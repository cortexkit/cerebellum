use super::source::{OpenAppError, WindowsLaunchGate, WindowsResumeFailure};
use std::io;

pub(crate) const EXIT_WAIT_MS: u32 = 1_000;

pub(crate) trait SuspendedChild {
    type Process;

    fn resume(&mut self) -> Result<Self::Process, WindowsResumeFailure>;
    fn terminate(&self) -> io::Result<()>;
    fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool>;
}

pub(crate) fn terminate_and_wait(child: &mut impl SuspendedChild, timeout_ms: u32) -> bool {
    // Terminate can fail if the child has already exited. Only the creation
    // handle's wait result proves exit, so always wait even on that error.
    let _ = child.terminate();
    matches!(child.wait_for_exit(timeout_ms), Ok(true))
}

/// Keep the owned child suspended until the image, the platform's other
/// checks and the call's final permission to resume all agree.
pub(crate) fn finish_suspended<T: SuspendedChild>(
    mut child: T,
    matches_image: bool,
    gate: &dyn WindowsLaunchGate,
    verify: impl FnOnce(&T) -> Result<(), OpenAppError>,
    retain_for_reap: impl FnOnce(T),
) -> Result<T::Process, OpenAppError> {
    let ready = if matches_image {
        verify(&child)
    } else {
        gate.refuse_image();
        Err(OpenAppError::IdentityMismatch)
    };
    let result = ready.and_then(|()| {
        let mut process = None;
        match gate.resume(&mut || child.resume().map(|resumed| process = Some(resumed))) {
            Some(Ok(())) => Ok(process.expect("successful resume transfers the process")),
            Some(Err(WindowsResumeFailure::NotResumed)) => Err(OpenAppError::ResumeFailed),
            Some(Err(WindowsResumeFailure::AlreadyRunnable)) => Err(OpenAppError::Failed),
            None => Err(OpenAppError::StoppedBeforeResume),
        }
    });
    if result.is_err() && !terminate_and_wait(&mut child, EXIT_WAIT_MS) {
        retain_for_reap(child);
        gate.unconfirmed_exit();
    }
    result
}

