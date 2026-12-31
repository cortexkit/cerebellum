use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::rc::Rc;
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

#[derive(Default)]
struct WriterProbeOverlap {
    started_in_probe: Cell<bool>,
    finished_in_probe: Cell<bool>,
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
        let mut child = Self::command(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self { child, output }
    }

    fn command(path: &Path) -> Command {
        let mut command = Command::new("/usr/bin/sqlite3");
        command
            .args(["-batch", "-bail", "-init", "/dev/null"])
            .arg(path)
            .env_clear();
        command
    }

    /// Runs `sql` in a new writer process and waits for it to exit. The SQL
    /// goes through standard input, where `-bail` makes the first failing
    /// statement end the process with its error on standard error.
    fn run_once(
        path: &Path,
        sql: &str,
        in_writer_probe: &Cell<bool>,
        overlap: &WriterProbeOverlap,
    ) -> std::io::Result<std::process::Output> {
        let mut child = Self::command(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        overlap.started_in_probe.set(in_writer_probe.get());
        let mut input = child.stdin.take().expect("stdin is piped");
        let written = input.write_all(sql.as_bytes());
        drop(input);
        let output = child.wait_with_output()?;
        overlap.finished_in_probe.set(in_writer_probe.get());
        written.map(|()| output)
    }

    fn write(&mut self, sql: &str) {
        assert!(self.try_write(sql), "fixture writer exited");
    }

    /// Like `write`, but reports a failure instead of panicking, for use in
    /// SQLite callbacks, which must not unwind.
    fn try_write(&mut self, sql: &str) -> bool {
        let Some(input) = self.child.stdin.as_mut() else {
            return false;
        };
        if writeln!(input, "{sql}\n.print done").is_err() {
            return false;
        }
        let mut line = String::new();
        loop {
            line.clear();
            match self.output.read_line(&mut line) {
                Ok(0) | Err(_) => return false,
                Ok(_) if line.trim_end() == "done" => return true,
                Ok(_) => {}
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
fn wal_reader_opens_a_checkpointed_store_with_an_empty_wal() {
    let fixture = Fixture::new();
    let mut writer = Writer::wal(&fixture.file(""));
    writer.write("PRAGMA wal_checkpoint(TRUNCATE);");
    // Killing the fixture writer leaves the checkpointed sidecars in place,
    // like a copy of the three files taken while the store is idle.
    drop(writer);
    assert_eq!(&fs::read(fixture.file("")).unwrap()[18..20], &[2, 2]);
    assert_eq!(fs::metadata(fixture.file("-wal")).unwrap().len(), 0);
    assert_eq!(fs::metadata(fixture.file("-shm")).unwrap().len(), 32_768);
    view(&fixture, &["committed"], &["", "-wal", "-shm"]);
}

#[test]
fn wal_reader_sees_a_commit_after_opening_an_empty_wal() {
    let fixture = Fixture::new();
    let mut writer = Writer::wal(&fixture.file(""));
    writer.write("PRAGMA wal_checkpoint(TRUNCATE);");
    assert_eq!(fs::metadata(fixture.file("-wal")).unwrap().len(), 0);
    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    assert_eq!(rows(&reader), ["committed"]);

    writer.write("INSERT INTO fixture VALUES ('new commit');");
    assert!(fs::metadata(fixture.file("-wal")).unwrap().len() > 0);
    let after_commit = fixture.bytes();
    assert_eq!(rows(&reader), ["committed", "new commit"]);
    drop(reader);
    assert_eq!(fixture.bytes(), after_commit);
}

#[test]
fn closing_readers_releases_every_store_descriptor() {
    // Count only descriptors on this fixture's files, so files that other
    // tests open in this process do not change the count.
    fn store_descriptors(fixture: &Fixture) -> usize {
        let identities: Vec<_> = ["", "-wal", "-shm"]
            .iter()
            .map(|suffix| {
                let metadata = fs::metadata(fixture.file(suffix)).unwrap();
                (metadata.dev() as u32, metadata.ino())
            })
            .collect();
        super::vnode::snapshot()
            .unwrap()
            .values()
            .filter(|open| identities.contains(&(open.device, open.inode)))
            .count()
    }

    let fixture = Fixture::new();
    let _writer = Writer::wal(&fixture.file(""));
    let baseline = store_descriptors(&fixture);
    for _ in 0..20 {
        let reader = fixture.preflight().open_read_only(deadline()).unwrap();
        assert_eq!(rows(&reader), ["committed"]);
        drop(reader);
    }
    assert_eq!(store_descriptors(&fixture), baseline);
}

#[test]
fn wal_reader_sees_a_row_committed_between_its_queries() {
    let fixture = Fixture::new();
    let mut writer = Writer::wal(&fixture.file(""));
    let test = SqliteOpenTest::default();
    let retries = test.shm_header_retries.clone();
    let reader = fixture
        .preflight()
        .open_read_only_for_test(deadline(), test)
        .unwrap();
    assert_eq!(rows(&reader), ["committed"]);
    assert_eq!(retries.get(), 0);
    writer.write("INSERT INTO fixture VALUES ('later');");
    assert_eq!(rows(&reader), ["committed", "later"]);
    // SQLite read both header copies from the copy made before the commit,
    // so they matched and it never asked for the writer lock. It saw the
    // commit in the copy made when its read lock was granted, and started
    // over from that copy.
    assert_eq!(retries.get(), 0);
}

/// Opens one reader after another while a separate writer process makes
/// `commits` commits, and returns how many reads there were and how many of
/// them saw an intermediate snapshot: neither the state before the first
/// commit nor the final one. Panics if a read fails, sees a mixed or older
/// snapshot, or if the writer fails any commit.
fn poll_readers_through_commits(commits: i64, busy_timeout: bool) -> (usize, usize) {
    let fixture = Fixture::new();
    let mut writer = Writer::open(&fixture.file(""));
    // Small pages keep the WAL well under the reader's cap. Each commit is
    // synced, which spaces commits out the way an application's writes are.
    // The shell runs with -bail, so a failed commit ends the writer.
    writer.write(&format!(
        "PRAGMA page_size=512; PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;\n\
         PRAGMA synchronous=FULL; PRAGMA busy_timeout={};\n\
         CREATE TABLE pair (side TEXT, n INTEGER); INSERT INTO pair VALUES ('a', 0), ('b', 0);",
        if busy_timeout { 10_000 } else { 0 }
    ));
    // Each commit changes both rows, so a reader that saw part of a commit,
    // or a wal-index header mixed from two commits, would see them differ.
    let waiter = std::thread::spawn(move || {
        writer.write(&"UPDATE pair SET n = n + 1;\n".repeat(commits as usize));
        writer
    });
    let (mut last, mut reads, mut intermediate) = (0, 0, 0);
    let give_up = Instant::now() + Duration::from_secs(120);
    while !waiter.is_finished() {
        assert!(Instant::now() < give_up, "the writer did not finish");
        let reader = fixture.preflight().open_read_only(deadline()).unwrap();
        let mut values = Vec::<i64>::new();
        reader
            .query("SELECT n FROM pair ORDER BY side", [], |row| {
                values.push(row.get(0)?);
                Ok(())
            })
            .unwrap();
        assert_eq!(values.len(), 2);
        assert_eq!(values[0], values[1], "mixed snapshot");
        assert!(values[0] >= last, "snapshot went backwards");
        last = values[0];
        reads += 1;
        // A read of the final state does not count, even if it started while
        // the writer was still committing.
        if (1..commits).contains(&last) {
            intermediate += 1;
        }
    }
    drop(
        waiter
            .join()
            .expect("the writer failed a commit while readers polled"),
    );
    (reads, intermediate)
}

#[test]
fn wal_reader_starting_while_a_writer_commits_in_a_loop_sees_only_whole_commits() {
    // The busy timeout keeps this test about what readers see; the test
    // below covers a writer that has no busy handler.
    let (reads, intermediate) = poll_readers_through_commits(5_000, true);
    assert!(
        intermediate > 0,
        "no reader saw an intermediate whole snapshot ({reads} reads)"
    );
}

#[test]
fn readers_never_make_a_writer_without_a_busy_handler_fail_a_commit() {
    // A writer must lock the writer byte of the SHM file exclusively to begin
    // each write. With no busy handler it fails at once if a reader holds it.
    let (reads, intermediate) = poll_readers_through_commits(20_000, false);
    assert!(
        intermediate > 0,
        "no reader saw an intermediate whole snapshot ({reads} reads)"
    );
}

#[test]
fn shared_writer_probe_does_not_block_a_native_writer() {
    // SQLite asks for the writer byte shared when its two header copies
    // differ. Making the first private copy disagree drives it there on the
    // first read, and a writer with no busy handler then begins a write from
    // inside that request. Had the reader taken the real shared lock, the
    // write would fail with "database is locked".
    let fixture = Fixture::new();
    let path = fixture.file("");
    let _keep_wal_open = Writer::wal(&path);
    let write = Rc::new(RefCell::new(None));
    let result = Rc::clone(&write);
    let overlap = Rc::new(WriterProbeOverlap::default());
    let observed = Rc::clone(&overlap);
    let test = SqliteOpenTest {
        mismatch_first_shm_headers: Cell::new(true),
        at_shm_writer_probe: RefCell::new(Some(Box::new(move |in_writer_probe| {
            // Waiting for the writer process here keeps its whole write
            // inside the reader's lock request. A failure is recorded rather
            // than panicking inside SQLite.
            *result.borrow_mut() = Some(Writer::run_once(
                &path,
                "PRAGMA busy_timeout=0;\n\
                 BEGIN IMMEDIATE;\n\
                 INSERT INTO fixture VALUES ('overlapped');\n\
                 COMMIT;\n",
                in_writer_probe,
                &observed,
            ));
        }))),
        ..Default::default()
    };
    let probes = Rc::clone(&test.shm_header_retries);
    let reader = fixture
        .preflight()
        .open_read_only_for_test(deadline(), test);

    assert!(
        probes.get() > 0,
        "SQLite never probed the shared writer lock"
    );
    let output = write
        .borrow_mut()
        .take()
        .expect("the probe did not start the writer")
        .expect("could not start the fixture writer");
    assert!(
        output.status.success(),
        "fixture writer failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        (
            overlap.started_in_probe.get(),
            overlap.finished_in_probe.get()
        ),
        (true, true),
        "fixture writer start and wait completion must both be inside the probe refresh"
    );
    assert_eq!(rows(&reader.unwrap()), ["committed", "overlapped"]);
}

#[test]
fn wal_reader_refreshes_its_copies_after_each_granted_lock() {
    // SQLite 3.54 follows every lock it reads under with a barrier, which also
    // refreshes, so no query result shows a missing refresh after a lock. The
    // count does. Without that refresh, a SQLite that reads the index after a
    // lock but before a barrier would read copies older than the lock.
    let fixture = Fixture::new();
    let _writer = Writer::wal(&fixture.file(""));
    let test = SqliteOpenTest::default();
    let refreshes = test.shm_lock_refreshes.clone();
    let reader = fixture
        .preflight()
        .open_read_only_for_test(deadline(), test)
        .unwrap();
    assert_eq!(rows(&reader), ["committed"]);
    assert!(
        refreshes.get() > 0,
        "no region re-read after a granted lock"
    );
}

/// A WAL store with a two-row table whose rows every commit changes together,
/// and the writer process that keeps it open.
fn pair_store(fixture: &Fixture) -> Writer {
    let mut writer = Writer::open(&fixture.file(""));
    writer.write(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;\n\
         CREATE TABLE pair (side TEXT, n INTEGER); INSERT INTO pair VALUES ('a', 0), ('b', 0);",
    );
    writer
}

fn pair(reader: &SqliteReader) -> SqliteResult<Vec<i64>> {
    let mut values = Vec::new();
    reader.query("SELECT n FROM pair ORDER BY side", [], |row| {
        values.push(row.get(0)?);
        Ok(())
    })?;
    Ok(values)
}

/// A reader whose writer commits at chosen wal-index barriers.
struct CommittingReader {
    reader: SqliteReader,
    /// Commits are made only while this is on. A failed commit turns it off.
    armed: Rc<Cell<bool>>,
    commits: Rc<Cell<i64>>,
    /// Writer-lock requests SQLite made, which it makes when the two header
    /// copies it read differ.
    probes: Rc<Cell<usize>>,
}

/// Opens a reader on `fixture` whose writer commits once at each of the
/// reader's wal-index barriers at `point`, up to `limit` commits, once the
/// reader is armed.
fn reader_committing_at(fixture: &Fixture, point: ShmBarrier, limit: i64) -> CommittingReader {
    let mut writer = pair_store(fixture);
    let armed = Rc::new(Cell::new(false));
    let commits = Rc::new(Cell::new(0_i64));
    let (on, made) = (Rc::clone(&armed), Rc::clone(&commits));
    let test = SqliteOpenTest {
        at_shm_barrier: Some(Box::new(move |barrier| {
            if on.get() && barrier == point && made.get() < limit {
                // A failed commit shows as a missing count; the callback
                // must not panic inside SQLite.
                if writer.try_write("UPDATE pair SET n = n + 1;") {
                    made.set(made.get() + 1);
                } else {
                    on.set(false);
                }
            }
        })),
        ..Default::default()
    };
    let probes = test.shm_header_retries.clone();
    let reader = fixture
        .preflight()
        .open_read_only_for_test(deadline(), test)
        .unwrap();
    CommittingReader {
        reader,
        armed,
        commits,
        probes,
    }
}

#[test]
fn a_commit_between_sqlites_two_header_reads_never_gives_it_differing_copies() {
    // The commit still lands before the read lock, so SQLite's check after
    // the lock starts over, as it does for a reader of the live index. Both
    // header copies must still come from one read of the index: copies that
    // differ cost a writer-lock request and a retry of their own.
    const COMMITS: i64 = 3;
    let fixture = Fixture::new();
    let committing = reader_committing_at(&fixture, ShmBarrier::BetweenHeaderCopies, COMMITS);
    let before = committing.probes.get();
    committing.armed.set(true);
    let values = pair(&committing.reader).unwrap();
    assert_eq!(
        committing.commits.get(),
        COMMITS,
        "the writer failed a commit"
    );
    assert_eq!(values, [COMMITS, COMMITS], "not the newest whole snapshot");
    assert_eq!(
        committing.probes.get() - before,
        0,
        "SQLite read two different header copies"
    );
}

#[test]
fn a_commit_after_the_read_lock_is_granted_does_not_make_the_reader_start_over() {
    // Every read attempt gets a commit after its lock, so a reader that
    // starts over on one never finishes. The limit stops such a reader's
    // writer once the reader's deadline has long passed.
    let fixture = Fixture::new();
    let committing = reader_committing_at(&fixture, ShmBarrier::BeforePostLockCheck, 1_000);
    committing.armed.set(true);
    let values = pair(&committing.reader).expect("the reader started over until it failed");
    assert!(committing.armed.get(), "the writer failed a commit");
    assert_eq!(values[0], values[1], "mixed snapshot");
    // The read sees the snapshot from before the commit made after its own
    // lock: one behind the writer.
    assert!(committing.commits.get() > 0);
    assert_eq!(values[0] + 1, committing.commits.get());
}

#[test]
fn wal_reader_keeps_its_snapshot_while_a_live_writer_checkpoints() {
    let fixture = Fixture::new();
    let mut writer = Writer::wal(&fixture.file(""));
    writer.write(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) \
         INSERT INTO fixture SELECT printf('%0200d', i) FROM n;",
    );
    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    let expected = rows(&reader);
    assert_eq!(expected.len(), 301);
    let mut seen = Vec::<String>::new();
    let mut checkpointed = false;
    reader
        .query("SELECT value FROM fixture ORDER BY rowid", [], |row| {
            seen.push(row.get(0)?);
            if !checkpointed {
                writer.write(
                    "UPDATE fixture SET value = 'replaced'; INSERT INTO fixture VALUES ('new');\n\
                     PRAGMA wal_checkpoint(PASSIVE);",
                );
                checkpointed = true;
            }
            Ok(())
        })
        .unwrap();
    assert!(checkpointed);
    assert_eq!(seen, expected);
    drop(reader);
    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    let after = rows(&reader);
    assert_eq!(after.len(), 302);
    assert!(after[..301].iter().all(|value| value == "replaced"));
    assert_eq!(after[301], "new");
}

#[test]
fn wal_reader_keeps_its_snapshot_when_a_live_writer_restarts_a_backfilled_wal() {
    let fixture = Fixture::new();
    let mut writer = Writer::wal(&fixture.file(""));
    // With autocheckpoint at one page, this commit is fully backfilled at
    // once, so the writer's next commit restarts the WAL from its start.
    writer.write(
        "PRAGMA wal_autocheckpoint=1;\n\
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 300) \
         INSERT INTO fixture SELECT printf('%0200d', i) FROM n;",
    );
    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    let expected = rows(&reader);
    assert_eq!(expected.len(), 301);
    let mut seen = Vec::<String>::new();
    let mut restarted = false;
    reader
        .query("SELECT value FROM fixture ORDER BY rowid", [], |row| {
            seen.push(row.get(0)?);
            if !restarted {
                writer.write(
                    "UPDATE fixture SET value = 'replaced';\n\
                     INSERT INTO fixture VALUES ('new');",
                );
                restarted = true;
            }
            Ok(())
        })
        .unwrap();
    assert!(restarted);
    assert_eq!(seen, expected);
    drop(reader);
    let reader = fixture.preflight().open_read_only(deadline()).unwrap();
    let after = rows(&reader);
    assert_eq!(after.len(), 302);
    assert!(after[..301].iter().all(|value| value == "replaced"));
}

#[test]
fn truncated_live_shm_fails_the_next_read_without_killing_the_reader() {
    use std::os::unix::process::ExitStatusExt;

    // A fault would kill the whole test binary, so the reader runs in a
    // child copy of this test, selected by this variable.
    const CHILD: &str = "CK_FDA_TRUNCATED_SHM_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let fixture = Fixture::new();
        let _writer = Writer::wal(&fixture.file(""));
        let reader = fixture.preflight().open_read_only(deadline()).unwrap();
        assert_eq!(rows(&reader), ["committed"]);
        // Truncation outside SQLite's lock protocol, while the writer still
        // holds the SHM file open and the reader still has its region.
        fs::OpenOptions::new()
            .write(true)
            .open(fixture.file("-shm"))
            .unwrap()
            .set_len(0)
            .unwrap();
        let error = reader
            .query("SELECT value FROM fixture", [], |_| Ok(()))
            .unwrap_err();
        assert_eq!(extended(error), ffi::SQLITE_IOERR_SHMMAP);
        return;
    }
    // Spawning opens descriptors; keep them out of other readers' snapshots.
    let _guard = FIXTURE_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let output = Command::new(std::env::current_exe().expect("the test binary's own path"))
        .args([
            "--exact",
            "ability_store::fda::tests::truncated_live_shm_fails_the_next_read_without_killing_the_reader",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .output()
        .expect("run the reader in a child process");
    assert!(
        output.status.signal().is_none() && output.status.success(),
        "reader child ended with {:?}: {}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "the child did not run the reader: {}",
        String::from_utf8_lossy(&output.stdout)
    );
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
