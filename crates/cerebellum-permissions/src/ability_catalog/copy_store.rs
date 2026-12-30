//! Private, content-addressed copies of just the files the loader needs.
//! The cache holds existing package formats, so an older build can ignore it.

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, MutexGuard, Weak,
    },
};

use cerebellum_ability::package::Package;
use cerebellum_core::format_floor::module_directory;
use sha2::{Digest, Sha256};

use super::{
    package_health::PackageHealth,
    reader::MAX_BYTES,
    verify::{
        is_sha256, parse_inventory, CopySpec, Inventory, MemberDigest, Pin, VerifiedPackage,
        MANIFEST, MAX_MANIFEST_BYTES,
    },
};

#[cfg(unix)]
pub(super) mod unix;
#[cfg(windows)]
pub(super) mod windows;
#[cfg(unix)]
pub(super) use unix::Directory;
#[cfg(windows)]
pub(super) use windows::Directory;

/// The store's folder below the module directory, one name per folder. On
/// Windows, joining "abilities/packages" onto a plain `C:\...` data home keeps
/// the `/` inside a single name, and the Windows no-follow walker refuses such
/// a name, so every open of the store would fail.
const ROOT_BELOW_MODULE: [&str; 2] = ["abilities", "packages"];
const TEMP_PREFIX: &str = ".prefetch-";
// Archive paths identify members in the pinned ck.json, never paths on disk.
const ABILITY_SLOT: &str = "ability.json";
const MODULE_SLOT: &str = "module.wasm";
const MEMBER_NAMES: [&str; 3] = [MANIFEST, ABILITY_SLOT, MODULE_SLOT];
static COPY_INVALID: AtomicU64 = AtomicU64::new(0);
static SWEEP_FAILED: AtomicU64 = AtomicU64::new(0);

pub fn health_counts() -> (u64, u64) {
    (
        COPY_INVALID.load(Ordering::Relaxed),
        SWEEP_FAILED.load(Ordering::Relaxed),
    )
}

#[derive(Debug)]
pub struct CopyInvalid;

impl CopyInvalid {
    pub const CODE: &'static str = "ability_copy_invalid";
}

pub struct LoadedCopy {
    pub package: Package,
    // Keep this value alive through the whole call, including guest execution.
    hold: Arc<Hold>,
}

impl LoadedCopy {
    pub(super) fn into_hold(self) -> Arc<Hold> {
        self.hold
    }
}

#[derive(Default)]
struct State {
    held: HashMap<String, Weak<Hold>>,
    retired: HashSet<String>,
    preparing: HashSet<String>,
    #[cfg(any(test, permission_fixtures))]
    remove_retired_once: Option<fn(&Directory, &str) -> io::Result<()>>,
    #[cfg(any(test, permission_fixtures))]
    before_prefetched_read: Option<Box<dyn FnOnce() + Send>>,
}

#[derive(Debug)]
pub struct Hold {
    store: Weak<CopyStore>,
    digest: String,
}

impl Drop for Hold {
    fn drop(&mut self) {
        if let Some(store) = self.store.upgrade() {
            let mut state = store.lock();
            store.collect_retired(&mut state, &self.digest);
        }
    }
}

pub struct CopyStore {
    root: PathBuf,
    state: Mutex<State>,
    pub(super) health: PackageHealth,
    #[cfg(any(test, permission_fixtures))]
    pub prefetched_reads: AtomicU64,
    #[cfg(any(test, permission_fixtures))]
    pub applied_loads: AtomicU64,
}

