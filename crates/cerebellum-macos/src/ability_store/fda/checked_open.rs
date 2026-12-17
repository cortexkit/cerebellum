use std::cell::Cell;
use std::ffi::{c_char, c_int, CStr};
use std::fs::File;
use std::io;
use std::mem::{self, MaybeUninit};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;

use rusqlite::ffi::{self, sqlite3_vfs};

use super::vnode::Identity;

type Open = unsafe extern "C" fn(*const c_char, c_int, c_int) -> c_int;

static ORIGINAL: OnceLock<Option<Open>> = OnceLock::new();

/// Install the Unix VFS store opener for the dedicated FDA helper process.
/// Call this at startup, before any SQLite connections or store workers exist.
/// A reader will refuse to open if the system SQLite lacks this hook.
pub fn initialize_fda_sqlite() {
    ORIGINAL.get_or_init(|| {
        // SAFETY: sqlite3_vfs_find returns a process-lifetime VFS. Startup
        // installs the hook before any threads use SQLite's Unix syscall table.
        unsafe {
            let unix = ffi::sqlite3_vfs_find(c"unix".as_ptr());
            let vfs: &sqlite3_vfs = unix.as_ref()?;
            if vfs.iVersion < 3 {
                return None;
            }
            let name = c"open".as_ptr();
            let original = vfs.xGetSystemCall?(unix, name)?;
            let set = vfs.xSetSystemCall?;
            // Unix SQLite's open entry uses (path, flags, mode), all fixed ABI
            // arguments even though libc's open is variadic.
            let original = mem::transmute::<unsafe extern "C" fn(), Open>(original);
            let hook = mem::transmute::<Open, unsafe extern "C" fn()>(open);
            (set(unix, name, Some(hook)) == ffi::SQLITE_OK).then_some(original)
        }
    });
}

pub(super) fn ready() -> bool {
    ORIGINAL.get().is_some_and(Option::is_some)
}

pub(super) struct CheckedFile {
    pub path: Vec<u8>,
    pub file: File,
    pub identity: Identity,
}

impl CheckedFile {
    pub(super) fn new(file: File, path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.as_os_str().as_bytes().to_vec(),
            identity: Identity::read(&file)?,
            file,
        })
    }
}

thread_local! {
    static STORE_FILE: Cell<*const CheckedFile> = const { Cell::new(std::ptr::null()) };
}

pub(super) fn with_checked_file<T>(checked: &CheckedFile, delegate: impl FnOnce() -> T) -> T {
    struct Restore(*const CheckedFile);
    impl Drop for Restore {
        fn drop(&mut self) {
            STORE_FILE.set(self.0);
        }
    }

    // The delegate makes synchronous calls on this thread. Restore the old
    // scope before returning the borrowed descriptor and path to the caller.
    let _restore = Restore(STORE_FILE.replace(checked));
    delegate()
}

unsafe extern "C" fn open(path: *const c_char, flags: c_int, mode: c_int) -> c_int {
    // SAFETY: SQLite passes a nul-terminated Unix path. A non-null scope is
    // borrowed until the delegate returns and is only visible on this thread.
    unsafe {
        if let Some(checked) = STORE_FILE.get().as_ref() {
            if !path.is_null()
                && CStr::from_ptr(path).to_bytes() == checked.path
                && flags & (libc::O_ACCMODE | libc::O_CREAT | libc::O_TRUNC) == libc::O_RDONLY
                && still_named(path, checked.identity)
            {
                // SQLite owns the duplicate. Keep the preflight copy until the
                // connection has closed so it cannot release a live POSIX lock.
                return libc::fcntl(checked.file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3);
            }
            *libc::__error() = libc::EACCES;
            return -1;
        }
        if let Some(original) = ORIGINAL.get().copied().flatten() {
            return original(path, flags, mode);
        }
        *libc::__error() = libc::EACCES;
        -1
    }
}

unsafe fn still_named(path: *const c_char, identity: Identity) -> bool {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the caller passes a live C string. lstat does not open the path or
    // follow a final symlink and initializes the stat output only on success.
    unsafe {
        if libc::lstat(path, stat.as_mut_ptr()) != 0 {
            return false;
        }
        let stat = stat.assume_init();
        stat.st_mode & libc::S_IFMT == libc::S_IFREG
            && stat.st_dev as u32 == identity.device
            && stat.st_ino == identity.inode
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn scoped_open_refuses_an_unexpected_name() {
        // Even a regular file with the expected identity must be refused when
        // SQLite's requested name does not match the name admitted to the scope.
        let _guard = super::super::tests::FIXTURE_LOCK.lock().unwrap();
        let path = std::env::current_exe().unwrap();
        let file = File::open(&path).unwrap();
        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let checked = CheckedFile::new(file, Path::new("/expected-store-file")).unwrap();
        let fd = with_checked_file(&checked, || {
            // SAFETY: this test supplies a live C string and fixed open flags.
            unsafe { open(path.as_ptr(), libc::O_RDONLY, 0) }
        });
        assert_eq!(fd, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EACCES)
        );
    }
}
