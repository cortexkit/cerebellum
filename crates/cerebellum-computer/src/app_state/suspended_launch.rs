use super::source::{OpenAppError, WindowsLaunchGate};

/// Keep the owned child suspended until the image, the platform's other
/// checks and the call's final permission to resume all agree.
pub(crate) fn finish_suspended<T, U>(
    child: T,
    matches_image: bool,
    gate: &dyn WindowsLaunchGate,
    verify: impl FnOnce(&T) -> Result<(), OpenAppError>,
    discard: impl FnOnce(T, OpenAppError),
    resume: impl FnOnce(T) -> Result<U, OpenAppError>,
) -> Result<U, OpenAppError> {
    if !matches_image {
        gate.refuse_image();
        discard(child, OpenAppError::IdentityMismatch);
        return Err(OpenAppError::IdentityMismatch);
    }
    verify(&child)?;
    if !gate.begin_resume() {
        discard(child, OpenAppError::StoppedBeforeResume);
        return Err(OpenAppError::StoppedBeforeResume);
    }
    resume(child)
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

        fn begin_resume(&self) -> bool {
            self.calls.borrow_mut().push("asked to resume");
            !self.stopped.get()
        }
    }

    #[test]
    fn suspended_launch_stop_during_checks_discards_without_resuming() {
        let gate = Gate::default();
        let result = finish_suspended(
            960,
            true,
            &gate,
            |_| {
                gate.stopped.set(true);
                Ok(())
            },
            |child, reason| {
                assert_eq!((child, reason), (960, OpenAppError::StoppedBeforeResume));
                gate.calls.borrow_mut().push("discarded");
            },
            |_| {
                gate.calls.borrow_mut().push("resumed");
                Ok(())
            },
        );
        assert_eq!(result, Err(OpenAppError::StoppedBeforeResume));
        assert_eq!(*gate.calls.borrow(), ["asked to resume", "discarded"]);
    }

    #[test]
    fn suspended_launch_negative_image_reports_refusal_and_discards_without_resume() {
        let gate = Gate::default();
        gate.stopped.set(true);
        let result = finish_suspended(
            960,
            false,
            &gate,
            |_| panic!("a negative image cannot reach the other checks"),
            |child, reason| {
                assert_eq!((child, reason), (960, OpenAppError::IdentityMismatch));
                gate.calls.borrow_mut().push("discarded");
            },
            |_| {
                gate.calls.borrow_mut().push("resumed");
                Ok(())
            },
        );
        assert_eq!(result, Err(OpenAppError::IdentityMismatch));
        assert_eq!(*gate.calls.borrow(), ["refused image", "discarded"]);
    }
}
