use super::*;
use crate::platform::windows::identity::packaged::SIGNATURE_KIND_STORE;
use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;

const FULL_NAME: &str = "Microsoft.WindowsCalculator_11.2502.2.0_arm64__8wekyb3d8bbwe";
const FAMILY: &str = "Microsoft.WindowsCalculator_8wekyb3d8bbwe";
const FOLDER: &str = r"\Device\HarddiskVolume3\Program Files\WindowsApps\Calculator";
const LIMIT: Duration = Duration::from_millis(200);
/// Far longer than the limit, so a slow test machine doesn't fail the test.
const HANG: Duration = Duration::from_secs(20);

/// The process handle of an action. It notes which thread reads it.
#[derive(Default)]
struct Handle(Vec<ThreadId>);

impl PackageReads for Handle {
    fn start_time(&mut self) -> Result<u64, PackageCheckError> {
        self.0.push(std::thread::current().id());
        Ok(77)
    }

    fn handle_package(&mut self) -> Result<Option<HandlePackage>, PackageCheckError> {
        self.0.push(std::thread::current().id());
        Ok(Some(HandlePackage {
            full_name: FULL_NAME.into(),
            application_user_model_id: format!("{FAMILY}!App"),
        }))
    }

    fn registration(&mut self, _: &str) -> Result<Registration, PackageCheckError> {
        panic!("the action's own thread asked the package service")
    }

    fn start_name(&mut self) -> Result<String, PackageCheckError> {
        self.0.push(std::thread::current().id());
        Ok(format!(r"{FOLDER}\CalculatorApp.exe"))
    }

    fn compare_program(
        &mut self,
        _: &str,
        _: &str,
        _: Compare,
    ) -> Result<Option<String>, PackageCheckError> {
        panic!("the action's own thread opened the program")
    }

    fn console_logon(&mut self) -> Result<(), PackageCheckError> {
        panic!("the check before an action reads no logon")
    }
}

fn registration(full_name: &str) -> Result<Registration, PackageCheckError> {
    Ok(Registration {
        full_name: full_name.into(),
        family: FAMILY.into(),
        publisher: "CN=Microsoft Corporation".into(),
        display_name: "Windows Calculator".into(),
        signature_kind: SIGNATURE_KIND_STORE,
        development_mode: false,
        status_ok: true,
        external_location: false,
        mutable_location: false,
        installed_path: r"C:\Program Files\WindowsApps\Calculator".into(),
    })
}

fn compare_program(
    _: &str,
    start: &str,
    compare: Compare,
) -> Result<Option<String>, PackageCheckError> {
    Ok(compare(&ProgramNames {
        start: start.into(),
        program: start.into(),
        folder: FOLDER.into(),
        fixed_volume: true,
    }))
}

const ANSWERING: RecordReads = RecordReads {
    registration,
    compare_program,
};

/// A read that doesn't return until the test is over.
struct Stuck {
    released: Mutex<bool>,
    changed: Condvar,
}

impl Stuck {
    const fn new() -> Self {
        Self {
            released: Mutex::new(false),
            changed: Condvar::new(),
        }
    }

    fn wait(&self) {
        let mut released = self.released.lock().unwrap();
        while !*released {
            released = self.changed.wait(released).unwrap();
        }
    }

    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.changed.notify_all();
    }
}

/// Prove on an action's thread and return what the action got and how long it
/// waited. Fails instead of hanging when the action itself is stuck.
fn action(
    records: RecordReads,
    worker: &'static Worker,
    limit: Duration,
) -> (Result<(), PackageCheckError>, Duration) {
    on_action_thread(limit, move |deadline| {
        let mut handle = Handle::default();
        let result = reprove_until(&mut handle, records, worker, deadline);
        let own = std::thread::current().id();
        assert!(handle.0.iter().all(|thread| *thread == own));
        result
    })
}

fn on_action_thread<T: Send + 'static>(
    limit: Duration,
    check: impl FnOnce(Instant) -> T + Send + 'static,
) -> (T, Duration) {
    let (send, receive) = sync_channel(1);
    std::thread::spawn(move || {
        let start = Instant::now();
        let result = check(start + limit);
        let _ = send.send((result, start.elapsed()));
    });
    receive
        .recv_timeout(HANG)
        .expect("the action is stuck in a read that Windows can't cancel")
}

