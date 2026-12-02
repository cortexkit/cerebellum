use super::{ElementActionError, ReadError, ReadResult, WindowsMutation};
use cerebellum_windows::{ScopedUia, UiaElementRef, UiaPatterns};
use std::{sync::Mutex, time::Instant};

fn admit_submission(end: Instant, permit: impl FnOnce() -> bool) -> ReadResult<()> {
    if Instant::now() >= end || !permit() || Instant::now() >= end {
        return Err(ReadError::Deadline);
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Submission(Mutex<SubmissionState>);

#[derive(Default, PartialEq, Eq)]
enum SubmissionState {
    #[default]
    Pending,
    Submitted,
    Closed,
}

impl Submission {
    pub fn prepare(end: Instant, permit: &WindowsMutation) -> ReadResult<()> {
        admit_submission(end, || {
            permit.prepare() && super::is_default_desktop() && !permit.stopped()
        })
    }

    pub fn claim(&self, end: Instant, permit: &WindowsMutation) -> ReadResult<()> {
        self.claim_with(|| Instant::now() < end && permit.claim())
    }

    fn claim_with(&self, claim: impl FnOnce() -> bool) -> ReadResult<()> {
        // The waiter can close preflight, but must not see an admitted local
        // submission unless the call's terminal gate admitted it too.
        let mut state = self.0.lock().unwrap();
        if *state != SubmissionState::Pending || !claim() {
            return Err(ReadError::Deadline);
        }
        *state = SubmissionState::Submitted;
        Ok(())
    }

    pub fn finish(&self, result: ReadResult<()>) -> Result<(), ElementActionError> {
        // Close a still-queued preflight when the receiver stops waiting. A
        // provider call already admitted at its submission boundary may run.
        let submitted = std::mem::replace(&mut *self.0.lock().unwrap(), SubmissionState::Closed)
            == SubmissionState::Submitted;
        result.map_err(|error| match error {
            _ if submitted => ElementActionError::Indeterminate,
            ReadError::Deadline => ElementActionError::PlatformRefused("dispatch_stopped"),
            error => error.into(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PressPattern {
    Invoke,
    Toggle,
    SelectionItem,
    ExpandCollapse,
}

impl PressPattern {
    pub fn first(patterns: UiaPatterns) -> Option<Self> {
        [
            (patterns.invoke, Self::Invoke),
            (patterns.toggle, Self::Toggle),
            (patterns.selection_item, Self::SelectionItem),
            (patterns.expand_collapse, Self::ExpandCollapse),
        ]
        .into_iter()
        .find_map(|(available, pattern)| available.then_some(pattern))
    }

    pub fn run(
        self,
        uia: &ScopedUia,
        window: u32,
        runtime_id: &[i32],
        before: impl FnOnce(&UiaElementRef) -> ReadResult<()>,
        submit: impl FnOnce() -> ReadResult<()>,
    ) -> ReadResult<()> {
        match self {
            Self::Invoke => uia.invoke_at(window, runtime_id, before, submit),
            Self::Toggle => uia.toggle_at(window, runtime_id, before, submit),
            Self::SelectionItem => uia.select_item_at(window, runtime_id, before, submit),
            Self::ExpandCollapse => uia.expand_collapse_at(
                window,
                runtime_id,
                |state| match state {
                    0 => Ok(true),  // Collapsed
                    1 => Ok(false), // Expanded
                    _ => Err(ReadError::Unsupported),
                },
                before,
                submit,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_mutation_boundary_refuses_first_uia_submission_after_stop() {
        let end = Instant::now() + std::time::Duration::from_secs(10);
        let mut provider_calls = 0;
        let result = admit_submission(end, || false).map(|()| provider_calls += 1);
        assert_eq!(provider_calls, 0, "stopped preflight reached the provider");
        assert!(result.is_err());
        assert!(admit_submission(end, || true).is_ok());
        assert!(admit_submission(Instant::now(), || true).is_err());
    }

    #[test]
    fn windows_uia_waiter_only_reports_uncertainty_after_a_submission_claim() {
        let closed = Submission::default();
        assert!(matches!(
            closed.finish(Err(ReadError::Deadline)),
            Err(ElementActionError::PlatformRefused("dispatch_stopped"))
        ));
        assert!(closed
            .claim_with(|| panic!("a closed waiter cannot claim the gate"))
            .is_err());

        let refused = Submission::default();
        assert!(refused.claim_with(|| false).is_err());
        assert!(matches!(
            refused.finish(Err(ReadError::Deadline)),
            Err(ElementActionError::PlatformRefused("dispatch_stopped"))
        ));

        let submitted = Submission::default();
        assert!(submitted.claim_with(|| true).is_ok());
        assert!(matches!(
            submitted.finish(Err(ReadError::Deadline)),
            Err(ElementActionError::Indeterminate)
        ));
    }

    #[test]
    fn fixed_pattern_precedence() {
        let mut facts = UiaPatterns {
            invoke: true,
            toggle: true,
            selection_item: true,
            expand_collapse: true,
            value_read_only: Some(false),
        };
        assert_eq!(PressPattern::first(facts), Some(PressPattern::Invoke));
        facts.invoke = false;
        assert_eq!(PressPattern::first(facts), Some(PressPattern::Toggle));
        facts.toggle = false;
        assert_eq!(
            PressPattern::first(facts),
            Some(PressPattern::SelectionItem)
        );
        facts.selection_item = false;
        assert_eq!(
            PressPattern::first(facts),
            Some(PressPattern::ExpandCollapse)
        );
        facts.expand_collapse = false;
        assert_eq!(PressPattern::first(facts), None);
    }
}
