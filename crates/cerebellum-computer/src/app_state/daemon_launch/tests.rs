use super::*;
use std::cell::{Cell, RefCell};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;

const PID: u32 = 42;
const CREATED: u64 = 133_992_494_000_000_001;

#[derive(Clone, Copy)]
enum Wait {
    Confirmed,
    TimedOut,
    Failed,
}

#[derive(Default)]
enum Fault {
    #[default]
    None,
    Pid,
    Filetime,
    Thread,
    InheritedProcess,
    InheritedThread,
    BindingRead,
    BindingUnwind,
    ResumedPayload,
    TerminatedPayload,
    PayloadUnwind,
    Clone,
    AlreadyRunnable,
    NotResumed,
}

struct Fixture {
    fault: Fault,
    wait: Cell<Wait>,
    events: RefCell<Vec<&'static str>>,
}

impl Fixture {
    fn new(fault: Fault, wait: Wait) -> Rc<Self> {
        Rc::new(Self {
            fault,
            wait: Cell::new(wait),
            events: RefCell::default(),
        })
    }

    fn event(&self, name: &'static str) {
        self.events.borrow_mut().push(name);
    }

    fn assert_events(&self, expected: &[&str]) {
        assert_eq!(*self.events.borrow(), expected);
    }

    fn wait(&self) -> io::Result<bool> {
        match self.wait.get() {
            Wait::Confirmed => Ok(true),
            Wait::TimedOut => Ok(false),
            Wait::Failed => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }

    fn guard<'a>(
        self: &'a Rc<Self>,
        queued: &'a RefCell<Vec<DaemonReap<FakeApp>>>,
    ) -> Guard<FakeApp, Permit, impl FnOnce(bool) + 'a, TestReap<'a>> {
        Guard::new(
            FakeApp(self.clone()),
            Permit(self.clone()),
            |exit_confirmed| self.event(if exit_confirmed { "released" } else { "queued" }),
            TestReap(self, queued),
        )
    }
}

struct FakeApp(Rc<Fixture>);

impl Child for FakeApp {
    type Process = ProcessRef;

    fn reply_identity(&self) -> (u32, u64) {
        (PID, CREATED)
    }

    fn binding_readings(&self) -> io::Result<BindingReadings> {
        self.0.event("read binding");
        match self.0.fault {
            Fault::BindingUnwind => panic!("binding reading panicked"),
            Fault::BindingRead => return Err(io::ErrorKind::PermissionDenied.into()),
            _ => {}
        }
        Ok(BindingReadings {
            pid: PID + u32::from(matches!(self.0.fault, Fault::Pid)),
            creation_time: CREATED + u64::from(matches!(self.0.fault, Fault::Filetime)),
            thread_pid: PID + u32::from(matches!(self.0.fault, Fault::Thread)),
            process_inheritable: matches!(self.0.fault, Fault::InheritedProcess),
            thread_inheritable: matches!(self.0.fault, Fault::InheritedThread),
        })
    }

    fn retain_process(&self) -> io::Result<Self::Process> {
        self.0.event("clone");
        if matches!(self.0.fault, Fault::Clone) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(ProcessRef(self.0.clone()))
    }

    fn resume(&self) -> Result<(), WindowsResumeFailure> {
        self.0.event("native resume");
        match self.0.fault {
            Fault::AlreadyRunnable => Err(WindowsResumeFailure::AlreadyRunnable),
            Fault::NotResumed => Err(WindowsResumeFailure::NotResumed),
            _ => Ok(()),
        }
    }
}

struct Gate<'a> {
    fixture: &'a Fixture,
    stop: bool,
    panic: bool,
}

impl WindowsLaunchGate for Gate<'_> {
    fn refuse_image(&self) {}

    fn resume(
        &self,
        native: &mut dyn FnMut() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        if self.stop {
            return None;
        }
        Some(native())
    }

    fn note_possible_resume(&self) {
        self.fixture.event("possible dispatch");
        assert!(
            !self.panic,
            "after native resume but before the callback returns"
        );
    }
}

#[test]
fn daemon_resume_settles_once_even_if_the_gate_unwinds_before_recording_success() {
    for panic in [false, true] {
        let fixture = Fixture::new(Fault::None, Wait::Confirmed);
        let queued = RefCell::default();
        let gate = Gate {
            fixture: &fixture,
            stop: false,
            panic,
        };
        let result = catch_unwind(AssertUnwindSafe(|| {
            let guard = fixture.guard(&queued).bind().unwrap();
            assert!(guard.process().is_some());
            drop(guard.resume(&gate).unwrap());
        }));
        assert_eq!(result.is_err(), panic);
        fixture.assert_events(&[
            "read binding",
            "prepare resumed",
            "prepare terminated",
            "clone",
            "native resume",
            "possible dispatch",
            "settle resumed",
            "release permit",
            "close pair",
            "close retained process",
        ]);
        assert!(queued.borrow().is_empty());
    }
}

