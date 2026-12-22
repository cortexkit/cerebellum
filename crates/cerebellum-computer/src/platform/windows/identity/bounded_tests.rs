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
    let (send, receive) = sync_channel(1);
    std::thread::spawn(move || {
        let mut handle = Handle::default();
        let start = Instant::now();
        let result = reprove_until(&mut handle, records, worker, start + limit);
        let own = std::thread::current().id();
        assert!(handle.0.iter().all(|thread| *thread == own));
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
    static WORKER: Worker = Worker::new();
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
    static WORKER: Worker = Worker::new();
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
