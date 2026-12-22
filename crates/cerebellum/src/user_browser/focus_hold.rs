//! One debugger attachment, and so one focus change, for the plans of a click
//! or typing call.
//!
//! Chrome ends focus emulation when the debugger detaches, which the extension
//! does after every plan. A background page would then lose focus and get it
//! again with each plan, the last time just before the input. Many pages load
//! their data again whenever they get focus and replace what they show, so the
//! node checked before that is gone. The extension therefore keeps one
//! attachment until the call's last plan. Copies older than
//! `revision::FOCUS_HOLD_MIN_REVISION` can't.

use super::*;

/// Where this call's next plan stands in the hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum FocusHold {
    #[default]
    None,
    Begin,
    Keep,
    End,
}

impl FocusHold {
    pub(super) fn is_open(self) -> bool {
        self != Self::None
    }

    fn word(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Begin => Some("begin"),
            Self::Keep => Some("keep"),
            Self::End => Some("end"),
        }
    }
}

fn swap(change: impl FnOnce(FocusHold) -> FocusHold) -> FocusHold {
    EXECUTION
        .try_with(|execution| {
            let mut state = execution
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = state.focus_hold;
            state.focus_hold = change(before);
            before
        })
        .unwrap_or_default()
}

/// Whether the page still has the focus this call gave it, as far as known.
pub(super) fn held() -> bool {
    swap(|hold| hold) == FocusHold::Keep
}

/// Whether the next plan only gives the page focus, before any input.
pub(super) fn begins() -> bool {
    swap(|hold| hold) == FocusHold::Begin
}

/// The next plan gives the page focus and keeps it.
pub(super) fn begin() {
    swap(|_| FocusHold::Begin);
}

/// No plan of this call needs the focus after the next one.
pub(super) fn end_after_next_plan() {
    swap(|hold| match hold {
        FocusHold::Keep => FocusHold::End,
        other => other,
    });
}

/// Whether an extension must know about holds to run `command`.
pub(crate) fn needed(command: &Value) -> bool {
    command["action"] == "release_focus" || command.get("focus_hold").is_some()
}

/// Mark a plan with its place in the hold.
pub(super) fn mark(command: &mut Value) {
    let hold = swap(|hold| match hold {
        FocusHold::Begin | FocusHold::Keep => FocusHold::Keep,
        FocusHold::End | FocusHold::None => FocusHold::None,
    });
    if let Some(word) = hold.word() {
        command["focus_hold"] = json!(word);
    }
}

/// The extension ends the hold itself when it refuses or cancels a plan.
pub(super) fn forget() {
    swap(|_| FocusHold::None);
}

/// End a hold that no further plan of this call will use. A failure is not the
/// call's: the extension also ends an unused hold after two seconds.
pub(super) async fn release(context: &Context<'_>, tab: &str) {
    if !held() {
        return;
    }
    forget();
    let _ = invoke(
        context.bridge(),
        context.route,
        &context.cancel,
        "release_focus",
        json!({"tab":tab}),
        Some(context.connection),
    )
    .await;
}
