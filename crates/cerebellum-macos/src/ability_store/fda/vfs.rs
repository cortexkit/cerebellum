use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_int, c_void, CStr};
use std::mem::size_of;
use std::os::fd::RawFd;
use std::os::unix::fs::FileExt;
use std::ptr::{self, NonNull};
use std::sync::atomic::{fence, Ordering};
use std::time::Instant;

use rusqlite::ffi::{self, sqlite3_file, sqlite3_io_methods, sqlite3_vfs};

use super::checked_open::{self, CheckedFile};
use super::sqlite::{MAX_SQLITE_PAGE_BYTES, MAX_WAL_BYTES};
use super::vnode::{self, Identity, Snapshot};
#[cfg(any(test, feature = "test-support"))]
use super::{ShmBarrier, SqliteOpenTest};

#[cfg(any(test, feature = "test-support"))]
type WalAccessHook = Box<dyn FnOnce() -> std::io::Result<()>>;
#[cfg(any(test, feature = "test-support"))]
type BarrierHook = Box<dyn FnMut(ShmBarrier)>;
#[cfg(test)]
type ShmReadHook = Box<dyn FnMut(u64, usize)>;

pub(super) struct Files {
    pub main: CheckedFile,
    pub wal: Option<WalFiles>,
}

pub(super) struct WalFiles {
    pub wal: CheckedFile,
    pub shm: CheckedFile,
}

pub(super) struct Context {
    unix: *mut sqlite3_vfs,
    files: Files,
    failure: Cell<Option<c_int>>,
    saw_wal: Cell<bool>,
    saw_shm: Cell<bool>,
    wal_bytes_left: Cell<i64>,
    /// Separate from `wal_bytes_left`, so that re-reading the wal-index while
    /// writers commit cannot use up the budget for reading WAL frames.
    shm_bytes_left: Cell<i64>,
    /// Files whose private SHM copies the VFS sleep refreshes. Each entry is
    /// added when SQLite first receives a copy and removed at xShmUnmap or
    /// xClose, before SQLite frees the file.
    shm_files: RefCell<Vec<*mut sqlite3_file>>,
    pub deadline: Instant,
    #[cfg(any(test, feature = "test-support"))]
    test: SqliteOpenTest,
    #[cfg(any(test, feature = "test-support"))]
    before_wal_access: RefCell<Option<WalAccessHook>>,
    #[cfg(any(test, feature = "test-support"))]
    at_shm_barrier: RefCell<Option<BarrierHook>>,
    /// Whether SQLite holds one of the WAL read locks, which tells the barrier
    /// hook which of SQLite's two barriers it is at.
    #[cfg(any(test, feature = "test-support"))]
    read_lock_held: Cell<bool>,
    /// Called after each successful SHM read with its offset and length.
    #[cfg(test)]
    after_shm_read: RefCell<Option<ShmReadHook>>,
    /// Set while the reader refreshes its copies inside SQLite's shared
    /// writer-lock request, so the test hook for that request runs in the
    /// middle of the refresh.
    #[cfg(test)]
    in_writer_probe: Cell<bool>,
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

