//! Async helper serving keeps exclusive use of the helper's request queue
//! through prompt teardown and the journal commit, without parking a pool thread.

use std::sync::Arc;

#[cfg(target_os = "macos")]
use std::{io, path::Path};

use cerebellum_ability::{
    cursor::CursorContext,
    filter::check_page_scope,
    ids::validate_id,
    page::{CHOICE_LABEL_BYTES, MAX_PAGE_BYTES},
    schema::MAX_LIMIT,
    Item, Token,
};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{
    journal::Summary,
    serving::{ReadOperation, ReadReply, ReadRequest, ReadResult, ScopeChoice},
    Availability, Refusal,
};
use crate::{
    ability_grants::card_picks::PickRequest,
    ability_helper::{Completion, ErrorCode, Failure, Manager, PermissionStatus, Reply, Request},
    ability_source::{SourceLease, UnitKind, SOURCE_LIMIT},
    terminal_arbiter::TerminalArbiter,
};

#[cfg(any(target_os = "macos", test))]
use crate::ability_helper::Launcher;
#[cfg(target_os = "macos")]
use crate::ability_helper::{
    macos::{installed_directory, AbilityHelperLauncher},
    HelperFuture, Process,
};

#[cfg(test)]
use {
    crate::ability_source::{SourceUnit, UnitStatus},
    cerebellum_ability::page::build_choices_page,
    std::path::PathBuf,
};

pub(super) struct Helpers {
    pim: Arc<Manager>,
    fda: Arc<Manager>,
}

impl Helpers {
    #[cfg(test)]
    pub(super) fn new(commit: String, launcher: Arc<dyn Launcher>) -> Self {
        Self {
            pim: Arc::new(Manager::new(
                UnitKind::Pim,
                commit.clone(),
                launcher.clone(),
            )),
            fda: Arc::new(Manager::new(UnitKind::Fda, commit, launcher)),
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn at_startup(verified_launcher_enabled: bool) -> Self {
        let directory = installed_directory();
        let launcher: Arc<dyn Launcher> = if verified_launcher_enabled {
            Arc::new(AbilityHelperLauncher::default())
        } else {
            Arc::new(Unverified)
        };
        let manager = |kind| {
            Arc::new(Manager::with_directory(
                kind,
                env!("CEREBELLUM_BUILD_REV").into(),
                launcher.clone(),
                directory.clone(),
            ))
        };
        Self {
            pim: manager(UnitKind::Pim),
            fda: manager(UnitKind::Fda),
        }
    }

    pub(super) fn for_unit(&self, kind: UnitKind) -> Arc<Manager> {
        match kind {
            UnitKind::Pim => self.pim.clone(),
            UnitKind::Fda => self.fda.clone(),
            _ => unreachable!("in-process sources have no helper"),
        }
    }

    fn for_token(&self, token: Token) -> Arc<Manager> {
        self.for_unit(if matches!(token, Token::Messages | Token::Mail) {
            UnitKind::Fda
        } else {
            UnitKind::Pim
        })
    }
}

#[cfg(target_os = "macos")]
struct Unverified;
#[cfg(target_os = "macos")]
impl Launcher for Unverified {
    fn start<'a>(
        &'a self,
        _: UnitKind,
        _: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async { Err(io::Error::other("helper is not verified")) })
    }
}

fn failure(error: Failure) -> Refusal {
    match error {
        Failure::Unverified => Refusal::Unavailable("helper_unverified"),
        Failure::RevisionMismatch => Refusal::Unavailable("helper_revision_mismatch"),
        Failure::TimedOut => Refusal::SourceTimeout,
        Failure::Failed | Failure::Stopped => Refusal::SourceFailed,
    }
}

fn reply(completion: Completion) -> Result<Reply, Refusal> {
    match completion {
        Completion::Reply(Reply::Error { code }) => Err(match code {
            ErrorCode::AbilityScopeStale => Refusal::ScopeStale,
            ErrorCode::AbilityItemNotFound => Refusal::ItemNotFound,
            ErrorCode::AbilitySourceTimeout => Refusal::SourceTimeout,
            ErrorCode::AbilitySourceFailed => Refusal::SourceFailed,
            ErrorCode::HelperUnverified => Refusal::Unavailable("helper_unverified"),
        }),
        Completion::Reply(reply) => Ok(reply),
        Completion::Unanswered => Err(Refusal::SourceFailed),
    }
}

