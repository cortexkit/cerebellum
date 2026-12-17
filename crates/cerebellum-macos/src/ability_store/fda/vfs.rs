use std::cell::Cell;
#[cfg(any(test, feature = "test-support"))]
use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::mem::size_of;
use std::os::fd::RawFd;
use std::ptr::{self, NonNull};
use std::time::Instant;

use rusqlite::ffi::{self, sqlite3_file, sqlite3_io_methods, sqlite3_vfs};

use super::sqlite::MAX_WAL_BYTES;
use super::vnode::{self, Identity, Snapshot};
#[cfg(any(test, feature = "test-support"))]
use super::SqliteOpenTest;

#[cfg(any(test, feature = "test-support"))]
type WalAccessHook = Box<dyn FnOnce() -> std::io::Result<()>>;

pub(super) struct Files {
    pub main: Identity,
    pub wal: Option<WalFiles>,
}

pub(super) struct WalFiles {
    pub wal: Identity,
    pub shm: Identity,
    pub wal_path: Vec<u8>,
    pub shm_path: Vec<u8>,
}

pub(super) struct Context {
    unix: *mut sqlite3_vfs,
    files: Files,
    failure: Cell<Option<c_int>>,
    saw_wal: Cell<bool>,
    saw_shm: Cell<bool>,
    pub deadline: Instant,
    #[cfg(any(test, feature = "test-support"))]
    test: SqliteOpenTest,
    #[cfg(any(test, feature = "test-support"))]
    before_wal_access: RefCell<Option<WalAccessHook>>,
}

impl Context {
    fn fail(&self, code: c_int) -> c_int {
        if self.failure.get().is_none() {
            self.failure.set(Some(code));
        }
        code
    }

    pub(super) fn failure(&self) -> Option<c_int> {
        self.failure.get()
    }

    pub(super) fn saw_wal_pair(&self) -> bool {
        self.files.wal.is_none() || (self.saw_wal.get() && self.saw_shm.get())
    }

    fn observed(
        &self,
        before: &Snapshot,
        after: &Snapshot,
        expected: Option<Identity>,
    ) -> Result<Option<RawFd>, ()> {
        let mut matched = None;
        let mut mismatch = false;
        for (&fd, &open) in after {
            if before.get(&fd) == Some(&open) {
                continue;
            }
            #[cfg(any(test, feature = "test-support"))]
            self.test.opens.borrow_mut().push(open);
            if Some(open.identity()) == expected && open.is_read_only() {
                matched = Some(fd);
            } else {
                mismatch = true;
            }
        }
        if mismatch {
            Err(())
        } else {
            Ok(matched)
        }
    }
}

/// Registered only for the lifetime of one reader, never as the default VFS.
pub(super) struct Registration {
    raw: NonNull<sqlite3_vfs>,
    context: NonNull<Context>,
}

impl Registration {
    pub(super) const NAME: &'static CStr = c"cerebellum_ability_read_only";

