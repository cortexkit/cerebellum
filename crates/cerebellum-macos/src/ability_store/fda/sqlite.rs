#[cfg(test)]
use std::cell::Cell;
#[cfg(any(test, feature = "test-support"))]
use std::cell::RefCell;
use std::ffi::{c_int, c_void, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
#[cfg(any(test, feature = "test-support"))]
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::ffi;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, Error, OpenFlags, Params, Result, Row};

use super::checked_open::CheckedFile;
use super::directory::{open_regular, StoreDirectory};
use super::vfs::{self, Files, Registration, WalFiles};
#[cfg(any(test, feature = "test-support"))]
use super::vnode::SqliteVnodeOpen;

// SQLite's unix VFS may reuse shared-memory state or a database descriptor
// from another live connection. Keep one reader alive at a time in the worker.
static READER: Mutex<()> = Mutex::new(());

// Values from sqlite3.h, absent from the non-bundled 3.14 bindings.
const SQLITE_OPEN_NOFOLLOW: c_int = 0x0100_0000;
const SQLITE_DBCONFIG_TRUSTED_SCHEMA: c_int = 1017;
pub(super) const MAX_WAL_BYTES: i64 = 64 * 1024 * 1024;
pub(super) const MAX_SQLITE_PAGE_BYTES: i64 = 65_536;
// Match the largest projected ability field (a Mail body). SQLite also
// applies its length limit to intermediate records, not just individual values.
const MAX_SQLITE_VALUE_BYTES: c_int = 256 * 1024;

/// A preflight I/O error, with the phase that produced it. A caller reporting
/// store presence can distinguish a missing sidecar from a missing main file.
#[derive(Debug)]
pub enum SqlitePreflightError {
    Main(io::Error),
    Sidecar(io::Error),
}

/// The identities read before SQLite opens the store. A preflight is consumed
/// by an open so that a later request must read fresh identities.
pub struct SqlitePreflight {
    path: PathBuf,
    files: Files,
}

impl SqlitePreflight {
    pub fn read(
        root: &StoreDirectory,
        relative: &Path,
    ) -> std::result::Result<Self, SqlitePreflightError> {
        use SqlitePreflightError::{Main, Sidecar};
        let (parent, name) = root.parent_and_name(relative).map_err(Main)?;
        let parent = parent.as_ref().unwrap_or(root);
        let file = open_regular(parent, name).map_err(Main)?;
        let path = parent.path().join(name);
        let mut versions = [0; 2];
        file.read_exact_at(&mut versions, 18).map_err(Main)?;
        let main = CheckedFile::new(file, &path).map_err(Main)?;
        let wal = if versions.contains(&2) {
            let wal_name = sidecar(name, "-wal");
            let shm_name = sidecar(name, "-shm");
            let wal = open_regular(parent, &wal_name).map_err(Sidecar)?;
            if wal.metadata().map_err(Sidecar)?.len() > MAX_WAL_BYTES as u64 {
                return Err(Sidecar(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "WAL exceeds read limit",
                )));
            }
            let shm = open_regular(parent, &shm_name).map_err(Sidecar)?;
            Some(WalFiles {
                wal: CheckedFile::new(wal, &parent.path().join(wal_name)).map_err(Sidecar)?,
                shm: CheckedFile::new(shm, &parent.path().join(shm_name)).map_err(Sidecar)?,
            })
        } else {
            None
        };
        // The checked descriptors remain pinned until the SQLite connection
        // closes. Closing them earlier could release its POSIX locks.
        Ok(Self {
            path,
            files: Files { main, wal },
        })
    }

    pub fn open_read_only(self, deadline: Instant) -> Result<SqliteReader> {
        self.open(
            deadline,
            #[cfg(any(test, feature = "test-support"))]
            SqliteOpenTest::default(),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn open_read_only_for_test(
        self,
        deadline: Instant,
        test: SqliteOpenTest,
    ) -> Result<SqliteReader> {
        self.open(deadline, test)
    }

    fn open(
        self,
        deadline: Instant,
        #[cfg(any(test, feature = "test-support"))] test: SqliteOpenTest,
    ) -> Result<SqliteReader> {
        before_deadline(deadline)?;
        let guard = match READER.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(error(ffi::SQLITE_BUSY)),
            Err(TryLockError::Poisoned(err)) => err.into_inner(),
        };
        let registration = Registration::new(
            self.files,
            deadline,
            #[cfg(any(test, feature = "test-support"))]
            test,
        )
        .map_err(error)?;
        registration.context().check_wal_size().map_err(error)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::from_bits_retain(SQLITE_OPEN_NOFOLLOW);
        let opened =
            Connection::open_with_flags_and_vfs(uri(&self.path), flags, Registration::NAME);
        // Keep the connection local until its authorizer and deadline handlers
        // are installed. If setup fails, it closes before the VFS unregisters.
        let connection =
            opened.map_err(|err| registration.context().failure().map_or(err, error))?;
        if !connection.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)? {
            return Err(error(ffi::SQLITE_ERROR));
        }
        // SAFETY: connection is live. Both APIs retain only the context pointer
        // or write to the supplied int. The boxed context outlives the handle.
        unsafe {
            let handle = connection.handle();
            ffi::sqlite3_limit(handle, ffi::SQLITE_LIMIT_LENGTH, MAX_SQLITE_VALUE_BYTES);
            ffi::sqlite3_limit(handle, ffi::SQLITE_LIMIT_SQL_LENGTH, 64 * 1024);
            ffi::sqlite3_limit(handle, ffi::SQLITE_LIMIT_ATTACHED, 0);
            let mut trusted_schema = 1;
            let result = ffi::sqlite3_db_config(
                handle,
                SQLITE_DBCONFIG_TRUSTED_SCHEMA,
                0,
                &mut trusted_schema as *mut c_int,
            );
            if result != ffi::SQLITE_OK || trusted_schema != 0 {
                return Err(error(if result == ffi::SQLITE_OK {
                    ffi::SQLITE_ERROR
                } else {
                    result
                }));
            }
            let context: *const vfs::Context = registration.context();
            let result = ffi::sqlite3_busy_handler(handle, Some(busy), context.cast_mut().cast());
            if result != ffi::SQLITE_OK {
                return Err(error(result));
            }
        }
        connection.progress_handler(1_000, Some(move || Instant::now() >= deadline));
        let reader = SqliteReader {
            connection,
            registration,
            _guard: guard,
        };
        reader.finish(reader.connection.pragma_update(None, "query_only", "ON"))?;
        reader.finish(
            reader
                .connection
                .pragma_update(None, "temp_store", "MEMORY"),
        )?;
        reader.connection.authorizer(Some(reads_only));
        // Force the pager to open the store now. A successful SELECT without
        // a committed WAL view is not sufficient after WAL-mode preflight.
        reader.query(
            "SELECT name FROM main.sqlite_schema LIMIT 1",
            [],
            |_| Ok(()),
        )?;
        if !reader.registration.context().saw_wal_pair() {
            return Err(error(ffi::SQLITE_CANTOPEN));
        }
        Ok(reader)
    }
}

