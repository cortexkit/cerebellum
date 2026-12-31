//! The capture directory on the real file system, reached through held
//! descriptors.
//!
//! Every operation here opens the capture root by walking from `/` one
//! component at a time without following symbolic links, then reaches the
//! profile directory through that held root descriptor, never through a
//! joined path name. Removal descends through held descriptors as well: it
//! does not follow symbolic links inside the profile, does not descend into
//! another mounted file system, and stops past a fixed depth. Before it
//! descends, and again just before it unlinks the profile directory itself,
//! it checks that the root and the directory are still the ones expected,
//! comparing their complete identities, stable ones included.
//!
//! What this cannot rule out, beyond what the system guarantees:
//! - creation names the new directory relative to the held root twice (to
//!   make it, then to open it), so a directory put in its place between the
//!   two would be the one identified;
//! - each removal unlinks by name relative to a held parent, so an entry
//!   swapped in between the last check and that unlink is the one unlinked:
//!   a file or symbolic link always, a directory only if it is empty;
//! - a removal that fails part way leaves the part already removed gone; it
//!   is reported as a failure, never as a finished removal.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use rustix::fs::{mkdirat, open, openat, unlinkat, AtFlags, Dir, Mode, OFlags};
use rustix::io::Errno;

use super::{
    identity_changed_error, ProfileIdentity, RemovalGate, ScratchIdentity, ScratchKind,
    StableIdentity,
};

/// Directories only, never through a symbolic link, and never blocking on
/// a special file that happens to be in the way.
const WALK: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC)
    .union(OFlags::NONBLOCK);

/// How deep removal descends inside one profile. A browser profile is far
/// shallower; anything deeper is left in place and the removal fails.
const MAX_DEPTH: usize = 64;

/// Test seam: runs just before each listed entry is opened, on whichever
/// thread removes, so a test can make one of its own entries disappear at
/// that moment. A hook must ignore names it did not plant.
#[cfg(test)]
pub(super) type BeforeChild = Box<dyn FnMut(&OsStr) + Send>;

#[cfg(test)]
pub(super) static BEFORE_CHILD: std::sync::Mutex<Option<BeforeChild>> = std::sync::Mutex::new(None);

/// Create `name` in `root` exclusively and read both identities from the
/// descriptors held on them.
pub(super) fn create_profile(root: &Path, name: &OsStr) -> io::Result<ProfileIdentity> {
    one_component(name)?;
    let root = open_root(root)?;
    // Only inside a private root of this user's, as the capture prepares it.
    if !identity(&root)?.is_private_directory() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    mkdirat(&root, name, Mode::RWXU)?;
    let directory = open_child(&root, name)?;
    identities(&root, &directory)
}

/// Read the identities of `root` and of `name` in it.
pub(super) fn profile_identity(root: &Path, name: &OsStr) -> io::Result<ProfileIdentity> {
    one_component(name)?;
    let root = open_root(root)?;
    let directory = open_child(&root, name)?;
    identities(&root, &directory)
}

/// Remove `name` in `root` and everything in it while both still have the
/// complete identities in `expected`, stable identities included. Without a
/// recorded stable identity nothing is removed.
///
/// `gate` passes right before the first unlink, wherever in the tree that
/// is: after the identity checks below and after the listings that led to
/// that entry. For an empty profile that is right before the profile itself
/// is unlinked. A refusal leaves the whole tree as it was.
///
/// `NotFound` means only one thing: the verified root holds nothing under
/// `name`. Every other missing entry, including one that vanished part way
/// through, is reported as another error, so it never reads as a removal.
pub(super) fn remove_profile(
    root: &Path,
    name: &OsStr,
    expected: &ProfileIdentity,
    gate: &mut RemovalGate<'_>,
) -> io::Result<()> {
    one_component(name)?;
    let Some((expected_root, expected_directory)) = expected.stable else {
        return Err(identity_changed_error());
    };
    let root = open_root(root).map_err(not_absence)?;
    check_root(&root, expected, &expected_root)?;
    let directory = match openat(&root, name, WALK, Mode::empty()) {
        Ok(directory) => File::from(directory),
        // The checked root holds nothing under the name: the profile is gone.
        Err(Errno::NOENT) => return Err(io::ErrorKind::NotFound.into()),
        Err(Errno::LOOP | Errno::NOTDIR) => return Err(identity_changed_error()),
        Err(error) => return Err(not_absence(error.into())),
    };
    check_directory(&directory, expected, &expected_directory)?;
    remove_contents(&directory, expected.directory.device, 0, gate).map_err(not_absence)?;
    // Right before the last unlink: the held root is still the one checked,
    // and the name still leads to the same directory.
    check_root(&root, expected, &expected_root)?;
    let again = match openat(&root, name, WALK, Mode::empty()) {
        Ok(directory) => File::from(directory),
        Err(Errno::LOOP | Errno::NOTDIR) => return Err(identity_changed_error()),
        Err(error) => return Err(not_absence(error.into())),
    };
    check_directory(&again, expected, &expected_directory)?;
    // Already passed when anything inside was removed; for an empty profile
    // this is the first and only removal.
    gate.pass()?;
    unlinkat(&root, name, AtFlags::REMOVEDIR).map_err(|error| not_absence(error.into()))?;
    Ok(())
}