    pub(super) fn new(
        files: Files,
        deadline: Instant,
        #[cfg(any(test, feature = "test-support"))] mut test: SqliteOpenTest,
    ) -> Result<Self, c_int> {
        // SAFETY: this name is a NUL-terminated constant. SQLite owns unix.
        let unix = unsafe { ffi::sqlite3_vfs_find(c"unix".as_ptr()) };
        if unix.is_null() {
            return Err(ffi::SQLITE_CANTOPEN);
        }
        let context = NonNull::from(Box::leak(Box::new(Context {
            unix,
            files,
            failure: Cell::new(None),
            saw_wal: Cell::new(false),
            saw_shm: Cell::new(false),
            deadline,
            #[cfg(any(test, feature = "test-support"))]
            before_wal_access: RefCell::new(test.before_wal_access.take()),
            #[cfg(any(test, feature = "test-support"))]
            test,
        })));
        // SAFETY: unix points to SQLite's process-lifetime VFS. The registered
        // vfs and its context are separately boxed and stay at stable addresses.
        let raw = NonNull::from(Box::leak(Box::new(sqlite3_vfs {
            iVersion: 2,
            szOsFile: size_of::<WrappedFile>() as c_int,
            mxPathname: unsafe { (*unix).mxPathname },
            pNext: ptr::null_mut(),
            zName: Self::NAME.as_ptr(),
            pAppData: context.as_ptr().cast(),
            xOpen: Some(open),
            xDelete: Some(delete),
            xAccess: Some(access),
            xFullPathname: Some(full_pathname),
            xDlOpen: None,
            xDlError: None,
            xDlSym: None,
            xDlClose: None,
            xRandomness: Some(randomness),
            xSleep: Some(sleep),
            xCurrentTime: Some(current_time),
            xGetLastError: Some(last_error),
            xCurrentTimeInt64: Some(current_time_int64),
            xSetSystemCall: None,
            xGetSystemCall: None,
            xNextSystemCall: None,
        })));
        // SAFETY: raw has the SQLite VFS layout and a static name. The caller
        // holds the single-reader guard and drops all users before unregistering.
        let result = unsafe { ffi::sqlite3_vfs_register(raw.as_ptr(), 0) };
        if result == ffi::SQLITE_OK {
            Ok(Self { raw, context })
        } else {
            // SAFETY: registration failed; these are the two owned allocations above.
            unsafe {
                drop(Box::from_raw(raw.as_ptr()));
                drop(Box::from_raw(context.as_ptr()));
            }
            Err(result)
        }
    }

    pub(super) fn context(&self) -> &Context {
        // SAFETY: the context is owned for the lifetime of the registration.
        unsafe { self.context.as_ref() }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: the SQLite connection was closed before dropping this VFS.
        unsafe {
            ffi::sqlite3_vfs_unregister(self.raw.as_ptr());
            drop(Box::from_raw(self.raw.as_ptr()));
            drop(Box::from_raw(self.context.as_ptr()));
        }
    }
}

#[repr(C)]
struct WrappedFile {
    methods: *const sqlite3_io_methods,
    inner: *mut sqlite3_file,
    context: *const Context,
    shm: Option<RawFd>,
    wal: bool,
}

unsafe fn context<'a>(vfs: *mut sqlite3_vfs) -> &'a Context {
    // Only used by callbacks on our live VFS; pAppData points at its boxed Context.
    unsafe { &*(*vfs).pAppData.cast() }
}

// SQLite supplies the file buffer, filename (including hidden URI parameters)
// and optional output flags. Give unix the original filename pointer unchanged.
unsafe extern "C" fn open(
    vfs: *mut sqlite3_vfs,
    name: *const c_char,
    file: *mut sqlite3_file,
    flags: c_int,
    out_flags: *mut c_int,
) -> c_int {
    unsafe {
        (*file).pMethods = ptr::null();
        let state = context(vfs);
        if name.is_null() {
            return state.fail(ffi::SQLITE_CANTOPEN);
        }
        #[cfg(any(test, feature = "test-support"))]
        if let Some(result) = state.test.open_result {
            return state.fail(result.code());
        }
        let flags = (flags
            & !(ffi::SQLITE_OPEN_CREATE
                | ffi::SQLITE_OPEN_READWRITE
                | ffi::SQLITE_OPEN_EXCLUSIVE
                | ffi::SQLITE_OPEN_DELETEONCLOSE))
            | ffi::SQLITE_OPEN_READONLY;
        let (expected, wal) = if flags & ffi::SQLITE_OPEN_MAIN_DB != 0 {
            (Some(state.files.main), false)
        } else if flags & ffi::SQLITE_OPEN_WAL != 0 {
            (state.files.wal.as_ref().map(|wal| wal.wal), true)
        } else {
            (None, false)
        };
        let Some(delegate) = (*state.unix).xOpen else {
            return state.fail(ffi::SQLITE_CANTOPEN);
        };
        let inner = ffi::sqlite3_malloc((*state.unix).szOsFile).cast::<sqlite3_file>();
        if inner.is_null() {
            return ffi::SQLITE_NOMEM;
        }
        ptr::write_bytes(inner.cast::<u8>(), 0, (*state.unix).szOsFile as usize);
        let Ok(before) = vnode::snapshot() else {
            ffi::sqlite3_free(inner.cast());
            return state.fail(ffi::SQLITE_IOERR);
        };
        let mut actual_flags = 0;
        let result = delegate(state.unix, name, inner, flags, &mut actual_flags);
        let seen = vnode::snapshot()
            .ok()
            .and_then(|after| state.observed(&before, &after, expected).ok());
        // A successful open without a new matching descriptor is not usable:
        // unix can reuse descriptors, but we have not seen how one was opened.
        let status = match (result, seen) {
            (_, None) | (ffi::SQLITE_OK, Some(None)) => state.fail(ffi::SQLITE_IOERR),
            (ffi::SQLITE_OK, Some(Some(_)))
                if actual_flags & ffi::SQLITE_OPEN_READONLY == 0
                    || actual_flags & (ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_READWRITE)
                        != 0 =>
            {
                state.fail(ffi::SQLITE_IOERR)
            }
            _ => result,
        };
        if status != ffi::SQLITE_OK {
            close_inner(inner);
            return status;
        }
        let Some(methods) = (*inner).pMethods.as_ref() else {
            close_inner(inner);
            return state.fail(ffi::SQLITE_IOERR);
        };
        let has_shm = methods.iVersion >= 2
            && methods.xShmMap.is_some()
            && methods.xShmLock.is_some()
            && methods.xShmBarrier.is_some()
            && methods.xShmUnmap.is_some();
        if flags & ffi::SQLITE_OPEN_MAIN_DB != 0 && state.files.wal.is_some() && !has_shm {
            close_inner(inner);
            return state.fail(ffi::SQLITE_CANTOPEN);
        }
        if wal {
            state.saw_wal.set(true);
        }
        file.cast::<WrappedFile>().write(WrappedFile {
            methods: if has_shm { &WAL_METHODS } else { &READ_METHODS },
            inner,
            context: state,
            shm: None,
            wal,
        });
        if !out_flags.is_null() {
            *out_flags = actual_flags;
        }
        ffi::SQLITE_OK
    }
}

