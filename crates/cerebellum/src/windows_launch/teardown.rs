//! Job accounting and retained process exit signals together prove drain.

use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use cerebellum_windows::spawn::{DevToolsProcess, JobProcessCounts};
use cerebellum_windows::{
    system_time_100ns, DevToolsReadiness, ProcessStartTime, RetainedProcessHandle,
};

use crate::browser::navigation::CdpNavigationDriver;
use crate::browser_launch::PlatformLaunchError;
use crate::browser_launch_readiness::{ChildExitStatus, HandshakeProcess, ReadyAttestedBrowser};
use crate::browser_session::{
    BrowserExitProbe, BrowserKiller, KillOutcome, OwnedBrowserProcess, ProcessControlFailure,
    ProcessControlStep,
};
use crate::cdp::WindowsCdpPipe;

mod members;
use members::{wait_for_member, DrainAccounting, MemberTracker};

const TEARDOWN_LIMIT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(10);
static UNSEEN_JOB_PROCESSES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn unseen_job_processes() -> u64 {
    UNSEEN_JOB_PROCESSES.load(Ordering::Relaxed)
}

#[derive(Clone, Copy)]
struct DrainPolicy {
    budget: Duration,
    #[cfg(test)]
    suppress_accounting: bool,
}

impl DrainPolicy {
    fn current() -> Self {
        #[cfg(test)]
        if test_hooks::SUPPRESS_ACCOUNTING.get() {
            return Self {
                budget: Duration::from_millis(40),
                suppress_accounting: true,
            };
        }
        Self {
            budget: TEARDOWN_LIMIT,
            #[cfg(test)]
            suppress_accounting: false,
        }
    }
}

pub(super) fn drain_failure(
    process: &DevToolsProcess,
    if_drained: PlatformLaunchError,
) -> PlatformLaunchError {
    match drain_job(process) {
        Ok(()) => if_drained,
        Err(error) => error,
    }
}

pub(super) fn drain_job(process: &DevToolsProcess) -> Result<(), PlatformLaunchError> {
    JobDrain::default().terminate_and_wait(process)
}

type ObservedMembers = MemberTracker<Arc<RetainedProcessHandle>>;

#[derive(Default)]
struct JobDrain {
    tracker: Mutex<Option<ObservedMembers>>,
    accounting_reported: OnceLock<()>,
}

impl JobDrain {
    fn with_tracker<T>(
        &self,
        process: &DevToolsProcess,
        deadline: Instant,
        use_tracker: impl FnOnce(&mut ObservedMembers) -> io::Result<T>,
    ) -> io::Result<T> {
        check_deadline(deadline)?;
        let mut slot = self
            .tracker
            .lock()
            .map_err(|_| io::Error::other("job member tracker poisoned"))?;
        check_deadline(deadline)?;
        // The connection owner and the shutdown backstop share the first
        // successful entry count. Failed samples must leave room for a retry.
        let tracker = match slot.as_mut() {
            Some(tracker) => tracker,
            None => {
                let entry = process.job_process_counts()?;
                slot.insert(MemberTracker::at_entry(entry.total, entry.active))
            }
        };
        use_tracker(tracker)
    }

    fn sample(&self, process: &DevToolsProcess, deadline: Instant) -> io::Result<JobProcessCounts> {
        self.with_tracker(process, deadline, |tracker| {
            Self::sample_members(process, deadline, tracker)
        })
    }

