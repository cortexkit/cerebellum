//! What the inbound call being served right now is, for code deep inside it.
//!
//! The frame loop runs each request under two task-local values: the in-flight
//! guard that counts it as busy, and the validated key of the tool call. Code
//! that raises a consent card reads them here, so a card can pause the busy
//! accounting while a person decides and can name the call that raised it.
//!
//! Tokio task-local values are not inherited by spawned tasks: a task spawned
//! from a call sees neither, and has to be handed what it needs before it is
//! spawned.

use std::cell::RefCell;
use std::sync::Arc;
use subc_protocol::scope::{ScopeKind, ScopeStamp};

use crate::identity::AcceptedBindFacts;

tokio::task_local! {
    /// The in-flight guard of the inbound call this task serves. Absent on
    /// tasks that serve no inbound call, such as a pending reply written
    /// after its call returned.
    pub static ROUTE_GUARD: Arc<crate::dispatch::InFlightGuard>;
    /// The validated key identifying the tool call that initiated this request.
    pub static CALL_KEY: String;
    /// The accepted call mode, installed by the module serving the call.
    pub static CALL_MODE: subc_protocol::call_mode::CallMode;
    /// Admission lookups spend the same action budget as dispatch, rather than
    /// acquiring a fresh timeout near the end of a call.
    pub static CALL_DEADLINE: tokio::time::Instant;
    /// Details of the program step, when the inbound call is part of one.
    pub static CALL_DETAIL: RefCell<Option<serde_json::Value>>;
    /// Reads whether the current program can suspend for its pending card.
    pub static PROGRAM_ENDS_ON_CARD: fn() -> bool;
    /// Scoped by the dispatcher when it continues a held browser call.
    pub static RESUMING_BROWSER_CALL: ();
}

/// The key of the tool call this task serves, when it serves one.
pub fn current_call_key() -> Option<String> {
    CALL_KEY.try_with(Clone::clone).ok()
}

pub fn program() -> bool {
    CALL_MODE
        .try_with(|mode| *mode == subc_protocol::call_mode::CallMode::Codemode)
        .unwrap_or(false)
}

pub fn program_active() -> bool {
    CALL_DETAIL
        .try_with(|detail| detail.borrow().is_some())
        .unwrap_or(false)
}

pub fn program_ends_on_card() -> bool {
    PROGRAM_ENDS_ON_CARD
        .try_with(|ends| ends())
        .unwrap_or(false)
}

pub fn resuming_browser_call() -> bool {
    RESUMING_BROWSER_CALL.try_with(|_| true).unwrap_or(false)
}

pub fn legacy_run(facts: &AcceptedBindFacts) -> bool {
    facts.codemode_head.is_none()
        && (facts.call_mode == subc_protocol::call_mode::CallMode::Codemode
            || facts
                .scope
                .as_ref()
                .is_some_and(|stamp| stamp.attributes.run_id.is_some()))
}

/// Keep direct head calls and linked runs behind the same admission checks.
pub fn admitted_head_scope(facts: &AcceptedBindFacts) -> Option<&ScopeStamp> {
    facts.scope.as_ref().filter(|stamp| {
        stamp.kind == ScopeKind::Head
            && stamp.owner_authorized
            && crate::principal::is_prefrontal(&stamp.owner)
            && stamp.attributes.run_id.is_none()
            && stamp.attributes.flow_id.is_none()
            && (crate::principal::admits_session_calls(&facts.principal)
                || facts.is_runner_head_route())
            && facts.agent_project_id_attested
            && facts.session_kind_attested
            && stamp.attributes.agent_id.as_deref()
                == Some(facts.identity.agent_project_id.as_str())
    })
}
