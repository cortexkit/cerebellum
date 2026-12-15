use std::collections::BTreeMap;
use std::fs::File;
use std::io;
use std::mem::{size_of, MaybeUninit};
use std::os::fd::RawFd;
use std::os::unix::fs::MetadataExt;
use std::ptr;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Identity {
    pub device: u32,
    pub inode: u64,
}

impl Identity {
    pub(super) fn read(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            device: metadata.dev() as u32,
            inode: metadata.ino(),
        })
    }
}

/// A vnode descriptor seen by the kernel during a SQLite VFS call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SqliteVnodeOpen {
    pub descriptor: RawFd,
    pub device: u32,
    pub inode: u64,
    pub open_flags: u32,
}

impl SqliteVnodeOpen {
    pub fn is_read_only(self) -> bool {
        // proc_fileinfo reports the kernel's FREAD/FWRITE bits, not O_ACCMODE.
        self.open_flags & 3 == 1
    }

    pub(super) fn identity(self) -> Identity {
        Identity {
            device: self.device,
            inode: self.inode,
        }
    }
}

// The two structs and flavor are from <sys/proc_info.h>. libc supplies the
// nested vnode_info_path and proc_pidfdinfo but not these outer definitions.
const PROC_PIDFDVNODEPATHINFO: libc::c_int = 2;

#[repr(C)]
struct ProcFileInfo {
    open_flags: u32,
    status: u32,
    offset: libc::off_t,
    kind: i32,
    guard_flags: u32,
}

#[repr(C)]
struct VnodeFdInfoWithPath {
    file: ProcFileInfo,
    vnode: libc::vnode_info_path,
}

pub(super) type Snapshot = BTreeMap<RawFd, SqliteVnodeOpen>;

/// This opens no descriptors itself. In the helper no other thread opens files
/// while the store worker is in a VFS callback.
pub(super) fn snapshot() -> io::Result<Snapshot> {
    // SAFETY: getpid has no preconditions. A null list buffer asks for its size.
    let pid = unsafe { libc::getpid() };
    let required = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, ptr::null_mut(), 0) };
    if required <= 0 {
        return Err(io::Error::last_os_error());
    }
    let mut count = required as usize / size_of::<libc::proc_fdinfo>() + 16;
    loop {
        let mut entries = Vec::<libc::proc_fdinfo>::with_capacity(count);
        let capacity = libc::c_int::try_from(entries.capacity() * size_of::<libc::proc_fdinfo>())
            .map_err(io::Error::other)?;
        // SAFETY: entries provides writable capacity for the byte count.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                entries.as_mut_ptr().cast(),
                capacity,
            )
        };
        if written <= 0 {
            return Err(io::Error::last_os_error());
        }
        if written > capacity || !(written as usize).is_multiple_of(size_of::<libc::proc_fdinfo>())
        {
            return Err(io::Error::other("short descriptor list entry"));
        }
        if written == capacity {
            count *= 2;
            continue;
        }
        // SAFETY: the kernel wrote this many whole entries to the list.
        unsafe { entries.set_len(written as usize / size_of::<libc::proc_fdinfo>()) };
        return entries
            .into_iter()
            .filter(|entry| entry.proc_fdtype == libc::PROX_FDTYPE_VNODE as u32)
            .map(|entry| {
                let info = vnode(pid, entry.proc_fd)?;
                Ok((info.descriptor, info))
            })
            .collect();
    }
}

fn vnode(pid: libc::pid_t, descriptor: RawFd) -> io::Result<SqliteVnodeOpen> {
    let mut info = MaybeUninit::<VnodeFdInfoWithPath>::uninit();
    let size = size_of::<VnodeFdInfoWithPath>() as libc::c_int;
    // SAFETY: info has the size and alignment of this flavor's output struct.
    let written = unsafe {
        libc::proc_pidfdinfo(
            pid,
            descriptor,
            PROC_PIDFDVNODEPATHINFO,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return Err(if written <= 0 {
            io::Error::last_os_error()
        } else {
            io::Error::other("short vnode descriptor reading")
        });
    }
    // SAFETY: the kernel reported a complete reading.
    let info = unsafe { info.assume_init() };
    Ok(SqliteVnodeOpen {
        descriptor,
        device: info.vnode.vip_vi.vi_stat.vst_dev,
        inode: info.vnode.vip_vi.vi_stat.vst_ino,
        open_flags: info.file.open_flags,
    })
}
