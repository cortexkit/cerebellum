//! Raising cards with Cingulate and reading their answers, for one held call.
//!
//! The rules this file keeps:
//!
//! - A route is opened only through [`ConsentDesk::session`], and only while
//!   the [`LiveCall`] it is given is still held.
//! - A held call waits on its card in place for at most the park limit. If
//!   the card has not settled by then, the card is detached
//!   (`consent.detach`) at the moment the call stops holding it, so a later
//!   answer reaches the agent through Cingulate's notice to core and is read
//!   by cerebellum on the agent's next call, never twice.
//! - A program's call answered with a held reply is not over: the program is
//!   suspended on it and gets its result once the person answers. Its card is
//!   not detached, or the agent would be told about an answer its program
//!   already used. The call record's durable hold stands in for the detach
//!   (see [`DeskSession::hold_for_program`]). The card is detached only when
//!   every such call ended while it was still open.
//! - Every answer cerebellum acts on belongs to a card cerebellum raised on
//!   the same session, found in its registry by elicitation id. An answer in
//!   the feed for any other card is ignored.
//! - A settlement read from the answers feed is acknowledged only after it
//!   was applied and the registry saying so was stored, so a crash between
//!   the two re-reads it and applies it again, idempotently, rather than
//!   losing it.

use std::collections::BTreeSet;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::answer_time::applying_recorded;
use super::card::{CardDetails, CardKind, CardRequest, GrantCardRequest};
use super::live_call::{LiveCall, NotLive, SessionKey};
use super::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};
use super::wire::{self, CardState, Execution, ExecutionReason, Record, RefusalCode};
#[cfg(target_os = "linux")]
use crate::computer_grants::linux_accessibility;
use crate::fleet_permissions::Enclosed;
use crate::health_sentences::Sentence;
use cerebellum_core::consent_ending::ConsentEnding;

mod own_cards;
#[cfg(any(test, permission_fixtures))]
pub use own_cards::same_agent;
pub(crate) use own_cards::OwnPass;
pub use own_cards::{writes_permission, Admitted, Gate};
pub mod program;
pub use program::CardRecords;
mod saved_write;
#[cfg(any(test, permission_fixtures))]
pub mod test_support;
#[cfg(test)]
mod tests;
use program::Waiting;
pub(crate) use saved_write::{OptionWrite, SavedWrite};
mod website;
pub(crate) use website::agent_answer_precedes;
pub use website::WebsiteEffect;
#[cfg(any(test, permission_fixtures))]
pub use website::{AppliedWebsite, WebsiteScope};
use website::{WebsiteState, WebsiteWalk};

pub fn agent_website_kind(kind: CardKind) -> bool {
    matches!(
        kind,
        CardKind::WebsiteAccessInCall | CardKind::WebsiteAccessInAdvance
    )
}

fn website_kind(kind: CardKind) -> bool {
    kind == CardKind::UserBrowserSite || agent_website_kind(kind)
}

/// How a card ended, from the point of view of the code that raised it.
///
/// The same endings the reverse elicitation lane reported, kept as separate
/// variants because callers must treat them differently: a refusal is a
/// decision, silence may be answered next time, a card nobody was shown
/// never will be, and a delivery failure is this side's fault and worth
/// retrying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    /// The operator chose one of the card's granting options.
    Granted { choice_id: String },
    /// The operator chose the decline, or a choice this card did not offer as
    /// a grant (read as not consent). An approval counts as the latter, too, if
    /// the signed permission that came with it doesn't fit it or never counts here.
    Declined { choice_id: String },
    /// The card expired unanswered, or is no longer retained.
    NoAnswer,
    /// Cingulate will not put the card to anyone, and asking again goes the
    /// same way until something outside cerebellum changes: cerebellum is not
    /// an admitted requester for this kind, Cingulate refuses a card without
    /// a safe default, the agent is retired, or a worker has no live head
    /// agent to ask on behalf of.
    NotPutToAnyone,
    /// The card or its answer could not be carried: no route, a transport
    /// failure, the consent module being unavailable, or cerebellum building
    /// a card Cingulate cannot accept (a defect on this side, not an
    /// unreachable person). Retry once; if it fails again the module needs
    /// attention.
    DeliveryFailed,
    /// Cerebellum withdrew the card.
    Withdrawn,
    /// No card could be filed for this call: see [`NoCard`].
    NoCard(NoCard),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretUseRefusal {
    MissingCapability,
    InvalidRequest,
    RequestConflict,
    RequesterRefused,
}

/// Why no card can be filed for a call. Each has its own reason and remedy;
/// none permits a fallback to a different kind of approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoCard {
    /// The call came from no agent session that could raise a card: an
    /// unscoped route (every operator `direct` route), a scope naming no
    /// agent, or a caller the session admission does not admit.
    NoAgentSession,
    /// The daemon refused the route because core does not list cerebellum
    /// as a carrier of the agent's session scope (`scope_not_carrier`).
    NotACarrier,
    /// The daemon refused the route because the session's scope has ended
    /// (`scope_ended`).
    ScopeEnded,
    /// The registry of raised cards on disk cannot be read.
    RegistryUnreadable,
    /// The registry of raised cards belongs to a newer version.
    RegistryNewer,
    /// A pending grant-store write needs recovery before asking for a grant.
    GrantStoreUnavailable { remedy: &'static str },
    /// The call is no longer held: its reply was already decided or its
    /// route unbound, so there is nobody to reply to.
    CallEnded,
    /// The dedicated vault-approval filing was refused or not negotiated.
    SecretUseRefused(SecretUseRefusal),
    /// The approval service cannot require verification on the person's device.
    DeviceCheckUnsupported,
    /// The approval service cannot show a checked ability picks card.
    AbilityCardUnsupported,
    /// The returned ability card belongs to another filing.
    AbilityCardBusy,
}

impl NoCard {
    /// The reason for a call that `LiveCall` refused ([`NotLive`]): an
    /// unscoped call or one naming no agent has no agent session to raise
    /// the card for, and an ended call has nobody to reply to.
    pub fn of_not_live(not_live: NotLive) -> Self {
        match not_live {
            NotLive::Unscoped | NotLive::NoAgent => Self::NoAgentSession,
            NotLive::CallEnded => Self::CallEnded,
        }
    }

    /// The `reason` the reply carries. `None` for [`NoCard::CallEnded`],
    /// whose call sends no reply about the card.
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::NoAgentSession => Some("no_agent_session"),
            Self::NotACarrier => Some("not_a_carrier"),
            Self::ScopeEnded => Some("scope_ended"),
            Self::RegistryUnreadable | Self::RegistryNewer => Some("consent_registry_unreadable"),
            Self::GrantStoreUnavailable { .. } => Some("grant_store_unavailable"),
            Self::CallEnded => None,
            Self::DeviceCheckUnsupported => Some("consent_unavailable"),
            Self::AbilityCardUnsupported => Some("ability_card_unsupported"),
            Self::AbilityCardBusy => Some("ability_card_busy"),
            Self::SecretUseRefused(SecretUseRefusal::MissingCapability) => {
                Some("secret_use_approval_unsupported")
            }
            Self::SecretUseRefused(SecretUseRefusal::InvalidRequest) => {
                Some("elicitation_invalid_request")
            }
            Self::SecretUseRefused(SecretUseRefusal::RequestConflict) => {
                Some("elicitation_request_conflict")
            }
            Self::SecretUseRefused(SecretUseRefusal::RequesterRefused) => {
                Some("elicitation_requester_refused")
            }
        }
    }

    /// What the agent can do about it. `None` for [`NoCard::CallEnded`].
    pub fn remedy(self) -> Option<&'static str> {
        match self {
            Self::NoAgentSession => {
                Some("call from the agent session that needs the permission; it can raise the card")
            }
            Self::NotACarrier => {
                Some("the agent session does not list cerebellum as a carrier; restart the session")
            }
            Self::ScopeEnded => Some("this session has ended; call from the current session"),
            Self::RegistryUnreadable => Some(REGISTRY_UNREADABLE),
            Self::RegistryNewer => Some(REGISTRY_NEWER),
            Self::GrantStoreUnavailable { remedy } => Some(remedy),
            Self::CallEnded => None,
            Self::DeviceCheckUnsupported => Some("This approval needs you to verify it's you. Update Approvals to a version that can ask you to verify it's you on consent cards."),
            Self::AbilityCardUnsupported => Some("Update Approvals to a version that supports choices on consent cards and can ask you to verify it's you."),
            Self::AbilityCardBusy => Some(crate::ability_grants::card_text::BUSY_REMEDY),
            Self::SecretUseRefused(_) => Some("This version of Approvals can't ask about saved logins. Update Approvals, or report this refusal."),
        }
    }
}

/// The daemon's refusal codes for opening the route to Cingulate that mean
/// no card can be raised in this session at all, so they map to their own
/// [`NoCard`] reason instead of a retryable delivery failure. Any other
/// refusal of the open is a delivery failure.
const OPEN_REFUSED_NOT_CARRIER: &str = "scope_not_carrier";
const OPEN_REFUSED_SCOPE_ENDED: &str = "scope_ended";

impl Ending {
    /// The ending a failed call to Cingulate stands for: a refusal of
    /// `consent.request`, `consent.await`, `consent.get` or another method,
    /// a refused or failed route open, or a call that could not open one.
    pub fn of_refusal(error: &CallError) -> Self {
        match error {
            CallError::NotLive => Self::NoCard(NoCard::CallEnded),
            CallError::RegistryUnreadable => Self::NoCard(NoCard::RegistryUnreadable),
            CallError::RegistryNewer => Self::NoCard(NoCard::RegistryNewer),
            CallError::Transport { code: Some(code) } if code == OPEN_REFUSED_NOT_CARRIER => {
                Self::NoCard(NoCard::NotACarrier)
            }
            CallError::Transport { code: Some(code) } if code == OPEN_REFUSED_SCOPE_ENDED => {
                Self::NoCard(NoCard::ScopeEnded)
            }
            CallError::Transport { .. } | CallError::Claim(_) => Self::DeliveryFailed,
            CallError::Refused(refusal) => match refusal.code {
                RefusalCode::RequesterRefused
                | RefusalCode::FailClosedRequired
                | RefusalCode::ConsentRetired
                | RefusalCode::AccessNoHead => Self::NotPutToAnyone,
                // Cerebellum built a card Cingulate cannot decode or accept:
                // a defect here, which telling the agent "nobody is
                // reachable" would hide.
                RefusalCode::InvalidRequest
                | RefusalCode::UnknownKind
                | RefusalCode::RequestTooLarge
                | RefusalCode::InvalidEnvelope => Self::DeliveryFailed,
                // The card is gone from this requester's view: acknowledged,
                // past retention, or not this session's. Nothing can be
                // concluded about a choice.
                RefusalCode::NotOwner | RefusalCode::NotFound | RefusalCode::Expired => {
                    Self::NoAnswer
                }
                RefusalCode::UnknownMethod
                | RefusalCode::ConsentUnavailable
                | RefusalCode::AccessUnavailable
                | RefusalCode::StoreError
                | RefusalCode::Cancelled
                | RefusalCode::InvalidExecution
                | RefusalCode::RequestConflict
                | RefusalCode::Unknown(_) => Self::DeliveryFailed,
            },
        }
    }

    /// The ending a settled record stands for, read against the card it
    /// answers. `None` while the card is still pending.
    pub fn of_record(record: &Record, card: &RaisedCard) -> Option<Self> {
        if card.kind == CardKind::SecretUse && record.state == CardState::Answered {
            return Some(
                match super::subject::secret_use_request_id(&card.subject)
                    .and_then(|id| record.secret_use_decision(&id))
                {
                    Some("allow") => Self::Granted {
                        choice_id: "allow".into(),
                    },
                    Some("decline") => Self::Declined {
                        choice_id: "decline".into(),
                    },
                    _ => Self::NoAnswer,
                },
            );
        }
        Some(match record.state {
            CardState::Pending => return None,
            CardState::Answered => match record.answered_choice_id.clone() {
                Some(choice_id)
                    if card.grant_ids.contains(&choice_id)
                        && !matches!(
                            record.enclosed,
                            Some(Enclosed::Refused | Enclosed::RemovedSince)
                        ) =>
                {
                    Self::Granted { choice_id }
                }
                Some(choice_id) => Self::Declined { choice_id },
                None => Self::NoAnswer,
            },
            CardState::Expired | CardState::Other(_) => Self::NoAnswer,
            CardState::Withdrawn => Self::Withdrawn,
        })
    }
}

/// How a held call's wait on its card ended.
///
/// A settlement is only reported here, never marked applied: the flow that
/// holds the card decides whether this call or another one (a second call
/// joined to the same card, or the session's next-call drain) acts on it,
/// and the one that does calls [`ConsentDesk::mark_applied`] after storing
/// the effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InCall {
    /// The card settled while the call held it: answer in the call.
    Settled(Ending),
    /// The call stops holding the card unsettled. The card was detached, so
    /// Cingulate notifies the agent when it settles, and the session's next
    /// call applies the answer.
    Pending { ask_id: String },
    /// The call was cancelled while it waited; the card was detached or
    /// withdrawn as the cancel asked (see [`LetGo`]).
    Cancelled,
    /// The call's route unbound while it waited; the card was withdrawn, or
    /// left open for a program that still waits for it.
    RouteClosed,
    /// This call could not learn the answer, for example because the consent
    /// service was lost, but a program's call is still suspended on the open
    /// card. The call replies as for this ending and settles nothing, so the
    /// answer still finds what it is about.
    LeftToProgram(Ending),
}

/// What a cancelled call does with the card it holds, chosen by whoever
/// cancels it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LetGo {
    /// The Mail offer has ended; the module's own reader withdraws its card.
    MailEnded,
    /// The conversation is still bound, so the agent may still want the
    /// answer: the card is detached and stays answerable, and its answer
    /// reaches the agent as a late answer.
    Detach,
    /// The module stops. A card whose answer counts after the restart all the
    /// same stays open, and the next call about the same thing joins it. Any
    /// other is withdrawn.
    Stopping,
    /// Nobody is left to want the answer (the conversation is gone, or the
    /// session said goodbye): the card is withdrawn. A card a program's call is
    /// still suspended on is left open instead.
    Withdraw,
}

/// What `consent.detach` did.
#[derive(Debug, Clone, PartialEq)]
pub enum Detach {
    /// The card is pending and now detached: a later settlement produces a
    /// notice to the agent. Detaching an already detached card says the same.
    Detached(Record),
    /// The card had already settled; no notice will ever be sent for it.
    AlreadySettled(Record),
    /// The card stays open but was not detached (the consent module answered
    /// `unknown_method`, or a pending record without the detached mark), so
    /// no notice would come for it. Callers withdraw such a card and end the
    /// call as [`Ending::DeliveryFailed`]: there is no way to promise the
    /// agent its answer.
    NotDetached,
}