    fn sample_members(
        process: &DevToolsProcess,
        deadline: Instant,
        tracker: &mut ObservedMembers,
    ) -> io::Result<JobProcessCounts> {
        check_deadline(deadline)?;
        let started = system_time_100ns();
        let ids = process.job_process_ids();
        let ended = system_time_100ns();
        match ids {
            Ok(ids) if ended >= started => {
                // Kept handles pin PID identities. For a new PID, require the
                // process to predate enumeration; a PID reused in the window
                // can only be observed on a later pass.
                tracker.observe(ids, |pid| {
                    check_deadline(deadline)?;
                    let handle = process.retain_job_member(pid)?;
                    match handle.creation_time() {
                        ProcessStartTime::Started(creation) if creation < started => {
                            Ok(Arc::new(handle))
                        }
                        creation => Err(io::Error::other(format!(
                            "creation {creation:?} does not predate PID-list window {started}..={ended}"
                        ))),
                    }
                });
            }
            Ok(_) => tracker.note_error("system clock moved backwards during job PID snapshot"),
            Err(error) => tracker.note_error(error),
        }
        check_deadline(deadline)?;
        let counts = process.job_process_counts()?;
        tracker.record_total(counts.total);
        Ok(counts)
    }

    fn terminate(&self, process: &DevToolsProcess, deadline: Instant) {
        let _ = self.sample(process, deadline);
        let _result = process.terminate(1);
        #[cfg(test)]
        if let Err(error) = _result {
            super::real_browser_tests::report_failure("TerminateJobObject", error);
        }
    }

    fn terminate_and_wait(&self, process: &DevToolsProcess) -> Result<(), PlatformLaunchError> {
        let policy = DrainPolicy::current();
        let deadline = Instant::now() + policy.budget;
        self.terminate(process, deadline);
        self.prove_drained(process, deadline, policy)
    }

    fn prove_drained(
        &self,
        process: &DevToolsProcess,
        deadline: Instant,
        policy: DrainPolicy,
    ) -> Result<(), PlatformLaunchError> {
        loop {
            prove_zero_active(self, process, deadline, policy)?;
            let result = self.finish_pass(process, deadline);
            #[cfg(test)]
            if let Err(error) = &result {
                super::real_browser_tests::report_failure("job member exit unproven", error);
            }
            if result.map_err(|_| PlatformLaunchError::WindowsDrainUnproven)? {
                return Ok(());
            }
        }
    }

    fn finish_pass(&self, process: &DevToolsProcess, deadline: Instant) -> io::Result<bool> {
        let members = self.with_tracker(process, deadline, |tracker| Ok(tracker.snapshot()))?;
        // Drop the tracker lock before waiting. The backstop and owner can
        // continue sampling while another caller waits for exit signals.
        let wait =
            |handle: &RetainedProcessHandle, timeout| handle.wait_for_exit_signal(wait_ms(timeout));
        if !members.contains(process.pid()) {
            // The retained root may have left the PID list before entry.
            wait_for_member(process.process(), deadline, wait)?;
        }
        members.prove_exit_after_zero(deadline, |handle, timeout| wait(handle, timeout))?;
        let accounting = self.with_tracker(process, deadline, |tracker| {
            let counts = Self::sample_members(process, deadline, tracker)?;
            check_deadline(deadline)?;
            Ok(tracker.completion_after_wait(counts.active, &members))
        })?;
        let Some(accounting) = accounting else {
            return Ok(false);
        };
        self.record_accounting(accounting);
        Ok(true)
    }

    fn record_accounting(&self, accounting: DrainAccounting) {
        // Normal connection shutdown and the forced-termination fallback can
        // both prove that the same job has drained. Count it only once.
        self.accounting_reported.get_or_init(|| {
            if let Some(unseen) = accounting.unseen.filter(|&count| count != 0) {
                UNSEEN_JOB_PROCESSES.fetch_add(u64::from(unseen), Ordering::Relaxed);
            }
            #[cfg(test)]
            if accounting.unseen != Some(0) {
                super::real_browser_tests::report_failure(
                    "job member teardown accounting (advisory)",
                    accounting.diagnostic,
                );
            }
        });
    }
}

fn check_deadline(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        Ok(())
    }
}