fn check_root(
    root: &File,
    expected: &ProfileIdentity,
    expected_stable: &StableIdentity,
) -> io::Result<()> {
    let same = identity(root).map_err(not_absence)? == expected.root
        && stable_identity(root).ok().as_ref() == Some(expected_stable);
    if same {
        Ok(())
    } else {
        Err(identity_changed_error())
    }
}

fn check_directory(
    directory: &File,
    expected: &ProfileIdentity,
    expected_stable: &StableIdentity,
) -> io::Result<()> {
    let same = identity(directory).map_err(not_absence)? == expected.directory
        && stable_identity(directory).ok().as_ref() == Some(expected_stable);
    if same {
        Ok(())
    } else {
        Err(identity_changed_error())
    }
}

/// A `NotFound` that does not prove the profile absent, reported as another
/// error so no caller takes it for a finished removal.
fn not_absence(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::NotFound {
        io::Error::other("an entry disappeared while the profile was being removed")
    } else {
        error
    }
}

/// Empty the held `directory`. Links in it are removed, never followed, and
/// another file system mounted inside is left as it is.
#[doc(hidden)]
pub fn remove_everything_in(directory: &File) -> io::Result<()> {
    let device = directory.metadata()?.dev();
    let mut gate = RemovalGate::new(|| true);
    remove_contents(directory, device, 0, &mut gate).map_err(not_absence)
}

/// Empty `directory`. An entry that can't be removed stays and the others go all
/// the same, because the cookies may come after it. The first error is returned
/// at the end. Only a refusal of `gate` stops at once.
fn remove_contents(
    directory: &File,
    device: u64,
    depth: usize,
    gate: &mut RemovalGate<'_>,
) -> io::Result<()> {
    let mut first_error = None;
    remove_what_goes(directory, device, depth, gate, &mut first_error)?;
    first_error.map_or(Ok(()), Err)
}

/// Fails only when `gate` refuses. Every other error is kept in `first_error`.
fn remove_what_goes(
    directory: &File,
    device: u64,
    depth: usize,
    gate: &mut RemovalGate<'_>,
    first_error: &mut Option<io::Error>,
) -> io::Result<()> {
    let names = if depth > MAX_DEPTH {
        Err(io::Error::other(
            "the profile directory is deeper than removal descends",
        ))
    } else {
        names_in(directory)
    };
    let names = match names {
        Ok(names) => names,
        Err(error) => {
            first_error.get_or_insert(error);
            return Ok(());
        }
    };
    for name in names {
        #[cfg(test)]
        if let Some(hook) = BEFORE_CHILD
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            hook(&name);
        }
        let flags = match open_child_directory(directory, &name, device) {
            Ok(Some(child)) => {
                remove_what_goes(&child, device, depth + 1, gate, first_error)?;
                AtFlags::REMOVEDIR
            }
            Ok(None) => AtFlags::empty(),
            Err(error) => {
                first_error.get_or_insert(error);
                continue;
            }
        };
        gate.pass()?;
        // A folder that kept something isn't empty and stays too.
        if let Err(error) = unlinkat(directory, &name, flags) {
            first_error.get_or_insert(error.into());
        }
    }
    Ok(())
}

/// Every name in `directory`, read before anything is removed, so that the
/// listing never reads a directory that is changing under it.
fn names_in(directory: &File) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if !matches!(name, b"." | b"..") {
            names.push(OsString::from_vec(name.to_vec()));
        }
    }
    Ok(names)
}

