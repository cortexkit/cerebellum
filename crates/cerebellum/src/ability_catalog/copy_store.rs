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
use sha2::{Digest, Sha256};

use super::{
    reader::MAX_BYTES,
    verify::{
        is_sha256, parse_copy, parse_inventory, CopySpec, MemberDigest, Pin, VerifiedPackage,
        ABILITY, MANIFEST, MODULE,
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

const TEMP_PREFIX: &str = ".prefetch-";
const MEMBER_NAMES: [&str; 3] = [MANIFEST, ABILITY, MODULE];
static COPY_INVALID: AtomicU64 = AtomicU64::new(0);
static SWEEP_FAILED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn health_counts() -> (u64, u64) {
    (
        COPY_INVALID.load(Ordering::Relaxed),
        SWEEP_FAILED.load(Ordering::Relaxed),
    )
}

#[derive(Debug)]
pub(crate) struct CopyInvalid;

impl CopyInvalid {
    pub(crate) const CODE: &'static str = "ability_copy_invalid";
}

pub(crate) struct LoadedCopy {
    pub(crate) package: Package,
    // Keep this value alive through the whole call, including guest execution.
    hold: Arc<()>,
}

impl LoadedCopy {
    pub(super) fn into_hold(self) -> Arc<()> {
        self.hold
    }
}

#[derive(Default)]
struct State {
    held: HashMap<String, Weak<()>>,
}

pub(crate) struct CopyStore {
    root: PathBuf,
    state: Mutex<State>,
    #[cfg(test)]
    pub(super) prefetched_reads: AtomicU64,
}

impl CopyStore {
    pub(crate) fn startup(data_home: &Path) -> Self {
        let store = Self::at_data_home(data_home);
        if store.sweep(None).is_err() {
            SWEEP_FAILED.fetch_add(1, Ordering::Relaxed);
        }
        store
    }

    pub(super) fn at_data_home(data_home: &Path) -> Self {
        Self {
            root: data_home.join("cortexkit/cerebellum/abilities/packages"),
            state: Mutex::default(),
            #[cfg(test)]
            prefetched_reads: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Load from the expected digests of an applied package, not from disk metadata.
    #[allow(
        dead_code,
        reason = "The installed resolver uses this entry point once it has an applied record"
    )]
    pub(crate) fn load(&self, spec: &CopySpec) -> Result<LoadedCopy, CopyInvalid> {
        let result = (|| {
            let mut state = self.lock();
            let root = Directory::open(&self.root, false)?;
            Self::load_locked(&mut state, &root, spec)
        })();
        result.map_err(|_| {
            COPY_INVALID.fetch_add(1, Ordering::Relaxed);
            CopyInvalid
        })
    }

    fn load_locked(state: &mut State, root: &Directory, spec: &CopySpec) -> io::Result<LoadedCopy> {
        let digest = copy_name(spec)?;
        let directory = root.child(digest)?;
        let package = read_package(&directory, spec)?;
        Ok(LoadedCopy {
            package,
            hold: state.hold(digest),
        })
    }

    /// Only a missing copy falls back to prefetch. A corrupt copy might still be referenced
    /// by an applied record or an in-flight call, so do not replace or delete it here.
    pub(super) fn load_prefetched(&self, pin: &Pin) -> io::Result<Option<(CopySpec, LoadedCopy)>> {
        #[cfg(test)]
        self.prefetched_reads.fetch_add(1, Ordering::Relaxed);
        if !pin.valid() {
            return Err(invalid());
        }
        let mut state = self.lock();
        let directory =
            Directory::open(&self.root, false).and_then(|root| root.child(&pin.archive_sha256));
        let directory = match directory {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let manifest = directory.read(MANIFEST, MAX_BYTES)?;
        if format!("{:x}", Sha256::digest(&manifest)) != pin.manifest_sha256 {
            return Err(invalid());
        }
        let (spec, _) = parse_inventory(&manifest, pin).map_err(|_| invalid())?;
        let package = read_package(&directory, &spec)?;
        let hold = state.hold(&pin.archive_sha256);
        Ok(Some((spec, LoadedCopy { package, hold })))
    }

    pub(super) fn stage(self: Arc<Self>, package: VerifiedPackage) -> io::Result<PreparedCopy> {
        let mut state = self.lock();
        let root = Directory::open(&self.root, true)?;
        let spec = package.spec;
        match root.child(copy_name(&spec)?) {
            Ok(directory) => {
                read_package(&directory, &spec)?;
                let hold = state.hold(copy_name(&spec)?);
                return Ok(PreparedCopy {
                    store: Arc::clone(&self),
                    spec,
                    temp: None,
                    _hold: Some(hold),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }

        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce)
            .map_err(|_| io::Error::other("could not name package staging directory"))?;
        let temp = format!("{TEMP_PREFIX}{:032x}", u128::from_ne_bytes(nonce));
        let directory = root.create(&temp)?;
        let written = (|| {
            directory.write(MANIFEST, &package.manifest)?;
            directory.write(ABILITY, &package.ability)?;
            directory.write(MODULE, package.package.module_bytes().ok_or_else(invalid)?)?;
            directory.sync()
        })();
        drop(directory);
        if let Err(error) = written {
            let _ = root.remove_tree(&temp);
            return Err(error);
        }
        Ok(PreparedCopy {
            store: Arc::clone(&self),
            spec,
            temp: Some(temp),
            _hold: None,
        })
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
                // Startup runs before the first prefetch; a live sweep cannot touch staged temps.
                None => name.strip_prefix(TEMP_PREFIX).is_some_and(|suffix| {
                    suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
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
    fn hold(&mut self, digest: &str) -> Arc<()> {
        self.held.retain(|_, hold| hold.strong_count() > 0);
        if let Some(hold) = self.held.get(digest).and_then(Weak::upgrade) {
            return hold;
        }
        let hold = Arc::new(());
        self.held.insert(digest.to_owned(), Arc::downgrade(&hold));
        hold
    }
}

pub(super) struct PreparedCopy {
    store: Arc<CopyStore>,
    spec: CopySpec,
    temp: Option<String>,
    _hold: Option<Arc<()>>,
}

impl PreparedCopy {
    pub(super) fn publish(mut self) -> io::Result<Arc<()>> {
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
            self.temp = None;
        }
        root.sync()?;
        CopyStore::load_locked(&mut state, &root, &self.spec).map(|copy| copy.hold)
    }
}

impl Drop for PreparedCopy {
    fn drop(&mut self) {
        if let Some(temp) = self.temp.take() {
            let _lock = self.store.lock();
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
    if [&spec.manifest, &spec.ability, &spec.module]
        .into_iter()
        .try_fold(0_u64, |total, member| total.checked_add(member.bytes))
        .is_none_or(|total| total > MAX_BYTES)
    {
        return Err(invalid());
    }
    let manifest = read_member(directory, MANIFEST, &spec.manifest)?;
    let ability = read_member(directory, ABILITY, &spec.ability)?;
    let module = read_member(directory, MODULE, &spec.module)?;
    parse_copy(spec, &manifest, &ability, module).map_err(|_| invalid())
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
