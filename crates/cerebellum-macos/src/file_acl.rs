//! Extended access lists from open Darwin file descriptors.

use std::ffi::{c_int, c_void};
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::ptr::{null_mut, NonNull};

type AclPtr = *mut c_void;
const ACL_TYPE_EXTENDED: c_int = 0x100;
const ACL_FIRST_ENTRY: c_int = 0;
const ACL_NEXT_ENTRY: c_int = -1;
const ACL_ENTRY_ONLY_INHERIT: c_int = 1 << 8;

extern "C" {
    fn acl_get_fd_np(fd: c_int, kind: c_int) -> AclPtr;
    fn acl_get_entry(acl: AclPtr, index: c_int, entry: *mut AclPtr) -> c_int;
    fn acl_get_tag_type(entry: AclPtr, tag: *mut c_int) -> c_int;
    fn acl_get_flagset_np(entry: AclPtr, flags: *mut AclPtr) -> c_int;
    fn acl_get_flag_np(flags: AclPtr, flag: c_int) -> c_int;
    fn acl_get_permset_mask_np(entry: AclPtr, permissions: *mut u64) -> c_int;
    fn acl_get_qualifier(entry: AclPtr) -> AclPtr;
    fn acl_free(pointer: AclPtr) -> c_int;
    fn mbr_uid_to_uuid(uid: libc::uid_t, uuid: *mut [u8; 16]) -> c_int;
}

struct Allocation(NonNull<c_void>);

impl Drop for Allocation {
    fn drop(&mut self) {
        // SAFETY: this is a unique allocation returned by the ACL API.
        unsafe { acl_free(self.0.as_ptr()) };
    }
}

pub struct FileAccessEntry {
    pub tag: c_int,
    pub inherit_only: bool,
    pub permissions: u64,
    pub subject: [u8; 16],
}

/// Read the access list of the file itself, not the current contents of its path.
pub fn file_access_list(file: &File) -> io::Result<Vec<FileAccessEntry>> {
    // SAFETY: the live File owns the descriptor for the whole call.
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    let Some(acl) = NonNull::new(acl).map(Allocation) else {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOENT) => Ok(Vec::new()),
            _ => Err(error),
        };
    };
    let mut entries = Vec::new();
    let mut index = ACL_FIRST_ENTRY;
    loop {
        let mut entry = null_mut();
        // SAFETY: entries and flag sets are borrowed from the live ACL. The
        // qualifier is a separately allocated UUID, also freed with acl_free.
        unsafe {
            if acl_get_entry(acl.0.as_ptr(), index, &mut entry) != 0 {
                let error = io::Error::last_os_error();
                return match error.raw_os_error() {
                    Some(libc::EINVAL) => Ok(entries),
                    _ => Err(error),
                };
            }
            let (mut tag, mut flags, mut permissions) = (0, null_mut(), 0);
            if acl_get_tag_type(entry, &mut tag) != 0
                || acl_get_flagset_np(entry, &mut flags) != 0
                || acl_get_permset_mask_np(entry, &mut permissions) != 0
            {
                return Err(io::Error::last_os_error());
            }
            let inherit_only = match acl_get_flag_np(flags, ACL_ENTRY_ONLY_INHERIT) {
                0 => false,
                1 => true,
                _ => return Err(io::Error::last_os_error()),
            };
            let qualifier = NonNull::new(acl_get_qualifier(entry))
                .map(Allocation)
                .ok_or_else(io::Error::last_os_error)?;
            entries.push(FileAccessEntry {
                tag,
                inherit_only,
                permissions,
                subject: *qualifier.0.cast::<[u8; 16]>().as_ptr(),
            });
        }
        index = ACL_NEXT_ENTRY;
    }
}

/// Read the user UUID that Darwin puts in access-list entries for this UID.
pub fn user_uuid(uid: u32) -> io::Result<[u8; 16]> {
    let mut uuid = [0; 16];
    // SAFETY: uuid is the 16-byte output buffer required by mbr_uid_to_uuid.
    match unsafe { mbr_uid_to_uuid(uid, &mut uuid) } {
        0 => Ok(uuid),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}
