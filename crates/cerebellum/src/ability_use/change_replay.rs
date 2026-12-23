//! What a resend of a finished Calendar, Reminders or Contacts change gets.
//!
//! The change never runs again while its call record is kept, whatever input the
//! resend carries. Its reply can hold data read under the Fonso's permission, so
//! it is repeated only while the change's grant and opt-in are still the same.
//! Otherwise the resend is answered as if the reply were no longer kept. It must
//! not be answered with a refusal: a refusal of a change means that nothing was
//! changed.
//!
//! Two limits come from the call records:
//!
//! - A record read back after a restart doesn't name its tool. So a key that
//!   another call in the same scope used, such as a read, also answers
//!   `call_result_not_retained` with outcome "unrecorded". No change ran then.
//! - A settled record can be dropped once it is 48 hours old, or earlier when
//!   more than 20,000 are held. After that the key is new: the call goes through
//!   every check again and can run, with a card or a live standing rule.

use cerebellum_ability::changes::{self, target::GrantGeneration, DecodeError};
use serde_json::Value;

use super::{covering_row, KeptGrant, Replay, Stamp};
use crate::{journal::call_records, journal::call_records::CallState, Planes, TerminalArbiter};

impl KeptGrant {
    /// The grant and opt-in a change runs under. Bind it to the call record
    /// before the change is handed over: a stop can choose the reply while the
    /// change is still running. A refusal is repeated even if this is bound.
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "The host flow for a change will bind it")
    )]
    pub(crate) fn for_change(ability: String, stamp: Stamp, generation: GrantGeneration) -> Self {
        Self {
            ability,
            stamp,
            command: true,
            progress: super::Progress::default(),
            change: Some(generation.0),
        }
    }
}

/// Whether the call was a change. The reply is read too, so that a change whose
/// grant was never bound is withheld rather than treated as a read.
pub(super) fn is_change(kept: Option<&KeptGrant>, body: Option<&Value>) -> bool {
    kept.is_some_and(|kept| kept.change.is_some())
        || body.is_some_and(|body| {
            let member = |name: &str| body.get(name).and_then(Value::as_str);
            member("ability")
                .zip(member("action"))
                .is_some_and(|(ability, action)| {
                    // An empty input is never valid, but an unknown pair of
                    // names is reported before the input is looked at.
                    !matches!(
                        changes::decode(ability, action, b""),
                        Err(DecodeError::UnknownPair)
                    )
                })
        })
}

pub(super) fn check(
    planes: &Planes,
    agent: &str,
    body: Option<&Value>,
    state: CallState,
    kept: Option<&KeptGrant>,
) -> Replay {
    let uncertain = match body {
        Some(body) => {
            let member = |name: &str| body.get(name).and_then(Value::as_str);
            let outcome = member("outcome");
            let uncertain = call_records::indeterminate(outcome, member("effect_status"));
            if outcome.is_some() && !uncertain {
                // A refusal holds only a code and fixed text.
                return Replay::Kept;
            }
            uncertain
        }
        // An error frame. The record says whether the change may have run.
        None if state == CallState::Refused => return Replay::Kept,
        None => true,
    };
    if kept.is_some_and(|kept| still_holds(planes, agent, kept)) {
        Replay::Kept
    } else if uncertain {
        Replay::OutcomeUnknown
    } else {
        Replay::NotRetained
    }
}

/// Anything that can't be read counts as no longer holding.
fn still_holds(planes: &Planes, agent: &str, kept: &KeptGrant) -> bool {
    let (Some(generation), Some(store)) = (kept.change, &planes.management.ability_changes) else {
        return false;
    };
    // Loading can finish an interrupted save, which a stopped call must not do.
    let terminal = TerminalArbiter::current();
    let live = || {
        !terminal
            .as_ref()
            .is_some_and(|terminal| terminal.gate.stopped())
    };
    // The change store is always locked before the grant store.
    let Ok(changes) = store.load(live) else {
        return false;
    };
    let Ok(Some(row)) = covering_row(planes, agent, &kept.ability, Some(kept.stamp)) else {
        return false;
    };
    changes
        .live_opt_in(&row)
        .is_ok_and(|live| live == Some(GrantGeneration(generation)))
}