async fn statuses(
    helper: &Manager,
    tokens: &[Token],
    deadline: Instant,
    gate: &TerminalArbiter,
) -> Result<Vec<(Token, Availability)>, Refusal> {
    let result = helper
        .request(
            Request::Status {
                tokens: tokens.to_vec(),
            },
            deadline,
            gate,
        )
        .await
        .map_err(failure)?;
    let Reply::Status { tokens: values } = reply(result)? else {
        return Err(Refusal::SourceFailed);
    };
    if values.len() != tokens.len()
        || tokens
            .iter()
            .any(|token| values.iter().filter(|v| v.token == *token).count() != 1)
    {
        helper.invalidate().await;
        return Err(Refusal::SourceFailed);
    }
    Ok(values
        .into_iter()
        .map(|value| {
            (
                value.token,
                Availability {
                    unavailable_reason: value.status.unavailable_reason(),
                },
            )
        })
        .collect())
}

#[cfg(test)]
pub(super) async fn describe(
    unit: &SourceUnit,
    helper: &Manager,
    gate: Arc<TerminalArbiter>,
    tokens: &'static [Token],
) -> UnitStatus<Vec<(Token, Availability)>> {
    let lease = match unit.arrive(gate.clone()) {
        Ok(ticket) => match ticket.wait().await {
            Ok(lease) => lease,
            Err(_) => return UnitStatus::SourceUnresponsive,
        },
        Err(_) => return UnitStatus::SourceUnresponsive,
    };
    match statuses(helper, tokens, lease.source_deadline(), &gate).await {
        Ok(values) => UnitStatus::Responsive(values),
        Err(Refusal::Unavailable(reason @ ("helper_unverified" | "helper_revision_mismatch"))) => {
            UnitStatus::Responsive(
                tokens
                    .iter()
                    .map(|&token| (token, Availability::unavailable(reason)))
                    .collect(),
            )
        }
        _ => UnitStatus::SourceUnresponsive,
    }
}

pub(super) async fn serve(
    helpers: &Helpers,
    lease: &SourceLease,
    request: ReadRequest,
) -> ReadResult {
    let completion = request._reservation.completion();
    let gate = request.gate.clone();
    let result = serve_inner(helpers, lease, request).await;
    *completion.lock().unwrap() = Some(Summary::from_result(&result));
    if gate.gate.stopped() {
        Ok(None)
    } else {
        result
    }
}

