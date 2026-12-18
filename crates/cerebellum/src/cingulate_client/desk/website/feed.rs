use super::{owner_matches, select, Identity};
use crate::cingulate_client::desk::{
    agent_website_kind, CardState, ConsentDesk, LiveCall, RaisedCard, Record,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, PartialEq, Eq)]
enum Website {
    Chrome(Identity),
    Agent,
}

#[derive(Clone)]
struct Matched {
    index: usize,
    website: Website,
    choice: String,
    answered_at: u64,
}

struct OrderedAnswers {
    current: (String, Matched),
    earlier: HashMap<String, Matched>,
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
    static PREDECESSORS: std::cell::RefCell<Option<OrderedAnswers>> = const { std::cell::RefCell::new(None) };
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
        let Some(card) = desk.raised(&record.elicitation_id).filter(|card| {
            card.kind == super::CardKind::UserBrowserSite || agent_website_kind(card.kind)
        }) else {
            return false;
        };
        if super::super::may_apply_from(&card, live) {
            if let Some((website, choice, answered_at)) = matched(record, &card) {
                self.matches.insert(
                    record.elicitation_id.clone(),
                    Matched {
                        index: self.seen.len(),
                        website,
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
                    && other.website == current.website
            })
            .map(|(id, other)| (id.clone(), other.clone()))
            .collect();
        struct Restore(Option<OrderedAnswers>);
        impl Drop for Restore {
            fn drop(&mut self) {
                PREDECESSORS.replace(self.0.take());
            }
        }
        let _restore = Restore(PREDECESSORS.replace(Some(OrderedAnswers {
            current: (id.into(), current.clone()),
            earlier,
        })));
        apply()
    }
}

fn matched(record: &Record, card: &RaisedCard) -> Option<(Website, String, u64)> {
    if record.state != CardState::Answered || card.elicitation_id != record.elicitation_id {
        return None;
    }
    let choice = record.answered_choice_id.as_deref()?;
    let time = record.raw.get("answered_at_ms")?.as_u64()?;
    if card.lifecycle.answered
        && (card.lifecycle.answer_choice.as_deref() != Some(choice)
            || card
                .lifecycle
                .settled_at_ms
                .is_some_and(|previous| previous != time))
    {
        return None;
    }
    let website = if agent_website_kind(card.kind) {
        if !card.grant_ids.iter().any(|id| id == choice) {
            return None;
        }
        Website::Agent
    } else {
        let intent = card.lifecycle.user_browser_grant.as_ref()?;
        let selection = select(&card.subject, &card.grant_ids, intent, choice)?;
        if !owner_matches(card, intent, selection.frozen) {
            return None;
        }
        Website::Chrome(selection.identity)
    };
    Some((website, choice.to_owned(), time))
}

pub(super) fn precedes(id: &str, identity: &Identity, receipt: Option<(&str, u64)>) -> Option<u64> {
    PREDECESSORS.with_borrow(|earlier| {
        let matched = earlier.as_ref()?.earlier.get(id)?;
        (matches!(&matched.website, Website::Chrome(site) if site == identity)
            && receipt
                .is_none_or(|(choice, at)| choice == matched.choice && at == matched.answered_at))
        .then_some(matched.answered_at)
    })
}

/// Agent-profile callers must also match both records to the exact selected
/// identity in their memory-only ordering state; the feed doesn't identify
/// selected sites.
pub(crate) fn agent_answer_precedes(current: (&str, &str, u64), prior: (&str, &str, u64)) -> bool {
    let same = |matched: &Matched, choice: &str, at| {
        matched.website == Website::Agent && matched.choice == choice && matched.answered_at == at
    };
    PREDECESSORS.with_borrow(|proof| {
        proof.as_ref().is_some_and(|proof| {
            proof.current.0 == current.0
                && same(&proof.current.1, current.1, current.2)
                && proof
                    .earlier
                    .get(prior.0)
                    .is_some_and(|matched| same(matched, prior.1, prior.2))
        })
    })
}
