use std::cell::Cell;
use std::collections::BTreeSet;
use std::ffi::{c_char, c_int, CStr};
use std::fs::File;
use std::io;
use std::mem::{self, MaybeUninit};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Mutex, OnceLock};

use rusqlite::ffi::{self, sqlite3_vfs};

use super::vnode::Identity;

type Open = unsafe extern "C" fn(*const c_char, c_int, c_int) -> c_int;
type Close = unsafe extern "C" fn(c_int) -> c_int;

static ORIGINAL: OnceLock<Option<Open>> = OnceLock::new();
static ORIGINAL_CLOSE: OnceLock<Close> = OnceLock::new();
// Descriptors the open hook duplicated for SQLite. Apple's SQLite closes its
// descriptors through a close entry that refuses these plain duplicates with
// EINVAL, which SQLite ignores, so the close hook must close them itself.
static DUPLICATES: Mutex<BTreeSet<c_int>> = Mutex::new(BTreeSet::new());

/// Install the Unix VFS store opener and closer for the dedicated FDA helper
/// process. Call this at startup, before any SQLite connections or store
/// workers exist. A reader will refuse to open if the system SQLite lacks
/// either hook.
pub fn initialize_fda_sqlite() {
    ORIGINAL.get_or_init(|| {
        // SAFETY: sqlite3_vfs_find returns a process-lifetime VFS. Startup
        // installs the hooks before any threads use SQLite's Unix syscall table.
        unsafe {
            let unix = ffi::sqlite3_vfs_find(c"unix".as_ptr());
            let vfs: &sqlite3_vfs = unix.as_ref()?;
            if vfs.iVersion < 3 {
                return None;
            }
            let get = vfs.xGetSystemCall?;
            let set = vfs.xSetSystemCall?;
            let open_name = c"open".as_ptr();
            let close_name = c"close".as_ptr();
            let original = get(unix, open_name)?;
            let original_close = get(unix, close_name)?;
            // Unix SQLite's open entry uses (path, flags, mode), all fixed ABI
            // arguments even though libc's open is variadic; close takes (fd).
            let original = mem::transmute::<unsafe extern "C" fn(), Open>(original);
            let original_close = mem::transmute::<unsafe extern "C" fn(), Close>(original_close);
            // Install the closer first: it passes every descriptor it did not
            // see duplicated to the original, so it is harmless on its own.
            ORIGINAL_CLOSE.get_or_init(|| original_close);
            let close_hook = mem::transmute::<Close, unsafe extern "C" fn()>(close);
            if set(unix, close_name, Some(close_hook)) != ffi::SQLITE_OK {
                return None;
            }
            let hook = mem::transmute::<Open, unsafe extern "C" fn()>(open);
            (set(unix, open_name, Some(hook)) == ffi::SQLITE_OK).then_some(original)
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

    pub(super) fn still_named(&self, path: &CStr) -> bool {
        path.to_bytes() == self.path && still_named(path, self.identity)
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
                && flags & (libc::O_ACCMODE | libc::O_CREAT | libc::O_TRUNC) == libc::O_RDONLY
                && checked.still_named(CStr::from_ptr(path))
            {
                // SQLite owns the duplicate. Keep the preflight copy until the
                // connection has closed so it cannot release a live POSIX lock.
                let fd = libc::fcntl(checked.file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3);
                if fd >= 0 && !duplicates().insert(fd) {
                    // The number was still listed, so a duplicate was closed
                    // without the close hook. Left in the set, it would make
                    // the hook plainly close whatever guarded descriptor
                    // Apple's open later gets that number, which the kernel
                    // punishes by killing the process. Drop the stale entry
                    // and refuse this open.
                    duplicates().remove(&fd);
                    libc::close(fd);
                    *libc::__error() = libc::EIO;
                    return -1;
                }
                return fd;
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

fn duplicates() -> std::sync::MutexGuard<'static, BTreeSet<c_int>> {
    DUPLICATES.lock().unwrap_or_else(|error| error.into_inner())
}

unsafe extern "C" fn close(fd: c_int) -> c_int {
    // SAFETY: SQLite passes a descriptor it owns. A duplicate made by the open
    // hook is an ordinary descriptor; any other came from the original open.
    unsafe {
        // Remove the entry as the descriptor is closed: once closed, the
        // kernel may hand the number to a guarded descriptor from Apple's
        // open, which must reach Apple's close.
        if duplicates().remove(&fd) {
            return libc::close(fd);
        }
        match ORIGINAL_CLOSE.get() {
            Some(original) => original(fd),
            None => libc::close(fd),
        }
    }
}

fn still_named(path: &CStr, identity: Identity) -> bool {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the caller passes a live C string. lstat does not open the path or
    // follow a final symlink and initializes the stat output only on success.
    unsafe {
        if libc::lstat(path.as_ptr(), stat.as_mut_ptr()) != 0 {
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
        let _guard = super::super::tests::FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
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

    #[test]
    fn scoped_open_refuses_when_its_duplicate_number_is_still_listed() {
        // Listing a number that is not this test's own could make another
        // test's SQLite close a guarded descriptor plainly, which kills the
        // process. So the check runs in a child copy of this test alone.
        const CHILD: &str = "CK_FDA_STALE_DUPLICATE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "ability_store::fda::checked_open::tests::scoped_open_refuses_when_its_duplicate_number_is_still_listed",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "child ended with {:?}: {stdout}{}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let path = std::env::current_exe().unwrap();
        let file = File::open(&path).unwrap();
        let checked = CheckedFile::new(file, &path).unwrap();
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        let scoped_open = || {
            with_checked_file(&checked, || {
                // SAFETY: this test supplies a live C string and fixed open flags.
                unsafe { open(name.as_ptr(), libc::O_RDONLY, 0) }
            })
        };
        // A first open shows which number the next duplicate gets once this
        // one is closed outside the hook, leaving its number listed.
        let first = scoped_open();
        assert!(first >= 0);
        // SAFETY: first is this test's own descriptor.
        assert_eq!(unsafe { libc::close(first) }, 0);
        assert!(duplicates().contains(&first));
        assert_eq!(scoped_open(), -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::EIO)
        );
        assert!(!duplicates().contains(&first));
        // SAFETY: fcntl(F_GETFD) only queries the descriptor.
        assert_eq!(unsafe { libc::fcntl(first, libc::F_GETFD) }, -1);
        // With the stale entry gone, the next open succeeds again.
        let next = scoped_open();
        assert!(next >= 0);
        // SAFETY: SQLite would close it through the hook, as here.
        assert_eq!(unsafe { close(next) }, 0);
        assert!(!duplicates().contains(&next));
    }
}