fn refused_in_time_and_usable_again(
    records: RecordReads,
    worker: &'static Worker,
    stuck: &'static Stuck,
) {
    let (result, waited) = action(records, worker, LIMIT);
    assert_eq!(result, Err(PackageCheckError::Deadline));
    assert!(waited >= LIMIT && waited < HANG, "{waited:?}");
    // The read is still stuck, so the next proof refuses at once instead of
    // blocking another thread.
    assert_eq!(
        action(ANSWERING, worker, HANG).0,
        Err(PackageCheckError::Unreadable)
    );
    stuck.release();
    let end = Instant::now() + HANG;
    while action(ANSWERING, worker, HANG).0.is_err() {
        assert!(Instant::now() < end, "the worker never became free");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_package_service_that_never_answers_refuses_the_action_in_time() {
    static WORKER: Worker = Worker::refusing_behind_abandoned();
    static STUCK: Stuck = Stuck::new();
    let records = RecordReads {
        registration: |full_name| {
            STUCK.wait();
            registration(full_name)
        },
        ..ANSWERING
    };
    refused_in_time_and_usable_again(records, &WORKER, &STUCK);
}

#[test]
fn a_file_open_that_never_returns_refuses_the_action_in_time() {
    static WORKER: Worker = Worker::refusing_behind_abandoned();
    static STUCK: Stuck = Stuck::new();
    let records = RecordReads {
        compare_program: |folder, start, compare| {
            STUCK.wait();
            compare_program(folder, start, compare)
        },
        ..ANSWERING
    };
    refused_in_time_and_usable_again(records, &WORKER, &STUCK);
}

#[test]
fn the_limit_covers_the_whole_proof_and_an_expired_one_reads_nothing_more() {
    static WORKER: Worker = Worker::new();
    let (result, _) = action(ANSWERING, &WORKER, HANG);
    assert_eq!(result, Ok(()));
    let unread = RecordReads {
        registration: |_| panic!("a read started after the time was up"),
        ..ANSWERING
    };
    assert_eq!(
        action(unread, &WORKER, Duration::ZERO).0,
        Err(PackageCheckError::Deadline)
    );
}

const SYSTEM32: &str = r"C:\Windows\System32";
const NATIVE_SYSTEM32: &str = r"\Device\HarddiskVolume3\Windows\System32";

fn compare_frame_host(
    folder: &str,
    start: &str,
    compare: Compare,
) -> Result<Option<String>, PackageCheckError> {
    assert_eq!(folder, SYSTEM32);
    Ok(compare(&ProgramNames {
        start: start.into(),
        program: start.into(),
        folder: NATIVE_SYSTEM32.into(),
        fixed_volume: true,
    }))
}

/// The records of a machine where the frame host's files can be opened.
const FRAME_HOST: RecordReads = RecordReads {
    registration: |_| panic!("a frame check asked the package service"),
    compare_program: compare_frame_host,
};

fn frame_check(
    program: &str,
    records: RecordReads,
    worker: &'static Worker,
    limit: Duration,
) -> (bool, Duration) {
    let start = program.to_owned();
    on_action_thread(limit, move |deadline| {
        runs_frame_host_until(start, SYSTEM32.into(), records, worker, deadline)
    })
}

#[test]
fn a_frame_host_check_that_never_returns_leaves_the_frame_unproven_in_time() {
    static WORKER: Worker = Worker::refusing_behind_abandoned();
    static STUCK: Stuck = Stuck::new();
    let host = format!(r"{NATIVE_SYSTEM32}\{FRAME_HOST_IMAGE}");
    let hanging = RecordReads {
        compare_program: |folder, start, compare| {
            STUCK.wait();
            compare_frame_host(folder, start, compare)
        },
        ..FRAME_HOST
    };
    let (proven, waited) = frame_check(&host, hanging, &WORKER, LIMIT);
    assert!(!proven, "an unanswered check proved the frame");
    assert!(waited >= LIMIT && waited < HANG, "{waited:?}");
    // The open is still stuck. Neither another frame nor a packaged program is
    // proven, even though both of these readings would answer.
    assert!(!frame_check(&host, FRAME_HOST, &WORKER, HANG).0);
    assert_eq!(
        action(ANSWERING, &WORKER, HANG).0,
        Err(PackageCheckError::Unreadable)
    );
    STUCK.release();
}

#[test]
fn only_the_system_frame_host_read_before_the_deadline_is_proven() {
    static WORKER: Worker = Worker::new();
    let host = format!(r"{NATIVE_SYSTEM32}\{FRAME_HOST_IMAGE}");
    assert!(frame_check(&host, FRAME_HOST, &WORKER, HANG).0);
    let elsewhere = format!(r"{FOLDER}\{FRAME_HOST_IMAGE}");
    assert!(!frame_check(&elsewhere, FRAME_HOST, &WORKER, HANG).0);
    let unreadable = RecordReads {
        compare_program: |_, _, _| Err(PackageCheckError::Unreadable),
        ..FRAME_HOST
    };
    assert!(!frame_check(&host, unreadable, &WORKER, HANG).0);
    let unread = RecordReads {
        compare_program: |_, _, _| panic!("a refused check opened a file"),
        ..FRAME_HOST
    };
    assert!(!frame_check(&host, unread, &WORKER, Duration::ZERO).0);
    let shared = format!(r"\Device\Mup\server\share\{FRAME_HOST_IMAGE}");
    assert!(!frame_check(&shared, unread, &WORKER, HANG).0);
}

/// How many callers wait for the worker's thread.
fn waiting(worker: &Worker) -> usize {
    worker.lock().waiting.len()
}

/// A caller on its own thread, whose reading is `read`.
fn caller<T: Send + 'static>(
    worker: &'static Worker,
    limit: Duration,
    read: impl FnOnce() -> T + Send + 'static,
) -> std::thread::JoinHandle<(Result<T, WorkerError>, Duration)> {
    std::thread::spawn(move || {
        let start = Instant::now();
        (worker.run(start + limit, read, drop), start.elapsed())
    })
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + HANG;
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn two_callers_at_once_both_get_their_answer() {
    for worker in [
        &*Box::leak(Box::new(Worker::new())),
        &*Box::leak(Box::new(Worker::refusing_behind_abandoned())),
    ] {
        let stuck: &'static Stuck = Box::leak(Box::new(Stuck::new()));
        let first = caller(worker, HANG, || {
            stuck.wait();
            1
        });
        until("the first reading never started", || {
            worker.lock().running.is_some()
        });
        let second = caller(worker, HANG, || 2);
        until("the second caller didn't wait", || waiting(worker) == 1);
        stuck.release();
        assert_eq!(first.join().unwrap().0, Ok(1));
        assert_eq!(second.join().unwrap().0, Ok(2));
    }
}

#[test]
fn a_caller_behind_a_hanging_reading_ends_at_its_own_deadline_and_starts_nothing() {
    static WORKER: Worker = Worker::new();
    static STUCK: Stuck = Stuck::new();
    let (hanging, _) = caller(&WORKER, LIMIT, || STUCK.wait()).join().unwrap();
    assert_eq!(hanging, Err(WorkerError::Deadline));
    let mut threads = 0;
    let start = Instant::now();
    let behind: Result<(), _> = WORKER.run(
        start + LIMIT,
        || panic!("a second reading started behind a hanging one"),
        |_| threads += 1,
    );
    let waited = start.elapsed();
    assert_eq!(behind, Err(WorkerError::Deadline));
    assert!(waited >= LIMIT && waited < HANG, "{waited:?}");
    assert_eq!(threads, 0, "a waiting caller started a thread");
    assert_eq!(waiting(&WORKER), 0, "a caller that gave up is still queued");
    STUCK.release();
    assert_eq!(caller(&WORKER, HANG, || 3).join().unwrap().0, Ok(3));
}

#[test]
fn waiting_callers_are_served_in_the_order_they_came() {
    static WORKER: Worker = Worker::new();
    static STUCK: Stuck = Stuck::new();
    static SERVED: Mutex<Vec<usize>> = Mutex::new(Vec::new());
    let first = caller(&WORKER, HANG, || STUCK.wait());
    until("the first reading never started", || {
        WORKER.lock().running.is_some()
    });
    let later: Vec<_> = (0..6)
        .map(|number| {
            let later = caller(&WORKER, HANG, move || SERVED.lock().unwrap().push(number));
            until("a caller didn't wait", || waiting(&WORKER) == number + 1);
            later
        })
        .collect();
    STUCK.release();
    first.join().unwrap().0.unwrap();
    for caller in later {
        caller.join().unwrap().0.unwrap();
    }
    assert_eq!(*SERVED.lock().unwrap(), [0, 1, 2, 3, 4, 5]);
}
