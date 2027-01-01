//! Host-neutral reads through the source lease.

use std::{collections::BTreeSet, sync::Arc};

pub use cerebellum_ability::page::ScopeChoice;
use cerebellum_ability::{
    filter::{retain_in_scope, scoped_get, TaggedItem},
    page::build_page,
    time::{ReminderDue, SourceTimeZone},
    BoundScope, Item, Token, ValidatedArgs,
};
use serde_json::Value;

#[cfg(any(test, ability_fixtures))]
use {cerebellum_ability::page::build_choices_page, serde_json::Map};

use super::{AbilityPlane, Availability, Refusal, StatusSource};
use crate::{
    ability::call::AbilityCall,
    ability_grants::card_picks::PickRequest,
    ability_source::{SourceLease, SourceOutcome},
};

pub enum ReadReply {
    Wire(Value),
    OfferChoices(Vec<ScopeChoice>),
    /// The store can be offered; nothing in it was read.
    OfferReady,
}

pub type ReadResult = Result<Option<ReadReply>, Refusal>;

pub struct SourceRead {
    /// All currently existing containers, including empty ones. Check every
    /// bound id before inspecting items, so a stale scope cannot yield a partial page.
    pub containers: BTreeSet<String>,
    /// Required for every events/reminders list and get, even an empty read.
    pub time_zone: Option<String>,
    pub records: Vec<SourceRecord>,
    /// Contacts, events and reminders from bound containers that couldn't be
    /// read, counted before filtering or paging because their fields and sort
    /// keys are unknown. Every page of a list therefore carries the same count.
    pub omitted: usize,
}

pub struct SourceRecord {
    pub tagged: TaggedItem,
    /// A source's floating/date-only due value. Already-resolved reminder
    /// instants may instead be carried in the item's due_ms.
    pub reminder_due: Option<ReminderDue>,
}

/// Unlike the shared source factory, a request-local session need not be Send
/// or Sync. Its interfaces never leave the blocking thread that opened it.
pub(super) trait ReadAccess {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()>;
    fn choices(&self, token: Token) -> Result<Vec<ScopeChoice>, Refusal>;
    fn choices_with_saved(
        &self,
        token: Token,
        saved: &[String],
    ) -> Result<Vec<ScopeChoice>, Refusal> {
        let _ = saved;
        self.choices(token)
    }
    fn read(
        &self,
        token: Token,
        op: &str,
        args: &ValidatedArgs,
        scope: &BoundScope,
    ) -> Result<SourceRead, Refusal>;
}

impl<S: StatusSource + ?Sized> ReadAccess for S {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        StatusSource::status(self, tokens)
    }

    fn choices(&self, token: Token) -> Result<Vec<ScopeChoice>, Refusal> {
        StatusSource::choices(self, token)
    }

    fn choices_with_saved(
        &self,
        token: Token,
        saved: &[String],
    ) -> Result<Vec<ScopeChoice>, Refusal> {
        StatusSource::choices_with_saved(self, token, saved)
    }

    fn read(
        &self,
        token: Token,
        op: &str,
        args: &ValidatedArgs,
        scope: &BoundScope,
    ) -> Result<SourceRead, Refusal> {
        StatusSource::read(self, token, op, args, scope)
    }
}