pub(crate) fn verify_child<E>(
    in_job: Result<bool, E>,
    token_allowed: impl FnOnce() -> bool,
    expired: impl FnOnce() -> bool,
) -> Result<(), OpenAppError> {
    if !matches!(in_job, Ok(true)) || !token_allowed() {
        return Err(OpenAppError::Failed);
    }
    if expired() {
        return Err(OpenAppError::TimedOut);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Gate {
        calls: RefCell<Vec<&'static str>>,
        stopped: Cell<bool>,
    }

    impl WindowsLaunchGate for Gate {
        fn refuse_image(&self) {
            self.calls.borrow_mut().push("refused image");
        }

        fn resume(
            &self,
            native: &mut dyn FnMut() -> Result<(), WindowsResumeFailure>,
        ) -> Option<Result<(), WindowsResumeFailure>> {
            self.calls.borrow_mut().push("asked to resume");
            (!self.stopped.get()).then(native)
        }

        fn unconfirmed_exit(&self) {
            self.calls.borrow_mut().push("unconfirmed exit");
        }
    }

    #[test]
    fn suspended_launch_stop_during_checks_discards_without_resuming() {
        let gate = Gate::default();
        let result = finish_suspended(
            FakeChild::new(&gate),
            true,
            &gate,
            |_| {
                gate.stopped.set(true);
                Ok(())
            },
            |_| panic!("the wait confirmed exit"),
        );
        assert_eq!(result, Err(OpenAppError::StoppedBeforeResume));
        assert_eq!(
            *gate.calls.borrow(),
            ["asked to resume", "terminate", "wait"]
        );
    }

    #[test]
    fn suspended_launch_negative_image_reports_refusal_and_discards_without_resume() {
        let gate = Gate::default();
        gate.stopped.set(true);
        let result = finish_suspended(
            FakeChild::new(&gate),
            false,
            &gate,
            |_| panic!("a negative image cannot reach the other checks"),
            |_| panic!("the wait confirmed exit"),
        );
        assert_eq!(result, Err(OpenAppError::IdentityMismatch));
        assert_eq!(*gate.calls.borrow(), ["refused image", "terminate", "wait"]);
    }

    #[derive(Debug, Clone, Copy)]
    enum Refusal {
        JobQuery,
        OutsideJob,
        Token,
        Expiry,
        Image,
        ResumeFailed,
    }

    #[derive(Debug, Clone, Copy)]
    enum Wait {
        Signaled,
        TimedOut,
        Failed,
    }

    struct FakeChild<'a> {
        gate: &'a Gate,
        creation_handle: Box<[u8]>,
        wait: Wait,
        resume_fails: bool,
    }

    impl<'a> FakeChild<'a> {
        fn new(gate: &'a Gate) -> Self {
            Self {
                gate,
                creation_handle: Box::new([42]),
                wait: Wait::Signaled,
                resume_fails: false,
            }
        }
    }

    impl SuspendedChild for FakeChild<'_> {
        type Process = ();

        fn resume(&mut self) -> Result<(), WindowsResumeFailure> {
            if self.resume_fails {
                self.gate.calls.borrow_mut().push("resume failed");
                Err(WindowsResumeFailure::NotResumed)
            } else {
                panic!("a rejected child must not resume")
            }
        }

        fn terminate(&self) -> io::Result<()> {
            self.gate.calls.borrow_mut().push("terminate");
            Err(io::ErrorKind::PermissionDenied.into())
        }

        fn wait_for_exit(&mut self, timeout_ms: u32) -> io::Result<bool> {
            assert_eq!(timeout_ms, EXIT_WAIT_MS);
            self.gate.calls.borrow_mut().push("wait");
            match self.wait {
                Wait::Signaled => Ok(true),
                Wait::TimedOut => Ok(false),
                Wait::Failed => Err(io::ErrorKind::InvalidInput.into()),
            }
        }
    }

    fn assert_rejection(refusal: Refusal, wait: Wait) {
        let gate = Gate::default();
        let retained = RefCell::new(None);
        let expected = match refusal {
            Refusal::Expiry => OpenAppError::TimedOut,
            Refusal::Image => OpenAppError::IdentityMismatch,
            Refusal::ResumeFailed => OpenAppError::ResumeFailed,
            _ => OpenAppError::Failed,
        };
        let child = FakeChild {
            wait,
            resume_fails: matches!(refusal, Refusal::ResumeFailed),
            ..FakeChild::new(&gate)
        };
        let creation_handle = child.creation_handle.as_ptr();
        let result = finish_suspended(
            child,
            !matches!(refusal, Refusal::Image),
            &gate,
            |_| {
                assert!(!matches!(refusal, Refusal::Image));
                verify_child(
                    match refusal {
                        Refusal::JobQuery => Err(io::ErrorKind::PermissionDenied),
                        Refusal::OutsideJob => Ok(false),
                        _ => Ok(true),
                    },
                    || !matches!(refusal, Refusal::Token),
                    || matches!(refusal, Refusal::Expiry),
                )
            },
            |child| assert!(retained.borrow_mut().replace(child).is_none()),
        );
        assert_eq!(result, Err(expected));
        let mut calls = match refusal {
            Refusal::Image => vec!["refused image"],
            Refusal::ResumeFailed => vec!["asked to resume", "resume failed"],
            _ => Vec::new(),
        };
        calls.extend(["terminate", "wait"]);
        if !matches!(wait, Wait::Signaled) {
            calls.push("unconfirmed exit");
        }
        assert_eq!(*gate.calls.borrow(), calls, "{refusal:?}, {wait:?}");
        assert_eq!(
            retained
                .borrow()
                .as_ref()
                .map(|child| child.creation_handle.as_ptr()),
            (!matches!(wait, Wait::Signaled)).then_some(creation_handle),
            "{refusal:?}, {wait:?}"
        );
    }

    #[test]
    fn suspended_launch_discards_when_job_query_fails() {
        assert_rejection(Refusal::JobQuery, Wait::Signaled);
    }

    #[test]
    fn suspended_launch_discards_when_child_is_outside_job() {
        assert_rejection(Refusal::OutsideJob, Wait::Signaled);
    }

    #[test]
    fn suspended_launch_discards_when_token_is_refused() {
        assert_rejection(Refusal::Token, Wait::Signaled);
    }

    #[test]
    fn suspended_launch_discards_when_deadline_expires() {
        assert_rejection(Refusal::Expiry, Wait::Signaled);
    }

    #[test]
    fn suspended_launch_retains_an_image_refusal_with_an_unconfirmed_exit() {
        assert_rejection(Refusal::Image, Wait::TimedOut);
        assert_rejection(Refusal::Image, Wait::Failed);
    }

    #[test]
    fn suspended_launch_discards_when_native_resume_fails() {
        assert_rejection(Refusal::ResumeFailed, Wait::Signaled);
    }
}