impl CopyStore {
    pub fn health(&self) -> &PackageHealth {
        &self.health
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn startup(data_home: &Path) -> Self {
        let store = Self::at_data_home(data_home);
        store.sweep_temps();
        store
    }

    pub(super) fn sweep_temps(&self) {
        if self.sweep(None).is_err() {
            SWEEP_FAILED.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn at_data_home(data_home: &Path) -> Self {
        Self {
            root: ROOT_BELOW_MODULE
                .iter()
                .fold(module_directory(data_home), |path, name| path.join(name)),
            state: Mutex::default(),
            health: PackageHealth::default(),
            #[cfg(any(test, permission_fixtures))]
            prefetched_reads: AtomicU64::new(0),
            #[cfg(any(test, permission_fixtures))]
            applied_loads: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn before_prefetched_read(&self, before: impl FnOnce() + Send + 'static) {
        self.lock().before_prefetched_read = Some(Box::new(before));
    }

    /// Load from the expected digests of an applied package, not from disk metadata.
    pub fn load(self: &Arc<Self>, spec: &CopySpec) -> Result<LoadedCopy, CopyInvalid> {
        #[cfg(any(test, permission_fixtures))]
        self.applied_loads.fetch_add(1, Ordering::Relaxed);
        let result = (|| {
            let mut state = self.lock();
            let root = Directory::open(&self.root, false)?;
            self.load_locked(&mut state, &root, spec)
        })();
        result.map_err(|_| {
            COPY_INVALID.fetch_add(1, Ordering::Relaxed);
            CopyInvalid
        })
    }

    fn load_locked(
        self: &Arc<Self>,
        state: &mut State,
        root: &Directory,
        spec: &CopySpec,
    ) -> io::Result<LoadedCopy> {
        let digest = copy_name(spec)?;
        let directory = root.child(digest)?;
        let package = read_package(&directory, spec)?;
        Ok(LoadedCopy {
            package,
            hold: state.hold(self, digest),
        })
    }

    /// The guide's archive path and digest, read from an applied copy's stored
    /// `ck.json`. The copy keeps no guide text; the catalog archive has it.
    pub fn guide_reference(&self, spec: &CopySpec) -> io::Result<(String, MemberDigest)> {
        let _state = self.lock();
        let root = Directory::open(&self.root, false)?;
        let directory = root.child(copy_name(spec)?)?;
        let manifest = read_member(&directory, MANIFEST, &spec.manifest)?;
        let inventory = parse_inventory(&manifest, &spec.pin).map_err(|_| invalid())?;
        if inventory.spec != *spec {
            return Err(invalid());
        }
        let (path, digest) = inventory.guide();
        Ok((path.to_owned(), digest.clone()))
    }

    /// Fall back to the catalog if the copy is missing or we cleared a retired leftover.
    pub fn load_prefetched(
        self: &Arc<Self>,
        pin: &Pin,
    ) -> io::Result<Option<(CopySpec, LoadedCopy)>> {
        #[cfg(any(test, permission_fixtures))]
        self.prefetched_reads.fetch_add(1, Ordering::Relaxed);
        if !pin.valid() {
            return Err(invalid());
        }
        let mut state = self.lock();
        #[cfg(any(test, permission_fixtures))]
        if let Some(before) = state.before_prefetched_read.take() {
            before();
        }
        let root = match Directory::open(&self.root, false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let digest = &pin.archive_sha256;
        let Some((spec, package)) =
            self.read_candidate(&mut state, &root, digest, |directory| {
                let manifest = directory.read(MANIFEST, MAX_MANIFEST_BYTES)?;
                if format!("{:x}", Sha256::digest(&manifest)) != pin.manifest_sha256 {
                    return Err(invalid());
                }
                let inventory = parse_inventory(&manifest, pin).map_err(|_| invalid())?;
                let package = read_payloads(directory, &inventory)?;
                Ok((inventory.spec, package))
            })?
        else {
            return Ok(None);
        };
        let hold = state.hold(self, digest);
        Ok(Some((spec, LoadedCopy { package, hold })))
    }

    fn read_candidate<T>(
        &self,
        state: &mut State,
        root: &Directory,
        digest: &str,
        read: impl FnOnce(&Directory) -> io::Result<T>,
    ) -> io::Result<Option<T>> {
        let directory = match root.child(digest) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let verified = read(&directory);
        // The open directory handle prevents deletion on Windows.
        drop(directory);
        match verified {
            Ok(value) => Ok(Some(value)),
            // Only a retired copy without live holds can be removed after a failed read.
            Err(_) if self.collect_retired(state, digest) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn stage(self: Arc<Self>, package: VerifiedPackage) -> io::Result<PreparedCopy> {
        let mut state = self.lock();
        let root = Directory::open(&self.root, true)?;
        let spec = package.spec;
        let digest = copy_name(&spec)?;
        if self
            .read_candidate(&mut state, &root, digest, |directory| {
                read_package(directory, &spec)
            })?
            .is_some()
        {
            let hold = state.hold(&self, digest);
            return Ok(PreparedCopy {
                store: Arc::clone(&self),
                spec,
                temp: None,
                _hold: Some(hold),
            });
        }

        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce)
            .map_err(|_| io::Error::other("could not name package staging directory"))?;
        let temp = format!("{TEMP_PREFIX}{:032x}", u128::from_ne_bytes(nonce));
        let directory = root.create(&temp)?;
        let written = (|| {
            directory.write(MANIFEST, &package.manifest)?;
            directory.write(ABILITY_SLOT, &package.ability)?;
            directory.write(
                MODULE_SLOT,
                package.package.module_bytes().ok_or_else(invalid)?,
            )?;
            directory.sync()
        })();
        drop(directory);
        if let Err(error) = written {
            let _ = root.remove_tree(&temp);
            return Err(error);
        }
        state.preparing.insert(temp.clone());
        Ok(PreparedCopy {
            store: Arc::clone(&self),
            spec,
            temp: Some(temp),
            _hold: None,
        })
    }

    pub(super) fn keep_referenced(&self, referenced: &HashSet<String>) {
        self.lock()
            .retired
            .retain(|digest| !referenced.contains(digest));
    }

    /// Called only with stable records, for digests referenced by neither record.
    pub(super) fn retire(&self, digests: &[String]) {
        let mut state = self.lock();
        for digest in digests.iter().filter(|digest| is_sha256(digest)) {
            state.retired.insert(digest.clone());
            self.collect_retired(&mut state, digest);
        }
    }

    fn collect_retired(&self, state: &mut State, digest: &str) -> bool {
        if !state.retired.contains(digest)
            || state
                .held
                .get(digest)
                .is_some_and(|hold| hold.strong_count() > 0)
        {
            return false;
        }
        let removed = Directory::open(&self.root, false).and_then(|root| {
            #[cfg(any(test, permission_fixtures))]
            if let Some(remove_tree) = state.remove_retired_once.take() {
                return remove_tree(&root, digest);
            }
            root.remove_tree(digest).and_then(|()| root.sync())
        });
        match removed {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                SWEEP_FAILED.fetch_add(1, Ordering::Relaxed);
                false
            }
            _ => {
                state.retired.remove(digest);
                true
            }
        }
    }

    /// The caller must keep both records stable while sweeping their combined references.
    pub(crate) fn sweep_unreferenced(&self, referenced: &HashSet<String>) -> io::Result<()> {
        self.sweep(Some(referenced)).inspect_err(|_| {
            SWEEP_FAILED.fetch_add(1, Ordering::Relaxed);
        })
    }

    fn sweep(&self, referenced: Option<&HashSet<String>>) -> io::Result<()> {
        let mut state = self.lock();
        let root = match Directory::open(&self.root, false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        state.held.retain(|_, hold| hold.strong_count() > 0);
        let mut removed = false;
        for name in root.names(usize::MAX)? {
            let Some(name) = name.to_str() else { continue };
            let remove = match referenced {
                None => name.strip_prefix(TEMP_PREFIX).is_some_and(|suffix| {
                    !state.preparing.contains(name)
                        && suffix.len() == 32
                        && suffix.bytes().all(|b| b.is_ascii_hexdigit())
                }),
                Some(referenced) => {
                    is_sha256(name) && !referenced.contains(name) && !state.held.contains_key(name)
                }
            };
            if remove {
                root.remove_tree(name)?;
                removed = true;
            }
        }
        if removed {
            root.sync()?;
        }
        Ok(())
    }
}

impl State {
    fn hold(&mut self, store: &Arc<CopyStore>, digest: &str) -> Arc<Hold> {
        self.held.retain(|_, hold| hold.strong_count() > 0);
        if let Some(hold) = self.held.get(digest).and_then(Weak::upgrade) {
            return hold;
        }
        let hold = Arc::new(Hold {
            store: Arc::downgrade(store),
            digest: digest.to_owned(),
        });
        self.held.insert(digest.to_owned(), Arc::downgrade(&hold));
        hold
    }
}

pub struct PreparedCopy {
    store: Arc<CopyStore>,
    spec: CopySpec,
    temp: Option<String>,
    _hold: Option<Arc<Hold>>,
}

impl PreparedCopy {
    pub fn publish(mut self) -> io::Result<Arc<Hold>> {
        let mut state = self.store.lock();
        let root = Directory::open(&self.store.root, false)?;
        let digest = copy_name(&self.spec)?;
        if let Some(temp) = self.temp.as_deref() {
            match root.child(digest) {
                Ok(_) => root.remove_tree(temp)?,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    root.publish(temp, digest)?
                }
                Err(error) => return Err(error),
            }
            state.preparing.remove(temp);
            self.temp = None;
        }
        root.sync()?;
        let copy = self.store.load_locked(&mut state, &root, &self.spec)?;
        // A new prefetch for identical bytes can arrive before an old call
        // releases the retiring copy. Keep the newly verified prefetch.
        state.retired.remove(digest);
        Ok(copy.hold)
    }
}

impl Drop for PreparedCopy {
    fn drop(&mut self) {
        if let Some(temp) = self.temp.take() {
            let mut state = self.store.lock();
            state.preparing.remove(&temp);
            let removed = Directory::open(&self.store.root, false)
                .and_then(|root| root.remove_tree(&temp).and_then(|()| root.sync()));
            if removed.is_err() {
                SWEEP_FAILED.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

fn copy_name(spec: &CopySpec) -> io::Result<&str> {
    let digest = &spec.pin.archive_sha256;
    is_sha256(digest)
        .then_some(digest.as_str())
        .ok_or_else(invalid)
}

fn read_package(directory: &Directory, spec: &CopySpec) -> io::Result<Package> {
    if spec.manifest.bytes > MAX_MANIFEST_BYTES
        || [&spec.manifest, &spec.ability, &spec.module]
            .into_iter()
            .try_fold(0_u64, |total, member| total.checked_add(member.bytes))
            .is_none_or(|total| total > MAX_BYTES)
    {
        return Err(invalid());
    }
    let manifest = read_member(directory, MANIFEST, &spec.manifest)?;
    let inventory = parse_inventory(&manifest, &spec.pin).map_err(|_| invalid())?;
    if inventory.spec != *spec {
        return Err(invalid());
    }
    read_payloads(directory, &inventory)
}

fn read_payloads(directory: &Directory, inventory: &Inventory) -> io::Result<Package> {
    let names = directory.names(MEMBER_NAMES.len() + 1)?;
    if names.len() != MEMBER_NAMES.len()
        || names.iter().any(|name| {
            !name
                .to_str()
                .is_some_and(|name| MEMBER_NAMES.contains(&name))
        })
    {
        return Err(invalid());
    }
    let ability = read_member(directory, ABILITY_SLOT, &inventory.spec.ability)?;
    let module = read_member(directory, MODULE_SLOT, &inventory.spec.module)?;
    inventory
        .load_package(&ability, module)
        .map_err(|_| invalid())
}

fn read_member(directory: &Directory, name: &str, digest: &MemberDigest) -> io::Result<Vec<u8>> {
    let bytes = directory.read(name, digest.bytes)?;
    if bytes.len() as u64 != digest.bytes
        || format!("{:x}", Sha256::digest(&bytes)) != digest.sha256
    {
        return Err(invalid());
    }
    Ok(bytes)
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

#[cfg(test)]
mod tests;