unsafe extern "C" fn access(
    vfs: *mut sqlite3_vfs,
    name: *const c_char,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    // SAFETY: SQLite passes the live VFS, a NUL-terminated path and output slot.
    unsafe {
        let state = context(vfs);
        let path = CStr::from_ptr(name).to_bytes();
        let sidecar = state.files.wal.as_ref().filter(|wal| {
            flags == ffi::SQLITE_ACCESS_EXISTS && (path == wal.wal_path || path == wal.shm_path)
        });
        #[cfg(any(test, feature = "test-support"))]
        if sidecar.is_some_and(|wal| path == wal.wal_path) {
            if let Some(hook) = state.before_wal_access.take() {
                if hook().is_err() {
                    return state.fail(ffi::SQLITE_IOERR_ACCESS);
                }
            }
        }
        let Some(delegate) = (*state.unix).xAccess else {
            return state.fail(ffi::SQLITE_IOERR_ACCESS);
        };
        let result = delegate(state.unix, name, flags, out);
        if result == ffi::SQLITE_OK && *out == 0 && sidecar.is_some() {
            state.fail(ffi::SQLITE_IOERR_ACCESS)
        } else {
            result
        }
    }
}

unsafe extern "C" fn delete(_: *mut sqlite3_vfs, _: *const c_char, _: c_int) -> c_int {
    ffi::SQLITE_IOERR_DELETE
}

macro_rules! vfs_delegate {
    ($name:ident, $method:ident, $default:expr; $($arg:ident: $arg_type:ty),*) => {
        unsafe extern "C" fn $name(vfs: *mut sqlite3_vfs, $($arg: $arg_type),*) -> c_int {
            // SAFETY: this VFS's context holds the live unix VFS; the caller's
            // arguments have exactly the delegated callback's ABI and lifetime.
            unsafe {
                let unix = context(vfs).unix;
                match (*unix).$method {
                    Some(delegate) => delegate(unix, $($arg),*),
                    None => $default,
                }
            }
        }
    };
}

vfs_delegate!(full_pathname, xFullPathname, ffi::SQLITE_CANTOPEN;
    name: *const c_char, capacity: c_int, out: *mut c_char);