#[test]
fn daemon_resume_cleans_up_only_when_the_thread_is_known_not_to_run() {
    for (fault, stop, expected, tail) in [
        (
            Fault::AlreadyRunnable,
            false,
            OpenAppError::ResumeOutcomeUnknown,
            &[
                "native resume",
                "possible dispatch",
                "close pair",
                "release permit",
                "close retained process",
            ][..],
        ),
        (
            Fault::NotResumed,
            false,
            OpenAppError::ResumeFailed,
            &[
                "native resume",
                "terminate SDK owner",
                "wait SDK owner",
                "settle terminated",
                "release permit",
                "close pair",
                "released",
                "close retained process",
            ][..],
        ),
        (
            Fault::None,
            true,
            OpenAppError::StoppedBeforeResume,
            &[
                "terminate SDK owner",
                "wait SDK owner",
                "settle terminated",
                "release permit",
                "close pair",
                "released",
                "close retained process",
            ][..],
        ),
    ] {
        let fixture = Fixture::new(fault, Wait::Confirmed);
        let queued = RefCell::default();
        let gate = Gate {
            fixture: &fixture,
            stop,
            panic: false,
        };
        let result = fixture.guard(&queued).bind().unwrap().resume(&gate);
        assert_eq!(result.err(), Some(expected));
        let mut events = vec![
            "read binding",
            "prepare resumed",
            "prepare terminated",
            "clone",
        ];
        events.extend_from_slice(tail);
        fixture.assert_events(&events);
        assert!(queued.borrow().is_empty());
    }
}

impl ExitCleanup for FakeApp {
    fn terminate(&self) -> io::Result<()> {
        self.0.event("terminate SDK owner");
        // Even a termination error must not suppress the wait.
        Err(io::ErrorKind::PermissionDenied.into())
    }

    fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool> {
        assert!(timeout_ms <= EXIT_WAIT_MS);
        self.0.event("wait SDK owner");
        self.0.wait()
    }
}

impl Drop for FakeApp {
    fn drop(&mut self) {
        self.0.event("close pair");
    }
}

struct ProcessRef(Rc<Fixture>);

impl ExitCleanup for ProcessRef {
    fn terminate(&self) -> io::Result<()> {
        self.0.event("terminate retained process");
        Ok(())
    }

    fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool> {
        assert_eq!(timeout_ms, 0);
        self.0.event("wait retained process");
        self.0.wait()
    }
}

impl Drop for ProcessRef {
    fn drop(&mut self) {
        self.0.event("close retained process");
    }
}

struct Permit(Rc<Fixture>);

impl Settlement<FakeApp> for Permit {
    type Frame = SettlementOutcome;

    fn prepare(&self, _: &FakeApp, outcome: SettlementOutcome) -> Option<SettlementOutcome> {
        let failed = match outcome {
            SettlementOutcome::Resumed => {
                self.0.event("prepare resumed");
                matches!(self.0.fault, Fault::ResumedPayload)
            }
            SettlementOutcome::Terminated => {
                self.0.event("prepare terminated");
                assert!(
                    !matches!(self.0.fault, Fault::PayloadUnwind),
                    "serialization panicked"
                );
                matches!(self.0.fault, Fault::TerminatedPayload)
            }
        };
        (!failed).then_some(outcome)
    }

    fn send(self, frame: SettlementOutcome) {
        self.0.event(match frame {
            SettlementOutcome::Resumed => "settle resumed",
            SettlementOutcome::Terminated => "settle terminated",
        });
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.event("release permit");
    }
}

struct TestReap<'a>(&'a Fixture, &'a RefCell<Vec<DaemonReap<FakeApp>>>);

impl Reap<FakeApp> for TestReap<'_> {
    fn retain(self, child: DaemonReap<FakeApp>) {
        self.0.event("retain for reap");
        self.1.borrow_mut().push(child);
    }
}

#[test]
fn dropping_before_binding_only_closes_the_pair() {
    let queued = RefCell::default();
    let fixture = Fixture::new(Fault::None, Wait::Confirmed);
    drop(fixture.guard(&queued));
    fixture.assert_events(&["release permit", "close pair", "queued"]);
    assert!(queued.borrow().is_empty());
}

#[test]
fn each_part_of_the_binding_proof_is_required_to_terminate() {
    for fault in [
        Fault::Pid,
        Fault::Filetime,
        Fault::Thread,
        Fault::InheritedProcess,
        Fault::InheritedThread,
        Fault::BindingRead,
    ] {
        let queued = RefCell::default();
        let fixture = Fixture::new(fault, Wait::Confirmed);
        assert!(matches!(
            fixture.guard(&queued).bind(),
            Err(OpenAppError::Failed)
        ));
        fixture.assert_events(&["read binding", "release permit", "close pair", "queued"]);
        assert!(queued.borrow().is_empty());
    }
}

#[test]
fn unwinding_during_binding_only_closes_the_pair() {
    let queued = RefCell::default();
    let fixture = Fixture::new(Fault::BindingUnwind, Wait::Confirmed);
    let result = catch_unwind(AssertUnwindSafe(|| drop(fixture.guard(&queued).bind())));
    assert!(result.is_err());
    fixture.assert_events(&["read binding", "release permit", "close pair", "queued"]);
    assert!(queued.borrow().is_empty());
}