fn prove_zero_active(
    drain: &JobDrain,
    process: &DevToolsProcess,
    deadline: Instant,
    _policy: DrainPolicy,
) -> Result<(), PlatformLaunchError> {
    #[cfg(test)]
    let mut reported_accounting_error = false;
    #[cfg(test)]
    let mut reported_completion_error = false;
    let result = wait_for_zero(
        deadline,
        || {
            #[cfg(test)]
            if _policy.suppress_accounting {
                return None;
            }
            let active = drain.sample(process, deadline).map(|counts| counts.active);
            #[cfg(test)]
            if let Err(error) = &active {
                if !std::mem::replace(&mut reported_accounting_error, true) {
                    super::real_browser_tests::report_failure(
                        "QueryInformationJobObject active count",
                        error,
                    );
                }
            }
            active.ok()
        },
        |timeout| {
            let notification = process.wait_for_job_zero_notification(wait_ms(timeout));
            #[cfg(test)]
            if let Err(error) = &notification {
                if !std::mem::replace(&mut reported_completion_error, true) {
                    super::real_browser_tests::report_failure("job completion-port wait", error);
                }
            }
            matches!(notification, Ok(true))
        },
    );
    #[cfg(test)]
    if result.is_err() {
        super::real_browser_tests::report_failure("job drain unproven", process.active_processes());
    }
    result
}

fn wait_for_zero(
    deadline: Instant,
    mut active_processes: impl FnMut() -> Option<u32>,
    mut zero_notification: impl FnMut(Duration) -> bool,
) -> Result<(), PlatformLaunchError> {
    loop {
        if Instant::now() >= deadline {
            return Err(PlatformLaunchError::WindowsDrainUnproven);
        }
        if active_processes() == Some(0) && Instant::now() < deadline {
            return Ok(());
        }
        let poll_at = deadline.min(Instant::now() + POLL_INTERVAL);
        let remaining = poll_at.saturating_duration_since(Instant::now());
        if !remaining.is_zero() && !zero_notification(remaining) {
            // A foreign/unrelated packet or a failed port read must not spin
            // or postpone the next accounting query. Poll at the same time.
            std::thread::sleep(poll_at.saturating_duration_since(Instant::now()));
        }
    }
}

fn wait_ms(duration: Duration) -> u32 {
    duration.as_millis().try_into().unwrap_or(u32::MAX - 1)
}

pub(crate) struct Released {
    pub(super) process: DevToolsProcess,
    pub(super) pipe: Option<WindowsCdpPipe>,
}

impl HandshakeProcess for Released {
    fn observe_exit(&mut self) -> Option<ChildExitStatus> {
        self.process
            .wait(0)
            .ok()
            .flatten()
            .map(|code| ChildExitStatus::Code(code as i32))
    }

    fn wait_and_reap(self) -> Result<(), PlatformLaunchError> {
        #[cfg(test)]
        super::real_browser_tests::observe_startup_exit(&self.process);
        // The root may have exited while its descendants still use the profile.
        drain_job(&self.process)
    }

    fn terminate_and_reap(self) -> Result<(), PlatformLaunchError> {
        #[cfg(test)]
        super::real_browser_tests::observe_startup_exit(&self.process);
        drain_job(&self.process)
    }
}

/// The session's connection owner retains this adapter until drain is proven.
/// The session joins that owner before calling its `SessionCleanup`.
pub(crate) struct LiveProcess {
    process: Arc<DevToolsProcess>,
    job_drain: Arc<JobDrain>,
    driver: CdpNavigationDriver<WindowsCdpPipe>,
    readiness: DevToolsReadiness,
    policy: DrainPolicy,
    teardown_until: Option<Instant>,
    terminate_requested: bool,
    #[cfg(test)]
    trace: test_hooks::TraceOnDrop,
    #[cfg(test)]
    timeout_fixture: Option<Arc<test_hooks::LiveTimeoutFixture>>,
}