vfs_delegate!(randomness, xRandomness, 0; count: c_int, out: *mut c_char);
vfs_delegate!(sleep, xSleep, 0; micros: c_int);
vfs_delegate!(current_time, xCurrentTime, ffi::SQLITE_ERROR; out: *mut f64);
vfs_delegate!(last_error, xGetLastError, 0; count: c_int, out: *mut c_char);
vfs_delegate!(current_time_int64, xCurrentTimeInt64, ffi::SQLITE_ERROR; out: *mut i64);

unsafe fn close_inner(inner: *mut sqlite3_file) -> c_int {
    // SAFETY: inner is our SQLite allocation. SQLite can leave methods null
    // after a failed xOpen, or provide xClose for any resources acquired so far.
    unsafe {
        let status = (*inner)
            .pMethods
            .as_ref()
            .and_then(|methods| methods.xClose)
            .map_or(ffi::SQLITE_OK, |close| close(inner));
        ffi::sqlite3_free(inner.cast());
        status
    }
}

unsafe extern "C" fn close(file: *mut sqlite3_file) -> c_int {
    // SAFETY: SQLite calls xClose once for each live wrapper file.
    unsafe {
        let wrapped = file.cast::<WrappedFile>();
        (*file).pMethods = ptr::null();
        close_inner((*wrapped).inner)
    }
}

macro_rules! file_delegate {
    ($name:ident, $method:ident, $default:expr, $mask:expr; $($arg:ident: $arg_type:ty),*) => {
        unsafe extern "C" fn $name(file: *mut sqlite3_file, $($arg: $arg_type),*) -> c_int {
            // SAFETY: these callbacks receive a live wrapper whose inner unix
            // file and methods were installed by xOpen. Arguments pass through.
            unsafe {
                let inner = (*file.cast::<WrappedFile>()).inner;
                match (*(*inner).pMethods).$method {
                    Some(delegate) => delegate(inner, $($arg),*) & $mask,
                    None => $default,
                }
            }
        }
    };
}

file_delegate!(read_inner, xRead, ffi::SQLITE_IOERR_READ, !0;
    output: *mut c_void, amount: c_int, offset: i64);
file_delegate!(file_size_inner, xFileSize, ffi::SQLITE_IOERR_FSTAT, !0; output: *mut i64);
file_delegate!(lock, xLock, ffi::SQLITE_IOERR_LOCK, !0; level: c_int);
file_delegate!(unlock, xUnlock, ffi::SQLITE_IOERR_UNLOCK, !0; level: c_int);
file_delegate!(reserved, xCheckReservedLock, ffi::SQLITE_IOERR_CHECKRESERVEDLOCK, !0;
    output: *mut c_int);
file_delegate!(sector_size, xSectorSize, 4096, !0;);
file_delegate!(device_characteristics, xDeviceCharacteristics, 0, !SQLITE_IOCAP_IMMUTABLE;);
file_delegate!(shm_lock, xShmLock, ffi::SQLITE_IOERR_SHMLOCK, !0;
    offset: c_int, count: c_int, flags: c_int);

// Constants absent from the non-bundled 3.14 bindings (`sqlite3.h`).
const SQLITE_IOCAP_IMMUTABLE: c_int = 0x00002000;
pub(super) const SQLITE_READONLY_CANTINIT: c_int = ffi::SQLITE_READONLY | (5 << 8);

unsafe extern "C" fn read(
    file: *mut sqlite3_file,
    output: *mut c_void,
    amount: c_int,
    offset: i64,
) -> c_int {
    // SAFETY: the live wrapper and output buffer come from SQLite's xRead call.
    unsafe {
        let wrapped = &*file.cast::<WrappedFile>();
        if wrapped.wal {
            let state = &*wrapped.context;
            // Index recovery scans the WAL below SQLite's SQL progress handler.
            let now = Instant::now();
            #[cfg(any(test, feature = "test-support"))]
            let now = state
                .test
                .wal_read_now
                .as_ref()
                .map_or(now, |clock| clock(offset));
            if now >= state.deadline {
                return state.fail(ffi::SQLITE_INTERRUPT);
            }
            if offset < 0 || amount < 0 || offset.saturating_add(i64::from(amount)) > MAX_WAL_BYTES
            {
                return state.fail(ffi::SQLITE_IOERR_READ);
            }
        }
        read_inner(file, output, amount, offset)
    }
}

