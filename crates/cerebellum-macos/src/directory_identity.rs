//! The identity of a directory that survives a restart, read from a
//! descriptor the caller holds: its volume's UUID, its inode and its birth
//! time.
//!
//! getattrlist(2) reports volume attributes only for a volume's root and
//! answers EINVAL for anything else (macOS 27.2 SDK manual). So the volume is
//! read through the mount point that the held directory's file system
//! reports: that path is opened as a directory, and its UUID is read only if
//! it is on the same file system and the same device as the held directory.
//! The device number itself is not reported as identity: macOS does not keep
//! it stable across boots.

use std::ffi::{c_void, CStr};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

/// From `<sys/attr.h>`.
const ATTR_BIT_MAP_COUNT: u16 = 5;
const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
const ATTR_VOL_INFO: u32 = 0x8000_0000;
const ATTR_VOL_UUID: u32 = 0x0004_0000;

/// The reply's length word, the returned-attributes set (five 32-bit
/// groups), then the 16-byte volume UUID.
const UUID_OFFSET: usize = 4 + 5 * 4;
const REPLY_LENGTH: usize = UUID_OFFSET + 16;

/// What identifies a directory across restarts, as read. The birth time is
/// reported exactly as fstat gave it, even when it is zero; whether a
/// reading is usable as an identity is for the caller to decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirectoryIdentity {
    pub volume_uuid: [u8; 16],
    pub inode: u64,
    pub birth_seconds: i64,
    pub birth_nanoseconds: i64,
}

/// Why no identity was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectoryIdentityError {
    /// A system call failed with this errno.
    Os(i32),
    /// The descriptor is not on a directory.
    NotADirectory,
    /// The file system reported no usable mount point path.
    MountPathUnreadable,
    /// What opened at the mount point path is not on the held directory's
    /// file system and device.
    MountRootDiffers,
    /// The volume reported no UUID, a reply too short to hold one, or an
    /// all-zero one.
    VolumeUuidUnreported,
}

/// `struct attrlist` from `<sys/attr.h>`.
#[repr(C)]
struct AttrList {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

/// Room for the reply, aligned as the kernel writes 32-bit words into it.
#[repr(C, align(8))]
struct ReplyBuffer([u8; 64]);

/// Read the identity of the directory `directory` is held on.
pub fn directory_identity(
    directory: BorrowedFd<'_>,
) -> Result<DirectoryIdentity, DirectoryIdentityError> {
    let held = file_status(directory.as_raw_fd())?;
    if held.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return Err(DirectoryIdentityError::NotADirectory);
    }
    let held_file_system = file_system_status(directory.as_raw_fd())?;
    let mount_root = open_mount_root(&held_file_system)?;
    let mount_status = file_status(mount_root.as_raw_fd())?;
    let mount_file_system = file_system_status(mount_root.as_raw_fd())?;
    if mount_status.st_dev != held.st_dev
        || fsid_bytes(&mount_file_system.f_fsid) != fsid_bytes(&held_file_system.f_fsid)
    {
        return Err(DirectoryIdentityError::MountRootDiffers);
    }
    Ok(DirectoryIdentity {
        volume_uuid: volume_uuid(mount_root.as_raw_fd())?,
        inode: held.st_ino,
        birth_seconds: held.st_birthtime,
        birth_nanoseconds: held.st_birthtime_nsec,
    })
}

fn last_os_error() -> DirectoryIdentityError {
    DirectoryIdentityError::Os(io::Error::last_os_error().raw_os_error().unwrap_or(0))
}

fn file_status(descriptor: i32) -> Result<libc::stat, DirectoryIdentityError> {
    let mut status = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `status` is writable for one `stat`, which fstat fills on success.
    if unsafe { libc::fstat(descriptor, status.as_mut_ptr()) } != 0 {
        return Err(last_os_error());
    }
    // SAFETY: fstat succeeded, so every field is initialised.
    Ok(unsafe { status.assume_init() })
}

fn file_system_status(descriptor: i32) -> Result<libc::statfs, DirectoryIdentityError> {
    let mut status = MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `status` is writable for one `statfs`, which fstatfs fills on
    // success.
    if unsafe { libc::fstatfs(descriptor, status.as_mut_ptr()) } != 0 {
        return Err(last_os_error());
    }
    // SAFETY: fstatfs succeeded, so every field is initialised.
    Ok(unsafe { status.assume_init() })
}