fn assert_failed_payload(fault: Fault) {
    let queued = RefCell::default();
    let fixture = Fixture::new(fault, Wait::Confirmed);
    assert!(matches!(
        fixture.guard(&queued).bind(),
        Err(OpenAppError::Failed)
    ));
    fixture.assert_events(&[
        "read binding",
        "prepare resumed",
        "prepare terminated",
        "terminate SDK owner",
        "wait SDK owner",
        "release permit",
        "close pair",
        "released",
    ]);
    assert!(queued.borrow().is_empty());
}

#[test]
fn resumed_payload_failure_does_not_send_the_terminated_frame() {
    assert_failed_payload(Fault::ResumedPayload);
}

#[test]
fn terminated_payload_failure_does_not_send_the_resumed_frame() {
    assert_failed_payload(Fault::TerminatedPayload);
}

#[test]
fn payload_failure_with_unproven_exit_reaps_without_a_permit() {
    let queued = RefCell::default();
    let fixture = Fixture::new(Fault::TerminatedPayload, Wait::TimedOut);
    assert!(matches!(
        fixture.guard(&queued).bind(),
        Err(OpenAppError::Failed)
    ));
    fixture.assert_events(&[
        "read binding",
        "prepare resumed",
        "prepare terminated",
        "terminate SDK owner",
        "wait SDK owner",
        "release permit",
        "clone",
        "close pair",
        "retain for reap",
        "queued",
    ]);
    assert_eq!(queued.borrow().len(), 1);
}

#[test]
fn unwinding_after_binding_uses_termination_even_without_payloads() {
    let queued = RefCell::default();
    let fixture = Fixture::new(Fault::PayloadUnwind, Wait::Confirmed);
    assert!(catch_unwind(AssertUnwindSafe(|| drop(fixture.guard(&queued).bind()))).is_err());
    fixture.assert_events(&[
        "read binding",
        "prepare resumed",
        "prepare terminated",
        "terminate SDK owner",
        "wait SDK owner",
        "release permit",
        "close pair",
        "released",
    ]);
    assert!(queued.borrow().is_empty());
}

#[test]
fn proven_exit_on_policy_unwind_sends_one_terminated_and_never_reaps() {
    let queued = RefCell::default();
    let fixture = Fixture::new(Fault::None, Wait::Confirmed);
    let bound = fixture.guard(&queued).bind().unwrap();
    assert!(bound.process().is_some());
    assert!(catch_unwind(AssertUnwindSafe(move || {
        let _owned = bound;
        panic!("policy check panicked");
    }))
    .is_err());
    fixture.assert_events(&[
        "read binding",
        "prepare resumed",
        "prepare terminated",
        "clone",
        "terminate SDK owner",
        "wait SDK owner",
        "settle terminated",
        "release permit",
        "close pair",
        "released",
        "close retained process",
    ]);
    assert!(queued.borrow().is_empty());
}

#[test]
fn unproven_exit_reaps_only_the_retained_process_without_settling() {
    let queued = RefCell::default();
    let fixture = Fixture::new(Fault::None, Wait::TimedOut);
    drop(fixture.guard(&queued).bind().unwrap());
    fixture.assert_events(&[
        "read binding",
        "prepare resumed",
        "prepare terminated",
        "clone",
        "terminate SDK owner",
        "wait SDK owner",
        "release permit",
        "close pair",
        "retain for reap",
        "queued",
    ]);
    assert_eq!(queued.borrow().len(), 1);
    fixture.events.borrow_mut().clear();
    fixture.wait.set(Wait::Confirmed);
    let mut entry = queued.borrow_mut().pop().unwrap();
    assert!(terminate_and_wait(&mut entry, 0));
    drop(entry);
    fixture.assert_events(&[
        "terminate retained process",
        "wait retained process",
        "close retained process",
    ]);
}

#[test]
fn persistent_clone_failure_keeps_the_stripped_owner_on_timeout_or_wait_error() {
    for wait in [Wait::TimedOut, Wait::Failed] {
        let queued = RefCell::default();
        let fixture = Fixture::new(Fault::Clone, wait);
        assert!(matches!(
            fixture.guard(&queued).bind(),
            Err(OpenAppError::Failed)
        ));
        fixture.assert_events(&[
            "read binding",
            "prepare resumed",
            "prepare terminated",
            "clone",
            "terminate SDK owner",
            "wait SDK owner",
            "release permit",
            "retain for reap",
            "queued",
        ]);
        assert_eq!(queued.borrow().len(), 1);
        fixture.events.borrow_mut().clear();
        fixture.wait.set(Wait::Confirmed);
        let mut entry = queued.borrow_mut().pop().unwrap();
        assert!(terminate_and_wait(&mut entry, 0));
        drop(entry);
        fixture.assert_events(&["terminate SDK owner", "wait SDK owner", "close pair"]);
    }
}