impl LiveProcess {
    pub(crate) fn new(ready: ReadyAttestedBrowser<Released, WindowsCdpPipe>) -> Self {
        let readiness = ready.pipe.readiness();
        let process = Arc::new(ready.process.process);
        let job_drain = Arc::new(JobDrain::default());
        #[cfg(test)]
        super::real_browser_tests::observe_live_process(&process);
        #[cfg(test)]
        let timeout_fixture = test_hooks::LIVE_TIMEOUT_FIXTURE.take().inspect(|fixture| {
            fixture.retain_job(Arc::clone(&process), Arc::clone(&job_drain));
        });
        Self {
            process,
            job_drain,
            driver: CdpNavigationDriver::new(ready.pipe, ready.transport, ready.decoder),
            readiness,
            policy: DrainPolicy::current(),
            teardown_until: None,
            terminate_requested: false,
            #[cfg(test)]
            trace: test_hooks::TraceOnDrop(test_hooks::LIVE_TRACE.take().or_else(|| {
                super::real_browser_tests::current_trace().map(|trace| Arc::clone(&trace.events))
            })),
            #[cfg(test)]
            timeout_fixture,
        }
    }

    fn teardown_deadline(&mut self) -> Instant {
        *self
            .teardown_until
            .get_or_insert_with(|| Instant::now() + self.policy.budget)
    }

    fn cdp_driver(&self) -> Option<&CdpNavigationDriver<WindowsCdpPipe>> {
        Some(&self.driver)
    }

    fn cdp_driver_mut(&mut self) -> Option<&mut CdpNavigationDriver<WindowsCdpPipe>> {
        Some(&mut self.driver)
    }

    pub(crate) fn capture_driver(&mut self) -> &mut CdpNavigationDriver<WindowsCdpPipe> {
        &mut self.driver
    }
}

struct RootExitProbe(Arc<DevToolsProcess>);

impl BrowserExitProbe for RootExitProbe {
    fn generation_matches(&self) -> bool {
        matches!(self.0.process().exit_signaled(), Ok(false))
    }

    fn generation_gone(&self) -> bool {
        matches!(self.0.process().exit_signaled(), Ok(true))
    }
}

struct JobShutdownKiller(Arc<DevToolsProcess>, Arc<JobDrain>);

impl BrowserKiller for JobShutdownKiller {
    fn kill_exact_generation(&self) -> KillOutcome {
        #[cfg(test)]
        super::real_browser_tests::report_failure(
            "root at shutdown backstop before job termination (None means still running)",
            (self.0.pid(), self.0.wait(0), self.0.active_processes()),
        );
        // The retained job handle names only the process family we created.
        // Never signal by PID and never use the CDP owner to terminate the job.
        match self.1.terminate_and_wait(&self.0) {
            Ok(()) => KillOutcome::Dead,
            Err(_) => KillOutcome::Refused,
        }
    }
}

#[path = "present.rs"]
mod present;

impl OwnedBrowserProcess for LiveProcess {
    fn connection_readiness(&self) -> std::io::Result<Option<DevToolsReadiness>> {
        Ok(Some(self.readiness.clone()))
    }

    crate::browser_launch_shared::cdp_delegation::delegate_cdp_operations!(@without_present);

    fn present(
        &mut self,
        context_key: &str,
        deadline_ms: u64,
    ) -> Result<(), crate::browser_session::NavigationDriveError> {
        self.present_window(context_key, deadline_ms)
    }

    fn shutdown_killer(&self) -> Option<Arc<dyn BrowserKiller>> {
        Some(Arc::new(JobShutdownKiller(
            Arc::clone(&self.process),
            Arc::clone(&self.job_drain),
        )))
    }

    fn generation_matches(&self) -> bool {
        matches!(self.process.process().exit_signaled(), Ok(false))
    }

    fn generation_gone(&self) -> bool {
        matches!(self.process.process().exit_signaled(), Ok(true))
    }

