use super::{owner_matches, select, Identity};
use crate::cingulate_client::desk::{CardState, ConsentDesk, LiveCall, RaisedCard, Record};
use std::collections::{HashMap, HashSet};

struct Matched {
    index: usize,
    identity: Identity,
    choice: String,
    answered_at: u64,
}

#[derive(Default)]
pub(in crate::cingulate_client::desk) struct WebsiteWalk {
    matches: HashMap<String, Matched>,
    seen: HashSet<String>,
    duplicates: HashSet<String>,
    complete: bool,
}

thread_local! {
    // Effects call into the desk synchronously; the proof cannot escape this
    // applying call, even if a different session drains on the same thread.
    static PREDECESSORS: std::cell::RefCell<Option<HashMap<String, Matched>>> = const { std::cell::RefCell::new(None) };
}

impl WebsiteWalk {
    pub(in crate::cingulate_client::desk) fn new() -> Self {
        Self {
            complete: true,
            ..Self::default()
        }
    }

    pub(in crate::cingulate_client::desk) fn discontinuity(&mut self) {
        self.complete = false;
    }

    pub(in crate::cingulate_client::desk) fn observe(
        &mut self,
        record: &Record,
        desk: &ConsentDesk,
        live: &LiveCall,
    ) -> bool {
        if !self.seen.insert(record.elicitation_id.clone()) {
            self.duplicates.insert(record.elicitation_id.clone());
            self.complete = false;
        }
        let Some(card) = desk
            .raised(&record.elicitation_id)
            .filter(|card| card.kind == super::CardKind::UserBrowserSite)
        else {
            return false;
        };
        if super::super::may_apply_from(&card, live) {
            if let Some((identity, choice, answered_at)) = matched(record, &card) {
                self.matches.insert(
                    record.elicitation_id.clone(),
                    Matched {
                        index: self.seen.len(),
                        identity,
                        choice,
                        answered_at,
                    },
                );
            }
        }
        true
    }

    pub(in crate::cingulate_client::desk) fn duplicate(&self, id: &str) -> bool {
        self.duplicates.contains(id)
    }

    pub(in crate::cingulate_client::desk) fn applying<T>(
        &self,
        id: &str,
        apply: impl FnOnce() -> T,
    ) -> T {
        let Some(current) = self.matches.get(id).filter(|_| self.complete) else {
            return apply();
        };
        let earlier = self
            .matches
            .iter()
            .filter(|(_, other)| {
                other.index < current.index
                    && other.answered_at < current.answered_at
                    && other.identity == current.identity
            })
            .map(|(id, other)| {
                (
                    id.clone(),
                    Matched {
                        index: other.index,
                        identity: other.identity.clone(),
                        choice: other.choice.clone(),
                        answered_at: other.answered_at,
                    },
                )
            })
            .collect();
        struct Restore(Option<HashMap<String, Matched>>);
        impl Drop for Restore {
            fn drop(&mut self) {
                PREDECESSORS.replace(self.0.take());
            }
        }
        let _restore = Restore(PREDECESSORS.replace(Some(earlier)));
        apply()
    }
}

fn matched(record: &Record, card: &RaisedCard) -> Option<(Identity, String, u64)> {
    if record.state != CardState::Answered || card.elicitation_id != record.elicitation_id {
        return None;
    }
    let intent = card.lifecycle.user_browser_grant.as_ref()?;
    let choice = record.answered_choice_id.as_deref()?;
    let selection = select(&card.subject, &card.grant_ids, intent, choice)?;
    let time = record.raw.get("answered_at_ms")?.as_u64()?;
    if !owner_matches(card, intent, selection.frozen)
        || (card.lifecycle.answered
            && (card.lifecycle.answer_choice.as_deref() != Some(choice)
                || card
                    .lifecycle
                    .settled_at_ms
                    .is_some_and(|previous| previous != time)))
    {
        return None;
    }
    Some((selection.identity, choice.to_owned(), time))
}

pub(super) fn precedes(id: &str, identity: &Identity, receipt: Option<(&str, u64)>) -> Option<u64> {
    PREDECESSORS.with_borrow(|earlier| {
        let matched = earlier.as_ref()?.get(id)?;
        (&matched.identity == identity
            && receipt
                .is_none_or(|(choice, at)| choice == matched.choice && at == matched.answered_at))
        .then_some(matched.answered_at)
    })
}