impl Detach {
    /// What a `consent.detach` reply says, read as the parsed record or the
    /// failure of the call.
    pub fn of_reply(reply: Result<Record, CallError>) -> Result<Self, Ending> {
        match reply {
            Ok(record) if record.is_settled() => Ok(Self::AlreadySettled(record)),
            Ok(record) if record.detached => Ok(Self::Detached(record)),
            // A pending record without `detached: true` means Cingulate did
            // not detach the card, so the agent cannot be promised the notice
            // Cingulate sends when a detached card settles.
            Ok(_) => Ok(Self::NotDetached),
            // A consent module that does not implement `consent.detach`
            // refuses it as an unknown method: the card stays open, not
            // detached.
            Err(CallError::Refused(refusal)) if refusal.code == RefusalCode::UnknownMethod => {
                Ok(Self::NotDetached)
            }
            Err(error) => Err(Ending::of_refusal(&error)),
        }
    }
}

/// A card cerebellum raised, remembered until its settlement has been applied
/// and acknowledged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaisedCard {
    pub elicitation_id: String,
    pub session: SessionKey,
    pub kind: CardKind,
    /// What the card is about, in the raising code's own terms (an app's
    /// bundle identity, a login's parameters): the key a later call looks
    /// its answer up by.
    pub subject: String,
    pub grant_ids: Vec<String>,
    pub decline_id: String,
    pub next_steps: BTreeMap<String, String>,
    /// The settlement has been applied; only its acknowledgment is left.
    pub applied: bool,
    #[serde(default, skip_serializing_if = "CardLifecycle::is_empty")]
    pub lifecycle: CardLifecycle,
}

/// Acknowledging the answer feed only tells Cingulate that the answer was saved.
/// Its later consumption and execution report must survive independently.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardLifecycle {
    pub agent_id: Option<String>,
    pub answered: bool,
    pub answer_choice: Option<String>,
    pub approval: Option<String>,
    pub approval_taken: bool,
    pub dispatch_started: bool,
    pub final_report: Option<ExecutionReport>,
    pub reported: bool,
    pub report_attempted: bool,
    pub sent_report: Option<ExecutionReport>,
    pub report_undeliverable: bool,
    pub settled_at_ms: Option<u64>,
    pub answer_lost: bool,
    pub ended: bool,
    pub acked: bool,
    pub deferred_use: bool,
    /// The person saw that a yes also turns on desktop accessibility support.
    /// Older cards and cards raised outside Linux omit this member.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub enables_linux_accessibility: bool,
    /// The exact authority offered by a person's Chrome site card. Retaining it
    /// with the card lets a later call store a durable answer before acking it,
    /// even when that call requests a different action or the process restarted.
    /// Older builds use `user_browser_grant` without checking which sites
    /// the card offered or whether Browser and Computer Use has restarted
    /// since the request. Read their spelling on upgrade, but leave them
    /// no grant to apply on rollback.
    #[serde(
        default,
        rename = "website_intent",
        alias = "user_browser_grant",
        skip_serializing_if = "Option::is_none"
    )]
    pub user_browser_grant: Option<UserBrowserGrant>,
    /// Only a pending Your Chrome card whose detach was confirmed, or one with
    /// `program_waits`, may carry a grant intent across a restart.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub user_browser_detached: bool,
    /// The card was raised or joined by a program's call that resumes by
    /// itself on the answer, so Cingulate has not been told that nobody waits
    /// for it. Once no call record holds such a call any more, for example
    /// after a restart, the session's next call detaches the card. It says
    /// nothing about a detach that happened. Older builds ignore it: they see
    /// a Your Chrome card with no confirmed detach and drop its grant intent.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub program_waits: bool,
    /// We decided to take this card back. It stays marked until Approvals confirms
    /// it, so that a yes which comes first doesn't count, also after a restart.
    /// Older builds ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub taken_back: bool,
    /// The chat that asked is over, but the answer still counts for the Fonso. No
    /// call joins the card any more. Older builds ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub chat_over: bool,
    /// What the answer writes, for a card about websites in the Fonso's own browser or
    /// about an app. Older builds ignore it: after a restart they take the card back
    /// and ask again.
    #[serde(
        default,
        deserialize_with = "saved_write::tolerant",
        skip_serializing_if = "Option::is_none"
    )]
    pub saved_write: Option<SavedWrite>,
    /// When the card was raised, by the desk's clock. An answer to it came no
    /// earlier, which bounds a 30-minute choice whose record carries no answer
    /// time. Absent from cards raised by older builds, which ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raised_at_ms: Option<u64>,
    /// Registration order for Windows rebind asks raised in this process.
    /// Cards restored from disk have no sequence and rank below new asks.
    #[cfg(windows)]
    #[serde(skip)]
    pub rebind_raise_sequence: Option<u64>,
    /// The answers feed applied this card's answer but has not acknowledged
    /// it yet, so the session's next call reads the feed again to do so.
    /// Absent unless owed; older builds ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ack_owed: bool,
    /// For an answered website card only: which permission rows the answer
    /// actually installed, or that it settled without installing any. Absent
    /// while pending, for cards settled by older builds (which ignore it),
    /// and whenever the outcome is uncertain. Never read to authorize an
    /// action or to order answers.
    #[serde(
        default,
        deserialize_with = "website::tolerant_effect",
        skip_serializing_if = "Option::is_none"
    )]
    pub website_effect: Option<WebsiteEffect>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserBrowserGrant {
    pub holder: crate::agent_grants::GrantHolder,
    pub origin: String,
    pub severity: crate::authorization::Severity,
    pub hazards: BTreeSet<crate::authorization::HazardClass>,
    /// Choices whose exact identity had no row or prior receipt before the
    /// request. Only the desk records this evidence for recovery.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub first_insert_choices: Vec<String>,
}

impl UserBrowserGrant {
    pub fn same_offer(&self, other: &Self) -> bool {
        self.holder == other.holder
            && self.origin == other.origin
            && self.severity == other.severity
            && self.hazards == other.hazards
    }
}

impl CardLifecycle {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

impl RaisedCard {
    fn void_website_intent(&mut self) {
        self.lifecycle.deferred_use = false;
        self.lifecycle.user_browser_grant = None;
        self.lifecycle.user_browser_detached = false;
        self.lifecycle.program_waits = false;
    }

    /// Whether the answer to this site card can no longer grant anything.
    fn site_answer_is_void(&self) -> bool {
        self.kind == CardKind::UserBrowserSite
            && (!self.lifecycle.deferred_use
                || self.lifecycle.ended
                || self.lifecycle.user_browser_grant.is_none())
    }

    /// A grant intent may outlive this process only once no call can cancel
    /// the card any more: it was detached, or it belongs to a program's call.
    /// Cancelling that call leaves the card answerable, so its answer may
    /// still grant.
    fn discard_unproven_website_recovery(&mut self) {
        if self.kind == CardKind::UserBrowserSite
            && !self.applied
            && !self.lifecycle.user_browser_detached
            && !self.lifecycle.program_waits
        {
            // Still read the feed for this card, without checking its remote
            // state first. No grant can be applied without the retained offer.
            self.lifecycle.user_browser_grant = None;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub execution: Execution,
    pub reason: Option<ExecutionReason>,
}

fn ability_report(saved: bool) -> ExecutionReport {
    if saved {
        ExecutionReport {
            execution: Execution::Executed,
            reason: None,
        }
    } else {
        ExecutionReport {
            execution: Execution::ApprovedNotExecuted,
            reason: Some(ExecutionReason::RefusedAtDispatch),
        }
    }
}

/// Cingulate owns cards by cerebellum's principal and fixed "consent" session,
/// not by the agent scope that authorized opening the route. Any live agent
/// call can deliver an old scope's report; only the raising agent can use its answer.
pub fn may_report_from(_card: &RaisedCard, live: &LiveCall) -> bool {
    live.is_held()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReportDelivery {
    Delivered,
    Undeliverable,
    Retry,
}

/// Older Cingulate releases hide acknowledged answers from reporting; all
/// releases prune their payload after 24 hours. Neither case can recover by
/// retrying. A pruned card is deliberately indistinguishable from another owner.
fn classify_report_delivery(reply: &Result<Record, CallError>, acked: bool) -> ReportDelivery {
    match reply {
        Ok(_) => ReportDelivery::Delivered,
        Err(CallError::Refused(refusal)) if refusal.code == RefusalCode::NotFound => {
            ReportDelivery::Undeliverable
        }
        Err(CallError::Refused(refusal)) if acked && refusal.code == RefusalCode::NotOwner => {
            ReportDelivery::Undeliverable
        }
        Err(CallError::Refused(refusal)) if refusal.code == RefusalCode::InvalidExecution => {
            ReportDelivery::Delivered
        }
        _ => ReportDelivery::Retry,
    }
}

fn may_apply_from(card: &RaisedCard, live: &LiveCall) -> bool {
    card.session == *live.session()
        && card
            .lifecycle
            .agent_id
            .as_deref()
            .is_none_or(|agent| Some(agent) == live.agent_id())
}

/// Where the registry of raised cards is kept across restarts.
pub trait RegistryStore: Send + Sync {
    /// Read the whole registry. A registry never written reads as empty. An
    /// error means the stored registry exists but cannot be read (a newer
    /// version, or damaged); the desk then raises no cards and never saves
    /// over it.
    fn load(&self) -> Result<Vec<RaisedCard>, String>;
    /// Distinguish files that require a newer reader without interpreting error text.
    fn load_checked(&self) -> Result<Vec<RaisedCard>, RegistryReadError> {
        self.load().map_err(RegistryReadError::Unreadable)
    }
    /// Store the whole registry. An error means the change may not survive
    /// a restart, so nothing that depends on it is acknowledged.
    fn save(&self, cards: &[RaisedCard]) -> Result<(), String>;
}

/// The registry file's name under the module's journal directory.
pub const CINGULATE_RAISED_FILE: &str = "cingulate_raised.json";
const REGISTRY_UNREADABLE: &str = "Browser and Computer Use cannot read cingulate_raised.json, so it cannot ask for approval or read answers.";
const REGISTRY_NEWER: &str = "Update Browser and Computer Use so it can read cingulate_raised.json and ask for approval again.";
const REGISTRY_RETRY: Duration = Duration::from_secs(3);

/// Why the stored list of cards could not be loaded.
#[derive(Debug)]
pub enum RegistryReadError {
    Unreadable(String),
    Newer(u64),
}

impl RegistryReadError {
    fn refusal(&self) -> CallError {
        match self {
            Self::Unreadable(_) => CallError::RegistryUnreadable,
            Self::Newer(_) => CallError::RegistryNewer,
        }
    }
}

/// The highest registry version this build reads. Writes use v4 when an
/// AbilityTurnOn card is present, otherwise v3 when a SecretUse card is
/// present, or v1/v2 for the other card kinds.
pub const CINGULATE_RAISED_VERSION: u64 = 4;

/// The registry file's durable format (name and version). Every format this
/// module writes is recorded in the operator's format-floor file before its
/// first write; installing a new build compares the floors against what that
/// build can read (`durable_formats::readable_formats`) and refuses a build
/// that could not read a file already on disk.
pub const CINGULATE_RAISED_FORMAT: cerebellum_core::format_floor::DurableFormat =
    cerebellum_core::format_floor::DurableFormat::new("cingulate-raised", CINGULATE_RAISED_VERSION);

/// The registry file's contents: its version, read before anything else so
/// a file from a newer build is refused rather than misread.
#[derive(Serialize, Deserialize)]
struct RegistryFile {
    version: u64,
    cards: Vec<RaisedCard>,
}

fn decode_registry(bytes: &[u8]) -> Result<Vec<RaisedCard>, RegistryReadError> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|error| RegistryReadError::Unreadable(error.to_string()))?;
    let version = value
        .get("version")
        .and_then(Value::as_u64)
        .filter(|version| *version != 0)
        .ok_or_else(|| {
            RegistryReadError::Unreadable("the registry file has no supported version".into())
        })?;
    if version > CINGULATE_RAISED_VERSION {
        return Err(RegistryReadError::Newer(version));
    }
    let file: RegistryFile = serde_json::from_value(value)
        .map_err(|error| RegistryReadError::Unreadable(error.to_string()))?;
    Ok(file.cards)
}

#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub fn registry_snapshot_readable(bytes: &[u8]) -> bool {
    decode_registry(bytes)
        .and_then(|cards| index_cards(cards).map_err(RegistryReadError::Unreadable))
        .is_ok()
}

/// The registry in one JSON file, replaced atomically on every save.
pub struct FileRegistryStore {
    path: std::path::PathBuf,
    floor: cerebellum_core::format_floor::FormatFloor,
}

static TEMPORARY_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
#[cfg(windows)]
static REBIND_RAISE_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl FileRegistryStore {
    /// A registry file at `path`, raising the format floor that governs
    /// where it is: the operator's floor under the module's data directory,
    /// none for a file anywhere else (a test's scratch directory).
    pub fn new(path: std::path::PathBuf) -> Self {
        let floor = cerebellum_core::format_floor::FormatFloor::governing(&path);
        Self { path, floor }
    }

    /// Raise `floor` instead of the one chosen from the file's location.
    pub fn with_format_floor(mut self, floor: cerebellum_core::format_floor::FormatFloor) -> Self {
        self.floor = floor;
        self
    }

    /// The operator's registry, beside the audit journal.
    pub fn production() -> Result<Self, String> {
        cerebellum_core::journal::journal_data_path(CINGULATE_RAISED_FILE)
            .map(Self::new)
            .map_err(|error| format!("{error:?}"))
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl RegistryStore for FileRegistryStore {
    fn load(&self) -> Result<Vec<RaisedCard>, String> {
        self.load_checked().map_err(|error| match error {
            RegistryReadError::Unreadable(error) => error,
            RegistryReadError::Newer(version) => format!(
                "the registry file is version {version}; this build reads up to {CINGULATE_RAISED_VERSION}"
            ),
        })
    }

    fn load_checked(&self) -> Result<Vec<RaisedCard>, RegistryReadError> {
        let bytes = match crate::permission_files::read(&self.path) {
            Ok(bytes) => bytes,
            // Never written: no card has been raised on this machine.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(RegistryReadError::Unreadable(error.to_string())),
        };
        decode_registry(&bytes)
    }

    fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
        use std::io::Write;

        crate::permission_files::check(&self.path).map_err(|error| error.to_string())?;
        // The format floor is raised here, before the first write, not at
        // startup: until a card is raised no file in this format exists, so
        // rolling back to a build without it stays a plain binary swap. Once
        // the file is written, the floor must record its format, or the
        // install-time check could accept a build that cannot read it.
        let version = if cards
            .iter()
            .any(|card| card.kind == CardKind::AbilityTurnOn)
        {
            4
        } else if cards.iter().any(|card| card.kind == CardKind::SecretUse) {
            3
        } else if cards.iter().any(|card| !card.lifecycle.is_empty()) {
            2
        } else {
            1
        };
        self.floor
            .raise(cerebellum_core::format_floor::DurableFormat::new(
                "cingulate-raised",
                version,
            ))
            .map_err(|error| error.to_string())?;
        let bytes = serde_json::to_vec_pretty(&RegistryFile {
            version,
            cards: cards.to_vec(),
        })
        .map_err(|error| error.to_string())?;
        let directory = self
            .path
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        cerebellum_core::private_fs::create_dir_all(&directory)
            .map_err(|error| error.to_string())?;
        let file_name = self
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| CINGULATE_RAISED_FILE.to_string());
        let temporary = directory.join(format!(
            ".{file_name}.{}.{}.tmp",
            std::process::id(),
            TEMPORARY_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        // Written beside the target and renamed over it, so a crash mid-write
        // leaves either the old registry or the new one, never half of one.
        let written = (|| {
            let mut file = cerebellum_core::private_fs::create_new_file(&temporary)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&temporary, &self.path)?;
            if let Ok(directory) = std::fs::File::open(&directory) {
                let _ = directory.sync_all();
            }
            Ok::<(), std::io::Error>(())
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        written.map_err(|error| error.to_string())
    }
}

/// The application of one settlement failed; it is not acknowledged, and is
/// read and applied again on a later call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyFailed(pub String);

/// Only an attended ability call supplies this adapter. Unlike other card
/// effects, ability settlement may need to await a fresh source listing.
pub trait AbilityAnswers: Sync {
    /// `Ok(None)` leaves the answer for a later call without blocking the
    /// other answers in this pass or acknowledging its cursor.
    fn allow<'a>(
        &'a self,
        session: &'a mut DeskSession<'_>,
        card: &'a RaisedCard,
    ) -> BoxFuture<'a, Result<Option<bool>, ApplyFailed>>;

    fn provisional(&self, _card: &RaisedCard) -> bool {
        false
    }

    fn non_allow(&self, card: &RaisedCard) -> Result<(), ApplyFailed>;

    fn acknowledged(&self, id: &str);
}

/// Takes in the signed permission that came with an answer. Checking one can wait for
/// other programs, and applying the answer can't, so it happens before.
pub(crate) trait Enclosures: Sync {
    fn take_in<'a>(&'a self, card: &'a RaisedCard, record: &'a mut Record) -> BoxFuture<'a, ()>;
}

/// What applying one settlement from the answers feed did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    /// The effect is stored.
    Applied,
    /// The effect is stored for the calls that come after this answer, although the
    /// chosen option is called `allow_once`, which otherwise allows only the call
    /// that waits for it.
    #[cfg(takeover_timed_approval_reviewed)]
    KeptForLaterCalls,
    /// The flow holds no record that could carry the effect (it was kept
    /// only in memory and lost in a restart), so nothing was done. The
    /// settlement is still acknowledged, so it is not read again, and no
    /// grant is ever made from it.
    NoRecord,
    /// The person removed a permission after the card was filed, so the answer allows
    /// nothing.
    RemovedSince,
    /// The flow consumed the answer but refused to perform the approved operation.
    #[cfg(any(windows, test, permission_fixtures))]
    RefusedAtDispatch,
}

/// What one pass over the answers feed did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrainReport {
    /// Settlements applied in this pass, by elicitation id.
    pub applied: Vec<String>,
    /// Settlements of this session's cards acknowledged without any effect.
    pub without_effect: Vec<String>,
    /// Settlements of cards cerebellum did not raise on this session, which
    /// were not applied.
    pub ignored: Vec<String>,
    /// Cards that could not be withdrawn, applied or saved in this pass.
    pub failed: Vec<String>,
    /// Cards that were left to a call that waits on them.
    pub waiting: Vec<String>,
    /// Rows this reader could not interpret.
    pub unread: usize,
    /// The cursor acknowledged, when the pass got that far.
    pub acked: Option<i64>,
}