unsafe extern "C" fn file_size(file: *mut sqlite3_file, output: *mut i64) -> c_int {
    // SAFETY: SQLite passes a live wrapper and a size output slot. The slot is
    // initialized by unix only on success.
    unsafe {
        let status = file_size_inner(file, output);
        let wrapped = &*file.cast::<WrappedFile>();
        // A writer may have grown the preflighted WAL since the size check.
        if status == ffi::SQLITE_OK && wrapped.wal && *output > MAX_WAL_BYTES {
            return (&*wrapped.context).fail(ffi::SQLITE_IOERR_FSTAT);
        }
        status
    }
}

unsafe extern "C" fn write(_: *mut sqlite3_file, _: *const c_void, _: c_int, _: i64) -> c_int {
    ffi::SQLITE_READONLY
}

unsafe extern "C" fn truncate(_: *mut sqlite3_file, _: i64) -> c_int {
    ffi::SQLITE_READONLY
}

unsafe extern "C" fn sync(_: *mut sqlite3_file, _: c_int) -> c_int {
    ffi::SQLITE_READONLY
}

unsafe extern "C" fn file_control(file: *mut sqlite3_file, op: c_int, arg: *mut c_void) -> c_int {
    if !matches!(
        op,
        ffi::SQLITE_FCNTL_HAS_MOVED | ffi::SQLITE_FCNTL_LOCKSTATE
    ) {
        return ffi::SQLITE_NOTFOUND;
    }
    // SAFETY: these two read-only file controls use the unmodified SQLite argument.
    unsafe {
        let inner = (*file.cast::<WrappedFile>()).inner;
        (*(*inner).pMethods)
            .xFileControl
            .map_or(ffi::SQLITE_NOTFOUND, |call| call(inner, op, arg))
    }
}

unsafe extern "C" fn shm_map(
    file: *mut sqlite3_file,
    page: c_int,
    size: c_int,
    _: c_int,
    out: *mut *mut c_void,
) -> c_int {
    // SAFETY: only WAL_METHODS registers this callback, after checking that unix
    // installed xShmMap. The file state and the output slot belong to SQLite.
    unsafe {
        *out = ptr::null_mut();
        let wrapped = &mut *file.cast::<WrappedFile>();
        let state = &*wrapped.context;
        let Some(wal) = &state.files.wal else {
            return state.fail(ffi::SQLITE_IOERR_SHMMAP);
        };
        let Some(delegate) = (*(*wrapped.inner).pMethods).xShmMap else {
            return state.fail(ffi::SQLITE_IOERR_SHMMAP);
        };
        let Ok(before) = vnode::snapshot() else {
            return state.fail(ffi::SQLITE_IOERR_SHMMAP);
        };
        // Never allow unix to extend the SHM file, even if SQLite asks to.
        let status = delegate(wrapped.inner, page, size, 0, out);
        let checked = vnode::snapshot().ok().and_then(|after| {
            let seen = state.observed(&before, &after, Some(wal.shm)).ok()?;
            Some(seen.or_else(|| {
                wrapped.shm.filter(|fd| {
                    after
                        .get(fd)
                        .is_some_and(|open| open.is_read_only() && open.identity() == wal.shm)
                })
            }))
        });
        match (status, checked) {
            (_, None)
            | (ffi::SQLITE_OK | ffi::SQLITE_READONLY | SQLITE_READONLY_CANTINIT, Some(None)) => {
                *out = ptr::null_mut();
                state.fail(ffi::SQLITE_IOERR_SHMMAP)
            }
            (SQLITE_READONLY_CANTINIT, Some(Some(fd))) => {
                // SQLite rebuilds the index in memory, still using the checked
                // SHM descriptor for its read lock and writer detection.
                *out = ptr::null_mut();
                wrapped.shm = Some(fd);
                state.saw_shm.set(true);
                status
            }
            (ffi::SQLITE_READONLY_RECOVERY, _) => {
                *out = ptr::null_mut();
                state.fail(status);
                ffi::SQLITE_IOERR_SHMMAP
            }
            (_, Some(seen)) => {
                wrapped.shm = seen;
                if seen.is_some() && !(*out).is_null() {
                    state.saw_shm.set(true);
                }
                status
            }
        }
    }
}

