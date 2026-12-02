use super::{ElementActionError, ReadError, ReadResult, WindowsMutation};
use cerebellum_windows::{ScopedUia, UiaElementRef, UiaPatterns};
use std::{
    sync::atomic::{AtomicU8, Ordering},
    time::Instant,
};

fn admit_submission(end: Instant, permit: impl FnOnce() -> bool) -> ReadResult<()> {
    if Instant::now() >= end || !permit() || Instant::now() >= end {
        return Err(ReadError::Deadline);
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Submission(AtomicU8);

impl Submission {
    const PENDING: u8 = 0;
    const SUBMITTED: u8 = 1;
    const CLOSED: u8 = 2;

    pub fn begin(&self, end: Instant, permit: &WindowsMutation) -> ReadResult<()> {
        admit_submission(end, || {
            permit.begin() && super::is_default_desktop() && !permit.stopped()
        })?;
        self.0
            .compare_exchange(
                Self::PENDING,
                Self::SUBMITTED,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .map_err(|_| ReadError::Deadline)?;
        Ok(())
    }

    pub fn finish(&self, result: ReadResult<()>) -> Result<(), ElementActionError> {
        // Close a still-queued preflight when the receiver stops waiting. A
        // provider call already admitted at its submission boundary may run.
        let submitted = self.0.swap(Self::CLOSED, Ordering::SeqCst) == Self::SUBMITTED;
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
    ) -> ReadResult<()> {
        match self {
            Self::Invoke => uia.invoke_at(window, runtime_id, before),
            Self::Toggle => uia.toggle_at(window, runtime_id, before),
            Self::SelectionItem => uia.select_item_at(window, runtime_id, before),
            Self::ExpandCollapse => uia.expand_collapse_at(
                window,
                runtime_id,
                |state| match state {
                    0 => Ok(true),  // Collapsed
                    1 => Ok(false), // Expanded
                    _ => Err(ReadError::Unsupported),
                },
                before,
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