/// Approvals of single-use cards (login import and capture) that arrived
/// after the raising call stopped waiting, keyed by session and subject. Each
/// waits for the agent's next call of the same tool with the same arguments,
/// which may act on it once.
#[derive(Default)]
struct SingleUse {
    approvals: HashMap<(SessionKey, String), (String, String)>,
}

/// Cerebellum's side of Cingulate: the opener and the registry of raised
/// cards.
pub struct ConsentDesk {
    opener: Arc<dyn CingulateOpener>,
    store: Option<Arc<dyn RegistryStore>>,
    /// Until the registry can be loaded, no route opens and no save may
    /// replace the file. One call at a time may try to read it again.
    unavailable: Mutex<Option<RegistryUnavailable>>,
    registry: Mutex<HashMap<String, RaisedCard>>,
    single_use: Mutex<SingleUse>,
    reporting: tokio::sync::Mutex<()>,
    /// Held while the registry is written. Whether the last write failed, so
    /// that the store lacks a change that this desk has made.
    saving: Mutex<bool>,
    settlements: Mutex<HashMap<SessionKey, Weak<tokio::sync::Mutex<()>>>>,
    website: Mutex<WebsiteState>,
    /// How many calls wait in place on each card right now, by elicitation id.
    waiting: Mutex<program::Waits>,
    /// Told of each change to the registry. One of them can be the end of a card.
    changed: tokio::sync::Notify,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    started_at_ms: u64,
    /// The grant store's suspend-inclusive clock, read when each reply from
    /// the consent service arrives. A timed website answer is bounded by that
    /// arrival; without it the answer cannot grant a temporary permission.
    receipt_clock: Option<Arc<crate::agent_grants::WebsiteClock>>,
    unread_answers: std::sync::atomic::AtomicU64,
    /// Whether Approvals lets the module read the answers to all of its cards.
    offered: own_cards::Offered,
    /// How many cards are on their way to Approvals.
    filing: std::sync::atomic::AtomicUsize,
    /// Told when a call stops waiting in place on a card.
    left_waiting: tokio::sync::Notify,
    /// The cards whose yes waits until the removals of permissions are read.
    held_back: Mutex<BTreeSet<String>>,
}

struct RegistryUnavailable {
    error: RegistryReadError,
    retry_at: tokio::time::Instant,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn index_cards(cards: Vec<RaisedCard>) -> Result<HashMap<String, RaisedCard>, String> {
    let mut registry = HashMap::<_, RaisedCard>::new();
    for card in cards {
        if registry.get(&card.elicitation_id).is_some_and(|existing| {
            existing.kind == CardKind::UserBrowserSite || card.kind == CardKind::UserBrowserSite
        }) {
            return Err("a Your Chrome card ID occurs more than once in the registry".into());
        }
        registry.insert(card.elicitation_id.clone(), card);
    }
    Ok(registry)
}

fn restore_cards(
    store: &dyn RegistryStore,
) -> Result<HashMap<String, RaisedCard>, RegistryReadError> {
    let mut registry = index_cards(store.load_checked()?).map_err(RegistryReadError::Unreadable)?;
    // Never reuse a claimed approval after a restart. A dispatch with no
    // final outcome may have run; a claim not yet dispatched did not run.
    for card in registry.values_mut() {
        card.discard_unproven_website_recovery();
        if (card.lifecycle.dispatch_started || card.lifecycle.approval_taken)
            && card.lifecycle.final_report.is_none()
        {
            card.lifecycle.final_report = Some(if card.lifecycle.dispatch_started {
                ExecutionReport {
                    execution: Execution::OutcomeUnknown,
                    reason: None,
                }
            } else {
                ExecutionReport {
                    execution: Execution::ApprovedNotExecuted,
                    reason: Some(ExecutionReason::RefusedAtDispatch),
                }
            });
        }
    }
    Ok(registry)
}

impl ConsentDesk {
    /// A desk whose registry lives only in memory.
    pub fn new(opener: Arc<dyn CingulateOpener>) -> Self {
        Self {
            opener,
            store: None,
            unavailable: Mutex::new(None),
            registry: Mutex::new(HashMap::new()),
            single_use: Mutex::new(SingleUse::default()),
            reporting: tokio::sync::Mutex::new(()),
            saving: Mutex::new(false),
            settlements: Mutex::new(HashMap::new()),
            website: Mutex::new(WebsiteState::default()),
            waiting: Mutex::new(HashMap::new()),
            changed: tokio::sync::Notify::new(),
            clock: Arc::new(crate::wall_clock_ms),
            started_at_ms: crate::wall_clock_ms(),
            receipt_clock: None,
            unread_answers: Default::default(),
            offered: Default::default(),
            filing: Default::default(),
            left_waiting: Default::default(),
            held_back: Default::default(),
        }
    }

    /// A desk whose registry is loaded from, and saved to, `store`. When the
    /// stored registry cannot be read, a later call tries to recover it.
    pub fn with_store(opener: Arc<dyn CingulateOpener>, store: Arc<dyn RegistryStore>) -> Self {
        let (unavailable, cards) = match restore_cards(store.as_ref()) {
            Ok(cards) => (None, cards),
            Err(error) => (
                Some(RegistryUnavailable {
                    error,
                    retry_at: tokio::time::Instant::now() + REGISTRY_RETRY,
                }),
                HashMap::new(),
            ),
        };
        Self {
            opener,
            store: Some(store),
            unavailable: Mutex::new(unavailable),
            registry: Mutex::new(cards),
            single_use: Mutex::new(SingleUse::default()),
            reporting: tokio::sync::Mutex::new(()),
            saving: Mutex::new(false),
            settlements: Mutex::new(HashMap::new()),
            website: Mutex::new(WebsiteState::default()),
            waiting: Mutex::new(HashMap::new()),
            changed: tokio::sync::Notify::new(),
            clock: Arc::new(crate::wall_clock_ms),
            started_at_ms: crate::wall_clock_ms(),
            receipt_clock: None,
            unread_answers: Default::default(),
            offered: Default::default(),
            filing: Default::default(),
            left_waiting: Default::default(),
            held_back: Default::default(),
        }
    }

    pub(crate) fn require_registry(&self) -> Result<(), CallError> {
        let mut state = lock(&self.unavailable);
        let Some(unavailable) = state.as_mut() else {
            return Ok(());
        };
        if tokio::time::Instant::now() >= unavailable.retry_at {
            let store = self
                .store
                .as_ref()
                .expect("only a stored registry can fail to load");
            match restore_cards(store.as_ref()) {
                Ok(cards) => {
                    *lock(&self.registry) = cards;
                    *state = None;
                    return Ok(());
                }
                Err(error) => {
                    unavailable.error = error;
                    unavailable.retry_at = tokio::time::Instant::now() + REGISTRY_RETRY;
                }
            }
        }
        Err(unavailable.error.refusal())
    }

    /// What health says, to operators and to the person.
    pub fn registry_health_message(&self) -> Option<(&'static str, Sentence)> {
        let unreadable = (REGISTRY_UNREADABLE, Sentence::CardsUnreadable);
        let Ok(state) = self.unavailable.try_lock() else {
            return Some(unreadable);
        };
        state.as_ref().map(|unavailable| match unavailable.error {
            RegistryReadError::Newer(_) => (REGISTRY_NEWER, Sentence::CardsNewer),
            RegistryReadError::Unreadable(_) => unreadable,
        })
    }

    pub fn unread_answer_count(&self) -> u64 {
        self.unread_answers
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Serialize card creation and custody preparation with inbound answer
    /// drains. Release this lock before any in-call wait for a person's answer.
    pub fn settlement_lock(&self, session: &SessionKey) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = lock(&self.settlements);
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(session).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(session.clone(), Arc::downgrade(&lock));
        lock
    }

    /// Open a route to Cingulate for `live`'s call.
    ///
    /// Returns `CallError::NotLive` without opening anything once the call is
    /// no longer held. The daemon admits this route only because core lists
    /// cerebellum as a carrier of the agent's session scope (allowed to open
    /// routes to Cingulate under it), and that permission exists for calls the
    /// agent is making, not for cerebellum acting on its own.
    ///
    /// Returns without opening anything when
    /// the stored registry could not be read: a card raised now could not be
    /// remembered without saving over that file.
    pub async fn session<'a>(&'a self, live: &'a LiveCall) -> Result<DeskSession<'a>, CallError> {
        let route = self.open_live_route(live).await?;
        self.note_offer(route.features());
        let mut session = DeskSession {
            desk: self,
            live: Some(live),
            own: None,
            route,
        };
        session.retry_reports().await;
        Ok(session)
    }

    /// Open a session-bound route without registering a durable card. A
    /// transient Send decision belongs only to its waiting invocation.
    pub async fn open_live_route(
        &self,
        live: &LiveCall,
    ) -> Result<Box<dyn super::route::CingulateRoute>, CallError> {
        if !live.is_held() {
            return Err(CallError::NotLive);
        }
        self.require_registry()?;
        let route = self.opener.open(live).await?;
        if !live.is_held() {
            return Err(CallError::NotLive);
        }
        Ok(route)
    }

    /// The capabilities Cingulate advertises, read afresh from the daemon's
    /// catalog outside any agent's call. `None` when they can't be read.
    pub async fn peer_features(&self) -> Option<super::features::CingulateFeatures> {
        let features = self.opener.features().await;
        self.note_offer(features);
        features
    }

    /// The history sender does not change which route reads card answers.
    pub(crate) async fn history_offer(&self) -> Option<super::features::CingulateFeatures> {
        self.opener.features().await
    }

    /// History needs a module route, but does not read or write the card registry.
    pub(crate) async fn open_history_route(
        &self,
    ) -> Result<Box<dyn super::route::CingulateRoute>, CallError> {
        self.opener.open_own().await
    }

    /// The card cerebellum raised under `elicitation_id`, if it still holds it.
    pub fn raised(&self, elicitation_id: &str) -> Option<RaisedCard> {
        lock(&self.registry).get(elicitation_id).cloned()
    }

    /// Answered cards without an execution outcome still need their owning
    /// scope watched, even after the module restarts with no browser open.
    pub fn awaiting_execution_sessions(&self) -> BTreeSet<SessionKey> {
        lock(&self.registry)
            .values()
            .filter(|card| {
                card.lifecycle.answered
                    && !card.lifecycle.ended
                    && !card.lifecycle.chat_over
                    && card.lifecycle.final_report.is_none()
            })
            .map(|card| card.session.clone())
            .collect()
    }

