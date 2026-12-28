use std::{
    fs,
    future::{pending, Future},
    io::{Seek, SeekFrom, Write},
    panic::{catch_unwind, AssertUnwindSafe},
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    task::{Context, Poll, Waker},
    thread,
};

use crate::{
    dispatch_witness::DispatchWitness,
    identity::SessionKind,
    journal::{CallOriginRecord, JournalIdentity},
};

use super::*;

const WAIT: Duration = Duration::from_secs(5);

fn who() -> Who {
    Who::new(
        &JournalIdentity {
            principal: "reserved:basal".into(),
            conversation_key: "ses_123".into(),
            agent_project_id: "agent_123".into(),
            session_kind: SessionKind::Primary,
            origin: CallOriginRecord::Absent,
            computer_order: None,
            witness: DispatchWitness::detached(),
        },
        Some("flow-123"),
    )
}

fn note(log: &ActivityLog, how: &str) {
    log.note(
        who(),
        Code::new("computer.read_state"),
        Place::app("com.apple.TextEdit"),
        Code::new(how),
    );
}

fn begin(log: &ActivityLog) -> Begun {
    log.begin(
        who(),
        Code::new("browser.click"),
        Place::site("https://example.com"),
    )
}

fn rows(text: &str) -> Vec<serde_json::Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .inspect(|row: &serde_json::Value| assert!(row["t"].is_u64(), "{row}"))
        .collect()
}

fn lost(row: &serde_json::Value, of: &str) -> u64 {
    assert_eq!(row["do"], "lost");
    row[of].as_u64().unwrap()
}

struct Hang {
    writing: mpsc::Sender<()>,
    release: Option<mpsc::Receiver<()>>,
    memory: Arc<Mutex<String>>,
}

impl Disk for Hang {
    fn write(&mut self, batch: &str) -> io::Result<()> {
        self.writing.send(()).unwrap();
        if let Some(release) = self.release.take() {
            let _ = release.recv();
        }
        self.memory.write(batch)
    }
}

#[test]
fn hanging_disk_never_holds_producers_and_full_queue_counts_loss() {
    let (release, stop) = mpsc::channel();
    let (writing, started) = mpsc::channel();
    let memory = Arc::new(Mutex::new(String::new()));
    let log = ActivityLog::start(
        Hang {
            writing,
            release: Some(stop),
            memory: memory.clone(),
        },
        Some(memory),
        3,
        RETRY,
    );
    note(&log, "first");
    started.recv_timeout(WAIT).unwrap();
    let limit = Duration::from_millis(10);
    let start = Instant::now();
    assert!(
        !log.flush(limit),
        "a queued barrier cannot pass a hung write"
    );
    assert!(start.elapsed() >= limit);
    let (done, finished) = mpsc::channel();
    let caller = log.clone();
    let producer = thread::spawn(move || {
        begin(&caller).end(Code::new("completed"));
        drop(begin(&caller));
        note(&caller, "also_dropped");
        done.send(()).unwrap();
    });
    let before_release = finished.recv_timeout(WAIT);
    release.send(()).unwrap();
    producer.join().unwrap();
    before_release.expect("the caller waited for the disk");
    started.recv_timeout(WAIT).unwrap();
    note(&log, "after_loss");
    assert!(log.flush(WAIT));
    let lines = rows(&log.lines());
    assert_eq!(lines[0]["how"], "first");
    assert_eq!(lost(&lines[1], "count"), 3);
    assert_eq!(lines[2]["do"], "begin");
    assert_eq!(lines[3]["how"], "completed");
    assert_eq!(lines[4]["how"], "after_loss");
}

struct Full {
    attempts: Arc<AtomicUsize>,
    memory: Arc<Mutex<String>>,
}

impl Disk for Full {
    fn write(&mut self, batch: &str) -> io::Result<()> {
        if self.attempts.fetch_add(1, Ordering::Relaxed) < 2 {
            Err(io::ErrorKind::StorageFull.into())
        } else {
            self.memory.write(batch)
        }
    }
}