async fn serve_inner(helpers: &Helpers, lease: &SourceLease, request: ReadRequest) -> ReadResult {
    if request.gate.gate.stopped() {
        return Ok(None);
    }
    let token = request.token;
    let helper = helpers.for_token(token);
    let deadline = lease.source_deadline();
    let gate = &request.gate;
    let wire = match &request.operation {
        #[cfg(test)]
        ReadOperation::Setup => Request::Setup { token },
        ReadOperation::OfferChoices(request) => {
            let result = Box::pin(offer_choices(&helper, deadline, gate, token, *request)).await;
            if matches!(result, Err(Refusal::SourceFailed)) {
                helper.invalidate().await;
            }
            return result;
        }
        operation => {
            let status = statuses(&helper, &[token], deadline, gate).await;
            if gate.gate.stopped() {
                return Ok(None);
            }
            if let Some(reason) = status?
                .into_iter()
                .next()
                .expect("one status")
                .1
                .unavailable_reason
            {
                return Err(Refusal::Unavailable(reason));
            }
            match operation {
                #[cfg(test)]
                ReadOperation::Choices { key, limit, cursor } => {
                    let result = Box::pin(collect_choices(&helper, deadline, gate, token, key))
                        .await
                        .and_then(|choices| {
                            choices
                                .map(|choices| {
                                    let page = build_choices_page(
                                        token,
                                        key,
                                        *limit,
                                        cursor.as_deref(),
                                        choices,
                                    )
                                    .map_err(|_| Refusal::SourceFailed)?;
                                    serde_json::to_value(page)
                                        .map(ReadReply::Wire)
                                        .map_err(|_| Refusal::SourceFailed)
                                })
                                .transpose()
                        });
                    if matches!(result, Err(Refusal::SourceFailed)) {
                        helper.invalidate().await;
                    }
                    return result;
                }
                ReadOperation::Call { op, args, scope } => Request::Call {
                    token,
                    op: op.clone(),
                    args: args.as_json().clone(),
                    scope: json!({token.info().scope_key: scope.ids()}),
                },
                #[cfg(test)]
                ReadOperation::Setup => unreachable!(),
                ReadOperation::OfferChoices(_) => unreachable!(),
            }
        }
    };
    let result = match helper.request(wire, deadline, gate).await {
        Err(Failure::Stopped) => return Ok(None),
        result => result.map_err(failure)?,
    };
    #[cfg(test)]
    if matches!(request.operation, ReadOperation::Setup) && matches!(result, Completion::Unanswered)
    {
        return Ok(Some(ReadReply::Wire(json!({"state":"unanswered"}))));
    }
    let result = match (request.operation, reply(result)?) {
        #[cfg(test)]
        (ReadOperation::Setup, Reply::Setup { status }) => {
            setup_state(&helper, token, status).map(SetupState::into_wire)
        }
        (operation, Reply::Result { value }) => validate_result(token, operation, value),
        _ => Err(Refusal::SourceFailed),
    };
    if matches!(result, Err(Refusal::SourceFailed)) {
        helper.invalidate().await;
    }
    result.map(|value| Some(ReadReply::Wire(value)))
}

async fn offer_choices(
    helper: &Manager,
    mut deadline: Instant,
    gate: &TerminalArbiter,
    token: Token,
    request: PickRequest,
) -> ReadResult {
    if let Some(reason) = unavailable(helper, deadline, gate, token).await? {
        if reason != "permission_missing" {
            return Err(Refusal::Unavailable(reason));
        }
        if !request.allows_setup() {
            return Err(Refusal::Unavailable("setup_needed"));
        }
        match helper
            .request(Request::Setup { token }, deadline, gate)
            .await
        {
            Err(Failure::Stopped) => return Ok(None),
            Ok(Completion::Unanswered) => return Err(Refusal::OfferSetupDeclined),
            result => {
                let Reply::Setup { status } = reply(result.map_err(failure)?)? else {
                    return Err(Refusal::SourceFailed);
                };
                match setup_state(helper, token, status)? {
                    SetupState::Denied => return Err(Refusal::OfferSetupDeclined),
                    SetupState::NeedsPersonAction { .. } => {
                        return Err(Refusal::Unavailable("setup_needed"))
                    }
                    SetupState::Granted => {}
                }
            }
        }
        // The system prompt can outlast the first source budget. Give the
        // follow-up read a fresh source budget, still under the same call gate.
        deadline = Instant::now() + SOURCE_LIMIT;
        if let Some(reason) = unavailable(helper, deadline, gate, token).await? {
            return Err(Refusal::Unavailable(reason));
        }
    }
    collect_choices(helper, deadline, gate, token, token.info().scope_key)
        .await
        .map(|choices| choices.map(ReadReply::OfferChoices))
}

async fn unavailable(
    helper: &Manager,
    deadline: Instant,
    gate: &TerminalArbiter,
    token: Token,
) -> Result<Option<&'static str>, Refusal> {
    Ok(statuses(helper, &[token], deadline, gate)
        .await?
        .into_iter()
        .next()
        .expect("one status")
        .1
        .unavailable_reason)
}

// Bound one enumeration even if the helper keeps returning advancing cursors.
const MAX_HELPER_CHOICE_PAGES: usize = 64;
// Bound what one enumeration holds in memory. Every page is within its own
// limits, but 64 full pages would still be about 50 MiB. Real calendars,
// lists, groups, chats and mailboxes come to far less than this.
const MAX_HELPER_CHOICE_BYTES: usize = 4 * MAX_PAGE_BYTES;