/// An open reader on the store worker, using the request's absolute deadline.
/// Drop closes the connection before unregistering the private VFS.
pub struct SqliteReader {
    connection: Connection,
    registration: Registration,
    _guard: MutexGuard<'static, ()>,
}

impl SqliteReader {
    /// Prepare a read-only query and visit its rows. Bind arguments rather than
    /// interpolating store values. Statements and the connection never escape.
    pub fn query(
        &self,
        sql: &str,
        params: impl Params,
        mut row: impl FnMut(&Row<'_>) -> Result<()>,
    ) -> Result<()> {
        self.finish(before_deadline(self.registration.context().deadline))?;
        // Prepare can open its own read transaction for schema access, and
        // stepping can open another one for the data query.
        let context = self.registration.context();
        self.finish(context.check_wal_size().map_err(error))?;
        let mut statement = self.finish(self.connection.prepare(sql))?;
        let mut rows = self.finish(statement.query(params))?;
        self.finish(context.check_wal_size().map_err(error))?;
        while let Some(value) = self.finish(rows.next())? {
            row(value)?;
        }
        Ok(())
    }

    fn finish<T>(&self, result: Result<T>) -> Result<T> {
        if let Some(code) = self.registration.context().failure() {
            return Err(error(code));
        }
        let value = result?;
        before_deadline(self.registration.context().deadline)?;
        Ok(value)
    }
}

/// The Mail and Messages tables that the reader joins by ROWID. Recognizing a
/// store checks that each one's ROWID is unique, which needs SQLite's table
/// list and index list for exactly these tables.
const ROWID_JOINED_TABLES: &[&str] = &[
    "addresses",
    "chat",
    "handle",
    "mailboxes",
    "message",
    "messages",
    "recipients",
    "subjects",
];

fn reads_only(context: AuthContext<'_>) -> Authorization {
    // Unknown actions, mutations (even in temp), attachment, configuration,
    // and external functions are not needed to read the main database.
    let read = match context.action {
        AuthAction::Select => true,
        AuthAction::Read { column_name, .. } => {
            // SQLite can omit the database for a table reference that uses no
            // columns (for example count(*)). No other database can be attached
            // and the authorizer does not allow creating temp tables.
            context.database_name == Some("main")
                || (context.database_name.is_none() && column_name.is_empty())
        }
        AuthAction::Pragma {
            pragma_name,
            pragma_value: None,
        } => pragma_name.eq_ignore_ascii_case("encoding"),
        AuthAction::Pragma {
            pragma_name,
            pragma_value: Some(argument),
        } => {
            pragma_name.eq_ignore_ascii_case("table_info")
                || pragma_name.eq_ignore_ascii_case("table_xinfo")
                || (context.database_name == Some("main")
                    && ROWID_JOINED_TABLES
                        .iter()
                        .any(|table| argument.eq_ignore_ascii_case(table))
                    && (pragma_name.eq_ignore_ascii_case("table_list")
                        || pragma_name.eq_ignore_ascii_case("index_list")))
        }
        AuthAction::Function { function_name } => matches!(
            function_name.to_ascii_lowercase().as_str(),
            "abs"
                | "coalesce"
                | "count"
                | "glob"
                | "group_concat"
                | "hex"
                | "ifnull"
                | "instr"
                | "length"
                | "like"
                | "lower"
                | "ltrim"
                | "max"
                | "min"
                | "nullif"
                | "replace"
                | "rtrim"
                | "substr"
                | "substring"
                | "sum"
                | "total"
                | "trim"
                | "typeof"
                | "upper"
        ),
        _ => false,
    };
    if read {
        Authorization::Allow
    } else {
        Authorization::Deny
    }
}

unsafe extern "C" fn busy(context: *mut c_void, _: c_int) -> c_int {
    // SAFETY: the installed context is boxed for the life of the connection.
    let deadline = unsafe { (*context.cast::<vfs::Context>()).deadline };
    let remaining = deadline.saturating_duration_since(Instant::now());
    if !remaining.is_zero() {
        std::thread::sleep(remaining.min(Duration::from_millis(5)));
    }
    i32::from(Instant::now() < deadline)
}

fn before_deadline(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(error(ffi::SQLITE_INTERRUPT));
    }
    Ok(())
}