#[test]
fn full_disk_degrades_on_second_failure_and_clears_after_recovery() {
    let memory = Arc::new(Mutex::new(String::new()));
    let log = ActivityLog::start(
        Full {
            attempts: Arc::default(),
            memory: memory.clone(),
        },
        Some(memory),
        CAPACITY,
        Duration::ZERO,
    );
    note(&log, "first");
    assert!(log.flush(WAIT));
    assert_eq!(log.trouble(), None);
    note(&log, "second");
    assert!(log.flush(WAIT));
    let trouble = log.trouble().unwrap();
    assert_eq!(trouble, Trouble::WriteFailed(io::ErrorKind::StorageFull));
    assert_eq!(trouble.to_string(), "The log of what your Fonsos do in browsers and apps can't be written. They can go on working. Free some space on the disk. To see what's wrong: `ck doctor`");
    note(&log, "recovered");
    assert!(log.flush(WAIT));
    assert_eq!(log.trouble(), None);
    assert_eq!(lost(&rows(&log.lines())[0], "count"), 2);
    assert_eq!(rows(&log.lines())[1]["how"], "recovered");
}

#[test]
fn retry_waits_for_backoff_and_does_not_prevent_flushing() {
    let attempts = Arc::new(AtomicUsize::new(0));
    let log = ActivityLog::start(
        Full {
            attempts: attempts.clone(),
            memory: Arc::default(),
        },
        None,
        CAPACITY,
        RETRY,
    );
    for _ in 0..3 {
        note(&log, "completed");
        assert!(log.flush(WAIT));
    }
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
    assert_eq!(log.trouble(), None);
}

#[test]
fn a_dead_writer_is_unavailable_without_changing_producer_behavior() {
    struct Dead;
    impl Disk for Dead {
        fn write(&mut self, _: &str) -> io::Result<()> {
            panic!("writer stopped");
        }
    }
    let mut log = ActivityLog::start(Dead, None, CAPACITY, RETRY);
    note(&log, "wake_writer");
    let writer = Arc::get_mut(log.0.as_mut().unwrap()).unwrap();
    assert!(writer.thread.take().unwrap().join().is_err());
    assert_eq!(log.trouble(), Some(Trouble::WriterUnavailable));
    note(&log, "still_works");
    begin(&log).end(Code::new("completed"));
    drop(begin(&log));
    assert!(!log.flush(WAIT));
}

#[test]
fn unwinding_and_cancelling_a_pending_action_finish_it_exactly_once() {
    let log = ActivityLog::in_memory();
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _begun = begin(&log);
        panic!("interrupted action");
    }))
    .is_err());
    let mut task = Box::pin(async {
        let _begun = begin(&log);
        pending::<()>().await;
    });
    assert_eq!(
        task.as_mut().poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    );
    drop(task);
    begin(&log).end(Code::new("completed"));
    assert!(log.flush(WAIT));
    let lines = rows(&log.lines());
    assert_eq!(lines.len(), 6);
    for (pair, outcome) in
        lines
            .as_chunks::<2>()
            .0
            .iter()
            .zip(["not_finished", "not_finished", "completed"])
    {
        assert_eq!(pair[0]["do"], "begin");
        assert_eq!(pair[1]["do"], "end");
        assert_eq!(pair[0]["id"], pair[1]["id"]);
        assert_eq!(pair[1]["how"], outcome);
        assert!(pair[1]["ms"].is_u64());
    }
    let first = lines[0]["id"].as_str().unwrap();
    let fresh = ActivityLog::in_memory();
    begin(&fresh).end(Code::new("completed"));
    assert!(fresh.flush(WAIT));
    let other = rows(&fresh.lines());
    assert_ne!(
        first.split_once('-').unwrap().0,
        other[0]["id"].as_str().unwrap().split_once('-').unwrap().0
    );
}