async fn collect_choices(
    helper: &Manager,
    deadline: Instant,
    gate: &TerminalArbiter,
    token: Token,
    key: &str,
) -> Result<Option<Vec<ScopeChoice>>, Refusal> {
    let context = CursorContext::for_choices(token, key).map_err(|_| Refusal::SourceFailed)?;
    let mut helper_cursor = None;
    let mut choices: Vec<ScopeChoice> = Vec::new();
    let mut held_bytes = 0;
    for _ in 0..MAX_HELPER_CHOICE_PAGES {
        let result = helper
            .request(
                Request::Choices {
                    token,
                    key: key.into(),
                    limit: Some(MAX_LIMIT),
                    cursor: helper_cursor,
                },
                deadline,
                gate,
            )
            .await;
        let completion = match result {
            Err(Failure::Stopped) => return Ok(None),
            result => result.map_err(failure)?,
        };
        let Reply::Result { value } = reply(completion)? else {
            return Err(Refusal::SourceFailed);
        };
        let (page, next) = validate_choices(token, &value)?;
        if choices
            .last()
            .is_some_and(|last| page.iter().any(|choice| choice.id <= last.id))
        {
            return Err(Refusal::SourceFailed);
        }
        if let Some(next) = &next {
            let last = page.last().ok_or(Refusal::SourceFailed)?;
            context
                .validate_choice_position(next, &last.id)
                .map_err(|_| Refusal::SourceFailed)?;
        }
        held_bytes += page
            .iter()
            .map(|choice| {
                choice.id.len()
                    + choice.label.len()
                    + choice.account.as_ref().map_or(0, String::len)
            })
            .sum::<usize>();
        if held_bytes > MAX_HELPER_CHOICE_BYTES {
            return Err(Refusal::SourceFailed);
        }
        choices.extend(page);
        if tokio::time::Instant::now() >= deadline {
            return Err(Refusal::SourceTimeout);
        }
        if next.is_none() {
            return Ok(Some(choices));
        }
        helper_cursor = next;
    }
    Err(Refusal::SourceFailed)
}

enum SetupState {
    Granted,
    Denied,
    NeedsPersonAction {
        #[cfg(test)]
        path: PathBuf,
    },
}

#[cfg(test)]
impl SetupState {
    fn into_wire(self) -> Value {
        match self {
            Self::Granted => json!({"state":"granted"}),
            Self::Denied => json!({"state":"denied"}),
            Self::NeedsPersonAction { path } => {
                json!({"state":"needs_person_action", "executable_path":path})
            }
        }
    }
}

fn setup_state(
    helper: &Manager,
    token: Token,
    status: PermissionStatus,
) -> Result<SetupState, Refusal> {
    use PermissionStatus::*;
    match status {
        SourceMissing => Err(Refusal::Unavailable("source_missing")),
        PermissionMissing if matches!(token, Token::Messages | Token::Mail) => {
            let _path = helper
                .executable_path()
                .map_err(|_| Refusal::Unavailable("helper_unverified"))?;
            Ok(SetupState::NeedsPersonAction {
                #[cfg(test)]
                path: _path,
            })
        }
        Granted => Ok(SetupState::Granted),
        FormatUnrecognized if matches!(token, Token::Messages | Token::Mail) => {
            Ok(SetupState::Granted)
        }
        Denied | Restricted | WriteOnly | PermissionMissing => Ok(SetupState::Denied),
        _ => Err(Refusal::SourceFailed),
    }
}