    fn exit_probe(&self) -> Option<Arc<dyn BrowserExitProbe>> {
        Some(Arc::new(RootExitProbe(Arc::clone(&self.process))))
    }

    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        self.request_graceful_termination_with_budget(Duration::from_millis(
            crate::budgets::TERMINATION_GRACE_MS,
        ))
        .map(|_| ())
    }

    fn request_graceful_termination_with_budget(
        &mut self,
        grace: Duration,
    ) -> Result<Duration, ProcessControlFailure> {
        let deadline = self.teardown_deadline().min(Instant::now() + grace);
        let _ = self.job_drain.sample(&self.process, deadline);
        let close = self.driver.request_browser_close(deadline);
        #[cfg(test)]
        if let Err(error) = &close {
            super::real_browser_tests::report_failure("Browser.close request", error);
        }
        close.map_err(|_| ProcessControlFailure::new(ProcessControlStep::GracefulCloseRequest))?;
        #[cfg(test)]
        self.trace.mark("Browser.close");
        Ok(deadline.saturating_duration_since(Instant::now()))
    }

    fn wait_for_exit(&mut self, grace: Duration) -> Result<bool, ProcessControlFailure> {
        let deadline = self.teardown_deadline().min(Instant::now() + grace);
        let wait = loop {
            let _ = self.job_drain.sample(&self.process, deadline);
            let remaining = deadline.saturating_duration_since(Instant::now());
            let result = self.process.wait(wait_ms(remaining.min(POLL_INTERVAL)));
            if !matches!(result, Ok(None)) || remaining <= POLL_INTERVAL {
                break result;
            }
        };
        #[cfg(test)]
        if let Err(error) = &wait {
            super::real_browser_tests::report_failure("root process wait", error);
        }
        let result = wait.map(|code| code.is_some()).map_err(|error| {
            ProcessControlFailure::from_io(ProcessControlStep::WaitForExit, &error)
        });
        #[cfg(test)]
        self.trace.mark("root wait");
        #[cfg(test)]
        if let Some(trace) = super::real_browser_tests::current_trace() {
            // A real-browser guard test installs its trace around close and
            // reads this back to tell a graceful exit from a forced kill in
            // failure messages. Production learns nothing new: both paths
            // drain the same job before the close returns.
            *trace.graceful_close.lock().unwrap() = Some(matches!(result, Ok(true)));
        }
        result
    }

    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        let deadline = self.teardown_deadline();
        self.terminate_requested = true;
        // TerminateJobObject can race with normal exit. The drain proof in
        // wait_until_reaped decides whether cleanup can proceed.
        self.job_drain.terminate(&self.process, deadline);
        #[cfg(test)]
        self.trace.mark("job terminate");
        Ok(())
    }

    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        // A graceful root exit, including one before close starts, can leave
        // job members. The shared session path may skip force_terminate then.
        if !self.terminate_requested {
            self.force_terminate()?;
        }
        let deadline = self.teardown_deadline();
        let policy = self.policy;
        #[cfg(test)]
        let (deadline, policy) = if self
            .timeout_fixture
            .as_ref()
            .is_some_and(|fixture| fixture.is_drained())
        {
            // The timed-out test has drained the same retained job. Let the
            // retry read accounting normally and join the connection owner.
            (Instant::now() + TEARDOWN_LIMIT, DrainPolicy::current())
        } else {
            (deadline, policy)
        };
        self.job_drain
            .prove_drained(&self.process, deadline, policy)
            .map_err(|_| ProcessControlFailure::new(ProcessControlStep::ReapWait))?;
        #[cfg(test)]
        self.trace.mark("job zero active");
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod test_hooks {
    use super::{DevToolsProcess, JobDrain, PlatformLaunchError};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, OnceLock};
    use std::time::Instant;

    pub(in crate::windows_launch) fn drain_after_expired_sample(
        process: &DevToolsProcess,
    ) -> Result<(), PlatformLaunchError> {
        let drain = JobDrain::default();
        assert!(drain.sample(process, Instant::now()).is_err());
        drain.terminate_and_wait(process)
    }

    type Trace = Arc<Mutex<Vec<&'static str>>>;

    thread_local! {
        pub(super) static SUPPRESS_ACCOUNTING: Cell<bool> = const { Cell::new(false) };
        pub(in crate::windows_launch) static LIVE_TRACE: Cell<Option<Trace>> = const { Cell::new(None) };
        pub(in crate::windows_launch) static LIVE_TIMEOUT_FIXTURE: Cell<Option<Arc<LiveTimeoutFixture>>> = const { Cell::new(None) };
    }

    #[derive(Default)]
    pub(in crate::windows_launch) struct LiveTimeoutFixture {
        job: OnceLock<(Arc<DevToolsProcess>, Arc<JobDrain>)>,
        drained: AtomicBool,
    }

    impl LiveTimeoutFixture {
        pub(super) fn retain_job(&self, process: Arc<DevToolsProcess>, proof: Arc<JobDrain>) {
            assert!(self.job.set((process, proof)).is_ok());
        }

        pub(in crate::windows_launch) fn terminate_and_drain(
            &self,
        ) -> Result<(), PlatformLaunchError> {
            let (process, proof) = self.job.get().expect("the timeout fixture owns its job");
            proof.terminate_and_wait(process)?;
            self.drained.store(true, Ordering::Release);
            Ok(())
        }

        pub(in crate::windows_launch) fn is_drained(&self) -> bool {
            self.drained.load(Ordering::Acquire)
        }
    }

    pub(super) struct TraceOnDrop(pub(super) Option<Trace>);

    impl TraceOnDrop {
        pub(super) fn mark(&self, event: &'static str) {
            if let Some(trace) = &self.0 {
                trace.lock().unwrap().push(event);
            }
        }
    }

    impl Drop for TraceOnDrop {
        fn drop(&mut self) {
            self.mark("connection dropped");
        }
    }

    pub(in crate::windows_launch) fn without_accounting<T>(run: impl FnOnce() -> T) -> T {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                SUPPRESS_ACCOUNTING.set(false);
            }
        }
        assert!(!SUPPRESS_ACCOUNTING.replace(true));
        let _reset = Reset;
        run()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn windows_job_teardown_unseen_processes_reach_health() {
        let count = || {
            let subc_protocol::session::ModuleControlResponse::HealthCheck {
                metrics: Some(metrics),
                ..
            } = crate::with_process_gauges(crate::HealthState::new().report())
            else {
                panic!("health reports metrics");
            };
            metrics["browserTeardownUnseenJobProcesses"]
                .as_u64()
                .expect("health reports a cumulative count")
        };
        let mut tracker = MemberTracker::at_entry(1, 1);
        tracker.observe([1], |_| Ok(()));
        tracker.record_total(3);
        let members = tracker.snapshot();
        members
            .prove_exit_after_zero(Instant::now() + Duration::from_secs(5), |_, _| Ok(true))
            .unwrap();
        let before = count();
        JobDrain::default().record_accounting(tracker.completion_after_wait(0, &members).unwrap());
        // Other tests may also complete drains in this process.
        assert!(count() >= before + 2);
    }

    #[test]
    fn windows_job_teardown_polls_when_the_packet_is_missing_or_foreign() {
        for foreign in [false, true] {
            let reads = Cell::new(0);
            let wakes = Cell::new(0);
            let result = wait_for_zero(
                Instant::now() + Duration::from_secs(1),
                || {
                    reads.set(reads.get() + 1);
                    Some(u32::from(reads.get() < 2))
                },
                |timeout| {
                    wakes.set(wakes.get() + 1);
                    if !foreign {
                        std::thread::sleep(timeout);
                    }
                    false
                },
            );
            assert!(result.is_ok());
            assert_eq!((reads.get(), wakes.get()), (2, 1));
        }
    }

    #[test]
    fn windows_job_teardown_refuses_even_a_matching_packet_without_zero_accounting() {
        let result = wait_for_zero(
            Instant::now() + Duration::from_millis(30),
            || None,
            |_| true,
        );
        assert_eq!(result, Err(PlatformLaunchError::WindowsDrainUnproven));
    }
}
