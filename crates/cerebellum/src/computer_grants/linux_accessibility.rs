//! The setting a person's Linux app consent can change along with a grant.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cerebellum_linux::session;
use serde_json::{json, Value};

use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::{Ending, RaisedCard};

const LABEL: &str = "Accessibility";
const SENTENCE: &str =
    "This also switches on your desktop's accessibility support, so that Fonsos can see your apps.";

static SWITCHED_ON: AtomicBool = AtomicBool::new(false);
static SWITCH_FAILED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Attempt {
    Enabled,
    AlreadyOn,
    Off,
    Unconfirmed,
}

pub(crate) fn switched_on() -> bool {
    SWITCHED_ON.load(Ordering::Acquire)
}

pub(crate) fn switch_failed() -> bool {
    SWITCH_FAILED.load(Ordering::Acquire)
}

pub(super) async fn disclose(body: Value) -> Value {
    #[cfg(test)]
    if let Ok(reading) = TEST_SWITCH.try_with(|switch| *switch.state.lock().unwrap()) {
        return with_disclosure(body, reading);
    }
    let read = async {
        let (desktop, _) = session::resolve_with_logind(false).await.ok()?;
        session::read_accessibility_switch(&desktop.environment).await
    };
    let state = tokio::time::timeout(Duration::from_millis(500), read)
        .await
        .ok()
        .flatten();
    with_disclosure(body, state)
}

fn with_disclosure(mut body: Value, state: Option<bool>) -> Value {
    if state == Some(false) {
        body["params"]["facts"]
            .as_array_mut()
            .expect("an app or takeover card has facts")
            .push(json!(crate::consent_card::Fact::new(LABEL, SENTENCE)));
    }
    body
}

/// Record what was actually sent, not what a subsequent read would put on a
/// new card. Older approval apps already render this same facts array.
pub(crate) fn disclosed(kind: CardKind, params: &Value) -> bool {
    app_card(kind)
        && params["facts"].as_array().is_some_and(|facts| {
            facts
                .iter()
                .any(|fact| fact["label"] == LABEL && fact["value"] == SENTENCE)
        })
}

fn app_card(kind: CardKind) -> bool {
    matches!(kind, CardKind::AppControl | CardKind::Takeover)
}

pub(crate) fn pending_offer(card: &RaisedCard) -> bool {
    app_card(card.kind)
        && card.lifecycle.enables_linux_accessibility
        && !card.lifecycle.ended
        && !card.applied
}

pub(crate) fn approves_switch(card: &RaisedCard, ending: &Ending) -> bool {
    pending_offer(card)
        && !card.lifecycle.answer_lost
        && matches!(ending, Ending::Granted { choice_id } if card.grant_ids.contains(choice_id))
}

/// Called only by the path that marked the answer applied. Session discovery,
/// the write, and its readback share one deadline, independent of the grant.
pub(crate) async fn apply() -> Attempt {
    #[cfg(test)]
    if let Ok(result) = TEST_SWITCH.try_with(|switch| {
        use std::sync::atomic::Ordering::Relaxed;
        let mut state = switch.state.lock().unwrap();
        match *state {
            Some(false) => {
                switch.writes.fetch_add(1, Relaxed);
                if switch.accepts_write {
                    *state = Some(true);
                    Attempt::Enabled
                } else {
                    Attempt::Off
                }
            }
            Some(true) => Attempt::AlreadyOn,
            None => Attempt::Unconfirmed,
        }
    }) {
        return result;
    }
    let enable = async {
        let (desktop, _) = session::resolve_with_logind(false).await.ok()?;
        session::enable_accessibility_switch(&desktop.environment).await
    };
    let reading = tokio::time::timeout(Duration::from_secs(2), enable)
        .await
        .ok()
        .flatten();
    match reading {
        Some((false, true)) => {
            SWITCHED_ON.store(true, Ordering::Release);
            SWITCH_FAILED.store(false, Ordering::Release);
            Attempt::Enabled
        }
        Some((_, true)) => {
            SWITCH_FAILED.store(false, Ordering::Release);
            Attempt::AlreadyOn
        }
        Some((_, false)) => {
            SWITCH_FAILED.store(true, Ordering::Release);
            Attempt::Off
        }
        None => {
            SWITCH_FAILED.store(true, Ordering::Release);
            Attempt::Unconfirmed
        }
    }
}

#[cfg(test)]
pub(super) struct TestSwitch {
    pub(super) state: std::sync::Mutex<Option<bool>>,
    pub(super) writes: std::sync::atomic::AtomicUsize,
    pub(super) accepts_write: bool,
}

#[cfg(test)]
tokio::task_local! {
    pub(super) static TEST_SWITCH: std::sync::Arc<TestSwitch>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cingulate_client::card::GrantCardRequest;
    use crate::computer_grants::{question_body, GrantNeed, ALLOW_ONCE, COMPUTER_30M, DENY};

    #[test]
    fn older_approval_apps_receive_the_same_accessibility_fact() {
        let body = question_body(
            &GrantNeed::Takeover,
            &[ALLOW_ONCE, COMPUTER_30M, DENY],
            false,
            None,
        );
        let warned = with_disclosure(body, Some(false));
        let wire = GrantCardRequest::takeover(&warned, Duration::from_secs(30), None, None)
            .unwrap()
            .into_details()
            .for_features(Default::default());
        assert_eq!(wire.grant_ids, [ALLOW_ONCE]);
        assert_eq!(
            wire.params["facts"][2],
            json!({
                "label": "Accessibility",
                "value": "This also switches on your desktop's accessibility support, so that Fonsos can see your apps."
            })
        );
        assert!(disclosed(wire.kind, &wire.params));
    }
}