fn validate_result(
    token: Token,
    operation: ReadOperation,
    mut value: Value,
) -> Result<Value, Refusal> {
    let object = value.as_object().ok_or(Refusal::SourceFailed)?;
    match operation {
        ReadOperation::Call { op, args, scope } => {
            let operation = token.operation(&op).expect("validated operation");
            let (items, cursor) = if operation.is_list {
                if object
                    .keys()
                    .any(|key| key != "items" && key != "next_cursor")
                {
                    return Err(Refusal::SourceFailed);
                }
                (
                    object
                        .get("items")
                        .and_then(Value::as_array)
                        .ok_or(Refusal::SourceFailed)?
                        .clone(),
                    object.get("next_cursor").cloned(),
                )
            } else {
                if object.len() != 1 {
                    return Err(Refusal::SourceFailed);
                }
                (
                    vec![object.get("item").ok_or(Refusal::SourceFailed)?.clone()],
                    None,
                )
            };
            if items.len()
                > args
                    .as_json()
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(100) as usize
            {
                return Err(Refusal::SourceFailed);
            }
            let mut items = items
                .into_iter()
                .map(|item| {
                    Item::from_json(operation.item_kind, item).map_err(|_| Refusal::SourceFailed)
                })
                .collect::<Result<Vec<_>, _>>()?;
            check_page_scope(&scope, &items).map_err(|_| Refusal::SourceFailed)?;
            for item in &mut items {
                item.normalize().map_err(|_| Refusal::SourceFailed)?;
            }
            if let Some(cursor) = cursor {
                if items.is_empty() {
                    return Err(Refusal::SourceFailed);
                }
                let cursor = cursor.as_str().ok_or(Refusal::SourceFailed)?;
                CursorContext::for_call(token, &op, &args, &scope)
                    .and_then(|ctx| ctx.validate(cursor))
                    .map_err(|_| Refusal::SourceFailed)?;
            }
            if serde_json::to_vec(&items)
                .map_err(|_| Refusal::SourceFailed)?
                .len()
                > MAX_PAGE_BYTES
            {
                return Err(Refusal::SourceFailed);
            }
            if operation.is_list {
                value["items"] = json!(items);
            } else {
                if items[0].id() != args.as_json()["id"].as_str().expect("validated id") {
                    return Err(Refusal::SourceFailed);
                }
                value["item"] = json!(items[0]);
            }
        }
        _ => return Err(Refusal::SourceFailed),
    }
    Ok(value)
}

fn validate_choices(
    token: Token,
    value: &Value,
) -> Result<(Vec<ScopeChoice>, Option<String>), Refusal> {
    let object = value.as_object().ok_or(Refusal::SourceFailed)?;
    if object
        .keys()
        .any(|key| key != "choices" && key != "next_cursor")
    {
        return Err(Refusal::SourceFailed);
    }
    let choices = object
        .get("choices")
        .and_then(Value::as_array)
        .ok_or(Refusal::SourceFailed)?;
    if choices.len() > MAX_LIMIT
        || serde_json::to_vec(choices)
            .map_err(|_| Refusal::SourceFailed)?
            .len()
            > MAX_PAGE_BYTES
    {
        return Err(Refusal::SourceFailed);
    }
    let choices = choices
        .iter()
        .map(|choice| {
            let choice = choice.as_object().ok_or(Refusal::SourceFailed)?;
            if choice
                .keys()
                .any(|key| !matches!(key.as_str(), "id" | "label" | "kind" | "account"))
            {
                return Err(Refusal::SourceFailed);
            }
            let id = choice
                .get("id")
                .and_then(Value::as_str)
                .ok_or(Refusal::SourceFailed)?;
            validate_id("id", id).map_err(|_| Refusal::SourceFailed)?;
            let label = choice
                .get("label")
                .and_then(Value::as_str)
                .filter(|label| label.len() <= CHOICE_LABEL_BYTES)
                .ok_or(Refusal::SourceFailed)?;
            let kind = choice
                .get("kind")
                .map(|kind| serde_json::from_value(kind.clone()))
                .transpose()
                .map_err(|_| Refusal::SourceFailed)?;
            if (token == Token::Contacts) != kind.is_some() {
                return Err(Refusal::SourceFailed);
            }
            let account = choice
                .get("account")
                .map(|value| {
                    value
                        .as_str()
                        .filter(|account| account.len() <= CHOICE_LABEL_BYTES)
                        .map(str::to_owned)
                        .ok_or(Refusal::SourceFailed)
                })
                .transpose()?;
            Ok(ScopeChoice {
                id: id.into(),
                label: label.into(),
                kind,
                account,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let cursor = object
        .get("next_cursor")
        .map(|cursor| {
            cursor
                .as_str()
                .map(str::to_owned)
                .ok_or(Refusal::SourceFailed)
        })
        .transpose()?;
    Ok((choices, cursor))
}
