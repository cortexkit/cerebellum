//! Async helper serving keeps exclusive use of the helper's request queue
//! through prompt teardown and the journal commit, without parking a pool thread.

use std::sync::Arc;

#[cfg(target_os = "macos")]
use std::{io, path::Path};

use cerebellum_ability::{
    cursor::CursorContext,
    ids::validate_id,
    page::{self, CHOICE_LABEL_BYTES, MAX_PAGE_BYTES},
    schema::MAX_LIMIT,
    Token,
};
use serde_json::{json, Value};
use tokio::time::Instant;

use super::{
    serving::{ReadOperation, ReadReply, ReadRequest, ReadResult, ScopeChoice},
    Availability, Refusal,
};
use crate::{
    ability::call::AbilityCall,
    ability_grants::card_picks::PickRequest,
    ability_helper::{Completion, ErrorCode, Failure, Manager, PermissionStatus, Reply, Request},
    ability_source::{SourceLease, UnitKind, SOURCE_LIMIT},
};

#[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
use crate::ability_helper::change_turn::ChangeTurns;
#[cfg(any(target_os = "macos", test, ability_fixtures))]
use crate::ability_helper::Launcher;
#[cfg(target_os = "macos")]
use crate::ability_helper::{
    macos::{installed_directory, AbilityHelperLauncher},
    HelperFuture, Process,
};

#[cfg(any(test, ability_fixtures))]
use {
    crate::ability_source::{SourceUnit, UnitStatus},
    cerebellum_ability::page::build_choices_page,
    std::path::PathBuf,
};

pub(super) struct Helpers {
    pim: Arc<Manager>,
    fda: Arc<Manager>,
    #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
    change_turns: Arc<ChangeTurns>,
}

impl Helpers {
    #[cfg(any(test, ability_fixtures))]
    pub(super) fn new(commit: String, launcher: Arc<dyn Launcher>) -> Self {
        Self::with_managers(
            Arc::new(Manager::new(
                UnitKind::Pim,
                commit.clone(),
                launcher.clone(),
            )),
            Arc::new(Manager::new(UnitKind::Fda, commit, launcher)),
        )
    }

    /// As on a host that has been running long enough for its first change.
    #[cfg(any(test, ability_fixtures))]
    pub(super) fn past_startup(self) -> Self {
        Self {
            change_turns: Arc::new(ChangeTurns::past_startup(self.pim.clone())),
            ..self
        }
    }

    #[cfg(target_os = "macos")]
    pub(super) fn at_startup(verified_launcher_enabled: bool) -> Self {
        // A separately linked fixture supplies its own launcher. It must not
        // spawn a helper from the installed bundle even when verification is enabled.
        let launcher: Arc<dyn Launcher> =
            if verified_launcher_enabled && !cfg!(all(ability_fixtures, not(test))) {
                Arc::new(AbilityHelperLauncher::default())
            } else {
                Arc::new(Unverified)
            };
        let manager = |kind| {
            Arc::new(Manager::with_directory(
                kind,
                env!("CEREBELLUM_BUILD_REV").into(),
                launcher.clone(),
                installed_directory(kind),
            ))
        };
        Self::with_managers(manager(UnitKind::Pim), manager(UnitKind::Fda))
    }

    #[cfg(any(target_os = "macos", test, ability_fixtures))]
    fn with_managers(pim: Arc<Manager>, fda: Arc<Manager>) -> Self {
        Self {
            #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
            change_turns: Arc::new(ChangeTurns::new(pim.clone())),
            pim,
            fda,
        }
    }