#[test]
fn a_call_has_one_line_or_the_lines_of_its_effects() {
    let log = ActivityLog::in_memory();
    let call = |what| CallLog::new(&log, who(), Code::new(what));

    let read = call("computer.read_state");
    read.at(Place::app("com.apple.TextEdit"));
    read.end(Code::new("completed"), &[Detail::ItemsRead(3)]);

    let click = call("browser.click");
    click.at(Place::site("https://example.com/private"));
    click.begin().end(Code::new("completed"));
    click.at(Place::site("https://example.org/next"));
    click.begin().end(Code::new("completed"));
    click.end(Code::new("completed"), &[]);

    drop(call("browser.read"));

    assert!(log.flush(WAIT));
    let rows = rows(&log.lines());
    let said: Vec<_> = rows
        .iter()
        .map(|row| {
            let text = |key: &str| row[key].as_str().unwrap_or("").to_owned();
            (text("do"), text("what"), text("where"), text("how"))
        })
        .collect();
    let expected = [
        (
            "note",
            "computer.read_state",
            "com.apple.TextEdit",
            "completed",
        ),
        ("begin", "browser.click", "https://example.com", ""),
        ("end", "", "", "completed"),
        ("begin", "browser.click", "https://example.org", ""),
        ("end", "", "", "completed"),
        ("note", "browser.read", "other", "not_finished"),
    ];
    assert_eq!(said.len(), expected.len(), "{rows:?}");
    for ((a, b, c, d), expected) in said.iter().zip(expected) {
        assert_eq!((a.as_str(), b.as_str(), c.as_str(), d.as_str()), expected);
    }
    assert_eq!(rows[0]["with"]["items"], 3);
}

#[test]
fn only_origins_app_ids_bounded_codes_and_closed_detail_fields_are_recorded() {
    const MARKERS: &[&str] = &[
        "PRIVATE URL PATH",
        "PRIVATE QUERY",
        "email-marker@",
        "private-title.txt",
        "PRIVATE APP DIR",
        "PRIVATE_TYPED_TEXT",
    ];
    let contains_private = |s: &str| MARKERS.iter().any(|marker| s.contains(marker));
    for marker in MARKERS {
        assert!(contains_private(&format!("{{\"text\":\"{marker}\"}}")));
    }
    let log = ActivityLog::in_memory();
    let mut action = log.begin(
        who(),
        Code::new("browser.click"),
        Place::site(
            "https://email-marker@example.com/PRIVATE URL PATH?q=PRIVATE QUERY#private-title.txt",
        ),
    );
    action.with(Detail::Key("Enter"));
    action.with(Detail::Element("AXButton"));
    action.with(Detail::Fronting("background"));
    action.end(Code::new("PRIVATE_TYPED_TEXT"));
    log.note_with(
        who(),
        Code::new("ability.store_read"),
        Place::ability("cap/calendar.read@1"),
        Code::new("completed"),
        &[Detail::ItemsRead(7)],
    );
    log.note(
        who(),
        Code::new(&"a".repeat(65)),
        Place::app(r"C:\PRIVATE APP DIR\Example.exe"),
        Code::new("screen_locked"),
    );
    assert!(log.flush(WAIT));
    let text = log.lines();
    assert!(!contains_private(&text), "{text}");
    let lines = rows(&text);
    assert_eq!(lines[0]["where"], "https://example.com");
    assert_eq!(lines[0]["agent"], "agent_123");
    assert_eq!(lines[0]["session"], "ses_123");
    assert_eq!(lines[0]["by"], "basal");
    assert_eq!(lines[0]["flow"], "flow-123");
    assert_eq!(lines[1]["how"], "other");
    assert_eq!(
        lines[1]["with"],
        serde_json::json!({"key":"Enter","element":"AXButton","fronting":"background"})
    );
    assert_eq!(lines[2]["with"]["items"], 7);
    assert_eq!(lines[3]["what"], "other");
    assert_eq!(lines[3]["where"], "Example.exe");
}

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("ck-activity-{:x}", RandomState::new().hash_one(())));
        crate::private_fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        self.0.join("activity").join(name)
    }

    fn small_log(&self) -> ActivityLog {
        let mut disk = FileDisk::new(&self.0);
        disk.limit = 100;
        ActivityLog::start(disk, None, CAPACITY, Duration::ZERO)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rotation_replaces_the_old_segment_and_keeps_complete_private_files() {
    let data = Sandbox::new();
    let log = data.small_log();
    for outcome in ["first", "second", "third"] {
        note(&log, outcome);
        assert!(log.flush(WAIT));
    }
    let active = data.file("activity.jsonl");
    let archived = data.file("activity.1.jsonl");
    assert_eq!(fs::read_dir(active.parent().unwrap()).unwrap().count(), 2);
    for (path, how) in [(&active, "third"), (&archived, "second")] {
        let text = fs::read_to_string(path).unwrap();
        assert!(text.ends_with('\n'));
        let lines = rows(&text);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["how"], how);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for (path, mode) in [
            (active.as_path(), 0o600),
            (archived.as_path(), 0o600),
            (active.parent().unwrap(), 0o700),
        ] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                mode
            );
        }
    }
}

