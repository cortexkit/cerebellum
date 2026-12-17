use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use rusqlite::{ffi, Connection};

use super::*;

static NEXT: AtomicUsize = AtomicUsize::new(0);
pub(super) static FIXTURE_LOCK: Mutex<()> = Mutex::new(());
const NAME: &str = "fixture ?#%.db";

// Descriptor snapshots are process-wide; fixture setup in other tests must not
// open files during a reader's snapshot.
struct Fixture(PathBuf, #[allow(dead_code)] MutexGuard<'static, ()>);

impl Fixture {
    fn new() -> Self {
        let guard = FIXTURE_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        initialize_fda_sqlite();
        let path = PathBuf::from("/tmp").join(format!(
            "cerebellum-fda-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path, guard)
    }

    fn root(&self) -> StoreDirectory {
        StoreDirectory::fixture_home(&self.0).unwrap()
    }

    fn preflight(&self) -> SqlitePreflight {
        SqlitePreflight::read(&self.root(), Path::new(NAME)).unwrap()
    }

    fn file(&self, suffix: &str) -> PathBuf {
        self.0.join(format!("{NAME}{suffix}"))
    }

    fn rollback(&self) {
        Connection::open(self.file(""))
            .unwrap()
            .execute_batch(
                "CREATE TABLE fixture (value TEXT); INSERT INTO fixture VALUES ('rollback')",
            )
            .unwrap();
    }

    fn bytes(&self) -> BTreeMap<std::ffi::OsString, Vec<u8>> {
        fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                (entry.file_name(), fs::read(entry.path()).unwrap())
            })
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

struct Writer {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Writer {
    fn wal(path: &Path) -> Self {
        let mut writer = Self::open(path);
        writer.write(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;\n\
             CREATE TABLE fixture (value TEXT); INSERT INTO fixture VALUES ('committed');\n",
        );
        writer
    }

    fn open(path: &Path) -> Self {
        // A separate writer process gives the fixture its own Unix locks and
        // shared-memory state. The shell opens no user startup script.
        let mut child = Command::new("/usr/bin/sqlite3")
            .args(["-batch", "-bail", "-init", "/dev/null"])
            .arg(path)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self { child, output }
    }

    fn write(&mut self, sql: &str) {
        let input = self.child.stdin.as_mut().unwrap();
        writeln!(input, "{sql}\n.print done").unwrap();
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(
                self.output.read_line(&mut line).unwrap(),
                0,
                "fixture writer exited"
            );
            if line.trim_end() == "done" {
                break;
            }
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(3)
}

fn rows(reader: &SqliteReader) -> Vec<String> {
    let mut values = Vec::new();
    reader
        .query("SELECT value FROM fixture ORDER BY rowid", [], |row| {
            values.push(row.get(0)?);
            Ok(())
        })
        .unwrap();
    values
}

fn extended(error: SqliteError) -> i32 {
    error.sqlite_error().unwrap().extended_code
}

fn assert_recorded(fixture: &Fixture, test: &SqliteOpenTest, files: &[&str]) {
    let identities: Vec<_> = files
        .iter()
        .map(|suffix| {
            let metadata = fs::metadata(fixture.file(suffix)).unwrap();
            (metadata.dev() as u32, metadata.ino())
        })
        .collect();
    let opens = test.opens.borrow();
    assert!(
        opens
            .iter()
            .all(|fd| fd.is_read_only() && identities.contains(&(fd.device, fd.inode))),
        "{opens:?}"
    );
    for (device, inode) in identities {
        assert!(
            opens
                .iter()
                .any(|fd| (fd.device, fd.inode) == (device, inode)),
            "missing {device}/{inode} in {opens:?}"
        );
    }
}

fn view(fixture: &Fixture, expected: &[&str], suffixes: &[&str]) {
    let recorded = SqliteOpenTest::default();
    let before = fixture.bytes();
    let reader = fixture
        .preflight()
        .open_read_only_for_test(
            deadline(),
            SqliteOpenTest {
                opens: recorded.opens.clone(),
                ..Default::default()
            },
        )
        .unwrap_or_else(|error| panic!("{error:?}; opens: {:?}", recorded.opens.borrow()));
    assert_eq!(rows(&reader), expected);
    drop(reader);
    assert_recorded(fixture, &recorded, suffixes);
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn rollback_store_needs_no_sidecars_and_only_reads_main() {
    let fixture = Fixture::new();
    fixture.rollback();
    view(&fixture, &["rollback"], &[""]);
}

#[test]
fn wal_reader_sees_committed_rows_and_does_not_change_live_files() {
    let fixture = Fixture::new();
    let _writer = Writer::wal(&fixture.file(""));
    view(&fixture, &["committed"], &["", "-wal", "-shm"]);
}

#[test]
fn private_wal_reader_sees_commits_after_writer_exits_without_checkpoint() {
    let fixture = Fixture::new();
    drop(Writer::wal(&fixture.file("")));
    view(&fixture, &["committed"], &["", "-wal", "-shm"]);
}

#[test]
fn private_wal_reader_keeps_a_consistent_snapshot_when_a_writer_commits() {
    let fixture = Fixture::new();
    drop(Writer::wal(&fixture.file("")));
    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    let mut writer = None;
    let mut values = Vec::<String>::new();
    let result = reader.query("SELECT value FROM fixture ORDER BY rowid", [], |row| {
        values.push(row.get(0)?);
        if writer.is_none() {
            let mut active = Writer::open(&fixture.file(""));
            active.write("PRAGMA wal_autocheckpoint=0; BEGIN IMMEDIATE; UPDATE fixture SET value = 'replaced'; INSERT INTO fixture VALUES ('new'); COMMIT;");
            writer = Some(active);
        }
        Ok(())
    });
    assert!(
        writer.is_some(),
        "fixture never committed during the active read"
    );
    match result {
        Ok(()) => assert_eq!(values, ["committed"]),
        Err(error) => assert!(
            matches!(
                error.sqlite_error_code(),
                Some(
                    ffi::ErrorCode::DatabaseBusy
                        | ffi::ErrorCode::DatabaseLocked
                        | ffi::ErrorCode::OperationInterrupted
                )
            ),
            "{error:?}"
        ),
    }
}

#[test]
fn private_wal_reader_refuses_oversized_wal_before_sqlite_opens() {
    let fixture = Fixture::new();
    drop(Writer::wal(&fixture.file("")));
    fs::OpenOptions::new()
        .write(true)
        .open(fixture.file("-wal"))
        .unwrap()
        .set_len(64 * 1024 * 1024 + 1)
        .unwrap();
    assert!(matches!(
        SqlitePreflight::read(&fixture.root(), Path::new(NAME)),
        Err(SqlitePreflightError::Sidecar(error)) if error.kind() == std::io::ErrorKind::InvalidData
    ));
}

#[test]
fn concurrent_writer_does_not_hide_committed_wal_rows_or_expose_uncommitted_rows() {
    let fixture = Fixture::new();
    let mut writer = Writer::wal(&fixture.file(""));
    writer.write("BEGIN IMMEDIATE; INSERT INTO fixture VALUES ('uncommitted');");
    view(&fixture, &["committed"], &["", "-wal", "-shm"]);
}

#[test]
fn sqlite_authorizer_denies_attach_insert_and_state_changes() {
    let fixture = Fixture::new();
    fixture.rollback();
    let before = fixture.bytes();
    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    for sql in [
        "ATTACH DATABASE ':memory:' AS other",
        "INSERT INTO fixture VALUES ('write')",
        "PRAGMA query_only=OFF",
        "CREATE TEMP TABLE injected (payload)",
    ] {
        let error = reader.query(sql, [], |_| Ok(())).unwrap_err();
        assert_eq!(extended(error), ffi::SQLITE_AUTH, "{sql}");
    }
    assert!(reader
        .query("SELECT load_extension('/not-a-library')", [], |_| Ok(()))
        .is_err());
    let mut count = 0_i64;
    reader
        .query("SELECT count(*) FROM fixture", [], |row| {
            count = row.get(0)?;
            Ok(())
        })
        .unwrap();
    assert_eq!(count, 1);
    let mut columns = Vec::<String>::new();
    reader
        .query("PRAGMA table_info(fixture)", [], |row| {
            columns.push(row.get(1)?);
            Ok(())
        })
        .unwrap();
    assert_eq!(columns, ["value"]);
    assert_eq!(rows(&reader), ["rollback"]);
    drop(reader);
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn confined_traversal_accepts_symlinks_only_above_the_anchor() {
    let fixture = Fixture::new();
    let real = fixture.0.join("real");
    fs::create_dir_all(real.join("home/nested")).unwrap();
    symlink(&real, fixture.0.join("prefix")).unwrap();
    fs::write(real.join("home/nested/file"), b"fixture").unwrap();
    symlink("file", real.join("home/nested/link")).unwrap();
    symlink("nested", real.join("home/directory-link")).unwrap();
    let home = StoreDirectory::fixture_home(&fixture.0.join("prefix/home")).unwrap();
    let nested = home.open_directory(Path::new("nested")).unwrap();
    assert_eq!(nested.entries().unwrap().len(), 2);
    assert_eq!(nested.entries().unwrap().len(), 2);
    assert_eq!(
        home.open_file(Path::new("nested/file"))
            .unwrap()
            .metadata()
            .unwrap()
            .len(),
        7
    );
    for path in ["nested/link", "directory-link/file", "../real"] {
        assert!(home.open_file(Path::new(path)).is_err(), "opened {path}");
    }
    assert!(home.open_file(&real.join("home/nested/file")).is_err());
    assert!(home.open_directory(Path::new("directory-link")).is_err());
}

#[test]
fn wal_preflight_needs_both_sidecars_and_never_follows_their_symlinks() {
    for missing in ["-wal", "-shm"] {
        let fixture = Fixture::new();
        let _writer = Writer::wal(&fixture.file(""));
        let surviving = fixture.file(missing);
        fs::rename(&surviving, fixture.0.join("moved")).unwrap();
        assert!(
            matches!(SqlitePreflight::read(&fixture.root(), Path::new(NAME)),
            Err(SqlitePreflightError::Sidecar(error)) if error.kind() == std::io::ErrorKind::NotFound)
        );
        assert!(!surviving.exists());
        symlink("moved", &surviving).unwrap();
        assert!(
            matches!(SqlitePreflight::read(&fixture.root(), Path::new(NAME)),
            Err(SqlitePreflightError::Sidecar(error)) if error.raw_os_error() == Some(libc::ELOOP))
        );
    }
}

#[test]
fn wal_vanishing_at_lookup_fails_instead_of_reading_main_only() {
    let fixture = Fixture::new();
    let _writer = Writer::wal(&fixture.file(""));
    let preflight = fixture.preflight();
    let wal = fixture.file("-wal");
    let remove = wal.clone();
    let mut before = fixture.bytes();
    before.remove(wal.file_name().unwrap());
    let result = preflight.open_read_only_for_test(
        deadline(),
        SqliteOpenTest {
            before_wal_access: Some(Box::new(move || fs::remove_file(remove))),
            ..Default::default()
        },
    );
    assert_eq!(
        extended(result.err().expect("absent WAL must fail")),
        ffi::SQLITE_IOERR_ACCESS
    );
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn wal_shm_removed_after_preflight_is_not_recreated() {
    let fixture = Fixture::new();
    let _writer = Writer::wal(&fixture.file(""));
    let preflight = fixture.preflight();
    fs::remove_file(fixture.file("-shm")).unwrap();
    let before = fixture.bytes();
    assert!(preflight.open_read_only(deadline()).is_err());
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn replaced_intermediate_directory_is_refused_at_sqlites_open() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let subdir = fixture.0.join("store");
    fs::create_dir(&subdir).unwrap();
    fixture.rollback();
    fs::rename(fixture.file(""), subdir.join(NAME)).unwrap();
    let relative = PathBuf::from("store").join(NAME);
    let preflight = SqlitePreflight::read(&root, &relative).unwrap();
    fs::rename(&subdir, fixture.0.join("detached")).unwrap();
    fs::create_dir(&subdir).unwrap();
    fs::copy(fixture.0.join("detached").join(NAME), subdir.join(NAME)).unwrap();
    let before = fs::read(subdir.join(NAME)).unwrap();
    let test = SqliteOpenTest::default();
    let result = preflight.open_read_only_for_test(
        deadline(),
        SqliteOpenTest {
            opens: test.opens.clone(),
            ..Default::default()
        },
    );
    assert_eq!(
        extended(result.err().expect("replaced inode must fail")),
        ffi::SQLITE_CANTOPEN
    );
    let replacement = fs::metadata(subdir.join(NAME)).unwrap();
    assert!(
        !test
            .opens
            .borrow()
            .iter()
            .any(|open| open.inode == replacement.ino()),
        "SQLite opened the replacement inode"
    );
    assert_eq!(fs::read(subdir.join(NAME)).unwrap(), before);
    assert_eq!(fs::read_dir(subdir).unwrap().count(), 1);
}

#[test]
fn unexpected_rollback_journal_is_not_read() {
    let fixture = Fixture::new();
    fixture.rollback();
    fs::write(fixture.file("-journal"), [1; 512]).unwrap();
    let before = fixture.bytes();
    assert!(fixture.preflight().open_read_only(deadline()).is_err());
    assert_eq!(fixture.bytes(), before);
}

#[test]
fn raw_open_failures_keep_the_original_sqlite_result() {
    let fixture = Fixture::new();
    fixture.rollback();
    for (fault, code) in [
        (SqliteOpenResult::Busy, ffi::SQLITE_BUSY),
        (SqliteOpenResult::Locked, ffi::SQLITE_LOCKED),
        (
            SqliteOpenResult::ReadOnlyCantInit,
            ffi::SQLITE_READONLY | (5 << 8),
        ),
    ] {
        let result = fixture.preflight().open_read_only_for_test(
            deadline(),
            SqliteOpenTest {
                open_result: Some(fault),
                ..Default::default()
            },
        );
        assert_eq!(extended(result.err().unwrap()), code);
    }
}

#[test]
fn open_and_query_use_the_same_absolute_deadline() {
    let fixture = Fixture::new();
    fixture.rollback();
    let expired = fixture.preflight().open_read_only(Instant::now());
    assert_eq!(extended(expired.err().unwrap()), ffi::SQLITE_INTERRUPT);

    let end = deadline();
    let reader = fixture.preflight().open_read_only(end).unwrap();
    let err = reader
        .query("SELECT value FROM fixture", [], |_| {
            std::thread::sleep(end.saturating_duration_since(Instant::now()));
            Ok(())
        })
        .unwrap_err();
    assert_eq!(extended(err), ffi::SQLITE_INTERRUPT);
}

#[test]
fn wal_over_the_cap_refuses_a_new_read_transaction_before_rows() {
    let fixture = Fixture::new();
    let _writer = Writer::wal(&fixture.file(""));
    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    assert_eq!(rows(&reader), ["committed"]);
    fs::OpenOptions::new()
        .write(true)
        .open(fixture.file("-wal"))
        .unwrap()
        .set_len(super::sqlite::MAX_WAL_BYTES as u64 + 1)
        .unwrap();

    let err = reader
        .query("SELECT value FROM fixture", [], |_| {
            panic!("a new read transaction yielded a row with an oversized WAL");
        })
        .unwrap_err();
    assert_eq!(extended(err), ffi::SQLITE_IOERR_FSTAT);
}

#[test]
fn sqlite_value_limit_refuses_oversized_text_before_visiting_rows() {
    let fixture = Fixture::new();
    fixture.rollback();
    let writer = Connection::open(fixture.file("")).unwrap();
    writer
        .execute(
            "INSERT INTO fixture VALUES (?1)",
            ["x".repeat(256 * 1024 + 1)],
        )
        .unwrap();
    drop(writer);

    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    let err = reader
        .query("SELECT value FROM fixture WHERE rowid = 2", [], |_| {
            panic!("SQLite returned an oversized value");
        })
        .unwrap_err();
    assert_eq!(extended(err), ffi::SQLITE_TOOBIG);
}