    #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
    pub(super) fn change_turns(&self) -> &Arc<ChangeTurns> {
        &self.change_turns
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

pub(super) fn failure(error: Failure) -> Refusal {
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
    gate: &dyn AbilityCall,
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

#[cfg(any(test, ability_fixtures))]
pub(super) async fn describe(
    unit: &SourceUnit,
    helper: &Manager,
    gate: Arc<dyn AbilityCall>,
    tokens: &'static [Token],
) -> UnitStatus<Vec<(Token, Availability)>> {
    let lease = match unit.arrive(gate.clone()) {
        Ok(ticket) => match ticket.wait().await {
            Ok(lease) => lease,
            Err(_) => return UnitStatus::SourceUnresponsive,
        },
        Err(_) => return UnitStatus::SourceUnresponsive,
    };
    match statuses(helper, tokens, lease.source_deadline(), gate.as_ref()).await {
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
    let gate = request.gate.clone();
    let result = serve_inner(helpers, lease, request).await;
    if gate.stopped() {
        Ok(None)
    } else {
        result
    }
}

async fn serve_inner(helpers: &Helpers, lease: &SourceLease, request: ReadRequest) -> ReadResult {
    if request.gate.stopped() {
        return Ok(None);
    }
    let token = request.token;
    let helper = helpers.for_token(token);
    let deadline = lease.source_deadline();
    let gate = request.gate.as_ref();
    let request_operation = &request.operation;
    let wire = match request_operation {
        #[cfg(any(test, ability_fixtures))]
        ReadOperation::Setup => Request::Setup { token },
        ReadOperation::OfferChoices { request, .. } | ReadOperation::OfferReady(request) => {
            let result = Box::pin(async {
                let ready = offer_ready(&helper, deadline, gate, token, *request).await?;
                match (ready, request_operation) {
                    (None, _) => Ok(None),
                    (Some(deadline), ReadOperation::OfferChoices { saved, .. }) => {
                        let key = token.info().scope_key;
                        collect_choices(&helper, deadline, gate, token, key, saved)
                            .await
                            .map(|choices| choices.map(ReadReply::OfferChoices))
                    }
                    (Some(_), _) => Ok(Some(ReadReply::OfferReady)),
                }
            })
            .await;
            if matches!(result, Err(Refusal::SourceFailed)) {
                helper.invalidate().await;
            }
            return result;
        }
        operation => {
            if request.stage != super::serving::ReadStage::Data {
                let status = statuses(&helper, &[token], deadline, gate).await;
                if gate.stopped() {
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
                if request.stage == super::serving::ReadStage::Preflight {
                    return Ok(Some(ReadReply::OfferReady));
                }
            }
            match operation {
                #[cfg(any(test, ability_fixtures))]
                ReadOperation::Choices { key, limit, cursor } => {
                    let result =
                        Box::pin(collect_choices(&helper, deadline, gate, token, key, &[]))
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
                #[cfg(any(test, ability_fixtures))]
                ReadOperation::Setup => unreachable!(),
                ReadOperation::Preflight
                | ReadOperation::OfferChoices { .. }
                | ReadOperation::OfferReady(_) => unreachable!(),
            }
        }
    };
    let result = match helper.request(wire, deadline, gate).await {
        Err(Failure::Stopped) => return Ok(None),
        result => result.map_err(failure)?,
    };
    #[cfg(any(test, ability_fixtures))]
    if matches!(request.operation, ReadOperation::Setup) && matches!(result, Completion::Unanswered)
    {
        return Ok(Some(ReadReply::Wire(json!({"state":"unanswered"}))));
    }
    let result = match (request.operation, reply(result)?) {
        #[cfg(any(test, ability_fixtures))]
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

/// Check that the store can be offered, setting it up first when the request
/// allows that. The helper's status call opens the store and checks its layout
/// but reads none of its records. Returns the deadline for a listing that
/// follows, or `None` when the call was stopped.
async fn offer_ready(
    helper: &Manager,
    mut deadline: Instant,
    gate: &dyn AbilityCall,
    token: Token,
    request: PickRequest,
) -> Result<Option<Instant>, Refusal> {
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
    Ok(Some(deadline))
}

async fn unavailable(
    helper: &Manager,
    deadline: Instant,
    gate: &dyn AbilityCall,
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
    gate: &dyn AbilityCall,
    token: Token,
    key: &str,
    saved: &[String],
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
                    saved: saved.to_vec(),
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
                    + choice.detail.as_ref().map_or(0, String::len)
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
        #[cfg(any(test, ability_fixtures))]
        path: PathBuf,
    },
}

#[cfg(any(test, ability_fixtures))]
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
                #[cfg(any(test, ability_fixtures))]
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

fn validate_result(token: Token, operation: ReadOperation, value: Value) -> Result<Value, Refusal> {
    let ReadOperation::Call { op, args, scope } = operation else {
        return Err(Refusal::SourceFailed);
    };
    // The signed helper enforces actual record provenance and scope membership.
    // The host checks the response tags against the requested scope; it does
    // not independently join the source database to verify those tags.
    page::validate_result(token, &op, &args, &scope, value).map_err(|_| Refusal::SourceFailed)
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
                .any(|key| !matches!(key.as_str(), "id" | "label" | "kind" | "account" | "detail"))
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
            let [account, detail] = ["account", "detail"].map(|member| {
                choice
                    .get(member)
                    .map(|value| {
                        value
                            .as_str()
                            .filter(|text| text.len() <= CHOICE_LABEL_BYTES)
                            .map(str::to_owned)
                            .ok_or(Refusal::SourceFailed)
                    })
                    .transpose()
            });
            Ok(ScopeChoice {
                id: id.into(),
                label: label.into(),
                kind,
                account: account?,
                detail: detail?,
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