    /// Whether a card of ours still waits for an answer that counts. An answer
    /// that no call has fetched yet isn't known here, so its card still waits.
    /// After an hour nobody expects the answer any more, and some cards never get
    /// one. They must not hold back a restart for ever.
    #[cfg(any(test, permission_fixtures, target_os = "macos"))]
    pub fn any_waiting(&self) -> bool {
        const EXPECTED_FOR_MS: u64 = 60 * 60 * 1_000;
        let now = (self.clock)();
        lock(&self.registry).values().any(|card| {
            let raised = card.lifecycle.raised_at_ms;
            raised.is_some_and(|raised| now.saturating_sub(raised) < EXPECTED_FOR_MS)
                && !card.applied
                && !card.lifecycle.answered
                && !card.lifecycle.ended
                && !card.site_answer_is_void()
                && !self.outlives_a_restart(card)
        })
    }

    #[cfg(any(test, permission_fixtures, target_os = "macos"))]
    pub fn changed(&self) -> &tokio::sync::Notify {
        &self.changed
    }

    /// End a person's-Chrome site card's ability to grant, whatever the
    /// consent service later says about it: its call stopped holding it
    /// (turn-stop, or the route closed), and the card's answer belongs only to
    /// that call. The card stays in the registry while it may still be open
    /// remotely, so a later drain withdraws it, or acknowledges an answer
    /// that was already given, without storing a grant: with no deferred use
    /// and no retained grant, the site adapter has nothing pending to apply.
    pub fn void_grant_intent(&self, id: &str) {
        let website = lock(&self.website);
        let voided = match lock(&self.registry).get_mut(id) {
            Some(card) if card.kind == CardKind::UserBrowserSite && !card.applied => {
                card.void_website_intent();
                true
            }
            _ => false,
        };
        if voided {
            // A held card's saved image already had no grant intent. A
            // cancellation must take effect even if this save fails.
            let _ = self.save_with_website(&website);
        }
    }

    /// The open card this session raised about `subject`, for a call that
    /// should wait on it rather than raise a second one. A site card whose
    /// grant intent was voided is never joined: its answer must not grant.
    pub fn open_card_for(&self, session: &SessionKey, subject: &str) -> Option<RaisedCard> {
        lock(&self.registry)
            .values()
            .find(|card| {
                !card.applied
                    && card.session == *session
                    && card.subject == subject
                    && !card.site_answer_is_void()
                    && !card.lifecycle.chat_over
                    && !self.is_lost_to_a_call(card)
            })
            .cloned()
    }

    /// Every card this session raised whose settlement has not been applied,
    /// in no particular order. A session with none has nothing to read from
    /// the answers feed, so its call need not open a route to Cingulate.
    pub fn unapplied(&self, session: &SessionKey) -> Vec<RaisedCard> {
        lock(&self.registry)
            .values()
            .filter(|card| !card.applied && card.session == *session)
            .cloned()
            .collect()
    }

    /// Whether this session owes Cingulate an acknowledgement for an answer
    /// the drain already applied: its acknowledgement failed, so the next call
    /// reads the feed again even with nothing left to apply.
    pub fn owes_ack(&self, live: &LiveCall) -> bool {
        self.owes_ack_for(live, true)
    }

    pub(crate) fn owes_ack_for(&self, live: &LiveCall, ability: bool) -> bool {
        lock(&self.registry).values().any(|card| {
            card.lifecycle.ack_owed
                && may_apply_from(card, live)
                && (ability || card.kind != CardKind::AbilityTurnOn)
        })
    }

    pub fn unapplied_for(&self, live: &LiveCall) -> Vec<RaisedCard> {
        lock(&self.registry)
            .values()
            .filter(|card| !card.applied && may_apply_from(card, live))
            .cloned()
            .collect()
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn with_clock(mut self, clock: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        self.started_at_ms = clock();
        self.clock = clock;
        self
    }

    /// Read `clock` when each reply arrives. It must be the clock of the
    /// grant store that settles this desk's website answers.
    pub fn with_receipt_clock(mut self, clock: Arc<cerebellum_core::clock::SystemClock>) -> Self {
        self.receipt_clock = Some(clock);
        self
    }

    /// A test store can have a controlled elapsed clock. Use that very
    /// instance to stamp its replies, without accepting a clock from a caller.
    #[cfg(any(test, permission_fixtures))]
    pub fn with_store_clock(mut self, store: &crate::agent_grants::AgentGrants) -> Self {
        if let Some(clock) = store.website_clock() {
            self.receipt_clock = Some(clock);
        }
        self
    }

    /// The elapsed reading for a reply arriving now, if this desk has a clock.
    fn arrival_reading(&self) -> Option<u64> {
        #[cfg(not(any(test, permission_fixtures)))]
        use cerebellum_core::clock::MonotonicClock;
        let clock = self.receipt_clock.as_ref()?;
        Some(clock.suspend_inclusive_now().as_nanos())
    }

    /// Take once the late approval recorded from the session's answer feed
    /// for `subject`. Returns its card id and granting choice, so the retry
    /// performs the selected action and reports what actually happened.
    pub fn take_single_use_approval(
        &self,
        session: &SessionKey,
        subject: &str,
    ) -> Option<(String, String)> {
        let approval = lock(&self.registry).values_mut().find_map(|card| {
            if card.session != *session
                || card.subject != subject
                || card.kind == CardKind::UserBrowserSite
                || card.lifecycle.ended
                || card.lifecycle.dispatch_started
                || card.lifecycle.approval_taken
                || card.lifecycle.final_report.is_some()
            {
                return None;
            }
            let choice = card.lifecycle.approval.take()?;
            card.lifecycle.approval_taken = true;
            Some((card.elicitation_id.clone(), choice))
        });
        if approval.is_some() {
            if self.save().is_err() {
                if let Some((id, choice)) = &approval {
                    if let Some(card) = lock(&self.registry).get_mut(id) {
                        card.lifecycle.approval = Some(choice.clone());
                        card.lifecycle.approval_taken = false;
                    }
                }
                return None;
            }
            lock(&self.single_use)
                .approvals
                .remove(&(session.clone(), subject.to_string()));
            return approval;
        }
        None
    }

    fn record_single_use_approval(&self, card: &RaisedCard, choice_id: &str) {
        if let Some(raised) = lock(&self.registry).get_mut(&card.elicitation_id) {
            raised.lifecycle.approval = Some(choice_id.to_string());
        }
        lock(&self.single_use).approvals.insert(
            (card.session.clone(), card.subject.clone()),
            (card.elicitation_id.clone(), choice_id.to_string()),
        );
    }

    pub fn save(&self) -> Result<(), String> {
        let mut website = lock(&self.website);
        website.cleanup(&lock(&self.registry));
        self.save_with_website(&website)
    }

    fn save_with_website(&self, website: &WebsiteState) -> Result<(), String> {
        let mut unsaved = lock(&self.saving);
        if lock(&self.unavailable).is_some() {
            // Never save over a registry this build could not read.
            return Err("the stored registry could not be read; it is not overwritten".into());
        }
        let cards = {
            let mut registry = lock(&self.registry);
            prune_finished(&mut registry, website);
            self.store.as_ref().map(|_| {
                registry
                    .values()
                    .cloned()
                    .map(|mut card| {
                        // Older readers ignore the detach flag. Don't give a
                        // held card any saved authority they could use either.
                        card.discard_unproven_website_recovery();
                        card
                    })
                    .collect::<Vec<_>>()
            })
        };
        let saved = match (&self.store, cards) {
            (Some(store), Some(cards)) => store.save(&cards),
            _ => Ok(()),
        };
        *unsaved = saved.is_err();
        self.changed.notify_waiters();
        saved
    }

    /// Record that `elicitation_id`'s settlement has been acted on and its
    /// effect stored, then store the registry.
    ///
    /// Returns whether this call is the one that marked it: `Ok(false)` when
    /// it was already marked, or is not a card this desk holds. An error
    /// means the registry could not be stored, so the mark may not survive a
    /// restart and nothing that depends on it may be acknowledged.
    pub fn mark_applied(&self, elicitation_id: &str) -> Result<bool, String> {
        self.mark_applied_with_report(elicitation_id, None)
    }

    pub fn note_website_answer(&self, expected: &RaisedCard, record: &Record) {
        if record.state != CardState::Answered || expected.elicitation_id != record.elicitation_id {
            return;
        }
        if let Some(card) = lock(&self.registry)
            .get_mut(&expected.elicitation_id)
            .filter(|card| {
                website_kind(card.kind)
                    && card.kind == expected.kind
                    && card.session == expected.session
                    && card.subject == expected.subject
                    && card.grant_ids == expected.grant_ids
                    && !card.applied
                    && !card.lifecycle.answered
            })
        {
            card.lifecycle.answered = true;
            card.lifecycle.answer_choice = record.answered_choice_id.clone();
            card.lifecycle.settled_at_ms = record.raw.get("answered_at_ms").and_then(Value::as_u64);
            // The user-browser path marks the card applied before writing a
            // grant. An offered answer still unapplied here never reached the
            // store (for example, its site scope changed). An already applied
            // card with no website_effect must keep that field unset. The
            // agent browser writes in the opposite order, so only a decline
            // proves no write here for both browsers.
            let no_write = card.lifecycle.answer_choice.as_ref().is_some_and(|choice| {
                *choice == card.decline_id
                    || (card.kind == CardKind::UserBrowserSite && card.grant_ids.contains(choice))
            });
            if no_write && card.lifecycle.website_effect.is_none() {
                card.lifecycle.website_effect = Some(WebsiteEffect::NotApplied);
            }
        }
    }

    fn mark_applied_with_report(
        &self,
        elicitation_id: &str,
        report: Option<ExecutionReport>,
    ) -> Result<bool, String> {
        let flipped = match lock(&self.registry).get_mut(elicitation_id) {
            Some(card) if !card.applied => {
                if card.kind == CardKind::UserBrowserSite {
                    // Website settlement saves the receipt before it writes a
                    // grant. The generic marker only closes cards with no grant.
                    card.lifecycle.user_browser_grant = None;
                    card.lifecycle.user_browser_detached = false;
                }
                card.applied = true;
                card.lifecycle.program_waits = false;
                if card.lifecycle.final_report.is_none() {
                    card.lifecycle.final_report = report;
                }
                if card.lifecycle.answered
                    && card
                        .lifecycle
                        .answer_choice
                        .as_ref()
                        .is_some_and(|choice| !card.grant_ids.contains(choice))
                    && card.lifecycle.final_report.is_none()
                {
                    card.lifecycle.final_report = Some(ExecutionReport {
                        execution: Execution::ApprovedNotExecuted,
                        reason: Some(ExecutionReason::RefusedAtDispatch),
                    });
                }
                true
            }
            _ => false,
        };
        if let Err(error) = self.save() {
            if flipped {
                if let Some(card) = lock(&self.registry).get_mut(elicitation_id) {
                    card.applied = false;
                }
            }
            return Err(error);
        }
        Ok(flipped)
    }

    /// Save a final outcome before any network report. Waiting for an action is
    /// deliberately not final and must not call this method.
    pub fn finish_execution(
        &self,
        id: &str,
        execution: Execution,
        reason: Option<ExecutionReason>,
    ) -> Result<(), String> {
        if let Some(card) = lock(&self.registry).get_mut(id) {
            if card.lifecycle.final_report.is_none() {
                card.lifecycle.final_report = Some(ExecutionReport {
                    execution,
                    reason: (execution == Execution::ApprovedNotExecuted)
                        .then_some(reason)
                        .flatten(),
                });
                card.lifecycle.approval = None;
            }
        }
        self.save()
    }

    pub fn begin_execution(&self, id: &str) -> Result<(), String> {
        if let Some(card) = lock(&self.registry).get_mut(id) {
            card.lifecycle.dispatch_started = true;
            card.lifecycle.approval = None;
        }
        self.save()
    }

    pub fn claim_execution(&self, id: &str) -> Result<(), String> {
        if let Some(card) = lock(&self.registry).get_mut(id) {
            card.lifecycle.approval_taken = true;
            card.lifecycle.approval = None;
        }
        self.save()
    }

    pub fn has_pending_reports(&self) -> bool {
        lock(&self.registry).values().any(|card| {
            card.lifecycle.final_report.is_some()
                && !card.lifecycle.reported
                && !card.lifecycle.report_undeliverable
        })
    }

    pub fn take_lost_answer(&self, session: &SessionKey, subject: &str) -> bool {
        let found = lock(&self.registry)
            .values_mut()
            .find_map(|card| {
                if card.session == *session && card.subject == subject && card.lifecycle.answer_lost
                {
                    card.lifecycle.answer_lost = false;
                    Some(())
                } else {
                    None
                }
            })
            .is_some();
        if found {
            let _ = self.save();
        }
        found
    }

    /// Remove an ended session's cards and unused approvals from storage.
    /// No route to the consent service is opened: the session has ended, so
    /// it can no longer authorize such a route.
    pub fn forget_session(&self, session: &SessionKey) -> Result<(), String> {
        self.forget_chat(session, false)
    }

    fn forget_chat(&self, session: &SessionKey, agent_gone: bool) -> Result<(), String> {
        self.end_sessions(|owner| owner == session, agent_gone);
        lock(&self.single_use)
            .approvals
            .retain(|(owner, _), _| owner != session);
        self.save()
    }

    /// Remove the cards and unused approvals of every session of one session
    /// scope (`owner`, `scope_ref`) at an epoch below `epoch`, as
    /// [`Self::forget_session`] does for one session. A bind at a higher epoch
    /// means every lower epoch's session has ended, including those with no
    /// route still bound to say so. No route to the consent service is opened.
    pub fn forget_sessions_before(
        &self,
        owner: &str,
        scope_ref: &str,
        epoch: u64,
    ) -> Result<(), String> {
        let ended = |session: &SessionKey| session.precedes(owner, scope_ref, epoch);
        self.end_sessions(ended, false);
        lock(&self.single_use)
            .approvals
            .retain(|(session, _), _| !ended(session));
        self.save()
    }

    /// The agents that have a card here whose session hasn't ended.
    pub fn agents_with_cards(&self) -> BTreeSet<String> {
        lock(&self.registry)
            .values()
            .filter(|card| !card.lifecycle.ended)
            .filter_map(|card| card.lifecycle.agent_id.clone())
            .collect()
    }

    /// End the sessions in which cards were raised for an agent that no longer
    /// exists, as [`Self::forget_session`] does for one. A session that also
    /// has another agent's card is left alone. Returns how many cards were open.
    pub fn forget_agent(&self, agent: &str) -> Result<usize, String> {
        let (sessions, open) = {
            let registry = lock(&self.registry);
            let of = |card: &RaisedCard| card.lifecycle.agent_id.as_deref() == Some(agent);
            let mut sessions: BTreeSet<_> = registry
                .values()
                .filter(|card| of(card) && !card.lifecycle.ended)
                .map(|card| card.session.clone())
                .collect();
            for card in registry.values() {
                if card.lifecycle.agent_id.is_some() && !of(card) {
                    sessions.remove(&card.session);
                }
            }
            let open = registry
                .values()
                .filter(|card| of(card) && sessions.contains(&card.session))
                .filter(|card| !card.lifecycle.answered && !card.applied)
                .count();
            (sessions, open)
        };
        for session in &sessions {
            self.forget_chat(session, true)?;
        }
        // An earlier attempt can have ended them here and failed to save that.
        let unsaved = *lock(&self.saving);
        if unsaved {
            self.save()?;
        }
        Ok(open)
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn has_single_use_approvals(&self) -> bool {
        !lock(&self.single_use).approvals.is_empty()
    }

    fn end_sessions(&self, ended: impl Fn(&SessionKey) -> bool, agent_gone: bool) {
        let mut website = lock(&self.website);
        website.end_sessions(&ended);
        let mut registry = lock(&self.registry);
        let mut kept = BTreeSet::new();
        for card in registry.values_mut().filter(|card| ended(&card.session)) {
            if self.keep_after_chat(card, agent_gone) {
                kept.insert(card.elicitation_id.clone());
                continue;
            }
            card.lifecycle.ended = true;
            card.lifecycle.approval = None;
            if card.lifecycle.answered && card.lifecycle.final_report.is_none() {
                card.lifecycle.final_report = Some(ExecutionReport {
                    execution: if card.lifecycle.dispatch_started {
                        Execution::OutcomeUnknown
                    } else {
                        Execution::ApprovedNotExecuted
                    },
                    reason: if card.lifecycle.dispatch_started {
                        None
                    } else {
                        Some(ExecutionReason::SessionEnded)
                    },
                });
            }
        }
        let protected = website.protected(&registry);
        registry.retain(|id, card| {
            !ended(&card.session)
                || kept.contains(id)
                || protected.contains(id)
                || (card.lifecycle.answered && !card.lifecycle.reported)
        });
        website.cleanup(&registry);
    }

    pub fn forget(&self, ids: &[String]) {
        {
            let mut website = lock(&self.website);
            let mut registry = lock(&self.registry);
            let protected = website.protected(&registry);
            for id in ids {
                if !protected.contains(id) {
                    registry.remove(id);
                }
            }
            website.cleanup(&registry);
        }
        let _ = self.save();
    }
}

/// How many finished cards the registry keeps, newest first, so an answer
/// record the approval service's answer feed sends again is still recognised
/// as this desk's. Older finished cards are
/// dropped, which keeps the registry, and every save of it, bounded.
const FINISHED_CARDS_KEPT: usize = 32;

/// A card nothing will read, apply, acknowledge or report again: its answer
/// was applied and acknowledged (or its session ended), its execution report
/// was delivered or can never be, and it holds no unused single-use approval
/// or lost-answer notice.
fn finished(card: &RaisedCard) -> bool {
    let lifecycle = &card.lifecycle;
    let consumed = (card.applied && lifecycle.acked && !lifecycle.ack_owed) || lifecycle.ended;
    let reported = !lifecycle.answered || lifecycle.reported || lifecycle.report_undeliverable;
    consumed && reported && lifecycle.approval.is_none() && !lifecycle.answer_lost
}

/// Drop all but the newest `FINISHED_CARDS_KEPT` finished cards. Cards raised
/// by older builds carry no raise time and count as the oldest.
fn prune_finished(registry: &mut HashMap<String, RaisedCard>, website: &WebsiteState) {
    let mut done: Vec<(Option<u64>, String)> = registry
        .values()
        .filter(|card| finished(card))
        .map(|card| (card.lifecycle.raised_at_ms, card.elicitation_id.clone()))
        .collect();
    if done.len() <= FINISHED_CARDS_KEPT {
        return;
    }
    done.sort();
    let protected = website.protected(registry);
    for (_, id) in &done[..done.len() - FINISHED_CARDS_KEPT] {
        if !protected.contains(id) {
            registry.remove(id);
        }
    }
}

/// One open route to Cingulate, for the life of one held call, or of one pass
/// over the answers to all of this module's cards.
pub struct DeskSession<'a> {
    desk: &'a ConsentDesk,
    /// The call that opened the route. The module's own route has one only while
    /// an ability's call reads on it.
    live: Option<&'a LiveCall>,
    /// Set on the module's own route, which files no card and waits on none.
    own: Option<OwnPass<'a>>,
    route: Box<dyn CingulateRoute>,
}

pub(crate) struct MailCardAttempt<'a> {
    pub(crate) in_english: bool,
    pub(crate) retry_in_english: &'a mut bool,
    pub(crate) expires: tokio::time::Instant,
    pub(crate) reserve:
        &'a mut (dyn FnMut() -> Result<crate::ability_grants::mail_limit::Flight, Ending> + Send),
}

enum RaiseRequest<'a> {
    Ordinary(CardRequest),
    Grant {
        card: GrantCardRequest,
        store: &'a crate::agent_grants::AgentGrants,
        frozen_grant_ids: Option<&'a [String]>,
    },
}

