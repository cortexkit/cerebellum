//! Delete the durable profile of a Fonso that no longer exists, sign-ins
//! included. The caller has just been told that the Fonso is gone for good,
//! holds the profile's custody and has closed its browser.
//!
//! The deletion has three steps, and stopping after any of them is safe:
//!
//! 1. The folder moves out of `profiles/` to a `.deleted-<random>` name. From
//!    then on nothing finds it as a profile.
//! 2. The record is removed. If step 1 was done and this one wasn't, the next
//!    run finds a record without a folder and removes it.
//! 3. The folder is deleted. [`ProfileRegistry::finish_deletions`] deletes one
//!    that was left behind.
//!
//! Every doubt keeps the folder where it is. macOS and Linux don't record
//! which folder a profile is, only its random name below the checked root. So
//! there the folder is held open, and the move must turn out to have moved
//! exactly that folder. Until that is known it only has a `.removing-<uuid>`
//! name, which nothing ever deletes: a later run puts it back first and starts
//! again. Windows records the folder's identity and moves the folder through
//! the handle on which it checked that identity.

use super::*;
#[cfg(windows)]
use crate::profile_custody::{
    FilesystemProfileCustodyJournal, KernelSupervisorLiveness, ProfileCustodyLockError,
};
use crate::profile_custody::{ProfileCustodyAcquisition, ProfileCustodyKey, ProfileCustodyLocks};

/// An error when anything about the profile is in doubt. It is then unchanged,
/// or at a step from which the next attempt goes on.
#[doc(hidden)]
pub fn delete_durable_profile(
    registry: &ProfileRegistry,
    agent: &str,
    executable: Option<&Path>,
) -> Result<DurableDeletion, RegistryError> {
    if !registry.durable_projects()?.contains(agent) {
        return Ok(DurableDeletion::NoProfile);
    }
    let taken = |_| RegistryError::Conflict;
    // A launch takes the same custody first. While a browser of this profile
    // runs, or couldn't be proven to have ended, it is taken.
    let mut locks =
        ProfileCustodyLocks::open_filesystem(registry.root().canonical_path()).map_err(taken)?;
    // A holder that died gives way. macOS and Linux then look at every process
    // before anything is moved.
    #[cfg(not(windows))]
    let acquired = locks
        .mint_holder()
        .and_then(|holder| locks.acquire(ProfileCustodyKey::durable(agent), holder));
    #[cfg(windows)]
    let acquired = acquire_from_dead_holder(registry, &mut locks, agent);
    let ProfileCustodyAcquisition::Acquired(claim) = acquired.map_err(taken)? else {
        return Err(RegistryError::Conflict);
    };
    let deleted =
        registry.delete_durable_for_good(agent, |folder| is_unused(folder, executable), |_| Ok(()));
    let _ = locks.release_exact(&claim);
    deleted
}

/// On Windows only the registry and the launch journal can say that a holder that
/// died has left no browser. A deleted Fonso never starts another one that would
/// clear the lock, so the deletion asks both.
#[cfg(windows)]
fn acquire_from_dead_holder(
    registry: &ProfileRegistry,
    locks: &mut ProfileCustodyLocks<FilesystemProfileCustodyJournal, KernelSupervisorLiveness>,
    agent: &str,
) -> Result<ProfileCustodyAcquisition, ProfileCustodyLockError> {
    let holder = locks.mint_holder()?;
    let acquired = locks.acquire_windows_at_rest(ProfileCustodyKey::durable(agent), holder, || {
        registry.durable_is_at_rest(agent)
    });
    // The record can still name a browser that was never started.
    #[cfg(windows_agent_browser_reviewed)]
    if matches!(
        acquired,
        Err(ProfileCustodyLockError::SupervisorLivenessUnavailable)
    ) {
        let holder = locks.mint_holder()?;
        return crate::browser_launch_service::take_from_holder_without_intent(
            registry, locks, agent, holder,
        );
    }
    acquired
}

#[cfg(unix)]
fn is_unused(folder: &Path, executable: Option<&Path>) -> bool {
    use crate::launch_recovery::{read_profile_evidence, SystemProcessTable};
    read_profile_evidence(folder, executable, &SystemProcessTable)
        .permits_clear()
        .is_ok()
}

/// A browser keeps files in its profile open, and Windows moves no folder while
/// anything in it is open. So the move itself is the proof.
#[cfg(windows)]
fn is_unused(_folder: &Path, _executable: Option<&Path>) -> bool {
    true
}