pub struct ReadRequest {
    pub(crate) token: Token,
    pub(crate) operation: ReadOperation,
    pub(crate) gate: Arc<dyn AbilityCall>,
    pub(super) stage: ReadStage,
    pub(super) _flight: Option<crate::ability_grants::mail_limit::Flight>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReadStage {
    Complete,
    Preflight,
    Data,
}

#[cfg_attr(notes_reviewed, derive(Clone))]
pub(crate) enum ReadOperation {
    Preflight,
    #[cfg(any(test, ability_fixtures))]
    Setup,
    #[cfg(any(test, ability_fixtures))]
    Choices {
        key: String,
        limit: Option<usize>,
        cursor: Option<String>,
    },
    OfferChoices {
        request: PickRequest,
        /// Address ids already granted, which the listing always includes.
        saved: Vec<String>,
    },
    /// The same check that comes before `OfferChoices`, setup included, but
    /// without listing anything.
    OfferReady(PickRequest),
    Call {
        op: String,
        args: ValidatedArgs,
        scope: BoundScope,
    },
}

#[cfg(any(test, ability_fixtures))]
impl ReadOperation {
    pub(super) fn choices(params: &Map<String, Value>) -> Self {
        Self::Choices {
            key: params["key"]
                .as_str()
                .expect("validated choices key")
                .into(),
            limit: params
                .get("limit")
                .map(|v| v.as_u64().expect("validated limit") as usize),
            cursor: params
                .get("cursor")
                .map(|v| v.as_str().expect("validated cursor").into()),
        }
    }
}

impl AbilityPlane {
    /// Serving uses the position already held by the caller's source lease.
    pub(super) async fn serve(&self, lease: &mut SourceLease, request: ReadRequest) -> ReadResult {
        #[cfg(notes_reviewed)]
        if request.token == Token::Notes {
            let source = crate::notes_port::source()?;
            let deadline = lease.source_deadline().into_std();
            return match lease.request(source, (request, deadline)).await {
                SourceOutcome::Completed(reply) => reply,
                SourceOutcome::Discarded(_) | SourceOutcome::Stopped => Ok(None),
                SourceOutcome::TimedOut => Err(Refusal::NotesUnresponsive),
                SourceOutcome::WorkerFailed => Err(Refusal::SourceFailed),
            };
        }
        if let Some(helpers) = &self.helpers {
            return super::helper::serve(helpers, lease, request).await;
        }
        match lease.request(self.source.clone(), request).await {
            SourceOutcome::Completed(reply) => reply,
            SourceOutcome::Discarded(_) | SourceOutcome::Stopped => Ok(None),
            SourceOutcome::TimedOut => Err(Refusal::SourceTimeout),
            SourceOutcome::WorkerFailed => Err(Refusal::SourceFailed),
        }
    }
}

/// Preflight and data access share one blocking closure and one source deadline.
/// No session or thread-affine source handle crosses back to the async handler.
pub(super) fn read(source: &dyn StatusSource, request: ReadRequest) -> ReadResult {
    source.request(request)
}

pub(super) fn read_inner(source: &(impl ReadAccess + ?Sized), request: ReadRequest) -> ReadResult {
    if request.gate.stopped() {
        return Ok(None);
    }
    let token = request.token;
    if request.stage == ReadStage::Data {
        return read_available(source, token, request.operation)
            .map(|value| Some(ReadReply::Wire(value)));
    }
    let tokens: &'static [Token] = match token {
        Token::Calendar => &[Token::Calendar],
        Token::Reminders => &[Token::Reminders],
        Token::Contacts => &[Token::Contacts],
        Token::Messages => &[Token::Messages],
        Token::Mail => &[Token::Mail],
        Token::Notes => &[Token::Notes],
    };
    let availability = source
        .status(tokens)
        .map_err(|_| Refusal::SourceFailed)?
        .into_iter()
        .find(|(candidate, _)| *candidate == token)
        .ok_or(Refusal::SourceFailed)?
        .1;
    // Status may block until after cancellation. Do not begin the next source
    // step; SourceLease will discard this stopped closure's empty result.
    if request.gate.stopped() {
        return Ok(None);
    }
    if let Some(reason) = availability.unavailable_reason {
        return Err(
            if reason == "source_unresponsive"
                && !matches!(
                    request.operation,
                    ReadOperation::OfferChoices { .. } | ReadOperation::OfferReady(_)
                )
            {
                Refusal::SourceTimeout
            } else {
                Refusal::Unavailable(reason)
            },
        );
    }
    if request.stage == ReadStage::Preflight
        || matches!(request.operation, ReadOperation::OfferReady(_))
    {
        return Ok(Some(ReadReply::OfferReady));
    }
    if let ReadOperation::OfferChoices { saved, .. } = &request.operation {
        // Native sources provide one complete result, unlike the helper's
        // cursor protocol. Keep source order and the original labels/accounts.
        let mut choices = source.choices_with_saved(token, saved)?;
        choices.retain(|choice| cerebellum_ability::ids::validate_id("id", &choice.id).is_ok());
        if choices
            .iter()
            .any(|choice| (token == Token::Contacts) != choice.kind.is_some())
        {
            return Err(Refusal::SourceFailed);
        }
        return Ok(Some(ReadReply::OfferChoices(choices)));
    }
    read_available(source, token, request.operation).map(|value| Some(ReadReply::Wire(value)))
}