/// Open the mount point `file_system` reports, as a directory, without
/// following a symbolic link in its last component.
fn open_mount_root(file_system: &libc::statfs) -> Result<OwnedFd, DirectoryIdentityError> {
    // SAFETY: the slice covers exactly the fixed `f_mntonname` array inside
    // `file_system`, which outlives it.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            file_system.f_mntonname.as_ptr().cast::<u8>(),
            file_system.f_mntonname.len(),
        )
    };
    let path = CStr::from_bytes_until_nul(bytes)
        .map_err(|_| DirectoryIdentityError::MountPathUnreadable)?;
    if path.to_bytes().first() != Some(&b'/') {
        return Err(DirectoryIdentityError::MountPathUnreadable);
    }
    // SAFETY: `path` is NUL-terminated and lives across the call.
    let descriptor = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if descriptor < 0 {
        return Err(last_os_error());
    }
    // SAFETY: open returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(descriptor) })
}

/// The file system id as raw bytes; `fsid_t` keeps its fields private.
fn fsid_bytes(fsid: &libc::fsid_t) -> [u8; 8] {
    const _: () = assert!(std::mem::size_of::<libc::fsid_t>() == 8);
    // SAFETY: `fsid_t` is two 32-bit integers, eight bytes with no padding
    // (asserted above), so reading it as bytes reads initialised memory.
    unsafe { std::ptr::read_unaligned(std::ptr::from_ref(fsid).cast::<[u8; 8]>()) }
}

/// The UUID of the volume whose root `mount_root` is held on.
fn volume_uuid(mount_root: i32) -> Result<[u8; 16], DirectoryIdentityError> {
    let mut request = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS,
        volattr: ATTR_VOL_INFO | ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut reply = ReplyBuffer([0; 64]);
    // SAFETY: `request` is a complete `attrlist`; `reply` is writable for the
    // length passed with it.
    let status = unsafe {
        libc::fgetattrlist(
            mount_root,
            std::ptr::from_mut(&mut request).cast::<c_void>(),
            reply.0.as_mut_ptr().cast::<c_void>(),
            reply.0.len(),
            0,
        )
    };
    if status != 0 {
        return Err(last_os_error());
    }
    reported_volume_uuid(&reply.0)
}

/// The volume UUID in a getattrlist reply, when the reply says it returned
/// one, is long enough to hold it, and it is not all zeros.
fn reported_volume_uuid(reply: &[u8]) -> Result<[u8; 16], DirectoryIdentityError> {
    let word = |offset: usize| {
        reply
            .get(offset..offset + 4)
            .and_then(|bytes| bytes.try_into().ok())
            .map(u32::from_ne_bytes)
    };
    let unreported = DirectoryIdentityError::VolumeUuidUnreported;
    let length = word(0).and_then(|length| usize::try_from(length).ok());
    // The returned-attributes set: common attributes, then volume ones.
    let returned_volume = word(8).ok_or(unreported)?;
    if !length.is_some_and(|length| (REPLY_LENGTH..=reply.len()).contains(&length))
        || returned_volume & ATTR_VOL_UUID == 0
    {
        return Err(unreported);
    }
    let uuid: [u8; 16] = reply
        .get(UUID_OFFSET..REPLY_LENGTH)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(unreported)?;
    if uuid == [0; 16] {
        return Err(unreported);
    }
    Ok(uuid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(length: u32, returned_volume: u32, uuid: [u8; 16]) -> [u8; 64] {
        let mut bytes = [0_u8; 64];
        bytes[..4].copy_from_slice(&length.to_ne_bytes());
        bytes[4..8].copy_from_slice(&ATTR_CMN_RETURNED_ATTRS.to_ne_bytes());
        bytes[8..12].copy_from_slice(&returned_volume.to_ne_bytes());
        bytes[UUID_OFFSET..REPLY_LENGTH].copy_from_slice(&uuid);
        bytes
    }

    #[test]
    fn a_reply_reports_a_uuid_only_when_it_says_so_and_holds_one() {
        let uuid = [7_u8; 16];
        let length = u32::try_from(REPLY_LENGTH).unwrap();
        assert_eq!(
            reported_volume_uuid(&reply(length, ATTR_VOL_UUID, uuid)),
            Ok(uuid)
        );
        for bad in [
            reply(length, 0, uuid),
            reply(length - 1, ATTR_VOL_UUID, uuid),
            reply(65, ATTR_VOL_UUID, uuid),
            reply(length, ATTR_VOL_UUID, [0; 16]),
        ] {
            assert_eq!(
                reported_volume_uuid(&bad),
                Err(DirectoryIdentityError::VolumeUuidUnreported)
            );
        }
    }

    #[test]
    fn a_held_directory_has_an_identity() {
        use std::os::fd::AsFd;
        let directory = std::fs::File::open("/tmp").unwrap();
        let identity = directory_identity(directory.as_fd()).unwrap();
        assert_ne!(identity.volume_uuid, [0; 16]);
    }
}
