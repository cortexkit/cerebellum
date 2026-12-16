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
//! it checks that the root and the directory are still the ones expected.
//!
//! What this cannot rule out, beyond what the system guarantees:
//! - creation names the new directory relative to the held root twice (to
//!   make it, then to open it), so a directory put in its place between the
//!   two would be the one identified;
//! - each removal unlinks by name relative to a held parent, so an entry
//!   swapped in between the last check and that unlink is the one unlinked:
//!   a file or symbolic link always, a directory only if it is empty;
//! - a removal that fails part way leaves the part already removed gone.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};

use rustix::fs::{mkdirat, open, openat, unlinkat, AtFlags, Dir, Mode, OFlags};
use rustix::io::Errno;

use super::{
    identity_changed_error, ProfileIdentity, ScratchIdentity, ScratchKind, StableIdentity,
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
/// identities in `expected`.
pub(super) fn remove_profile(
    root: &Path,
    name: &OsStr,
    expected: &ProfileIdentity,
) -> io::Result<()> {
    one_component(name)?;
    let root = open_root(root)?;
    if identity(&root)? != expected.root {
        return Err(identity_changed_error());
    }
    let directory = open_expected(&root, name, &expected.directory)?;
    remove_contents(&directory, expected.directory.device, 0)?;
    // The name must still lead to the same directory right before it goes.
    drop(open_expected(&root, name, &expected.directory)?);
    unlinkat(&root, name, AtFlags::REMOVEDIR)?;
    Ok(())
}

fn open_expected(root: &File, name: &OsStr, expected: &ScratchIdentity) -> io::Result<File> {
    let directory = match openat(root, name, WALK, Mode::empty()) {
        Ok(directory) => File::from(directory),
        // A symbolic link or something other than a directory now has the
        // name.
        Err(Errno::LOOP | Errno::NOTDIR) => return Err(identity_changed_error()),
        Err(error) => return Err(error.into()),
    };
    if identity(&directory)? != *expected {
        return Err(identity_changed_error());
    }
    Ok(directory)
}

fn remove_contents(directory: &File, device: u64, depth: usize) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(io::Error::other(
            "the profile directory is deeper than removal descends",
        ));
    }
    // Names first, then removal, so the listing never reads a directory
    // that is changing under it.
    let mut names = Vec::new();
    for entry in Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_bytes();
        if !matches!(name, b"." | b"..") {
            names.push(OsString::from_vec(name.to_vec()));
        }
    }
    for name in names {
        match openat(directory, &name, WALK, Mode::empty()) {
            Ok(child) => {
                let child = File::from(child);
                if child.metadata()?.dev() != device {
                    return Err(io::Error::other(
                        "another file system is mounted inside the profile directory",
                    ));
                }
                remove_contents(&child, device, depth + 1)?;
                unlinkat(directory, &name, AtFlags::REMOVEDIR)?;
            }
            // A file, a symbolic link (removed itself, never followed) or a
            // special file.
            Err(Errno::LOOP | Errno::NOTDIR) => unlinkat(directory, &name, AtFlags::empty())?,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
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
    Ok(StableIdentity {
        volume_uuid: reading.volume_uuid,
        inode: reading.inode,
        birth_seconds: reading.birth_seconds,
        birth_nanoseconds: reading.birth_nanoseconds,
    })
}

/// A host-neutral stand-in for tests on other Unix hosts: the device in
/// place of the volume UUID and no birth time. It exists only in tests, so
/// outside macOS no directory has a stable identity in a real build.
#[cfg(all(not(target_os = "macos"), test))]
fn stable_identity(file: &File) -> io::Result<StableIdentity> {
    let metadata = file.metadata()?;
    let mut volume_uuid = [0_u8; 16];
    volume_uuid[..8].copy_from_slice(&metadata.dev().to_be_bytes());
    Ok(StableIdentity {
        volume_uuid,
        inode: metadata.ino(),
        birth_seconds: 0,
        birth_nanoseconds: 0,
    })
}

#[cfg(all(not(target_os = "macos"), not(test)))]
fn stable_identity(_file: &File) -> io::Result<StableIdentity> {
    Err(io::ErrorKind::Unsupported.into())
}