/// The directory `name`, or `None` for a file, a special file or a symbolic
/// link, which is removed itself and never followed.
fn open_child_directory(directory: &File, name: &OsStr, device: u64) -> io::Result<Option<File>> {
    match openat(directory, name, WALK, Mode::empty()) {
        Ok(child) => {
            let child = File::from(child);
            if child.metadata()?.dev() != device {
                return Err(io::Error::other(
                    "another file system is mounted inside the profile directory",
                ));
            }
            Ok(Some(child))
        }
        Err(Errno::LOOP | Errno::NOTDIR) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// The capture root, opened from `/` one component at a time without
/// following a symbolic link anywhere on the way.
fn open_root(root: &Path) -> io::Result<File> {
    if !root.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut current = File::from(open("/", WALK, Mode::empty())?);
    for component in root.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => current = open_child(&current, name)?,
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
    }
    Ok(current)
}

fn open_child(parent: &File, name: &OsStr) -> io::Result<File> {
    Ok(File::from(openat(parent, name, WALK, Mode::empty())?))
}

/// `name` must be a single ordinary path component.
fn one_component(name: &OsStr) -> io::Result<()> {
    let mut components = Path::new(name).components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(only)), None) if only == name => Ok(()),
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

fn identities(root: &File, directory: &File) -> io::Result<ProfileIdentity> {
    Ok(ProfileIdentity {
        root: identity(root)?,
        directory: identity(directory)?,
        stable: stable_identity(root)
            .and_then(|root| Ok((root, stable_identity(directory)?)))
            .ok(),
    })
}

/// The identity of the file a descriptor is held on.
fn identity(file: &File) -> io::Result<ScratchIdentity> {
    let metadata = file.metadata()?;
    let kind = if metadata.is_dir() {
        ScratchKind::Directory
    } else if metadata.is_file() {
        ScratchKind::File
    } else {
        ScratchKind::Other
    };
    Ok(ScratchIdentity {
        kind,
        owned_by_this_user: metadata.uid() == rustix::process::geteuid().as_raw(),
        private: metadata.mode() & 0o077 == 0,
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(target_os = "macos")]
fn stable_identity(file: &File) -> io::Result<StableIdentity> {
    use std::os::fd::AsFd;
    let reading = cerebellum_macos::directory_identity(file.as_fd())
        .map_err(|_| io::Error::from(io::ErrorKind::Unsupported))?;
    stable_from_reading(StableIdentity {
        volume_uuid: reading.volume_uuid,
        inode: reading.inode,
        birth_seconds: reading.birth_seconds,
        birth_nanoseconds: reading.birth_nanoseconds,
    })
}

/// A reading as a stable identity, or unreadable when its birth time cannot
/// tell this directory from a later one with the same inode. A file system
/// that keeps no birth time reports zero, and every directory on it would
/// then share that time; a time at or before the epoch, or nanoseconds out
/// of range, are no reading either.
#[cfg(any(target_os = "macos", test, browser_fixtures))]
fn stable_from_reading(reading: StableIdentity) -> io::Result<StableIdentity> {
    if reading.birth_seconds <= 0 || !(0..1_000_000_000).contains(&reading.birth_nanoseconds) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(reading)
}

/// A host-neutral stand-in for tests on other Unix hosts: the device in
/// place of the volume UUID and a fixed birth time, since none is read
/// here. It exists only in tests, so outside macOS no directory has a
/// stable identity in a real build.
#[cfg(all(not(target_os = "macos"), any(test, browser_fixtures)))]
fn stable_identity(file: &File) -> io::Result<StableIdentity> {
    let metadata = file.metadata()?;
    let mut volume_uuid = [0_u8; 16];
    volume_uuid[..8].copy_from_slice(&metadata.dev().to_be_bytes());
    stable_from_reading(StableIdentity {
        volume_uuid,
        inode: metadata.ino(),
        birth_seconds: 1,
        birth_nanoseconds: 0,
    })
}

#[cfg(all(not(target_os = "macos"), not(any(test, browser_fixtures))))]
fn stable_identity(_file: &File) -> io::Result<StableIdentity> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zero or otherwise unreported birth time is no stable identity: it
    /// cannot tell a directory from a later one that reuses its inode.
    #[test]
    fn an_unreported_birth_time_is_unreadable() {
        let reading = |birth_seconds, birth_nanoseconds| StableIdentity {
            volume_uuid: [7; 16],
            inode: 42,
            birth_seconds,
            birth_nanoseconds,
        };
        for (seconds, nanoseconds) in [(0, 0), (0, 5), (-1, 0), (1, -1), (1, 1_000_000_000)] {
            let error = stable_from_reading(reading(seconds, nanoseconds)).unwrap_err();
            assert_eq!(
                error.kind(),
                io::ErrorKind::Unsupported,
                "{seconds}.{nanoseconds}"
            );
        }
        assert_eq!(
            stable_from_reading(reading(1_700_000_000, 999_999_999)).unwrap(),
            reading(1_700_000_000, 999_999_999)
        );
    }
}