    pub(super) fn check_wal_size(&self) -> Result<(), c_int> {
        if let Some(wal) = &self.files.wal {
            let size = wal
                .wal
                .file
                .metadata()
                .map_err(|_| self.fail(ffi::SQLITE_IOERR_FSTAT))?
                .len();
            if size > MAX_WAL_BYTES as u64 {
                return Err(self.fail(ffi::SQLITE_IOERR_FSTAT));
            }
        }
        Ok(())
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
        if !checked_open::ready() {
            return Err(ffi::SQLITE_CANTOPEN);
        }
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
            wal_bytes_left: Cell::new(MAX_WAL_BYTES + MAX_SQLITE_PAGE_BYTES),
            shm_bytes_left: Cell::new(MAX_SHM_REFRESH_BYTES),
            shm_files: RefCell::new(Vec::new()),
            deadline,
            #[cfg(any(test, feature = "test-support"))]
            before_wal_access: RefCell::new(test.before_wal_access.take()),
            #[cfg(any(test, feature = "test-support"))]
            at_shm_barrier: RefCell::new(test.at_shm_barrier.take()),
            #[cfg(any(test, feature = "test-support"))]
            read_lock_held: Cell::new(false),
            #[cfg(test)]
            after_shm_read: RefCell::new(None),
            #[cfg(test)]
            in_writer_probe: Cell::new(false),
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
    /// This connection's private copies of the shared-memory regions handed to
    /// SQLite, indexed by region number. SQLite never sees unix's live mapping:
    /// a truncated mapped file faults on access, while a short read only fails.
    /// Each buffer keeps its address until xShmUnmap or xClose frees it.
    regions: Vec<Option<Box<[u64]>>>,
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
        let wal = if flags & ffi::SQLITE_OPEN_WAL != 0 {
            let Some(wal) = &state.files.wal else {
                return state.fail(ffi::SQLITE_CANTOPEN);
            };
            Some(wal)
        } else {
            None
        };
        let checked = if let Some(wal) = wal {
            &wal.wal
        } else if flags & ffi::SQLITE_OPEN_MAIN_DB != 0 {
            &state.files.main
        } else {
            return state.fail(ffi::SQLITE_CANTOPEN);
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
        let result = checked_open::with_checked_file(checked, || {
            delegate(state.unix, name, inner, flags, &mut actual_flags)
        });
        let seen = vnode::snapshot()
            .ok()
            .and_then(|after| state.observed(&before, &after, Some(checked.identity)).ok());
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
        if wal.is_some() {
            state.saw_wal.set(true);
        }
        file.cast::<WrappedFile>().write(WrappedFile {
            methods: if has_shm { &WAL_METHODS } else { &READ_METHODS },
            inner,
            context: state,
            shm: None,
            wal: wal.is_some(),
            regions: Vec::new(),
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
        let name_ref = CStr::from_ptr(name);
        let path = name_ref.to_bytes();
        let sidecar = state.files.wal.as_ref().filter(|wal| {
            flags == ffi::SQLITE_ACCESS_EXISTS && (path == wal.wal.path || path == wal.shm.path)
        });
        if let Some(wal) = sidecar.filter(|wal| path == wal.wal.path) {
            #[cfg(any(test, feature = "test-support"))]
            if let Some(hook) = state.before_wal_access.take() {
                if hook().is_err() {
                    return state.fail(ffi::SQLITE_IOERR_ACCESS);
                }
            }
            // Unix xAccess treats an empty WAL as absent. A truncate checkpoint
            // leaves it empty, and a writer can append to it at any time. Report
            // the checked file as present so SQLite opens it and uses its WAL
            // locks, rather than reading the main file alone.
            if !wal.wal.still_named(name_ref) {
                return state.fail(ffi::SQLITE_IOERR_ACCESS);
            }
            *out = 1;
            return ffi::SQLITE_OK;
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
vfs_delegate!(current_time, xCurrentTime, ffi::SQLITE_ERROR; out: *mut f64);
vfs_delegate!(last_error, xGetLastError, 0; count: c_int, out: *mut c_char);
vfs_delegate!(current_time_int64, xCurrentTimeInt64, ffi::SQLITE_ERROR; out: *mut i64);

unsafe extern "C" fn sleep(vfs: *mut sqlite3_vfs, micros: c_int) -> c_int {
    // SAFETY: this VFS and its context remain live throughout the callback.
    let state = unsafe { context(vfs) };
    let remaining = state.deadline.saturating_duration_since(Instant::now());
    let delay = u128::from(micros.max(0) as u32).min(remaining.as_micros()) as u64;
    if delay != 0 {
        std::thread::sleep(std::time::Duration::from_micros(delay));
    }
    if Instant::now() >= state.deadline {
        state.fail(ffi::SQLITE_INTERRUPT);
    } else {
        // SQLite sleeps between attempts to start a read transaction, then
        // reads the header before any other callback. Refresh here so that
        // the header it reads is not older than the sleep; it is read last
        // so that it is as fresh as possible when SQLite asks for a read lock.
        // A failure is recorded on the context and fails the query.
        let files = state.shm_files.borrow().clone();
        for file in files {
            // SAFETY: entries are removed before SQLite frees their file, and
            // SQLite holds no reference into the wrapper during xSleep.
            if unsafe { refresh_regions(file, HeaderOrder::Last) }.is_err() {
                break;
            }
        }
    }
    delay as c_int
}

fn forget_shm_file(state: &Context, file: *mut sqlite3_file) {
    state.shm_files.borrow_mut().retain(|&kept| kept != file);
}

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
        // SQLite frees the wrapper memory without dropping its fields.
        drop(std::mem::take(&mut (*wrapped).regions));
        forget_shm_file(&*(*wrapped).context, file);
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
file_delegate!(shm_lock_inner, xShmLock, ffi::SQLITE_IOERR_SHMLOCK, !0;
    offset: c_int, count: c_int, flags: c_int);

// Constants absent from the non-bundled 3.14 bindings (`sqlite3.h`).
const SQLITE_IOCAP_IMMUTABLE: c_int = 0x00002000;
pub(super) const SQLITE_READONLY_CANTINIT: c_int = ffi::SQLITE_READONLY | (5 << 8);
const SHM_REGION_BYTES: c_int = 32 * 1024;
// SQLite's WAL format has a 32-byte header and each frame has a 24-byte
// header plus a page of at least 512 bytes. Index region zero loses 34
// of its 4096 frame slots to the SHM header.
const MAX_INDEX_SLOTS: u64 = ((MAX_WAL_BYTES as u64 - 32) / (512 + 24)) + 34;
const MAX_SHM_REGIONS: c_int = MAX_INDEX_SLOTS.div_ceil(4096) as c_int;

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
            let remaining = state.wal_bytes_left.get() - i64::from(amount);
            if remaining < 0 {
                return state.fail(ffi::SQLITE_IOERR_READ);
            }
            // Count attempts, including short reads and retries on the same bytes.
            state.wal_bytes_left.set(remaining);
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
        if Instant::now() >= state.deadline {
            return state.fail(ffi::SQLITE_INTERRUPT);
        }
        if !(0..MAX_SHM_REGIONS).contains(&page) || size != SHM_REGION_BYTES {
            return state.fail(ffi::SQLITE_IOERR_SHMMAP);
        }
        let Some(wal) = &state.files.wal else {
            return state.fail(ffi::SQLITE_IOERR_SHMMAP);
        };
        let Some(delegate) = (*(*wrapped.inner).pMethods).xShmMap else {
            return state.fail(ffi::SQLITE_IOERR_SHMMAP);
        };
        let Ok(before) = vnode::snapshot() else {
            return state.fail(ffi::SQLITE_IOERR_SHMMAP);
        };
        // unix still opens, locks and maps the SHM file so that its lock state
        // stays shared with writers, but its live pointer never leaves this
        // function and is never read. Never allow unix to extend the file.
        let mut live: *mut c_void = ptr::null_mut();
        let status = checked_open::with_checked_file(&wal.shm, || {
            delegate(wrapped.inner, page, size, 0, &mut live)
        });
        let checked = vnode::snapshot().ok().and_then(|after| {
            let seen = state
                .observed(&before, &after, Some(wal.shm.identity))
                .ok()?;
            Some(seen.or_else(|| {
                wrapped.shm.filter(|fd| {
                    after.get(fd).is_some_and(|open| {
                        open.is_read_only() && open.identity() == wal.shm.identity
                    })
                })
            }))
        });
        match (status, checked) {
            (ffi::SQLITE_OK | ffi::SQLITE_READONLY, _) if page != 0 && live.is_null() => {
                state.fail(ffi::SQLITE_IOERR_SHMMAP)
            }
            (_, None)
            | (ffi::SQLITE_OK | ffi::SQLITE_READONLY | SQLITE_READONLY_CANTINIT, Some(None)) => {
                state.fail(ffi::SQLITE_IOERR_SHMMAP)
            }
            (SQLITE_READONLY_CANTINIT, Some(Some(fd))) => {
                // SQLite rebuilds the index in memory, still using the checked
                // SHM descriptor for its read lock and writer detection. Only
                // unix's own result is passed on: SQLite's in-memory index is
                // safe only while no writer is attached, because it reads WAL
                // frames under WAL_READ_LOCK(0), which does not stop a live
                // writer from restarting a backfilled WAL over those frames.
                wrapped.shm = Some(fd);
                state.saw_shm.set(true);
                status
            }
            (ffi::SQLITE_READONLY_RECOVERY, _) => {
                state.fail(status);
                ffi::SQLITE_IOERR_SHMMAP
            }
            // SQLITE_OK would tell SQLite that it may write the wal-index.
            // Writes to a private copy never reach other connections, so only
            // unix's read-only result is usable.
            (ffi::SQLITE_OK, _) => state.fail(ffi::SQLITE_IOERR_SHMMAP),
            (ffi::SQLITE_READONLY, Some(seen)) if live.is_null() => {
                // Region zero of an SHM file shorter than one region: SQLite
                // handles the missing index itself.
                wrapped.shm = seen;
                status
            }
            (ffi::SQLITE_READONLY, Some(seen)) => match private_region(wrapped, page as usize) {
                Ok(region) => {
                    *out = region;
                    let mut files = state.shm_files.borrow_mut();
                    if !files.contains(&file) {
                        files.push(file);
                    }
                    drop(files);
                    wrapped.shm = seen;
                    if seen.is_some() {
                        state.saw_shm.set(true);
                    }
                    status
                }
                Err(code) => code,
            },
            (_, Some(seen)) => {
                wrapped.shm = seen;
                status
            }
        }
    }
}

const SHM_REGION_WORDS: usize = SHM_REGION_BYTES as usize / size_of::<u64>();

/// Returns this connection's buffer for `page`, filled from the live SHM file.
/// A region SQLite already holds keeps its address; a new one is kept only
/// after a complete copy.
fn private_region(wrapped: &mut WrappedFile, page: usize) -> Result<*mut c_void, c_int> {
    // SAFETY: the wrapper's context outlives every file SQLite opened on it.
    let state = unsafe { &*wrapped.context };
    if wrapped.regions.len() <= page {
        wrapped.regions.resize_with(page + 1, || None);
    }
    let slot = &mut wrapped.regions[page];
    // SQLite maps region zero right before it reads the header to accept it.
    match slot {
        Some(region) => copy_region(state, page, region, HeaderOrder::Last)?,
        None => {
            // u64 words give the buffer the alignment SQLite's u32 and u64
            // wal-index accesses need.
            let mut region = vec![0_u64; SHM_REGION_WORDS].into_boxed_slice();
            copy_region(state, page, &mut region, HeaderOrder::Last)?;
            *slot = Some(region);
        }
    }
    #[cfg(test)]
    if let Some(region) = slot
        .as_mut()
        .filter(|_| page == 0 && state.test.mismatch_first_shm_headers.replace(false))
    {
        region[WAL_HEADER_BYTES / size_of::<u64>()] ^= 1;
    }
    Ok(slot
        .as_mut()
        .map_or(ptr::null_mut(), |region| region.as_mut_ptr().cast()))
}

// Region zero starts with two copies of SQLite's 48-byte wal-index header,
// followed by its checkpoint information: nBackfill, the read marks, the lock
// bytes and nBackfillAttempted (`WalCkptInfo` in SQLite's wal.c). Its hash
// table follows.
const WAL_HEADER_BYTES: usize = 48;
const SHM_HEADERS_END: usize = 2 * WAL_HEADER_BYTES;
const SHM_CHECKPOINT_END: usize = SHM_HEADERS_END + 40;
// How many times a stable header whose two copies differ is read again before
// it is handed to SQLite as it is. A writer rewrites both copies within a few
// instructions, so a mismatch that lasts is a damaged header, which SQLite
// handles itself (by retrying until its limit or the deadline).
const MAX_HEADER_PAIR_RETRIES: usize = 3;

/// Where a refresh reads region zero's header and checkpoint information,
/// relative to the hash tables in every region.
///
/// SQLite accepts a header, takes a read lock, then compares the header again
/// and starts over if it changed. Any commit between the header read it
/// accepted and the one it compares with makes it start over, so both are
/// placed as close to the lock as the protocol allows.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderOrder {
    /// After unix grants a lock: SQLite's post-lock check reads this header.
    /// The hash tables follow; SQLite's lookups only need them to be read
    /// after the read lock was granted.
    First,
    /// After xSleep, the writer-lock answer and xShmMap, where SQLite next
    /// reads the header to accept it and then asks for a read lock.
    Last,
}

/// Copies one whole region of the pinned SHM file into `region`. On any
/// failure, including a short read from a truncated file, `region` is left
/// unchanged and the failure is recorded, so SQLite never sees a partial copy.
fn copy_region(
    state: &Context,
    page: usize,
    region: &mut [u64],
    order: HeaderOrder,
) -> Result<(), c_int> {
    let mut bytes = vec![0_u8; SHM_REGION_BYTES as usize];
    let offset = page as u64 * SHM_REGION_BYTES as u64;
    if page == 0 {
        let (head, hash) = bytes.split_at_mut(SHM_CHECKPOINT_END);
        if order == HeaderOrder::Last {
            read_shm(state, SHM_CHECKPOINT_END as u64, hash)?;
            fence(Ordering::SeqCst);
        }
        read_index_header(state, head)?;
        if order == HeaderOrder::First {
            fence(Ordering::SeqCst);
            read_shm(state, SHM_CHECKPOINT_END as u64, hash)?;
        }
    } else {
        read_shm(state, offset, &mut bytes)?;
    }
    let (words, _) = bytes.as_chunks::<{ size_of::<u64>() }>();
    for (word, native) in region.iter_mut().zip(words) {
        *word = u64::from_ne_bytes(*native);
    }
    Ok(())
}

/// Fills `head` with region zero's two header copies and its checkpoint
/// information, read so that SQLite's checks hold for it as they do for the
/// live index.
///
/// The header is read before and after the checkpoint information, and the
/// read is repeated until both header reads are identical. Then the header was
/// unchanged over the whole read, so it was read both before nBackfill (as
/// SQLite reads them when it accepts a header) and after it (as SQLite's
/// post-lock check needs, so that no checkpointer working from a newer header
/// set the nBackfill it uses). A changing header is bounded only by the
/// deadline and the SHM budget: a commit lands between two small reads only
/// by chance, so retries end quickly.
///
/// The two copies are also read again until they match, so that a read racing
/// a writer's update of the header does not make SQLite retry.
fn read_index_header(state: &Context, head: &mut [u8]) -> Result<(), c_int> {
    let mut again = [0_u8; SHM_HEADERS_END];
    let mut pair_retries = 0;
    loop {
        read_shm(state, 0, &mut head[..SHM_HEADERS_END])?;
        fence(Ordering::SeqCst);
        read_shm(
            state,
            SHM_HEADERS_END as u64,
            &mut head[SHM_HEADERS_END..SHM_CHECKPOINT_END],
        )?;
        fence(Ordering::SeqCst);
        read_shm(state, 0, &mut again)?;
        if again[..] != head[..SHM_HEADERS_END] {
            continue;
        }
        let (copy_0, copy_1) = again.split_at(WAL_HEADER_BYTES);
        if copy_0 == copy_1 || pair_retries == MAX_HEADER_PAIR_RETRIES {
            return Ok(());
        }
        pair_retries += 1;
    }
}

/// Reads `bytes.len()` bytes of the pinned SHM file at `offset`, charging the
/// read to the deadline and to the registration's SHM refresh budget. Running
/// out of that budget is reported as SQLITE_TOOBIG, so that it is told apart
/// from a read that failed or came up short.
fn read_shm(state: &Context, offset: u64, bytes: &mut [u8]) -> Result<(), c_int> {
    if Instant::now() >= state.deadline {
        return Err(state.fail(ffi::SQLITE_INTERRUPT));
    }
    let Some(wal) = &state.files.wal else {
        return Err(state.fail(ffi::SQLITE_IOERR_SHMMAP));
    };
    let remaining = state.shm_bytes_left.get() - bytes.len() as i64;
    if remaining < 0 {
        return Err(state.fail(ffi::SQLITE_TOOBIG));
    }
    state.shm_bytes_left.set(remaining);
    if wal.shm.file.read_exact_at(bytes, offset).is_err() {
        return Err(state.fail(ffi::SQLITE_IOERR_SHMMAP));
    }
    if Instant::now() >= state.deadline {
        return Err(state.fail(ffi::SQLITE_INTERRUPT));
    }
    #[cfg(test)]
    if let Some(hook) = state.after_shm_read.borrow_mut().as_mut() {
        hook(offset, bytes.len());
    }
    #[cfg(test)]
    if state.in_writer_probe.get() {
        if let Some(hook) = state.test.at_shm_writer_probe.take() {
            hook(&state.in_writer_probe);
        }
    }
    Ok(())
}

/// Re-reads every region already handed to SQLite into its existing buffer.
/// Region zero comes first or last, as `order` says. Returns how many regions
/// it re-read.
unsafe fn refresh_regions(file: *mut sqlite3_file, order: HeaderOrder) -> Result<usize, c_int> {
    // SAFETY: the caller passes a live wrapper and holds no other reference
    // to it. SQLite makes these callbacks on one thread per connection.
    let wrapped = unsafe { &mut *file.cast::<WrappedFile>() };
    // SAFETY: the wrapper's context outlives every file SQLite opened on it.
    let state = unsafe { &*wrapped.context };
    let count = wrapped.regions.len();
    let mut copied = 0;
    for step in 0..count {
        let page = match order {
            HeaderOrder::First => step,
            HeaderOrder::Last => (step + 1) % count,
        };
        if let Some(region) = &mut wrapped.regions[page] {
            copy_region(state, page, region, order)?;
            copied += 1;
        }
    }
    Ok(copied)
}

unsafe extern "C" fn shm_lock(
    file: *mut sqlite3_file,
    offset: c_int,
    count: c_int,
    flags: c_int,
) -> c_int {
    // SAFETY: SQLite passes a live wrapper for both lock and unlock calls.
    unsafe {
        let state = &*(*file.cast::<WrappedFile>()).context;
        let acquire = flags & ffi::SQLITE_SHM_LOCK != 0;
        // Unlock still has to work while an interrupted reader closes.
        if acquire && Instant::now() >= state.deadline {
            return state.fail(ffi::SQLITE_INTERRUPT);
        }
        // SQLite asks for this lock shared when the two header copies it read
        // differ, and if it is granted reports SQLITE_READONLY_RECOVERY
        // instead of retrying. Both copies come from one read of the index
        // (see read_index_header), so they differ only for a damaged header
        // or one a writer was rewriting during the read.
        // The real lock is never taken: a writer must lock this byte
        // exclusively to begin every write, and one with no busy handler
        // would fail. Instead refresh the copies and report the lock busy,
        // so SQLite reads the header again from the fresh copy. A damaged
        // index then retries until SQLite's retry limit or the deadline.
        if offset == WAL_WRITE_LOCK
            && count == 1
            && flags == ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED
        {
            #[cfg(test)]
            state.in_writer_probe.set(true);
            let refreshed = refresh_regions(file, HeaderOrder::Last);
            #[cfg(test)]
            state.in_writer_probe.set(false);
            if let Err(code) = refreshed {
                return code;
            }
            #[cfg(any(test, feature = "test-support"))]
            state
                .test
                .shm_header_retries
                .set(state.test.shm_header_retries.get() + 1);
            return ffi::SQLITE_BUSY;
        }
        let status = shm_lock_inner(file, offset, count, flags);
        #[cfg(any(test, feature = "test-support"))]
        if offset >= WAL_READ_LOCK_0 && (!acquire || status == ffi::SQLITE_OK) {
            state.read_lock_held.set(acquire);
        }
        if !acquire || status != ffi::SQLITE_OK {
            return status;
        }
        // SQLite reads the index after taking a lock, so its copies must show
        // what writers published before the lock was granted.
        let copied = match refresh_regions(file, HeaderOrder::First) {
            Ok(copied) => copied,
            Err(code) => {
                // SQLite treats a failed lock call as not holding the lock,
                // so release what unix granted.
                let mode = flags & (ffi::SQLITE_SHM_SHARED | ffi::SQLITE_SHM_EXCLUSIVE);
                shm_lock_inner(file, offset, count, ffi::SQLITE_SHM_UNLOCK | mode);
                #[cfg(any(test, feature = "test-support"))]
                state.read_lock_held.set(false);
                return code;
            }
        };
        #[cfg(any(test, feature = "test-support"))]
        state
            .test
            .shm_lock_refreshes
            .set(state.test.shm_lock_refreshes.get() + copied);
        #[cfg(not(any(test, feature = "test-support")))]
        let _ = copied;
        status
    }
}

// The lock slot SQLite's WAL code uses for its single writer.
const WAL_WRITE_LOCK: c_int = 0;
// The first of SQLite's WAL read-lock slots, WAL_READ_LOCK(0).
#[cfg(any(test, feature = "test-support"))]
const WAL_READ_LOCK_0: c_int = 3;
// Bounds how much one reader re-reads the wal-index while writers commit: 256
// refreshes of the largest index (32 regions), or 8,192 of a one-region index.
// A query normally refreshes a few times; retries under heavy commits add more.
const MAX_SHM_REFRESH_BYTES: i64 = 256 * 1024 * 1024;

unsafe extern "C" fn shm_barrier(file: *mut sqlite3_file) {
    // SAFETY: WAL_METHODS is installed only with a live inner SHM implementation.
    unsafe {
        #[cfg(any(test, feature = "test-support"))]
        {
            let state = &*(*file.cast::<WrappedFile>()).context;
            if let Some(hook) = state.at_shm_barrier.borrow_mut().as_mut() {
                hook(if state.read_lock_held.get() {
                    ShmBarrier::BeforePostLockCheck
                } else {
                    ShmBarrier::BetweenHeaderCopies
                });
            }
        }
        let inner = (*file.cast::<WrappedFile>()).inner;
        if let Some(call) = (*(*inner).pMethods).xShmBarrier {
            call(inner);
        }
        // The private copies are deliberately not refreshed here. A reader's
        // SQLite makes this barrier in two kinds of place: between its reads
        // of header copy 0 and copy 1, and after a read lock is granted,
        // before comparing the header with the one it accepted (for a read
        // mark, after reading nBackfill). A refresh between the header copies
        // would let any commit in between make them differ. After a lock, the
        // refresh made when unix granted it has already read the header after
        // nBackfill, the order SQLite's check relies on; reading again here
        // would only let a commit that lands after the grant make SQLite
        // start over.
    }
}

unsafe extern "C" fn shm_unmap(file: *mut sqlite3_file, _: c_int) -> c_int {
    // SAFETY: WAL_METHODS is installed only with a live inner SHM implementation.
    unsafe {
        let wrapped = &mut *file.cast::<WrappedFile>();
        wrapped.shm = None;
        // SQLite drops every region pointer before unmapping.
        drop(std::mem::take(&mut wrapped.regions));
        forget_shm_file(&*wrapped.context, file);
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
    use std::{fs::File, path::Path, rc::Rc, time::Duration};

    fn unused_file() -> CheckedFile {
        let path = Path::new("/dev/null");
        CheckedFile::new(File::open(path).unwrap(), path).unwrap()
    }

    fn test_context(wal: Option<WalFiles>, deadline: Instant) -> Context {
        Context {
            unix: ptr::null_mut(),
            files: Files {
                main: unused_file(),
                wal,
            },
            failure: Cell::new(None),
            saw_wal: Cell::new(false),
            saw_shm: Cell::new(false),
            wal_bytes_left: Cell::new(MAX_WAL_BYTES + MAX_SQLITE_PAGE_BYTES),
            shm_bytes_left: Cell::new(MAX_SHM_REFRESH_BYTES),
            shm_files: RefCell::new(Vec::new()),
            deadline,
            test: SqliteOpenTest::default(),
            before_wal_access: RefCell::new(None),
            at_shm_barrier: RefCell::new(None),
            read_lock_held: Cell::new(false),
            after_shm_read: RefCell::new(None),
            in_writer_probe: Cell::new(false),
        }
    }

    // The delegate fills the buffer so tests can detect any forwarded read.
    unsafe extern "C" fn fill(
        _: *mut sqlite3_file,
        output: *mut c_void,
        amount: c_int,
        _: i64,
    ) -> c_int {
        // SAFETY: the tests supply a buffer of `amount` bytes.
        unsafe { output.cast::<u8>().write_bytes(1, amount as usize) };
        ffi::SQLITE_OK
    }

    #[test]
    fn wal_read_ending_past_the_limit_does_not_reach_the_inner_vfs() {
        let _guard = super::super::tests::FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let context = test_context(None, Instant::now() + Duration::from_secs(10));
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
            regions: Vec::new(),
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

    #[test]
    fn repeated_wal_reads_share_one_io_budget() {
        let _guard = super::super::tests::FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let context = test_context(None, Instant::now() + Duration::from_secs(10));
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
            regions: Vec::new(),
        };
        let file = (&mut wrapped as *mut WrappedFile).cast();
        let mut page = vec![0_u8; 65_536];
        // SAFETY: the wrapper and buffer remain live for all synchronous reads.
        unsafe {
            for _ in 0..1025 {
                assert_eq!(
                    read(file, page.as_mut_ptr().cast(), 65_536, 0),
                    ffi::SQLITE_OK
                );
            }
            page[0] = 0;
            assert_eq!(
                read(file, page.as_mut_ptr().cast(), 1, 0),
                ffi::SQLITE_IOERR_READ
            );
        }
        assert_eq!(page[0], 0, "an over-budget read reached xRead");
    }

    fn shm_request(page: c_int, size: c_int, deadline: Instant) -> (c_int, Option<c_int>) {
        unsafe extern "C" fn map(
            _: *mut sqlite3_file,
            _: c_int,
            _: c_int,
            _: c_int,
            _: *mut *mut c_void,
        ) -> c_int {
            ffi::SQLITE_BUSY
        }

        let _guard = super::super::tests::FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let context = test_context(
            Some(WalFiles {
                wal: unused_file(),
                shm: unused_file(),
            }),
            deadline,
        );
        let methods = sqlite3_io_methods {
            xShmMap: Some(map),
            ..WAL_METHODS
        };
        let mut inner = sqlite3_file { pMethods: &methods };
        let mut wrapped = WrappedFile {
            methods: &WAL_METHODS,
            inner: &mut inner,
            context: &context,
            shm: None,
            wal: false,
            regions: Vec::new(),
        };
        let mut out = ptr::dangling_mut();
        // SAFETY: both the synthetic file wrapper and the output slot are live.
        let status = unsafe {
            shm_map(
                (&mut wrapped as *mut WrappedFile).cast(),
                page,
                size,
                1,
                &mut out,
            )
        };
        assert!(out.is_null());
        (status, context.failure())
    }

    #[test]
    fn shm_rejects_region_count_and_size_outside_the_wal_index_bound() {
        let deadline = Instant::now() + Duration::from_secs(30);
        assert_eq!(shm_request(30, 32_768, deadline), (ffi::SQLITE_BUSY, None));
        for (page, size) in [(31, 32_768), (0, 65_536), (-1, 32_768)] {
            assert_eq!(
                shm_request(page, size, deadline),
                (ffi::SQLITE_IOERR_SHMMAP, Some(ffi::SQLITE_IOERR_SHMMAP))
            );
        }
    }

    #[test]
    fn shm_map_refuses_an_expired_deadline_before_the_delegate() {
        assert_eq!(
            shm_request(0, 32_768, Instant::now()),
            (ffi::SQLITE_INTERRUPT, Some(ffi::SQLITE_INTERRUPT))
        );
    }

    #[test]
    fn sleep_with_expired_deadline_returns_promptly_and_records_interrupt() {
        let _guard = super::super::tests::FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut context = test_context(None, Instant::now() - Duration::from_secs(1));
        // SAFETY: zero is a valid value for each SQLite VFS field; sleep only
        // accesses pAppData, which is set to the live context below.
        let mut vfs: sqlite3_vfs = unsafe { std::mem::zeroed() };
        vfs.pAppData = (&mut context as *mut Context).cast();
        let started = Instant::now();
        // SAFETY: vfs and its context remain live throughout this callback.
        let slept = unsafe { sleep(&mut vfs, 10_000_000) };
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(slept, 0);
        assert_eq!(context.failure(), Some(ffi::SQLITE_INTERRUPT));
    }

    #[test]
    fn shm_lock_refuses_expired_lock_but_delegates_unlock() {
        #[repr(C)]
        struct TestFile {
            file: sqlite3_file,
            calls: Cell<usize>,
            flags: Cell<c_int>,
        }

        unsafe extern "C" fn lock(
            file: *mut sqlite3_file,
            _: c_int,
            _: c_int,
            flags: c_int,
        ) -> c_int {
            // SAFETY: file points to the first field of a live TestFile.
            let file = unsafe { &*file.cast::<TestFile>() };
            file.calls.set(file.calls.get() + 1);
            file.flags.set(flags);
            ffi::SQLITE_BUSY
        }

        let _guard = super::super::tests::FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let context = test_context(None, Instant::now() - Duration::from_secs(1));
        let methods = sqlite3_io_methods {
            xShmLock: Some(lock),
            ..WAL_METHODS
        };
        let mut inner = TestFile {
            file: sqlite3_file { pMethods: &methods },
            calls: Cell::new(0),
            flags: Cell::new(0),
        };
        let mut wrapped = WrappedFile {
            methods: &WAL_METHODS,
            inner: &mut inner.file,
            context: &context,
            shm: None,
            wal: false,
            regions: Vec::new(),
        };
        let file = (&mut wrapped as *mut WrappedFile).cast();
        // SAFETY: the wrapper and synthetic inner file are live for both calls.
        unsafe {
            assert_eq!(
                shm_lock(file, 0, 1, ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED),
                ffi::SQLITE_INTERRUPT
            );
            assert_eq!(inner.calls.get(), 0);
            assert_eq!(context.failure(), Some(ffi::SQLITE_INTERRUPT));
            let unlock = ffi::SQLITE_SHM_UNLOCK | ffi::SQLITE_SHM_SHARED;
            assert_eq!(shm_lock(file, 0, 1, unlock), ffi::SQLITE_BUSY);
            assert_eq!(inner.calls.get(), 1);
            assert_eq!(inner.flags.get(), unlock);
        }
    }

    // An inner SHM layer whose xShmMap returns `status` and a pointer to `live`
    // (or null), and whose xShmLock grants every request and records it.
    #[repr(C)]
    struct FakeShm {
        file: sqlite3_file,
        live: Box<[u8]>,
        status: c_int,
        null: bool,
        locks: RefCell<Vec<(c_int, c_int, c_int)>>,
    }

    unsafe extern "C" fn fake_map(
        file: *mut sqlite3_file,
        _: c_int,
        _: c_int,
        _: c_int,
        out: *mut *mut c_void,
    ) -> c_int {
        // SAFETY: file points to the first field of a live FakeShm, and out is
        // the wrapper's output slot.
        unsafe {
            let fake = &*file.cast::<FakeShm>();
            *out = if fake.null {
                ptr::null_mut()
            } else {
                fake.live.as_ptr().cast_mut().cast()
            };
            fake.status
        }
    }

    unsafe extern "C" fn fake_lock(
        file: *mut sqlite3_file,
        offset: c_int,
        count: c_int,
        flags: c_int,
    ) -> c_int {
        // SAFETY: file points to the first field of a live FakeShm.
        let fake = unsafe { &*file.cast::<FakeShm>() };
        fake.locks.borrow_mut().push((offset, count, flags));
        ffi::SQLITE_OK
    }

    unsafe extern "C" fn fake_barrier(_: *mut sqlite3_file) {}

    unsafe extern "C" fn fake_unmap(_: *mut sqlite3_file, _: c_int) -> c_int {
        ffi::SQLITE_OK
    }

    const FAKE_SHM_METHODS: sqlite3_io_methods = sqlite3_io_methods {
        xShmMap: Some(fake_map),
        xShmLock: Some(fake_lock),
        xShmBarrier: Some(fake_barrier),
        xShmUnmap: Some(fake_unmap),
        ..WAL_METHODS
    };

    static NEXT_SHM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    // A real SHM file under /tmp that the wrapper copies regions from.
    struct ShmFile(std::path::PathBuf);

    fn write_shm(path: &Path, offset: u64, bytes: &[u8]) {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .write_all_at(bytes, offset)
            .unwrap();
    }

    impl ShmFile {
        fn write(&self, offset: u64, bytes: &[u8]) {
            write_shm(&self.0, offset, bytes);
        }

        fn truncate(&self) {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&self.0)
                .unwrap()
                .set_len(0)
                .unwrap();
        }
    }

    impl Drop for ShmFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    // A region-zero image with a distinct byte in each position mod 251, except
    // that header copy 1 repeats copy 0, as a writer leaves them.
    fn region_zero() -> Vec<u8> {
        let mut region: Vec<u8> = (0..SHM_REGION_BYTES as usize)
            .map(|at| (at % 251) as u8)
            .collect();
        region.copy_within(..WAL_HEADER_BYTES, WAL_HEADER_BYTES);
        region
    }

    // Runs `test` with a wrapper whose inner SHM layer is `FakeShm` and whose
    // checked SHM file holds `contents`.
    fn with_shm(
        contents: &[u8],
        status: c_int,
        null: bool,
        test: impl FnOnce(&ShmFile, *mut sqlite3_file, &FakeShm, &Context),
    ) {
        use std::os::fd::AsRawFd;
        let _guard = super::super::tests::FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let shm = ShmFile(std::path::PathBuf::from(format!(
            "/tmp/cerebellum-fda-shm-{}-{}",
            std::process::id(),
            NEXT_SHM.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        )));
        std::fs::write(&shm.0, contents).unwrap();
        let checked = CheckedFile::new(File::open(&shm.0).unwrap(), &shm.0).unwrap();
        let fd = checked.file.as_raw_fd();
        let context = test_context(
            Some(WalFiles {
                wal: unused_file(),
                shm: checked,
            }),
            Instant::now() + Duration::from_secs(30),
        );
        let fake = FakeShm {
            file: sqlite3_file {
                pMethods: &FAKE_SHM_METHODS,
            },
            live: vec![0xAA; SHM_REGION_BYTES as usize].into_boxed_slice(),
            status,
            null,
            locks: RefCell::new(Vec::new()),
        };
        let mut wrapped = WrappedFile {
            methods: &WAL_METHODS,
            inner: (&fake as *const FakeShm).cast_mut().cast(),
            context: &context,
            // As if unix had already opened the checked SHM descriptor.
            shm: Some(fd),
            wal: false,
            regions: Vec::new(),
        };
        test(
            &shm,
            (&mut wrapped as *mut WrappedFile).cast(),
            &fake,
            &context,
        );
    }

    unsafe fn map_region(file: *mut sqlite3_file, page: c_int) -> (c_int, *mut c_void) {
        let mut out = ptr::dangling_mut();
        // SAFETY: the caller passes a live wrapper; out is a local slot.
        let status = unsafe { shm_map(file, page, SHM_REGION_BYTES, 0, &mut out) };
        (status, out)
    }

    unsafe fn bytes<'a>(region: *mut c_void) -> &'a [u8] {
        // SAFETY: the caller passes a region the wrapper handed out and still owns.
        unsafe { std::slice::from_raw_parts(region.cast::<u8>(), SHM_REGION_BYTES as usize) }
    }

    const READ_LOCK_1: (c_int, c_int) = (4, 1);

    #[test]
    fn shm_map_hands_sqlite_a_private_copy_refreshed_in_place_at_each_lock() {
        let contents = region_zero();
        with_shm(
            &contents,
            ffi::SQLITE_READONLY,
            false,
            |shm, file, fake, context| {
                let shared = ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED;
                let unlock = ffi::SQLITE_SHM_UNLOCK | ffi::SQLITE_SHM_SHARED;
                // SAFETY: the wrapper, fake inner file and handed-out region stay
                // live until shm_unmap below; every call is synchronous.
                unsafe {
                    let (status, region) = map_region(file, 0);
                    assert_eq!(status, ffi::SQLITE_READONLY);
                    assert!(!region.is_null());
                    assert_ne!(region, fake.live.as_ptr().cast_mut().cast::<c_void>());
                    assert_eq!(region as usize % size_of::<u64>(), 0);
                    assert_eq!(bytes(region), contents.as_slice());

                    shm.write(200, &[1]);
                    assert_eq!(
                        shm_lock(file, READ_LOCK_1.0, READ_LOCK_1.1, shared),
                        ffi::SQLITE_OK
                    );
                    assert_eq!(bytes(region)[200], 1);

                    // Unlocking does not refresh.
                    shm.write(200, &[2]);
                    assert_eq!(
                        shm_lock(file, READ_LOCK_1.0, READ_LOCK_1.1, unlock),
                        ffi::SQLITE_OK
                    );
                    assert_eq!(bytes(region)[200], 1);

                    // Mapping the region again returns the same, refreshed buffer.
                    assert_eq!(map_region(file, 0), (ffi::SQLITE_READONLY, region));
                    assert_eq!(bytes(region)[200], 2);

                    shm_unmap(file, 0);
                    assert!((*file.cast::<WrappedFile>()).regions.is_empty());
                }
                assert_eq!(context.failure(), None);
            },
        );
    }

    #[test]
    fn shm_barrier_leaves_handed_out_regions_unchanged() {
        // SQLite reads header copy 0 before the barrier and copy 1 after it;
        // both must come from the same read of the index.
        let contents = region_zero();
        with_shm(
            &contents,
            ffi::SQLITE_READONLY,
            false,
            |shm, file, _, context| {
                // SAFETY: the wrapper and its handed-out region stay live here.
                unsafe {
                    let (_, region) = map_region(file, 0);
                    shm.write(60, &[9]);
                    shm.write(300, &[9]);
                    shm_barrier(file);
                    assert_eq!(bytes(region), contents.as_slice());
                }
                assert_eq!(context.failure(), None);
            },
        );
    }

    #[test]
    fn truncated_shm_fails_a_lock_without_changing_the_handed_out_copy() {
        let contents = region_zero();
        with_shm(
            &contents,
            ffi::SQLITE_READONLY,
            false,
            |shm, file, fake, context| {
                let shared = ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED;
                // SAFETY: the wrapper and its handed-out region stay live here.
                unsafe {
                    let (_, region) = map_region(file, 0);
                    shm.truncate();
                    assert_eq!(
                        shm_lock(file, READ_LOCK_1.0, READ_LOCK_1.1, shared),
                        ffi::SQLITE_IOERR_SHMMAP
                    );
                    assert_eq!(bytes(region), contents.as_slice());
                    // The lock unix granted is released again.
                    assert_eq!(
                        *fake.locks.borrow(),
                        [
                            (READ_LOCK_1.0, READ_LOCK_1.1, shared),
                            (
                                READ_LOCK_1.0,
                                READ_LOCK_1.1,
                                ffi::SQLITE_SHM_UNLOCK | ffi::SQLITE_SHM_SHARED
                            ),
                        ]
                    );
                }
                assert_eq!(context.failure(), Some(ffi::SQLITE_IOERR_SHMMAP));
            },
        );
    }

    #[test]
    fn shm_map_mirrors_a_null_region_zero_and_refuses_writable_shm() {
        with_shm(
            &[0; 3],
            ffi::SQLITE_READONLY,
            true,
            |_, file, _, context| {
                // SAFETY: the wrapper is live for this synchronous call.
                let (status, region) = unsafe { map_region(file, 0) };
                assert_eq!((status, region), (ffi::SQLITE_READONLY, ptr::null_mut()));
                assert_eq!(context.failure(), None);
            },
        );
        let contents = region_zero();
        with_shm(&contents, ffi::SQLITE_OK, false, |_, file, _, context| {
            // SAFETY: the wrapper is live for this synchronous call.
            let (status, region) = unsafe { map_region(file, 0) };
            assert_eq!(
                (status, region),
                (ffi::SQLITE_IOERR_SHMMAP, ptr::null_mut())
            );
            assert_eq!(context.failure(), Some(ffi::SQLITE_IOERR_SHMMAP));
        });
    }

    #[test]
    fn writer_lock_request_never_reaches_unix_and_retries_after_a_refresh() {
        let shared = ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED;
        let contents = region_zero();
        with_shm(
            &contents,
            ffi::SQLITE_READONLY,
            false,
            |shm, file, fake, context| {
                // SAFETY: the wrapper and its handed-out region stay live here.
                unsafe {
                    let (_, region) = map_region(file, 0);
                    // Whatever the index holds, even a damaged header, the
                    // answer is busy after a refresh and unix is never asked.
                    for byte in [1, 2] {
                        shm.write(0, &[byte; 96]);
                        assert_eq!(shm_lock(file, WAL_WRITE_LOCK, 1, shared), ffi::SQLITE_BUSY);
                        assert_eq!(bytes(region)[..96], [byte; 96]);
                    }
                    assert!(fake.locks.borrow().is_empty());
                    // Any other shape still goes to unix.
                    let exclusive = ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_EXCLUSIVE;
                    assert_eq!(shm_lock(file, WAL_WRITE_LOCK, 1, exclusive), ffi::SQLITE_OK);
                    assert_eq!(shm_lock(file, WAL_WRITE_LOCK, 2, shared), ffi::SQLITE_OK);
                    assert_eq!(
                        *fake.locks.borrow(),
                        [(WAL_WRITE_LOCK, 1, exclusive), (WAL_WRITE_LOCK, 2, shared)]
                    );
                    // A refresh that fails is returned instead of busy.
                    shm.truncate();
                    assert_eq!(
                        shm_lock(file, WAL_WRITE_LOCK, 1, shared),
                        ffi::SQLITE_IOERR_SHMMAP
                    );
                }
                assert_eq!(context.failure(), Some(ffi::SQLITE_IOERR_SHMMAP));
                assert_eq!(context.test.shm_header_retries.get(), 2);
            },
        );
    }

    #[test]
    fn vfs_sleep_refreshes_handed_out_regions_until_unmap() {
        let contents = region_zero();
        with_shm(
            &contents,
            ffi::SQLITE_READONLY,
            false,
            |shm, file, _, context| {
                // SAFETY: zero is a valid value for each SQLite VFS field; sleep
                // only accesses pAppData, which points at the live context.
                let mut vfs: sqlite3_vfs = unsafe { std::mem::zeroed() };
                vfs.pAppData = (context as *const Context).cast_mut().cast();
                // SAFETY: the wrapper, its region and the VFS stay live here.
                unsafe {
                    let (_, region) = map_region(file, 0);
                    shm.write(400, &[5]);
                    sleep(&mut vfs, 1);
                    assert_eq!(bytes(region)[400], 5);
                    shm_unmap(file, 0);
                }
                assert!(context.shm_files.borrow().is_empty());
                assert_eq!(context.failure(), None);
            },
        );
    }

    #[test]
    fn shm_refreshes_use_their_own_budget_and_report_running_out_distinctly() {
        let shared = ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED;
        let contents = region_zero();
        with_shm(
            &contents,
            ffi::SQLITE_READONLY,
            false,
            |_, file, _, context| {
                let wal_budget = context.wal_bytes_left.get();
                // SAFETY: the wrapper and its handed-out region stay live here.
                unsafe {
                    let (_, region) = map_region(file, 0);
                    // The region once, plus the second read of the header.
                    assert_eq!(
                        context.shm_bytes_left.get(),
                        MAX_SHM_REFRESH_BYTES
                            - i64::from(SHM_REGION_BYTES)
                            - SHM_HEADERS_END as i64
                    );
                    context.shm_bytes_left.set(i64::from(SHM_REGION_BYTES) - 1);
                    assert_eq!(
                        shm_lock(file, WAL_WRITE_LOCK, 1, shared),
                        ffi::SQLITE_TOOBIG
                    );
                    assert_eq!(bytes(region), contents.as_slice());
                }
                assert_eq!(context.wal_bytes_left.get(), wal_budget);
                // A short read reports SQLITE_IOERR_SHMMAP instead (see
                // truncated_shm_fails_a_lock_without_changing_the_handed_out_copy).
                assert_eq!(context.failure(), Some(ffi::SQLITE_TOOBIG));
            },
        );
    }

    // Records the offset and length of every SHM read the wrapper makes.
    fn record_reads(context: &Context) -> Rc<RefCell<Vec<(u64, usize)>>> {
        let reads = Rc::new(RefCell::new(Vec::new()));
        let recorded = Rc::clone(&reads);
        context
            .after_shm_read
            .replace(Some(Box::new(move |offset, len| {
                recorded.borrow_mut().push((offset, len));
            })));
        reads
    }

    const HEADERS: (u64, usize) = (0, SHM_HEADERS_END);
    const CHECKPOINT: (u64, usize) = (SHM_HEADERS_END as u64, SHM_CHECKPOINT_END - SHM_HEADERS_END);
    const HASH: (u64, usize) = (
        SHM_CHECKPOINT_END as u64,
        SHM_REGION_BYTES as usize - SHM_CHECKPOINT_END,
    );

    #[test]
    fn a_granted_lock_reads_the_header_first_and_other_refreshes_read_it_last() {
        let shared = ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED;
        let contents = region_zero();
        with_shm(
            &contents,
            ffi::SQLITE_READONLY,
            false,
            |_, file, _, context| {
                // SAFETY: zero is a valid value for each SQLite VFS field; sleep
                // only accesses pAppData, which points at the live context.
                let mut vfs: sqlite3_vfs = unsafe { std::mem::zeroed() };
                vfs.pAppData = (context as *const Context).cast_mut().cast();
                let reads = record_reads(context);
                // SAFETY: the wrapper, its region and the VFS stay live here.
                unsafe {
                    map_region(file, 0);
                    assert_eq!(*reads.borrow(), [HASH, HEADERS, CHECKPOINT, HEADERS]);
                    reads.borrow_mut().clear();
                    sleep(&mut vfs, 1);
                    assert_eq!(*reads.borrow(), [HASH, HEADERS, CHECKPOINT, HEADERS]);
                    reads.borrow_mut().clear();
                    shm_lock(file, WAL_WRITE_LOCK, 1, shared);
                    assert_eq!(*reads.borrow(), [HASH, HEADERS, CHECKPOINT, HEADERS]);
                    reads.borrow_mut().clear();
                    shm_lock(file, READ_LOCK_1.0, READ_LOCK_1.1, shared);
                    assert_eq!(*reads.borrow(), [HEADERS, CHECKPOINT, HEADERS, HASH]);
                }
                assert_eq!(context.failure(), None);
            },
        );
    }

    #[test]
    fn a_header_that_changes_around_the_checkpoint_information_is_read_again() {
        let shared = ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED;
        let contents = region_zero();
        with_shm(
            &contents,
            ffi::SQLITE_READONLY,
            false,
            |shm, file, _, context| {
                // SAFETY: the wrapper and its handed-out region stay live here.
                let (_, region) = unsafe { map_region(file, 0) };
                let reads = Rc::new(RefCell::new(Vec::new()));
                let recorded = Rc::clone(&reads);
                let path = shm.0.clone();
                // A writer commits right after the first read of the
                // checkpoint information, while nBackfill moves too.
                context
                    .after_shm_read
                    .replace(Some(Box::new(move |offset, len| {
                        recorded.borrow_mut().push((offset, len));
                        if (offset, len) == CHECKPOINT && recorded.borrow().len() == 2 {
                            write_shm(&path, 0, &[7; SHM_CHECKPOINT_END]);
                        }
                    })));
                // SAFETY: the wrapper and its handed-out region stay live here.
                unsafe {
                    assert_eq!(
                        shm_lock(file, READ_LOCK_1.0, READ_LOCK_1.1, shared),
                        ffi::SQLITE_OK
                    );
                    assert_eq!(
                        *reads.borrow(),
                        [HEADERS, CHECKPOINT, HEADERS, HEADERS, CHECKPOINT, HEADERS, HASH]
                    );
                    assert_eq!(bytes(region)[..SHM_CHECKPOINT_END], [7; SHM_CHECKPOINT_END]);
                    assert_eq!(
                        bytes(region)[SHM_CHECKPOINT_END..],
                        contents[SHM_CHECKPOINT_END..]
                    );
                }
                assert_eq!(context.failure(), None);
            },
        );
    }

    #[test]
    fn header_copies_that_differ_are_read_again_a_bounded_number_of_times() {
        let shared = ffi::SQLITE_SHM_LOCK | ffi::SQLITE_SHM_SHARED;
        let mut damaged = region_zero();
        damaged[WAL_HEADER_BYTES] ^= 1;
        with_shm(
            &damaged,
            ffi::SQLITE_READONLY,
            false,
            |shm, file, _, context| {
                let reads = record_reads(context);
                // SAFETY: the wrapper and its handed-out region stay live here.
                unsafe {
                    // A damaged header is handed to SQLite as it is after the
                    // retries, so that SQLite's own handling decides.
                    let (_, region) = map_region(file, 0);
                    assert_eq!(bytes(region), damaged.as_slice());
                    let header_reads = reads.borrow().iter().filter(|&&r| r == HEADERS).count();
                    assert_eq!(header_reads, 2 * (MAX_HEADER_PAIR_RETRIES + 1));
                    // A writer finishing its update of copy 0 between reads is
                    // picked up by the next attempt.
                    reads.borrow_mut().clear();
                    let path = shm.0.clone();
                    let recorded = Rc::clone(&reads);
                    context
                        .after_shm_read
                        .replace(Some(Box::new(move |offset, len| {
                            recorded.borrow_mut().push((offset, len));
                            if recorded.borrow().len() == 3 {
                                write_shm(&path, WAL_HEADER_BYTES as u64, &[3; 48]);
                                write_shm(&path, 0, &[3; 48]);
                            }
                        })));
                    assert_eq!(
                        shm_lock(file, READ_LOCK_1.0, READ_LOCK_1.1, shared),
                        ffi::SQLITE_OK
                    );
                    assert_eq!(
                        *reads.borrow(),
                        [HEADERS, CHECKPOINT, HEADERS, HEADERS, CHECKPOINT, HEADERS, HASH]
                    );
                    assert_eq!(bytes(region)[..SHM_HEADERS_END], [3; SHM_HEADERS_END]);
                }
                assert_eq!(context.failure(), None);
            },
        );
    }
}