fn error(code: c_int) -> Error {
    Error::SqliteFailure(ffi::Error::new(code), None)
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = OsString::from(path.as_os_str());
    name.push(suffix);
    PathBuf::from(name)
}

fn uri(path: &Path) -> String {
    use std::fmt::Write;
    let mut uri = String::from("file:");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~') {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri.push_str("?readonly_shm=1");
    uri
}

/// SQLite failures injected at the raw VFS open callback, before any file open.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug)]
pub enum SqliteOpenResult {
    Busy,
    Locked,
    ReadOnlyCantInit,
}

#[cfg(any(test, feature = "test-support"))]
impl SqliteOpenResult {
    pub(super) fn code(self) -> c_int {
        match self {
            Self::Busy => ffi::SQLITE_BUSY,
            Self::Locked => ffi::SQLITE_LOCKED,
            Self::ReadOnlyCantInit => vfs::SQLITE_READONLY_CANTINIT,
        }
    }
}

#[cfg(test)]
type WriterProbeHook = Box<dyn FnOnce(&Cell<bool>)>;

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
pub struct SqliteOpenTest {
    pub open_result: Option<SqliteOpenResult>,
    pub before_wal_access: Option<Box<dyn FnOnce() -> io::Result<()>>>,
    /// Clock used by the WAL read callback, with the requested byte offset.
    pub wal_read_now: Option<Box<dyn Fn(i64) -> Instant>>,
    pub opens: Rc<RefCell<Vec<SqliteVnodeOpen>>>,
    /// Times the reader answered SQLite's writer-lock request as busy, so that
    /// SQLite read the wal-index header again from a refreshed copy.
    pub shm_header_retries: Rc<std::cell::Cell<usize>>,
    /// Regions the reader re-read after locks unix granted.
    pub shm_lock_refreshes: Rc<std::cell::Cell<usize>>,
    /// Called at each wal-index barrier SQLite makes, before the barrier
    /// itself, so a test can commit at an exact point of a read's start.
    pub at_shm_barrier: Option<Box<dyn FnMut(ShmBarrier)>>,
    /// Make the reader's first private wal-index header pair disagree without
    /// changing the live SHM file the writer uses.
    #[cfg(test)]
    pub mismatch_first_shm_headers: std::cell::Cell<bool>,
    /// Runs once inside SQLite's shared writer-lock request, after the first
    /// SHM read of the refresh. The hook receives the live refresh flag so
    /// it can verify that the writer runs entirely within the interval that
    /// a real shared lock on the writer byte would cover.
    #[cfg(test)]
    pub at_shm_writer_probe: RefCell<Option<WriterProbeHook>>,
}

/// Where SQLite is when it makes a wal-index barrier on a reader's path.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShmBarrier {
    /// No read lock is held: SQLite has read header copy 0 and reads copy 1
    /// after the barrier.
    BetweenHeaderCopies,
    /// A read lock is held: SQLite has read nBackfill and compares the header
    /// with the one it accepted after the barrier.
    BeforePostLockCheck,
}