unsafe extern "C" fn shm_barrier(file: *mut sqlite3_file) {
    // SAFETY: WAL_METHODS is installed only with a live inner SHM implementation.
    unsafe {
        let inner = (*file.cast::<WrappedFile>()).inner;
        if let Some(call) = (*(*inner).pMethods).xShmBarrier {
            call(inner);
        }
    }
}

unsafe extern "C" fn shm_unmap(file: *mut sqlite3_file, _: c_int) -> c_int {
    // SAFETY: WAL_METHODS is installed only with a live inner SHM implementation.
    unsafe {
        let wrapped = &mut *file.cast::<WrappedFile>();
        wrapped.shm = None;
        // Closing the mapping must never unlink the sidecar.
        (*(*wrapped.inner).pMethods)
            .xShmUnmap
            .map_or(ffi::SQLITE_OK, |call| call(wrapped.inner, 0))
    }
}

const READ_METHODS: sqlite3_io_methods = sqlite3_io_methods {
    iVersion: 1,
    xClose: Some(close),
    xRead: Some(read),
    xWrite: Some(write),
    xTruncate: Some(truncate),
    xSync: Some(sync),
    xFileSize: Some(file_size),
    xLock: Some(lock),
    xUnlock: Some(unlock),
    xCheckReservedLock: Some(reserved),
    xFileControl: Some(file_control),
    xSectorSize: Some(sector_size),
    xDeviceCharacteristics: Some(device_characteristics),
    xShmMap: None,
    xShmLock: None,
    xShmBarrier: None,
    xShmUnmap: None,
    xFetch: None,
    xUnfetch: None,
};

const WAL_METHODS: sqlite3_io_methods = sqlite3_io_methods {
    iVersion: 2,
    xShmMap: Some(shm_map),
    xShmLock: Some(shm_lock),
    xShmBarrier: Some(shm_barrier),
    xShmUnmap: Some(shm_unmap),
    ..READ_METHODS
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn wal_read_ending_past_the_limit_does_not_reach_the_inner_vfs() {
        // The delegate fills the buffer so the test can tell if even part of
        // an out-of-bounds read was forwarded to it.
        unsafe extern "C" fn fill(
            _: *mut sqlite3_file,
            output: *mut c_void,
            amount: c_int,
            _: i64,
        ) -> c_int {
            // SAFETY: both calls in this test pass a buffer of `amount` bytes.
            unsafe { output.cast::<u8>().write_bytes(1, amount as usize) };
            ffi::SQLITE_OK
        }

        let context = Context {
            unix: ptr::null_mut(),
            files: Files {
                main: Identity {
                    device: 0,
                    inode: 0,
                },
                wal: None,
            },
            failure: Cell::new(None),
            saw_wal: Cell::new(false),
            saw_shm: Cell::new(false),
            deadline: Instant::now() + Duration::from_secs(10),
            test: SqliteOpenTest::default(),
            before_wal_access: RefCell::new(None),
        };
        let methods = sqlite3_io_methods {
            xRead: Some(fill),
            ..READ_METHODS
        };
        let mut inner = sqlite3_file { pMethods: &methods };
        let mut wrapped = WrappedFile {
            methods: &READ_METHODS,
            inner: &mut inner,
            context: &context,
            shm: None,
            wal: true,
        };
        let file = (&mut wrapped as *mut WrappedFile).cast();
        let mut bytes = [0_u8; 2];
        // SAFETY: the live wrapper has the C file prefix. The two-byte buffer
        // remains writable for the duration of both synchronous callbacks.
        unsafe {
            assert_eq!(
                read(file, bytes.as_mut_ptr().cast(), 2, MAX_WAL_BYTES - 2),
                ffi::SQLITE_OK
            );
            assert_eq!(bytes, [1, 1]);
            bytes.fill(0);
            assert_eq!(
                read(file, bytes.as_mut_ptr().cast(), 2, MAX_WAL_BYTES - 1),
                ffi::SQLITE_IOERR_READ
            );
        }
        assert_eq!(context.failure(), Some(ffi::SQLITE_IOERR_READ));
        assert_eq!(bytes, [0, 0]);
    }
}