#[test]
fn failed_rotation_truncates_the_active_segment_and_explains_the_loss() {
    let data = Sandbox::new();
    let log = data.small_log();
    note(&log, "first");
    assert!(log.flush(WAIT));
    let path = data.file("activity.jsonl");
    let original = fs::metadata(&path).unwrap().len();
    fs::create_dir(data.file("activity.1.jsonl")).unwrap();
    note(&log, "cannot_rotate");
    assert!(log.flush(WAIT));
    let left = rows(&fs::read_to_string(&path).unwrap());
    assert_eq!(left.len(), 1);
    assert_eq!(lost(&left[0], "bytes"), original);
    fs::remove_dir(data.file("activity.1.jsonl")).unwrap();
    note(&log, "recovered");
    assert!(log.flush(WAIT));
    let lines = rows(&fs::read_to_string(path).unwrap());
    assert_eq!(lost(&lines[1], "count"), 1);
    assert_eq!(lines[2]["how"], "recovered");
}

#[test]
fn a_partial_last_line_does_not_consume_the_next_record() {
    let data = Sandbox::new();
    let path = data.file("activity.jsonl");
    crate::private_fs::create_dir_all(path.parent().unwrap()).unwrap();
    let torn = "{\"do\":\"be";
    crate::private_fs::create_file(&path)
        .unwrap()
        .write_all(torn.as_bytes())
        .unwrap();
    let log = ActivityLog::open(&data.0);
    note(&log, "after_crash");
    assert!(log.flush(WAIT));
    let text = fs::read_to_string(path).unwrap();
    let (old, new) = text.split_once('\n').unwrap();
    assert_eq!(old, torn);
    assert_eq!(rows(new)[0]["how"], "after_crash");
}

#[test]
fn enqueue_cost_with_ten_megabytes_of_log_is_below_point_one_ms_per_action() {
    let data = Sandbox::new();
    for name in ["activity.jsonl", "activity.1.jsonl"] {
        let path = data.file(name);
        crate::private_fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = crate::private_fs::create_file(&path).unwrap();
        file.seek(SeekFrom::Start(4_999_999)).unwrap();
        file.write_all(b"\n").unwrap();
    }
    let log = ActivityLog::open(&data.0);
    let inputs: Vec<_> = (0..256)
        .map(|_| {
            (
                who(),
                Code::new("browser.click"),
                Place::site("https://example.com"),
                Code::new("completed"),
            )
        })
        .collect();
    let count = inputs.len();
    let start = Instant::now();
    for (who, what, place, how) in inputs {
        log.begin(who, what, place).end(how);
    }
    let per_action = start.elapsed().as_nanos() / count as u128;
    eprintln!("activity enqueue: {per_action} ns/action with 10 MB on disk");
    assert!(per_action < 100_000, "{per_action} ns/action");
    assert!(log.flush(WAIT));
    assert_eq!(
        rows(&fs::read_to_string(data.file("activity.jsonl")).unwrap()).len(),
        count * 2
    );
}
