//! What a call that opened a tab says about it when the call itself fails.
//!
//! No path here closes a tab, so one that has been opened stays open whatever
//! ends the call. Without its handle an agent would open the page once more.

use super::*;

/// How far `open_tab` has come.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum Stage {
    #[default]
    None,
    /// The extension was asked and hasn't answered.
    MayBeOpen,
    /// The tab is open, but this route can't use it.
    LeftOpen,
    Claimed(String),
}

/// Shared with the terminal arbiter, which words the reply of a stopped call.
#[derive(Default)]
pub(crate) struct OpenedTab(Mutex<Stage>);

impl OpenedTab {
    fn stage(&self) -> std::sync::MutexGuard<'_, Stage> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Say in a failed call's reply which tab it has left open.
    pub(crate) fn name_in(&self, reply: &mut Value) {
        if reply["outcome"] == "ok" {
            return;
        }
        let mut sentence = match &*self.stage() {
            Stage::None => return,
            Stage::MayBeOpen => "This call may already have opened a tab. Call status before you open another one. If no new tab is listed, one may still be open in Chrome. Tell the person, so that they can close it.".to_owned(),
            Stage::LeftOpen => "The tab that this call opened is still open in Chrome, but you can't use it. Tell the person, so that they can close it.".to_owned(),
            Stage::Claimed(tab) => {
                reply["tab"] = json!(tab);
                format!("Tab {tab}, which this call opened, is still open and yours. Use navigate in it instead of opening another one.")
            }
        };
        if left_the_group(reply) {
            return;
        }
        let said = match reply["remedy"].as_str() {
            Some(remedy) => Some(remedy.to_owned()),
            None => reply.as_object().and_then(refusal_text::text),
        };
        if let Some(said) = said {
            sentence = format!("{said} {sentence}");
        }
        reply["remedy"] = json!(sentence);
    }
}

/// The person closed the tab or took it, which the reply says itself.
fn left_the_group(reply: &Value) -> bool {
    matches!(
        reply["reason"].as_str(),
        Some("tab_not_in_agent_group" | "unknown_tab")
    ) || matches!(
        reply["detail"]["cancel_cause"].as_str(),
        Some("tab_closed" | "tab_left_group")
    )
}

/// Note how far this call's `open_tab` has come. Any other call ignores it.
pub(super) fn set(stage: Stage) {
    let _ = EXECUTION.try_with(|execution| {
        if let Some(opened) = &execution.opened_tab {
            *opened.stage() = stage;
        }
    });
}

/// The extension didn't open a usable tab. A refusal is certain about that; it
/// says itself if a tab stayed open. A lost or cancelled answer isn't.
pub(super) fn not_opened(reply: Value) -> Value {
    if reply["outcome"] == "refused" {
        let _ = EXECUTION.try_with(|execution| {
            if let Some(opened) = &execution.opened_tab {
                let mut stage = opened.stage();
                if *stage == Stage::MayBeOpen {
                    *stage = Stage::None;
                }
            }
        });
    }
    reply
}

/// Finish a call's own reply. Claims end with the route or the connection, and
/// the handle then names nothing any more.
pub(super) fn finish(target: &UserBrowser, execution: &UserExecution, reply: &mut Value) {
    let Some(opened) = &execution.opened_tab else {
        return;
    };
    {
        let mut stage = opened.stage();
        if matches!(&*stage, Stage::Claimed(tab) if target.state().claim_owner(tab) != Some(execution.route))
        {
            *stage = Stage::LeftOpen;
        }
    }
    opened.name_in(reply);
}