const DELETED_PREFIX: &str = ".deleted-";
#[cfg(unix)]
const REMOVING_PREFIX: &str = ".removing-";

/// What a deletion has just done. Tests stop it, or change the folder, there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeletionStep {
    /// The folder is proven, and nothing has changed yet.
    Checked,
    /// The folder has its `.removing-<uuid>` name.
    #[cfg(unix)]
    SetAside,
    /// The folder has its `.deleted-<random>` name.
    Renamed,
    RecordRemoved,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum DurableDeletion {
    /// This registry has no profile for the Fonso.
    NoProfile,
    Deleted,
    /// The record is gone and the folder has its `.deleted-<random>` name, but
    /// some of it is still on the disk.
    FolderLeft,
}

/// A profile folder that has its `.deleted-<random>` name.
struct Renamed {
    name: String,
    #[cfg(unix)]
    held: File,
    #[cfg(unix)]
    identity: FolderIdentity,
    #[cfg(windows)]
    identity: windows_fs::DirectoryIdentity,
}

impl ProfileRegistry {
    /// The projects that have a durable profile here.
    #[doc(hidden)]
    pub fn durable_projects(&self) -> Result<BTreeSet<String>, RegistryError> {
        if !self.artifact_enabled() {
            return Err(RegistryError::InvalidTransition);
        }
        Ok(self
            .read_document()?
            .into_iter()
            .flat_map(|document| document.records.into_values())
            .filter(|record| record.kind == ProfileKind::Durable)
            .map(|record| record.project_id)
            .collect())
    }

    /// Delete the durable profile of `project_id` for good.
    ///
    /// `unused` answers whether no process uses the folder at the given path.
    /// `after` runs after each step; an error from it stops the deletion there.
    pub(crate) fn delete_durable_for_good(
        &self,
        project_id: &str,
        unused: impl FnOnce(&Path) -> bool,
        mut after: impl FnMut(DeletionStep) -> io::Result<()>,
    ) -> Result<DurableDeletion, RegistryError> {
        if !self.artifact_enabled() {
            return Err(RegistryError::InvalidTransition);
        }
        let Some(record) = self.durable_record(project_id)? else {
            return Ok(DurableDeletion::NoProfile);
        };
        require_deletable(project_id, &record)?;
        // Looking at every process takes a while, and other Fonsos can't start
        // a browser while the slot is held. The caller's custody keeps this
        // Fonso from starting one meanwhile.
        if !unused(&self.root.canonical_path().join(&record.target)) {
            return Err(RegistryError::Conflict);
        }
        let slot = self.acquire_slot_lock()?;
        if self.durable_record(project_id)?.as_ref() != Some(&record) {
            return Err(RegistryError::Conflict);
        }
        let renamed = self.move_out_of_profiles(&record, &mut after)?;
        self.remove_record_locked(project_id)?;
        // Deleting a large folder takes a while too.
        drop(slot);
        after(DeletionStep::RecordRemoved)?;
        let Some(renamed) = renamed else {
            return Ok(DurableDeletion::Deleted);
        };
        Ok(match self.delete_renamed(renamed) {
            Ok(()) => DurableDeletion::Deleted,
            Err(_) => DurableDeletion::FolderLeft,
        })
    }

    /// Whether the registry can be read and names no browser that has the
    /// durable profile of `project_id` or may still have it.
    #[cfg(windows)]
    pub(crate) fn durable_is_at_rest(&self, project_id: &str) -> bool {
        self.durable_record(project_id).is_ok_and(|record| {
            record.is_none_or(|record| require_deletable(project_id, &record).is_ok())
        })
    }

    fn durable_record(&self, project_id: &str) -> Result<Option<RegistryRecord>, RegistryError> {
        Ok(self
            .read_document()?
            .and_then(|mut document| document.records.remove(project_id)))
    }

    /// Delete the `.deleted-<random>` folders that an interrupted deletion left
    /// in the root. Returns how many are still there.
    #[doc(hidden)]
    pub fn finish_deletions(&self) -> Result<usize, RegistryError> {
        // Reading the registry also checks that this is the recorded root.
        if !self.artifact_enabled() || self.read_document()?.is_none() {
            return Ok(0);
        }
        self.root.revalidate()?;
        let mut left = 0;
        for entry in fs::read_dir(self.root.canonical_path())? {
            let name = entry?.file_name();
            let Some(name) = name.to_str().filter(|name| is_deleted_name(name)) else {
                continue;
            };
            let deleted = self
                .hold_leftover(name)
                .and_then(|folder| self.delete_renamed(folder));
            left += usize::from(deleted.is_err());
        }
        Ok(left)
    }
}