fn read_available(
    source: &(impl ReadAccess + ?Sized),
    token: Token,
    operation: ReadOperation,
) -> Result<Value, Refusal> {
    match operation {
        ReadOperation::Preflight
        | ReadOperation::OfferChoices { .. }
        | ReadOperation::OfferReady(_) => {
            unreachable!("served separately")
        }
        #[cfg(any(test, ability_fixtures))]
        ReadOperation::Setup => unreachable!("only the helper supports setup"),
        #[cfg(any(test, ability_fixtures))]
        ReadOperation::Choices { key, limit, cursor } => {
            let choices = source.choices(token)?;
            let page = build_choices_page(token, &key, limit, cursor.as_deref(), choices)
                .map_err(failed)?;
            serde_json::to_value(page).map_err(failed)
        }
        ReadOperation::Call { op, args, scope } => {
            let read = source.read(token, &op, &args, &scope)?;
            if !scope.ids().is_subset(&read.containers) {
                return Err(Refusal::ScopeStale);
            }
            let zone = if op.starts_with("events.") || op.starts_with("reminders.") {
                Some(SourceTimeZone::from_iana_name(read.time_zone.as_deref()).map_err(failed)?)
            } else {
                None
            };
            let mut items = Vec::with_capacity(read.records.len());
            for mut record in read.records {
                let Some(item) = retain_in_scope(&scope, record.tagged) else {
                    continue;
                };
                // Discard other containers before conversion too: a malformed
                // out-of-scope record must not reveal its presence through get.
                record.tagged = TaggedItem::from_item(item);
                if let Some(zone) = zone {
                    match &mut record.tagged.item {
                        Item::Event(event) => zone.normalize_event(event).map_err(failed)?,
                        Item::Reminder(reminder) => {
                            if let Some(due) = record.reminder_due {
                                reminder.due_ms =
                                    zone.reminder_due_ms(Some(due)).map_err(failed)?;
                            }
                        }
                        _ => {}
                    }
                }
                items.push(record.tagged);
            }
            let operation = token.operation(&op).expect("validated operation");
            if operation.is_list {
                let page = build_page(token, &op, &args, &scope, items).map_err(failed)?;
                let mut value = serde_json::to_value(page).map_err(failed)?;
                if read.omitted != 0 {
                    value["omitted"] = serde_json::json!(read.omitted);
                }
                Ok(value)
            } else {
                let id = args.as_json()["id"].as_str().expect("validated get id");
                let mut candidates = items.into_iter().filter(|item| item.item.id() == id);
                let candidate = candidates.next();
                if candidates.next().is_some() {
                    return Err(Refusal::SourceFailed);
                }
                let item = scoped_get(&scope, candidate)
                    .map_err(failed)?
                    .ok_or(Refusal::ItemNotFound)?;
                if item.kind() != operation.item_kind {
                    return Err(Refusal::SourceFailed);
                }
                Ok(serde_json::json!({"item": item}))
            }
        }
    }
}

fn failed<E>(_: E) -> Refusal {
    Refusal::SourceFailed
}
