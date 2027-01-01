//! Delivery records the captured child identity before considering its parent.

use super::*;
use cerebellum_core::scope_key::ScopeKey;
use subc_protocol::scope::{ParentState, ScopeKind, ScopeStamp};

pub type VisitRoutes<'a> =
    dyn for<'route> FnMut(&mut dyn Iterator<Item = &'route AcceptedBindFacts>) + 'a;

pub trait LiveSessions: Sync {
    /// Visit the routes while both the named epoch and the route set stay current.
    /// If that epoch has already ended, don't call the visitor.
    fn while_current(&self, key: &ScopeKey, visit: &mut VisitRoutes<'_>);
}

pub(super) fn retention(stamp: &ScopeStamp) -> Retention {
    if stamp.attributes.run_id.is_some()
        || stamp.attributes.flow_id.is_some()
        || stamp.kind == ScopeKind::Ephemeral
    {
        Retention::Run
    } else {
        Retention::Head
    }
}

fn candidate(stamp: &ScopeStamp, child: &SessionKey) -> Option<(SessionKey, ScopeKey)> {
    let parent = stamp.parent.as_ref()?;
    if stamp.kind == ScopeKind::Head
        || stamp.attributes.flow_id.is_some()
        || stamp.parent_state != Some(ParentState::Linked)
        || parent.scope_ref == child.scope_ref
    {
        return None;
    }
    let key = SessionKey::new(&parent.owner, &parent.scope_ref, parent.scope_epoch)?;
    (key.owner == child.owner).then(|| {
        (
            key,
            ScopeKey {
                owner: parent.owner.clone(),
                scope_ref: parent.scope_ref.clone(),
                scope_epoch: parent.scope_epoch,
            },
        )
    })
}

enum Evidence<'a> {
    Valid(&'a str),
    UnprovenHead,
    NonHead,
}

fn evidence<'a>(
    facts: &'a AcceptedBindFacts,
    parent: &SessionKey,
    now: u64,
) -> Option<Evidence<'a>> {
    let stamp = facts.scope.as_ref().filter(|s| parent.matches(s))?;
    if stamp.kind != ScopeKind::Head
        || stamp.attributes.run_id.is_some()
        || stamp.attributes.flow_id.is_some()
        || stamp.parent.is_some()
        || stamp.parent_state.is_some()
        || stamp.expires_at_ms.is_some_and(|at| at <= now)
    {
        return Some(Evidence::NonHead);
    }
    Some(
        match cerebellum_core::call_context::admitted_head_scope(facts)
            .and_then(|s| s.attributes.agent_id.as_deref().filter(|id| !id.is_empty()))
        {
            Some(agent) => Evidence::Valid(agent),
            None => Evidence::UnprovenHead,
        },
    )
}

enum Decision {
    Skip,
    Copy,
    Veto,
}

fn decide<'a>(
    live: impl Iterator<Item = Evidence<'a>>,
    retained: Option<Evidence<'a>>,
    child: Option<&str>,
) -> Decision {
    let mut live = live.peekable();
    let has_live = live.peek().is_some();
    let mut agent = None;
    let mut disputed = false;
    let mut all_non_heads = true;
    for item in live.chain(retained) {
        match item {
            Evidence::Valid(id) => {
                all_non_heads = false;
                disputed |= agent.is_some_and(|other| other != id);
                agent = Some(id);
            }
            Evidence::UnprovenHead => {
                all_non_heads = false;
                disputed = true;
            }
            Evidence::NonHead => disputed = true,
        }
    }
    if has_live && all_non_heads {
        return Decision::Skip;
    }
    match (agent, child, disputed) {
        (Some(parent), Some(child), false) if parent == child => Decision::Copy,
        (Some(_), Some(_), false) => Decision::Skip,
        _ => Decision::Veto,
    }
}

pub(super) fn record(
    store: &PrivateContent,
    sessions: &dyn LiveSessions,
    facts: &AcceptedBindFacts,
    sources: &[Source],
    now: u64,
) -> Option<u64> {
    let stamp = facts.scope.as_ref();
    let agent = stamp
        .and_then(|s| s.attributes.agent_id.as_deref())
        .filter(|id| !id.is_empty());
    let Some((stamp, child)) = stamp.and_then(|s| Some((s, SessionKey::from_stamp(s)?))) else {
        return store.record_legacy(
            &facts.identity.conversation_key,
            Retention::Head,
            sources,
            now,
            agent,
        );
    };
    let pending = store.record_exact(&child, retention(stamp), sources, now, agent);
    let Some((parent, fence_key)) = candidate(stamp, &child) else {
        return pending;
    };
    #[cfg(any(test, agent_data_fixtures))]
    {
        let hook = store.before_parent_fence.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    // Keep the live routes stable through the mutation. The retained head is
    // from the original bind, so a route closing cannot erase that evidence.
    let mut parent_pending = None;
    sessions.while_current(&fence_key, &mut |routes| {
        let decision_now = store.delivery_now();
        let live = routes.filter_map(|f| evidence(f, &parent, decision_now));
        let retained = facts
            .codemode_head
            .as_deref()
            .and_then(|f| evidence(f, &parent, decision_now));
        let marks = match decide(live, retained, agent) {
            Decision::Skip => return,
            Decision::Copy => sources,
            Decision::Veto => &[Source::Unattributed],
        };
        parent_pending = store.record_exact(&parent, Retention::Head, marks, now, agent);
    });
    parent_pending.or(pending)
}