/// Refuse a record that isn't this project's own durable profile at rest.
fn require_deletable(project_id: &str, record: &RegistryRecord) -> Result<(), RegistryError> {
    let own = record.kind == ProfileKind::Durable
        && record.project_id == project_id
        && record
            .profile_uuid
            .bytes()
            .all(|byte| byte == b'-' || byte.is_ascii_hexdigit())
        && record.target == format!("profiles/{}", record.profile_uuid);
    if !own {
        return Err(RegistryError::Conflict);
    }
    let at_rest = matches!(
        record.state,
        ProfileState::Available | ProfileState::Released | ProfileState::Provisional
    ) && record.quarantine.is_none()
        && record.seal_state != SealState::Ambiguous;
    let observation = LivenessObservation {
        session: record.session_id.clone(),
        attachment: record.attachment_id.clone(),
        supervised_process: record.process.clone(),
        ..LivenessObservation::all_absent(record.generation, record.generation)
    };
    if !at_rest || !observation.proves_absence(record.generation, record.generation) {
        return Err(RegistryError::InvalidTransition);
    }
    Ok(())
}

fn deleted_name() -> Result<String, RegistryError> {
    let mut random = [0_u8; 16];
    getrandom::getrandom(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    Ok(format!("{DELETED_PREFIX}{}", hex(&random)))
}

fn is_deleted_name(name: &str) -> bool {
    name.strip_prefix(DELETED_PREFIX).is_some_and(|random| {
        random.len() == 32
            && random
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct FolderIdentity {
    device: u64,
    inode: u64,
    /// `None` where the file system doesn't record one.
    birth: Option<SystemTime>,
}

#[cfg(unix)]
impl FolderIdentity {
    fn of(folder: &File) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt;
        let metadata = folder.metadata()?;
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            birth: metadata.created().ok(),
        })
    }
}

/// Open a folder below `parent` without following a link. `None` when there is
/// nothing under the name; anything that isn't a folder is an error.
#[cfg(unix)]
fn open_folder(parent: &File, name: &str) -> Result<Option<File>, RegistryError> {
    use rustix::{fs, io::Errno};
    let flags =
        fs::OFlags::RDONLY | fs::OFlags::DIRECTORY | fs::OFlags::NOFOLLOW | fs::OFlags::CLOEXEC;
    match fs::openat(parent, name, flags, fs::Mode::empty()) {
        Ok(folder) => Ok(Some(File::from(folder))),
        Err(Errno::NOENT) => Ok(None),
        Err(Errno::LOOP) => Err(RootError::SymlinkNotAllowed.into()),
        Err(Errno::NOTDIR) => Err(RootError::NotDirectory.into()),
        Err(error) => Err(io::Error::from(error).into()),
    }
}

/// Rename without ever replacing what has the new name already.
#[cfg(unix)]
fn rename_to_free_name(from: (&File, &str), to: (&File, &str)) -> io::Result<()> {
    rustix::fs::renameat_with(
        from.0,
        from.1,
        to.0,
        to.1,
        rustix::fs::RenameFlags::NOREPLACE,
    )
    .map_err(io::Error::from)
}

#[cfg(unix)]
impl ProfileRegistry {
    /// `None` when the record has no folder any more.
    fn move_out_of_profiles(
        &self,
        record: &RegistryRecord,
        after: &mut impl FnMut(DeletionStep) -> io::Result<()>,
    ) -> Result<Option<Renamed>, RegistryError> {
        self.root.revalidate()?;
        let root = &self.root.handle;
        let name = record.profile_uuid.as_str();
        let removing = format!("{REMOVING_PREFIX}{name}");
        let Some(profiles) = open_folder(root, "profiles")? else {
            return match open_folder(root, &removing)? {
                Some(_) => Err(RootError::Unstable.into()),
                None => Ok(None),
            };
        };
        // An earlier run stopped before it knew what it had moved. If the old
        // name is taken by now, neither folder can be told to be the profile.
        match rename_to_free_name((root, &removing), (&profiles, name)) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let Some(held) = open_folder(&profiles, name)? else {
            return Ok(None);
        };
        let identity = FolderIdentity::of(&held)?;
        self.require_own_folder(&held, identity)?;
        after(DeletionStep::Checked)?;
        rename_to_free_name((&profiles, name), (root, &removing))?;
        after(DeletionStep::SetAside)?;
        if !is_same_folder(root, &removing, identity) {
            // Not the folder that was checked. Put it back unless something
            // else has the name by now; then it stays here, undeleted.
            let _ = rename_to_free_name((root, &removing), (&profiles, name));
            return Err(RootError::Unstable.into());
        }
        let deleted = deleted_name()?;
        rename_to_free_name((root, &removing), (root, &deleted))?;
        // The folder must not come back under its old name after the record is
        // gone: a folder without a record keeps every Fonso from a new profile.
        root.sync_all()?;
        profiles.sync_all()?;
        after(DeletionStep::Renamed)?;
        Ok(Some(Renamed {
            name: deleted,
            held,
            identity,
        }))
    }

    /// Only a folder of this account on the root's own file system.
    fn require_own_folder(
        &self,
        folder: &File,
        identity: FolderIdentity,
    ) -> Result<(), RegistryError> {
        use std::os::unix::fs::MetadataExt;
        if folder.metadata()?.uid() != rustix::process::geteuid().as_raw()
            || identity.device != FolderIdentity::of(&self.root.handle)?.device
        {
            return Err(RootError::OutsideRoot.into());
        }
        Ok(())
    }

    fn hold_leftover(&self, name: &str) -> Result<Renamed, RegistryError> {
        let held = open_folder(&self.root.handle, name)?.ok_or(RootError::Unstable)?;
        let identity = FolderIdentity::of(&held)?;
        self.require_own_folder(&held, identity)?;
        Ok(Renamed {
            name: name.to_owned(),
            held,
            identity,
        })
    }

    /// Everything inside goes through the held folder, and links in it are
    /// removed, never followed. The last call removes only an empty folder.
    fn delete_renamed(&self, folder: Renamed) -> Result<(), RegistryError> {
        crate::login_capture::remove_everything_in(&folder.held)?;
        if !is_same_folder(&self.root.handle, &folder.name, folder.identity) {
            return Err(RootError::Unstable.into());
        }
        rustix::fs::unlinkat(
            &self.root.handle,
            folder.name.as_str(),
            rustix::fs::AtFlags::REMOVEDIR,
        )
        .map_err(io::Error::from)?;
        Ok(())
    }
}

#[cfg(unix)]
fn is_same_folder(parent: &File, name: &str, identity: FolderIdentity) -> bool {
    open_folder(parent, name)
        .ok()
        .flatten()
        .and_then(|folder| FolderIdentity::of(&folder).ok())
        == Some(identity)
}

#[cfg(windows)]
impl ProfileRegistry {
    /// `None` when the record has no folder any more.
    fn move_out_of_profiles(
        &self,
        record: &RegistryRecord,
        after: &mut impl FnMut(DeletionStep) -> io::Result<()>,
    ) -> Result<Option<Renamed>, RegistryError> {
        self.root.revalidate()?;
        let native = &self.root.native;
        let held = match native.inspect_profile_if_present(Path::new(&record.target)) {
            Ok(Some(held)) => held,
            Ok(None) => return Ok(None),
            // `profiles` itself is missing below the checked root.
            Err(windows_fs::OpenError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(None)
            }
            Err(error) => return Err(RootError::from(error).into()),
        };
        self.check_profile_pin(record, &held)?;
        revalidate_windows_profile(&held).map_err(RootError::from)?;
        after(DeletionStep::Checked)?;
        let identity = held.identity();
        let deleted = deleted_name()?;
        // Windows refuses this while anything inside the folder is open.
        held.rename_into_root(native, std::ffi::OsStr::new(&deleted), |observed| {
            require_windows_profile_identity(identity, observed)
        })
        .map_err(RootError::from)?;
        after(DeletionStep::Renamed)?;
        Ok(Some(Renamed {
            name: deleted,
            identity,
        }))
    }

    fn hold_leftover(&self, name: &str) -> Result<Renamed, RegistryError> {
        let held = self
            .root
            .native
            .inspect_profile(Path::new(name))
            .map_err(RootError::from)?;
        Ok(Renamed {
            name: name.to_owned(),
            identity: held.identity(),
        })
    }

    /// Everything inside goes through the held folder, and links in it are
    /// removed, never followed.
    fn delete_renamed(&self, folder: Renamed) -> Result<(), RegistryError> {
        let same = |observed| require_windows_profile_identity(folder.identity, observed);
        let held = self
            .root
            .native
            .open_profile(Path::new(&folder.name))
            .map_err(RootError::from)?;
        same(held.identity()).map_err(RootError::from)?;
        held.remove_tree(&self.root.native, same)
            .map_err(RootError::from)?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "deleted_tests.rs"]
mod tests;