/// What ended a held call's wait on its card.
enum Woke<C> {
    Read(Result<Record, CallError>),
    GiveUp,
    Cancelled(C),
    RouteClosed,
}

fn check_ability_turn_on(features: super::features::CingulateFeatures) -> Result<(), NoCard> {
    // The turn-on card cannot offer Allow without both consent-card-picks/v1
    // for the choices and card-presence/v1 for the person's device check.
    if !features.card_picks || !features.card_presence {
        return Err(NoCard::AbilityCardUnsupported);
    }
    Ok(())
}

impl DeskSession<'_> {
    /// The session that asks here. On the module's own route it can be one that
    /// no card has.
    pub(crate) fn session_key(&self) -> &SessionKey {
        self.live
            .map_or_else(|| own_cards::no_session(), LiveCall::session)
    }

    pub fn settlement_lock(&self) -> Arc<tokio::sync::Mutex<()>> {
        self.desk.settlement_lock(self.session_key())
    }

    pub(crate) fn agent_id(&self) -> Option<&str> {
        self.live?.agent_id()
    }

    pub fn is_held(&self) -> bool {
        self.live.is_some_and(LiveCall::is_held)
    }

    pub(crate) fn known_ids_for(&self, subject: &str) -> BTreeSet<String> {
        lock(&self.desk.registry)
            .values()
            .filter(|card| card.subject == subject)
            .map(|card| card.elicitation_id.clone())
            .collect()
    }

    /// Run before reading stores for an attended call that has no grant
    /// covering the ability's current reach and authority.
    pub fn check_ability_turn_on(&self) -> Result<(), NoCard> {
        check_ability_turn_on(super::features::negotiated(self.route.features()))
    }

    /// Whether Approvals decides if everyday cards ask for the device check.
    #[cfg(takeover_timed_approval_reviewed)]
    pub(crate) fn approvals_decides_device_check(&self) -> bool {
        super::features::negotiated(self.route.features()).card_check_setting
    }

    /// Whether an everyday card filed in this session demands the check
    /// itself, given our own older setting. Refuses if it must and Approvals
    /// can't ask. Refuses, too, if what Approvals offers couldn't be read:
    /// Approvals may decide by a setting of its own on these cards, and a card
    /// filed without knowing that would ask for less than the person chose
    /// there. The next call reads it again.
    ///
    /// The result belongs in the subject the card is filed under, so that a call
    /// joins only a card with the same demand.
    pub fn everyday_device_check(&self, setting: bool) -> Result<bool, Ending> {
        let features = self.route.features().ok_or(Ending::DeliveryFailed)?;
        let required = features.own_device_check(setting);
        self.check_device_presence(required)?;
        Ok(required)
    }

    fn check_device_presence(&self, required: bool) -> Result<(), Ending> {
        if required && !super::features::negotiated(self.route.features()).card_picks {
            return Err(Ending::NoCard(NoCard::DeviceCheckUnsupported));
        }
        Ok(())
    }

    pub fn delivered_grant_ids(&self, card: &CardDetails) -> Vec<String> {
        card.clone()
            .for_features(super::features::negotiated(self.route.features()))
            .grant_ids
    }

    async fn record(&mut self, method: &str, params: Value) -> Result<Record, CallError> {
        let result = self.route.call(method, params).await?;
        let received = self.desk.arrival_reading();
        let record = Record::parse(result)
            .ok_or(CallError::Transport { code: None })?
            .received_at(received);
        if let Some(card) = lock(&self.desk.registry).get_mut(&record.elicitation_id) {
            if !website_kind(card.kind) && record.state == CardState::Answered {
                card.lifecycle.answered = true;
                card.lifecycle.answer_choice = record.answered_choice_id.clone();
                if let Some(settled) = record.raw.get("answered_at_ms").and_then(Value::as_u64) {
                    card.lifecycle.settled_at_ms = Some(settled);
                }
            }
        }
        Ok(record)
    }

    /// What Approvals offers, as far as this route could read it.
    pub fn features(&self) -> Option<super::features::CingulateFeatures> {
        self.route.features()
    }

    pub fn supports_secret_use_approval(&self) -> bool {
        super::features::negotiated(self.route.features()).secret_use_approval
    }

    /// Raise a card that does not use the unified agent-grant store.
    pub async fn raise(&mut self, card: CardRequest, subject: &str) -> Result<String, Ending> {
        self.raise_inner(RaiseRequest::Ordinary(card), subject, None)
            .await
    }

    pub(crate) async fn raise_mail_turn_on(
        &mut self,
        card: CardRequest,
        subject: &str,
        attempt: MailCardAttempt<'_>,
    ) -> Result<String, Ending> {
        self.raise_inner(RaiseRequest::Ordinary(card), subject, Some(attempt))
            .await
    }

    /// Raise an agent-grant card unless its store needs pending-write recovery,
    /// and optionally detach it without waiting for the answer.
    pub async fn raise_grant(
        &mut self,
        card: GrantCardRequest,
        subject: &str,
        store: &crate::agent_grants::AgentGrants,
        detached: bool,
    ) -> Result<String, Ending> {
        let id = self
            .raise_inner(
                RaiseRequest::Grant {
                    card,
                    store,
                    frozen_grant_ids: None,
                },
                subject,
                None,
            )
            .await?;
        if detached {
            self.detach_raised(id).await
        } else {
            Ok(id)
        }
    }

    /// Raise a website grant card only if the negotiated choices still match
    /// the frozen offer and the grant store does not need recovery.
    pub async fn raise_with_grant_ids(
        &mut self,
        card: GrantCardRequest,
        subject: &str,
        grant_ids: &[String],
        store: &crate::agent_grants::AgentGrants,
    ) -> Result<String, Ending> {
        self.raise_inner(
            RaiseRequest::Grant {
                card,
                store,
                frozen_grant_ids: Some(grant_ids),
            },
            subject,
            None,
        )
        .await
    }

    /// Raise `card` about `subject` and remember it. Returns the card's
    /// elicitation id, the ask id the agent is given.
    async fn raise_inner(
        &mut self,
        request: RaiseRequest<'_>,
        subject: &str,
        mail: Option<MailCardAttempt<'_>>,
    ) -> Result<String, Ending> {
        let (card, grant) = match request {
            RaiseRequest::Ordinary(card) => (card.into_details(), None),
            RaiseRequest::Grant {
                card,
                store,
                frozen_grant_ids,
            } => (card.into_details(), Some((store, frozen_grant_ids))),
        };
        let Some(live) = self
            .live
            .filter(|live| self.own.is_none() && live.is_held())
        else {
            return Err(Ending::NoCard(NoCard::CallEnded));
        };
        let features = super::features::negotiated(self.route.features());
        let secret_use = card.kind == CardKind::SecretUse;
        let mut card = card.for_features(features);
        if card.kind == CardKind::AbilityTurnOn {
            check_ability_turn_on(features).map_err(Ending::NoCard)?;
            if !card.requires_device_check()
                || !card.params["card_picks"]["sections"]
                    .as_array()
                    .is_some_and(|s| !s.is_empty())
                || !card.params["picks_digest"].is_string()
                || card.params["dedup_key"] != subject
            {
                return Err(Ending::DeliveryFailed);
            }
        } else {
            self.check_device_presence(card.requires_device_check())?;
        }
        if secret_use && !features.secret_use_approval {
            return Err(Ending::NoCard(NoCard::SecretUseRefused(
                SecretUseRefusal::MissingCapability,
            )));
        }
        if let Some((store, frozen_grant_ids)) = grant {
            if frozen_grant_ids.is_some_and(|ids| ids != card.grant_ids) {
                return Err(Ending::DeliveryFailed);
            }
            // A pending write may have put the store into recovery after the offer
            // was prepared. Check at the only send, for held and detached cards.
            if let Some(remedy) = store.pending_recovery_remedy() {
                return Err(Ending::NoCard(NoCard::GrantStoreUnavailable { remedy }));
            }
        }
        let _filing = self.desk.begin_filing();
        let filed = if let Some(mail) = mail {
            if mail.in_english {
                card.drop_words();
            }
            let _reservation = (mail.reserve)()?;
            let filed = tokio::time::timeout_at(
                mail.expires,
                self.route.call(wire::CONSENT_REQUEST, card.params.clone()),
            )
            .await
            .map_err(|_| Ending::NoAnswer)?;
            *mail.retry_in_english = !mail.in_english
                && matches!(&filed, Err(CallError::Refused(refusal)) if refusal.words_incomplete())
                && card.drop_words();
            filed
        } else {
            let mut filed = self
                .route
                .call(wire::CONSENT_REQUEST, card.params.clone())
                .await;
            // A card in English is better for the person than none.
            if matches!(&filed, Err(CallError::Refused(refusal)) if refusal.words_incomplete())
                && card.drop_words()
            {
                filed = self
                    .route
                    .call(wire::CONSENT_REQUEST, card.params.clone())
                    .await;
            }
            filed
        };
        let result = filed.map_err(|error| match &error {
            CallError::Refused(refusal)
                if secret_use && refusal.code == RefusalCode::InvalidRequest =>
            {
                Ending::NoCard(NoCard::SecretUseRefused(SecretUseRefusal::InvalidRequest))
            }
            CallError::Refused(refusal)
                if secret_use && refusal.code == RefusalCode::RequestConflict =>
            {
                Ending::NoCard(NoCard::SecretUseRefused(SecretUseRefusal::RequestConflict))
            }
            CallError::Refused(refusal)
                if secret_use && refusal.code == RefusalCode::RequesterRefused =>
            {
                Ending::NoCard(NoCard::SecretUseRefused(SecretUseRefusal::RequesterRefused))
            }
            _ => Ending::of_refusal(&error),
        })?;
        let elicitation_id = result
            .get("elicitation_id")
            .and_then(Value::as_str)
            .ok_or(Ending::DeliveryFailed)?
            .to_string();
        if card.kind == CardKind::UserBrowserSite && !live.is_held() && !program::person_stopped() {
            return Err(Ending::NoCard(NoCard::CallEnded));
        }
        {
            let mut registry = lock(&self.desk.registry);
            if registry.get(&elicitation_id).is_some_and(|existing| {
                // Approvals can return the same pending card until a
                // withdrawal gets through. Never reopen it locally.
                existing.lifecycle.taken_back
                    || website_kind(card.kind)
                    || website_kind(existing.kind)
            }) {
                return Err(Ending::DeliveryFailed);
            }
            if let Some(existing) = registry
                .get(&elicitation_id)
                .filter(|_| card.kind == CardKind::AbilityTurnOn)
            {
                if !may_apply_from(existing, live)
                    || existing.kind != card.kind
                    || existing.subject != subject
                {
                    return Err(Ending::NoCard(NoCard::AbilityCardBusy));
                }
                // The original turn-on offer belongs to this registry entry.
                return Ok(elicitation_id);
            }
            // For a card that another call raised already, the person sees that call's text.
            #[cfg(target_os = "linux")]
            let enables_linux_accessibility = registry.get(&elicitation_id).map_or_else(
                || linux_accessibility::disclosed(card.kind, &card.params),
                |existing| existing.lifecycle.enables_linux_accessibility,
            );
            registry.insert(
                elicitation_id.clone(),
                RaisedCard {
                    elicitation_id: elicitation_id.clone(),
                    session: live.session().clone(),
                    kind: card.kind,
                    subject: subject.to_string(),
                    grant_ids: card.grant_ids,
                    decline_id: card.decline_id,
                    next_steps: card.next_steps,
                    applied: false,
                    lifecycle: CardLifecycle {
                        agent_id: live.agent_id().map(str::to_string),
                        deferred_use: card.kind.single_use()
                            || card.kind == CardKind::UserBrowserSite,
                        raised_at_ms: Some((self.desk.clock)()),
                        #[cfg(target_os = "linux")]
                        enables_linux_accessibility,
                        // Set with the card's first save, so a call that
                        // stops before it stored its hold still leaves the
                        // detach owed.
                        program_waits: program::accepts_held(),
                        #[cfg(windows)]
                        rebind_raise_sequence: (card.kind == CardKind::ProfileReidentification)
                            .then(|| {
                                REBIND_RAISE_SEQUENCE
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                            }),
                        ..Default::default()
                    },
                },
            );
        }
        // The save result is deliberately ignored: if it fails, the card is
        // missing from the stored registry and an answer arriving after a
        // restart would be ignored, but the card is raised either way, so an
        // answer given while this call waits is unaffected.
        let _ = self.desk.save();
        Ok(elicitation_id)
    }

    /// Raise `card` about `subject`, then detach it at once, without waiting
    /// on it: for cards asked ahead, whose call replies `consent_pending`
    /// straight away. Returns the elicitation id, the ask id the agent is
    /// given. The answer reaches the agent through Cingulate's notice and is
    /// applied on the session's next call.
    ///
    /// A card that could not be detached is withdrawn and the call ends
    /// [`Ending::DeliveryFailed`], since nothing would tell the agent it was
    /// answered. A card already settled by the time of the detach is returned
    /// like a detached one: its settlement waits in the answers feed for the
    /// next call.
    pub async fn raise_detached(
        &mut self,
        card: CardRequest,
        subject: &str,
    ) -> Result<String, Ending> {
        let elicitation_id = self.raise(card, subject).await?;
        self.detach_raised(elicitation_id).await
    }

    async fn detach_raised(&mut self, elicitation_id: String) -> Result<String, Ending> {
        match self.detach_or_withdraw(&elicitation_id).await? {
            Detach::Detached(_) | Detach::AlreadySettled(_) => Ok(elicitation_id),
            Detach::NotDetached => Err(Ending::DeliveryFailed),
        }
    }

    /// Wait on `elicitation_id` for at most `wait`, while also watching for
    /// the caller's cancellation and for the route the call arrived on
    /// unbinding.
    async fn wait_on<C>(
        &mut self,
        elicitation_id: &str,
        wait: Duration,
        cancelled: impl Future<Output = C>,
    ) -> Woke<C> {
        let _person_wait = cerebellum_core::person_wait::PersonWait::start();
        let Some(live) = self.live.filter(|_| self.own.is_none()) else {
            return Woke::RouteClosed;
        };
        let route_closed = async {
            while live.is_held() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        let timeout_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
        let waiting = self.record(
            wire::CONSENT_AWAIT,
            wire::await_params(elicitation_id, timeout_ms),
        );
        tokio::select! {
            read = tokio::time::timeout(wait.min(Duration::from_millis(wire::AWAIT_CAP_MS)), waiting) => match read { Ok(read) => Woke::Read(read), Err(_) => Woke::GiveUp },
            cancel = cancelled => Woke::Cancelled(cancel),
            () = route_closed => Woke::RouteClosed,
        }
    }

    /// Hold the call on the card for at most `park`, then either answer in
    /// the call or detach the card and report it pending.
    ///
    /// `cancelled` resolves when the caller cancels the call, saying whether
    /// the card is detached or withdrawn ([`LetGo`]). The route the call
    /// arrived on is watched too; its unbinding withdraws the card.
    ///
    /// A settlement returned here is not marked applied: the caller marks it
    /// with [`ConsentDesk::mark_applied`] once it has stored the effect, and
    /// only if it is the one that acts on it.
    pub async fn park(
        &mut self,
        elicitation_id: &str,
        park: Duration,
        cancelled: impl Future<Output = LetGo>,
    ) -> InCall {
        self.park_recording(elicitation_id, park, cancelled).await.0
    }

    pub async fn park_recording(
        &mut self,
        elicitation_id: &str,
        park: Duration,
        cancelled: impl Future<Output = LetGo>,
    ) -> (InCall, Option<Record>) {
        let (ended, record) = Box::pin(self.park_on_card(elicitation_id, park, cancelled)).await;
        match ended {
            // The answers feed may never list this card, and no answer can
            // come any more, so programs suspended on it are told now.
            InCall::Settled(ending @ (Ending::NoAnswer | Ending::Withdrawn)) => {
                program::end_program_holds(
                    elicitation_id,
                    if ending == Ending::Withdrawn {
                        ConsentEnding::Withdrawn
                    } else {
                        ConsentEnding::Expired
                    },
                );
                (InCall::Settled(ending), record)
            }
            InCall::Settled(ending)
                if record.is_none() && program::program_holds(elicitation_id) =>
            {
                (InCall::LeftToProgram(ending), None)
            }
            ended => (ended, record),
        }
    }

    async fn park_on_card(
        &mut self,
        elicitation_id: &str,
        park: Duration,
        cancelled: impl Future<Output = LetGo>,
    ) -> (InCall, Option<Record>) {
        let Some(card) = self.desk.raised(elicitation_id) else {
            // Never wait on, and never act on, a card this desk did not raise.
            // Being asked to is a defect on this side.
            return (InCall::Settled(Ending::DeliveryFailed), None);
        };
        if card.kind == CardKind::AbilityTurnOn && !self.reads(&card) {
            return (
                InCall::Settled(Ending::NoCard(NoCard::AbilityCardBusy)),
                None,
            );
        }
        let _ = cerebellum_core::call::CURRENT_CALL
            .try_with(|call| call.set_step(cerebellum_core::call::CallStep::Consent));
        let _waiting = Waiting::enter(self.desk, elicitation_id);
        if self
            .desk
            .raised(elicitation_id)
            .is_none_or(|card| self.desk.is_lost_to_a_call(&card))
        {
            return (InCall::Cancelled, None);
        }
        // Keep the timeout and cancellation futures out of the park future's
        // inline state so nested polling uses less of the route's stack.
        let woke = Box::pin(self.wait_on(elicitation_id, park, cancelled)).await;
        if program::person_stopped() && card.kind != CardKind::SecretUse {
            let record = Box::pin(self.stop_wait(elicitation_id)).await;
            if let Some(record) = record.filter(|record| Ending::of_record(record, &card).is_some())
            {
                let ending = Ending::of_record(&record, &card).unwrap();
                return (InCall::Settled(ending), Some(record));
            }
            return (InCall::Cancelled, None);
        }
        let read = match woke {
            Woke::Read(read) => read,
            Woke::GiveUp => return self.park_detach(&card).await,
            Woke::Cancelled(LetGo::Detach) => {
                Box::pin(self.detach_after_cancel(elicitation_id)).await;
                return (InCall::Cancelled, None);
            }
            Woke::Cancelled(LetGo::Stopping)
                if self.desk.reads_own_cards() && card.write().is_some() =>
            {
                let _ = self.detach_or_withdraw(elicitation_id).await;
                return (InCall::Cancelled, None);
            }
            Woke::Cancelled(LetGo::Withdraw | LetGo::Stopping) => {
                self.withdraw_unless_held(&card).await;
                return (InCall::Cancelled, None);
            }
            Woke::Cancelled(LetGo::MailEnded) => return (InCall::Cancelled, None),
            Woke::RouteClosed => {
                self.withdraw_unless_held(&card).await;
                return (InCall::RouteClosed, None);
            }
        };
        let record = match read {
            Ok(record) => record,
            Err(error) => return (InCall::Settled(Ending::of_refusal(&error)), None),
        };
        // An answer to another card says nothing about this one.
        if record.elicitation_id != card.elicitation_id {
            return (InCall::Settled(Ending::DeliveryFailed), None);
        }
        if let Some(ending) = Ending::of_record(&record, &card) {
            if matches!(ending, Ending::Granted { .. }) && self.desk.is_held_back(elicitation_id) {
                // The reader saves this older yes once the removals are read.
                let ask_id = elicitation_id.to_owned();
                return (InCall::Pending { ask_id }, None);
            }
            return (InCall::Settled(ending), Some(record));
        }
        self.park_detach(&card).await
    }

    async fn park_detach(&mut self, card: &RaisedCard) -> (InCall, Option<Record>) {
        let id = &card.elicitation_id;
        let state = match self.detach_or_withdraw(id).await {
            Ok(Detach::Detached(record)) => {
                let proof = (card.kind == CardKind::UserBrowserSite).then_some(record);
                return (InCall::Pending { ask_id: id.clone() }, proof);
            }
            Ok(Detach::AlreadySettled(record)) if record.elicitation_id == *id => {
                let ending = Ending::of_record(&record, card).unwrap_or(Ending::NoAnswer);
                return (InCall::Settled(ending), Some(record));
            }
            Ok(Detach::AlreadySettled(_)) => InCall::Settled(Ending::DeliveryFailed),
            Ok(Detach::NotDetached) => InCall::Settled(Ending::DeliveryFailed),
            Err(Ending::NoCard(NoCard::CallEnded)) if program::person_stopped() => {
                InCall::Cancelled
            }
            Err(ending) => InCall::Settled(ending),
        };
        (state, None)
    }

    /// User-browser calls use the same bounded wait and detach handoff as all
    /// other cards. The wait deadline is not the card's lifetime.
    pub async fn hold(
        &mut self,
        elicitation_id: &str,
        wait: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> InCall {
        self.hold_recording(elicitation_id, wait, cancelled).await.0
    }

    pub async fn hold_recording(
        &mut self,
        elicitation_id: &str,
        wait: Duration,
        cancelled: impl Future<Output = ()>,
    ) -> (InCall, Option<Record>) {
        let result = self
            .park_recording(elicitation_id, wait, async {
                cancelled.await;
                LetGo::Withdraw
            })
            .await;
        match result.0 {
            InCall::Settled(Ending::NoAnswer | Ending::Withdrawn) => {
                self.desk.forget(&[elicitation_id.to_string()]);
            }
            InCall::Cancelled | InCall::RouteClosed if !program::person_stopped() => {
                // This call still counts as the card's holder here, so a drain
                // pass cannot store the answer yet. Waiting for the session's
                // settlement lock lets a pass that read the card before it was
                // voided finish first; every later pass sees the voided card
                // and acknowledges its answer without granting.
                let settlement = self.settlement_lock();
                let _pass = settlement.lock().await;
                // A program that still waits for the card needs its intent.
                if !program::program_holds(elicitation_id) {
                    self.desk.void_grant_intent(elicitation_id);
                }
            }
            _ => {}
        }
        result
    }

    /// Mark the moment cerebellum stops holding the call on `elicitation_id`.
    ///
    /// Cingulate orders detach and settlement in one transaction, so exactly
    /// one of "settled while held" (returned here, to answer in the call) and
    /// "settled after detach" (notified to the agent) applies.
    pub async fn detach(&mut self, elicitation_id: &str) -> Result<Detach, Ending> {
        if self.person_stop_applies(elicitation_id) {
            return self
                .stop_wait(elicitation_id)
                .await
                .map(Detach::AlreadySettled)
                .ok_or(Ending::NoCard(NoCard::CallEnded));
        }
        self.send_detach(elicitation_id).await
    }

    fn person_stop_applies(&self, id: &str) -> bool {
        program::person_stopped()
            && self
                .desk
                .raised(id)
                .is_some_and(|card| card.kind != CardKind::SecretUse)
    }

    async fn send_detach(&mut self, elicitation_id: &str) -> Result<Detach, Ending> {
        let reply = self
            .record(wire::CONSENT_DETACH, wire::id_params(elicitation_id))
            .await;
        let detach = Detach::of_reply(reply)?;
        if matches!(detach, Detach::Detached(_)) {
            self.desk.note_program_card_detached(elicitation_id);
        }
        Ok(detach)
    }

    /// Detach `elicitation_id`, and withdraw it if it could not be detached:
    /// an open card nobody would hear the answer to must not stay on the
    /// person's phone.
    pub async fn detach_or_withdraw(&mut self, elicitation_id: &str) -> Result<Detach, Ending> {
        if self.person_stop_applies(elicitation_id) {
            return self
                .stop_wait(elicitation_id)
                .await
                .map(Detach::AlreadySettled)
                .ok_or(Ending::NoCard(NoCard::CallEnded));
        }
        self.detach_with_fallback(elicitation_id).await
    }

    /// The caller already holds the session's settlement lock.
    pub async fn detach_or_withdraw_locked(&mut self, id: &str) -> Result<Detach, Ending> {
        if self.person_stop_applies(id) {
            let calls = program::CALL_RECORDS.try_with(Arc::clone).ok();
            return self
                .stop_wait_locked(id, calls.as_deref())
                .await
                .map(Detach::AlreadySettled)
                .ok_or(Ending::NoCard(NoCard::CallEnded));
        }
        self.detach_with_fallback(id).await
    }

    async fn detach_with_fallback(&mut self, elicitation_id: &str) -> Result<Detach, Ending> {
        let detach = self.send_detach(elicitation_id).await?;
        if matches!(detach, Detach::NotDetached) {
            let _ = self.withdraw(elicitation_id).await;
        }
        Ok(detach)
    }

    pub async fn get(&mut self, elicitation_id: &str) -> Result<Record, Ending> {
        self.record(wire::CONSENT_GET, wire::id_params(elicitation_id))
            .await
            .map_err(|error| Ending::of_refusal(&error))
    }

    #[cfg(windows)]
    pub fn delivered_rebind_deadline_ms(&self, card: &CardDetails) -> Option<u64> {
        let features = super::features::negotiated(self.route.features());
        let wire_card = card.clone().for_features(features);
        let duration = wire_card.params.get("expires_in_ms")?.as_u64()?;
        // Start the local cutoff before sending the request so round-trip
        // delay cannot extend a finite deadline the person was shown.
        Some((self.desk.clock)().saturating_add(duration))
    }

    /// Withdraw a card cerebellum raised. A card that already settled keeps
    /// its settlement; withdrawal never reverses an answer.
    ///
    /// The desk forgets the card when it is withdrawn, and when Cingulate
    /// says it is not this session's or no longer exists
    /// (`elicitation_not_owner`, `elicitation_not_found`): no answer to it
    /// can ever be read, so nothing else would clear it from the registry.
    pub async fn withdraw(&mut self, elicitation_id: &str) -> Result<Record, Ending> {
        self.desk.note_taken_back(elicitation_id);
        self.send_withdraw(elicitation_id, false).await
    }

    /// With settlement held, retain only the acknowledgement of an answered
    /// Mail filing whose offer is gone. An unconfirmed withdrawal still
    /// leaves an open entry for a later consent cleanup pass to take back.
    pub(crate) async fn withdraw_mail_filing(&mut self, id: &str, retired: bool) {
        self.desk.note_taken_back(id);
        let Ok(Ok(record)) = tokio::time::timeout(
            program::PERSON_STOP_LIMIT,
            self.withdraw_record(id, program::person_stopped()),
        )
        .await
        else {
            return;
        };
        if record.elicitation_id != id {
            return;
        }
        match record.state {
            CardState::Withdrawn => self.forget_unanswerable(id),
            CardState::Answered if retired => {
                if let Some(card) = lock(&self.desk.registry).get_mut(id) {
                    card.applied = true;
                    card.lifecycle.answered = true;
                    card.lifecycle.ack_owed = true;
                }
                let _ = self.desk.save();
            }
            _ => {}
        }
    }

    /// Send the first withdrawal for a Stop already marked under the
    /// settlement lock. Only this reply can establish that an answer won.
    pub async fn send_person_stop(&mut self, id: &str) -> Result<Record, Ending> {
        let record = self.send_withdraw(id, true).await?;
        if record.elicitation_id == id && record.state == CardState::Answered {
            self.desk.restore_answer_before_stop(id);
        }
        Ok(record)
    }

    async fn send_withdraw(
        &mut self,
        elicitation_id: &str,
        person_stopped: bool,
    ) -> Result<Record, Ending> {
        match self.withdraw_record(elicitation_id, person_stopped).await {
            Ok(record) => {
                // A withdrawal never appears in the answers feed, so nothing
                // would ever clear it from the registry otherwise. A card that
                // settled first stays, for the feed to apply.
                if record.state == CardState::Withdrawn {
                    self.forget_unanswerable(elicitation_id);
                }
                Ok(record)
            }
            Err(error) => {
                if let CallError::Refused(refusal) = &error {
                    if matches!(refusal.code, RefusalCode::NotOwner | RefusalCode::NotFound) {
                        self.forget_unanswerable(elicitation_id);
                    }
                }
                Err(Ending::of_refusal(&error))
            }
        }
    }

    async fn withdraw_record(
        &mut self,
        id: &str,
        person_stopped: bool,
    ) -> Result<Record, CallError> {
        let mut params = wire::id_params(id);
        if person_stopped
            && self
                .features()
                .is_some_and(|features| features.withdraw_person_stopped)
        {
            params["reason"] = json!("person_stopped");
        }
        self.record(wire::CONSENT_WITHDRAW, params).await
    }

    /// Report what became of an answered card.
    pub async fn report_execution(
        &mut self,
        elicitation_id: &str,
        execution: Execution,
    ) -> Result<(), CallError> {
        self.report_execution_reason(elicitation_id, execution, None)
            .await
    }

    pub async fn report_execution_reason(
        &mut self,
        id: &str,
        execution: Execution,
        reason: Option<ExecutionReason>,
    ) -> Result<(), CallError> {
        self.desk
            .finish_execution(id, execution, reason)
            .map_err(|_| CallError::RegistryUnreadable)?;
        self.retry_reports().await;
        Ok(())
    }

    pub(crate) async fn record_ability_answer(&mut self, id: &str, saved: Option<bool>) {
        if let Some(card) = lock(&self.desk.registry).get_mut(id) {
            card.lifecycle.ack_owed = !card.lifecycle.acked;
        }
        if self
            .desk
            .mark_applied_with_report(id, saved.map(ability_report))
            .is_ok()
        {
            self.retry_reports_for(Some(id)).await;
        }
    }

    /// The outbox is driven by live route opens, not by a background timer.
    /// Read back an uncertain send before retrying: a lost response may have
    /// committed, and a completed execution report must never be overwritten.
    async fn retry_reports(&mut self) {
        self.retry_reports_for(None).await;
    }

    async fn retry_reports_for(&mut self, id: Option<&str>) {
        let _reporting = self.desk.reporting.lock().await;
        let cards: Vec<_> = lock(&self.desk.registry)
            .values()
            .filter(|card| {
                id.is_none_or(|id| id == card.elicitation_id)
                    && (card.kind != CardKind::AbilityTurnOn || card.applied)
                    && (self.own.is_some()
                        || self.live.is_some_and(|live| may_report_from(card, live)))
                    && card.lifecycle.final_report.is_some()
                    && !card.lifecycle.reported
                    && !card.lifecycle.report_undeliverable
            })
            .cloned()
            .collect();
        for card in cards {
            if self.desk.save().is_err() {
                return;
            }
            if card.lifecycle.settled_at_ms.is_some_and(|settled| {
                // Give reports left by an earlier process a full chance to
                // reach Approvals once this process is running again.
                (self.desk.clock)().saturating_sub(settled.max(self.desk.started_at_ms))
                    >= 24 * 60 * 60 * 1000
            }) {
                if let Some(current) = lock(&self.desk.registry).get_mut(&card.elicitation_id) {
                    current.lifecycle.report_undeliverable = true;
                }
                let _ = self.desk.save();
                continue;
            }
            let mut done = false;
            if card.lifecycle.report_attempted {
                match self
                    .record(wire::CONSENT_GET, wire::id_params(&card.elicitation_id))
                    .await
                {
                    Ok(record) if record.state == CardState::Answered => {
                        let sent = card
                            .lifecycle
                            .sent_report
                            .or(card.lifecycle.final_report)
                            .expect("pending report");
                        // A scope-end backstop is not necessarily our execution.
                        // Only our own payload confirms that a lost send committed.
                        done = record.raw.get("execution").and_then(Value::as_str)
                            == Some(sent.execution.as_str())
                            && record.raw.get("execution_reason").and_then(Value::as_str)
                                == sent.reason.map(ExecutionReason::as_str);
                    }
                    Ok(record) if record.state == CardState::Pending => continue,
                    Ok(_) => {
                        if let Some(current) =
                            lock(&self.desk.registry).get_mut(&card.elicitation_id)
                        {
                            current.lifecycle.report_undeliverable = true;
                        }
                        let _ = self.desk.save();
                        continue;
                    }
                    Err(CallError::Refused(refusal)) if refusal.code == RefusalCode::NotFound => {
                        if let Some(current) =
                            lock(&self.desk.registry).get_mut(&card.elicitation_id)
                        {
                            current.lifecycle.report_undeliverable = true;
                        }
                        let _ = self.desk.save();
                        continue;
                    }
                    Err(_) => continue,
                }
            }
            if !done {
                if !card.lifecycle.answered {
                    continue;
                }
                if let Some(current) = lock(&self.desk.registry).get_mut(&card.elicitation_id) {
                    current.lifecycle.report_attempted = true;
                }
                if self.desk.save().is_err() {
                    continue;
                }
                let report = card.lifecycle.final_report.expect("selected final report");
                let reason = super::features::negotiated(self.route.features())
                    .no_expiry
                    .then_some(report.reason)
                    .flatten();
                if let Some(current) = lock(&self.desk.registry).get_mut(&card.elicitation_id) {
                    current.lifecycle.sent_report = Some(ExecutionReport {
                        execution: report.execution,
                        reason,
                    });
                }
                if self.desk.save().is_err() {
                    continue;
                }
                let reply = self
                    .record(
                        wire::CONSENT_REPORT_EXECUTION,
                        wire::report_execution_with_reason(
                            &card.elicitation_id,
                            report.execution,
                            reason,
                        ),
                    )
                    .await;
                match classify_report_delivery(&reply, card.lifecycle.acked) {
                    ReportDelivery::Delivered => done = true,
                    ReportDelivery::Undeliverable => {
                        if let Some(current) =
                            lock(&self.desk.registry).get_mut(&card.elicitation_id)
                        {
                            current.lifecycle.report_undeliverable = true;
                        }
                        let _ = self.desk.save();
                    }
                    ReportDelivery::Retry => {}
                }
            }
            if done {
                if let Some(current) = lock(&self.desk.registry).get_mut(&card.elicitation_id) {
                    current.lifecycle.reported = true;
                }
                if self.desk.save().is_err() {
                    if let Some(current) = lock(&self.desk.registry).get_mut(&card.elicitation_id) {
                        current.lifecycle.reported = false;
                    }
                }
            }
        }
    }

    /// Apply every settlement in the answers feed that answers a card this
    /// session raised, then acknowledge the feed.
    ///
    /// `apply` receives the card, its record and its ending, and must make
    /// the effect durable before returning [`Apply::Applied`]; it returns
    /// [`Apply::NoRecord`] when the flow holds nothing the effect could be
    /// applied to. The feed is acknowledged only after every settlement read
    /// is marked in the stored registry, either way. A single-use card's
    /// (login import or capture, see `CardKind::single_use`) approval is
    /// also recorded here, but only when it was applied, so the agent's next
    /// call of the same tool with the same arguments can take it with
    /// [`ConsentDesk::take_single_use_approval`] and act on it once.
    pub async fn drain_answers(
        &mut self,
        apply: &mut (dyn FnMut(&RaisedCard, &Record, &Ending) -> Result<Apply, ApplyFailed> + Send),
    ) -> Result<DrainReport, Ending> {
        self.drain_answers_recording(apply, &mut |_, _| Ok(()))
            .await
    }

    /// Store a held call's late answer after its grant is durable and before
    /// acknowledging Cingulate. A failed custody write leaves the feed readable
    /// on the next live inbound call, including cards already marked applied.
    pub(crate) async fn drain_answers_recording(
        &mut self,
        apply: &mut (dyn FnMut(&RaisedCard, &Record, &Ending) -> Result<Apply, ApplyFailed> + Send),
        stored: &mut (dyn FnMut(&RaisedCard, &Ending) -> Result<(), ApplyFailed> + Send),
    ) -> Result<DrainReport, Ending> {
        self.drain_answers_with_ability(apply, stored, None, None)
            .await
    }

    pub(crate) async fn drain_answers_with_ability(
        &mut self,
        apply: &mut (dyn FnMut(&RaisedCard, &Record, &Ending) -> Result<Apply, ApplyFailed> + Send),
        stored: &mut (dyn FnMut(&RaisedCard, &Ending) -> Result<(), ApplyFailed> + Send),
        ability: Option<&dyn AbilityAnswers>,
        enclosures: Option<&dyn Enclosures>,
    ) -> Result<DrainReport, Ending> {
        let mut report = DrainReport::default();
        let mut seen = Vec::new();
        // A taken-back, already settled turn-on has nothing to apply, even
        // after restart. A complete feed can acknowledge it without its row.
        let mut retired_turn_ons: Vec<_> = lock(&self.desk.registry)
            .values()
            .filter(|card| retired_turn_on_owes_ack(card) && self.reads(card))
            .map(|card| card.elicitation_id.clone())
            .collect();
        let mut since = 0;
        let mut can_ack = true;
        let mut website_walk = WebsiteWalk::new();
        let mut website_records = Vec::new();
        let mut final_cursor = None;
        #[cfg(target_os = "linux")]
        let mut accessibility_tried = false;
        let cursor = loop {
            let mut records = if final_cursor.is_some() {
                std::mem::take(&mut website_records)
            } else {
                let raw = self
                    .route
                    .call(
                        wire::CONSENT_ANSWERS,
                        if self.own.is_some() {
                            wire::own_answers_params(since)
                        } else {
                            wire::answers_params(since)
                        },
                    )
                    .await
                    .map_err(|error| Ending::of_refusal(&error))?;
                // One arrival reading for the whole page, taken before any of
                // its records is parsed or applied. Website records keep it
                // while they wait for the rest of the walk.
                let received = self.desk.arrival_reading();
                let mut page = wire::AnswersPage::parse(&raw).ok_or(Ending::DeliveryFailed)?;
                page.records = page
                    .records
                    .into_iter()
                    .map(|record| record.received_at(received))
                    .collect();
                if page.unread > 0 {
                    report.unread += page.unread;
                    self.desk
                        .unread_answers
                        .fetch_add(page.unread as u64, std::sync::atomic::Ordering::Relaxed);
                    can_ack = false;
                    website_walk.discontinuity();
                }
                match page.continuation {
                    Some(next) if next > since => since = next,
                    Some(_) => return Err(Ending::DeliveryFailed),
                    None => final_cursor = Some(page.cursor),
                }
                // Look at the whole walk before relying on order. A duplicate
                // on a later page invalidates an otherwise plausible prefix.
                let mut other = Vec::new();
                for record in page.records {
                    if website_walk.observe(&record, self.desk, |card| self.reads(card)) {
                        website_records.push(record);
                    } else {
                        other.push(record);
                    }
                }
                other
            };
            let applying_websites = final_cursor.is_some() && website_records.is_empty();
            for record in &mut records {
                let mut card = self
                    .desk
                    .raised(&record.elicitation_id)
                    .filter(|card| self.reads(card));
                // A session's own pass holds its lock already. Here the cards
                // belong to many sessions.
                let _settling = match card.as_ref().filter(|_| self.own.is_some()) {
                    Some(found) => {
                        let settling = self.desk.settlement_lock(&found.session);
                        let settling = settling.lock_owned().await;
                        card = self.desk.raised(&record.elicitation_id);
                        Some(settling)
                    }
                    None => None,
                };
                let Some(card) = card else {
                    if self.own.is_some() && self.desk.is_filing() {
                        // It can be the card that is being filed right now.
                        can_ack = false;
                    }
                    if let Some(other) = self.desk.raised(&record.elicitation_id) {
                        if !other.lifecycle.ended {
                            can_ack = false;
                        }
                    }
                    report.ignored.push(record.elicitation_id.clone());
                    continue;
                };
                let turn_on = card.kind == CardKind::AbilityTurnOn;
                let website = website_kind(card.kind);
                if turn_on
                    && !card.lifecycle.ended
                    && !card.lifecycle.taken_back
                    && !(self.own.is_some()
                        && self.live.is_none()
                        && self.desk.is_lost_to_a_call(&card))
                    && (ability.is_none_or(|ability| ability.provisional(&card))
                        || !self.live.is_some_and(|live| may_apply_from(&card, live)))
                {
                    // This call cannot settle ability cards, and must not
                    // consume their answers while draining other kinds.
                    can_ack &= card.lifecycle.acked;
                    continue;
                }
                if report.failed.contains(&card.elicitation_id) {
                    continue;
                }
                let mut void = self.is_void(&card, record);
                let mut _admitted = None;
                let mut nobody_waits = false;
                if let Some(pass) = self.own.filter(|_| !card.applied && !void) {
                    // A call that waits on the card is the first to use its
                    // answer. Only it can use one that allows a single action.
                    if self.desk.waited_on(&card.elicitation_id) {
                        can_ack = false;
                        report.waiting.push(card.elicitation_id.clone());
                        continue;
                    }
                    nobody_waits = pass.nobody_waits(&card, self.live);
                    let admitted = pass.admit(&card, record);
                    let after_removals = matches!(admitted, Admitted::AfterRemovals);
                    self.desk.hold_back(&card.elicitation_id, after_removals);
                    match admitted {
                        Admitted::Now(hold) => _admitted = hold,
                        Admitted::Later | Admitted::AfterRemovals => {
                            report.failed.push(card.elicitation_id.clone());
                            continue;
                        }
                        Admitted::Never => void = true,
                    }
                }
                seen.push(card.elicitation_id.clone());
                if card.kind == CardKind::UserBrowserSite
                    && website_walk.duplicate(&card.elicitation_id)
                {
                    self.desk.void_grant_intent(&card.elicitation_id);
                }
                if record.state == CardState::Expired
                    && record.raw.get("settled_at").is_some()
                    && record.raw.get("options").is_none()
                {
                    if let Some(current) = lock(&self.desk.registry).get_mut(&card.elicitation_id) {
                        current.lifecycle.answer_lost = true;
                        current.lifecycle.approval = None;
                    }
                }
                if !website && record.state == CardState::Answered {
                    if let Some(current) = lock(&self.desk.registry).get_mut(&card.elicitation_id) {
                        current.lifecycle.answered = true;
                        current.lifecycle.answer_choice = record.answered_choice_id.clone();
                        current.lifecycle.settled_at_ms =
                            record.raw.get("answered_at_ms").and_then(Value::as_u64);
                    }
                }
                if card.applied {
                    if retired_turn_on_owes_ack(&card) {
                        retired_turn_ons.push(card.elicitation_id.clone());
                    }
                    if let Some(ending) = Ending::of_record(record, &card).filter(|ending| {
                        !turn_on
                            && !(agent_website_kind(card.kind)
                                && matches!(ending, Ending::Granted { .. })
                                && card.lifecycle.final_report.as_ref().is_some_and(|report| {
                                    report.execution == Execution::ApprovedNotExecuted
                                }))
                    }) {
                        if stored(&card, &ending).is_err() {
                            report.failed.push(card.elicitation_id.clone());
                        }
                    }
                    continue;
                }
                if let Some(enclosures) = enclosures
                    .filter(|_| website && !void && !website_walk.duplicate(&card.elicitation_id))
                {
                    enclosures.take_in(&card, record).await;
                    // A Stop can mark the card while this pass holds the
                    // settlement lock and waits for the signed permissions.
                    void |= self
                        .desk
                        .raised(&card.elicitation_id)
                        .is_some_and(|card| card.lifecycle.taken_back);
                }
                let record = &*record;
                let Some(ending) = Ending::of_record(record, &card) else {
                    continue;
                };
                let result = if void {
                    // The flow only hears that its card is over. An ability's
                    // card has none here.
                    let told = if turn_on {
                        Ok(Apply::NoRecord)
                    } else {
                        apply(&card, record, &Ending::Withdrawn)
                    };
                    told.map(|_| (Apply::NoRecord, None))
                } else if let Some(ability) = ability.filter(|_| turn_on) {
                    if matches!(ending, Ending::Granted { .. }) {
                        let saved = match ability.allow(self, &card).await {
                            Ok(None) => {
                                seen.pop();
                                can_ack &= card.lifecycle.acked;
                                continue;
                            }
                            Ok(Some(saved)) => Ok(saved),
                            Err(error) => Err(error),
                        };
                        saved.map(|saved| {
                            (
                                if saved {
                                    Apply::Applied
                                } else {
                                    Apply::NoRecord
                                },
                                Some(ability_report(saved)),
                            )
                        })
                    } else {
                        ability.non_allow(&card).map(|()| (Apply::NoRecord, None))
                    }
                } else if website {
                    let application = if agent_website_kind(card.kind)
                        && website_walk.duplicate(&card.elicitation_id)
                    {
                        &Ending::DeliveryFailed
                    } else {
                        &ending
                    };
                    website_walk
                        .applying(&card.elicitation_id, || apply(&card, record, application))
                        .map(|applied| (applied, None))
                } else {
                    // A 30-minute choice runs from the person's answer, not
                    // from this later drain (see `answer_time`).
                    applying_recorded(record, card.lifecycle.raised_at_ms, || {
                        apply(&card, record, &ending)
                    })
                    .map(|applied| (applied, None))
                };
                let (applied, execution) = match result {
                    Ok(result) => result,
                    Err(ApplyFailed(_)) => {
                        report.failed.push(card.elicitation_id.clone());
                        continue;
                    }
                };
                let mut nobody_left = None;
                // Whoever waits for this answer hears that it allows nothing, whether the
                // removal was found before the answer was applied or only then.
                let (applied, ending) = match (applied, ending) {
                    (Apply::RemovedSince, Ending::Granted { choice_id }) => {
                        (Apply::NoRecord, Ending::Declined { choice_id })
                    }
                    (Apply::RemovedSince, ending) => (Apply::NoRecord, ending),
                    (_, Ending::Granted { choice_id }) if void => {
                        if card.lifecycle.ended || card.lifecycle.chat_over {
                            nobody_left = Some(ExecutionReport {
                                execution: Execution::ApprovedNotExecuted,
                                reason: Some(ExecutionReason::SessionEnded),
                            });
                        }
                        (Apply::NoRecord, Ending::Declined { choice_id })
                    }
                    unchanged => unchanged,
                };
                let execution = nobody_left.or(execution);

                let failed_agent_website = agent_website_kind(card.kind)
                    && applied == Apply::NoRecord
                    && matches!(ending, Ending::Granted { .. });
                let execution = if failed_agent_website {
                    Some(ExecutionReport {
                        execution: Execution::ApprovedNotExecuted,
                        reason: Some(ExecutionReason::TargetGone),
                    })
                } else {
                    execution
                };
                #[cfg(any(windows, test, permission_fixtures))]
                let execution = if applied == Apply::RefusedAtDispatch
                    && record.state == CardState::Answered
                    && matches!(ending, Ending::Granted { .. })
                {
                    Some(ExecutionReport {
                        execution: Execution::ApprovedNotExecuted,
                        reason: Some(ExecutionReason::RefusedAtDispatch),
                    })
                } else {
                    execution
                };
                let execution = if nobody_waits
                    && execution.is_none()
                    && applied == Apply::Applied
                    && matches!(&ending, Ending::Granted { choice_id } if choice_id != "allow_once")
                {
                    Some(ExecutionReport {
                        execution: Execution::ApprovedNotExecuted,
                        reason: Some(ExecutionReason::NobodyWaits),
                    })
                } else {
                    execution
                };
                if applied == Apply::Applied
                    // The site adapter publishes its own grant. A retry must
                    // use that live permission, not replay the card's answer.
                    && card.kind != CardKind::UserBrowserSite
                    && (card.kind.single_use() || card.lifecycle.deferred_use)
                {
                    if let Ending::Granted { choice_id } = &ending {
                        self.desk.record_single_use_approval(&card, choice_id);
                    }
                }
                // Owed until the feed is acknowledged; the applied mark's save
                // below stores this too.
                if website {
                    self.desk.note_website_answer(&card, record);
                }
                if let Some(current) = lock(&self.desk.registry).get_mut(&card.elicitation_id) {
                    current.lifecycle.ack_owed = true;
                }
                let marked = match self
                    .desk
                    .mark_applied_with_report(&card.elicitation_id, execution)
                {
                    Ok(marked) => marked,
                    Err(_) => {
                        report.failed.push(card.elicitation_id.clone());
                        continue;
                    }
                };
                #[cfg(not(target_os = "linux"))]
                let _ = marked;
                #[cfg(target_os = "linux")]
                if marked
                    && !accessibility_tried
                    && linux_accessibility::approves_switch(&card, &ending)
                {
                    // Several yeses in one feed all allow the same setting.
                    // A desktop that doesn't answer gets one deadline, not one per card.
                    accessibility_tried = true;
                    linux_accessibility::apply().await;
                }
                #[cfg(takeover_timed_approval_reviewed)]
                let kept_for_later = applied == Apply::KeptForLaterCalls;
                #[cfg(not(takeover_timed_approval_reviewed))]
                let kept_for_later = false;
                if (turn_on || execution.is_some()) && record.state == CardState::Answered {
                    self.retry_reports_for(Some(&card.elicitation_id)).await;
                }
                if !turn_on && !failed_agent_website {
                    let saved = website
                        .then(|| self.desk.raised(&card.elicitation_id))
                        .flatten();
                    if stored(saved.as_ref().unwrap_or(&card), &ending).is_err() {
                        report.failed.push(card.elicitation_id.clone());
                        continue;
                    }
                }
                if record.state == CardState::Answered && matches!(ending, Ending::Declined { .. })
                {
                    let _ = self.desk.finish_execution(
                        &card.elicitation_id,
                        Execution::ApprovedNotExecuted,
                        Some(ExecutionReason::RefusedAtDispatch),
                    );
                } else if record.state == CardState::Answered
                    && applied == Apply::NoRecord
                    && !turn_on
                {
                    let _ = self.desk.finish_execution(
                        &card.elicitation_id,
                        Execution::ApprovedNotExecuted,
                        Some(ExecutionReason::TargetGone),
                    );
                } else if matches!(card.kind, CardKind::AppControl | CardKind::Takeover)
                    && !kept_for_later
                    && matches!(&ending, Ending::Granted { choice_id } if choice_id == "allow_once")
                {
                    // The drain is not an action holder. A one-call permission
                    // cannot dispatch there or be lent to another waiting call.
                    let _ = self.desk.finish_execution(
                        &card.elicitation_id,
                        Execution::ApprovedNotExecuted,
                        Some(ExecutionReason::RefusedAtDispatch),
                    );
                } else if record.state == CardState::Answered
                    && matches!(
                        card.kind,
                        CardKind::ProfileReidentification | CardKind::StuckProfileClearance
                    )
                    && applied == Apply::Applied
                    && matches!(ending, Ending::Granted { .. })
                {
                    let _ =
                        self.desk
                            .finish_execution(&card.elicitation_id, Execution::Executed, None);
                }
                match applied {
                    Apply::Applied => report.applied.push(card.elicitation_id.clone()),
                    #[cfg(takeover_timed_approval_reviewed)]
                    Apply::KeptForLaterCalls => report.applied.push(card.elicitation_id.clone()),
                    Apply::NoRecord | Apply::RemovedSince => {
                        report.without_effect.push(card.elicitation_id.clone())
                    }
                    #[cfg(any(windows, test, permission_fixtures))]
                    Apply::RefusedAtDispatch => {
                        report.without_effect.push(card.elicitation_id.clone())
                    }
                }
            }
            if let Some(cursor) = final_cursor.filter(|_| applying_websites) {
                break cursor;
            }
        };
        // The cursor covers the entire walk, not just the cards saved here.
        // Leave it unacknowledged so a failed card comes back on the next call.
        if can_ack
            && report.failed.is_empty()
            && self
                .route
                .call(
                    wire::CONSENT_ACK,
                    if self.own.is_some() {
                        wire::own_ack_params(cursor)
                    } else {
                        wire::ack_params(cursor)
                    },
                )
                .await
                .is_ok()
        {
            report.acked = Some(cursor);
            {
                let mut registry = lock(&self.desk.registry);
                for id in retired_turn_ons {
                    if registry.get(&id).is_some_and(retired_turn_on_owes_ack) {
                        registry.remove(&id);
                    }
                }
            }
            for id in seen {
                let mut registry = lock(&self.desk.registry);
                if let Some(card) = registry.get_mut(&id) {
                    card.lifecycle.acked = true;
                    card.lifecycle.ack_owed = false;
                    if card.kind == CardKind::AbilityTurnOn {
                        drop(registry);
                        if let Some(ability) = ability {
                            ability.acknowledged(&id);
                        }
                    }
                }
            }
            let _ = self.desk.save();
        }
        Ok(report)
    }
}

fn retired_turn_on_owes_ack(card: &RaisedCard) -> bool {
    card.kind == CardKind::AbilityTurnOn
        && card.applied
        && card.lifecycle.taken_back
        && card.lifecycle.answered
        && card.lifecycle.ack_owed
}

/// The reply a call gives when it stops holding an unsettled card. A card is
/// reported pending only once `consent.detach` detached it (see
/// [`Detach::Detached`]), so Cingulate's notice will wake the agent when it
/// settles, or once the call is held for a program that resumes on the answer.
pub fn pending_reply(ask_id: &str) -> Value {
    let remedy = "The person has been asked and hasn't answered yet. You'll be woken when they \
                  answer; then call this tool again with the same arguments.";
    json!({"outcome": "consent_pending", "ask_id": ask_id, "remedy": remedy})
}

/// The instruction for the agent after the operator chose `choice_id`, which
/// belongs on cerebellum's reply and never on the card.
pub fn next_step_for(card: &RaisedCard, choice_id: &str) -> Option<String> {
    card.next_steps.get(choice_id).cloned()
}
