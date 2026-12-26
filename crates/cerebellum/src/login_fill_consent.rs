//! The person's approval for `browser.fill_login`, asked for on the vault's
//! behalf.
//!
//! When the vault answers `approval_required`, cerebellum raises a Cingulate
//! consent card carrying the vault's request id and statement unchanged, and
//! holds the call on it like its own cards. If the person approves while the
//! call waits, the vault is asked again and the login filled. An approval
//! that arrives after the call stopped waiting fills nothing: the vault
//! records the approval from the person's answer itself, and the agent's next
//! `browser.fill_login` call is the one that uses it. Cerebellum's part in a
//! late answer is only to acknowledge it.
//!
//! A vault can also ask the person itself. Its `approval_required` then
//! carries no statement, and the card isn't cerebellum's: there is nothing to
//! file, withdraw or acknowledge. The call waits by repeating its question to
//! the vault, which files no second card while the first is open.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::browser::fill::{
    Approval, FillPlan, FillRefusal, LoginMaterial, LoginMaterialSource, PendingLimitReason,
    SecretUseAnswer, SecretUseCoverage, SecretUseRefusalReason, SecretUseRequest,
    SourceUnavailable, VaultCard, WAITING,
};
use crate::browser::BrowserError;
use crate::cingulate_client::card::{CardKind, CardRequest};
use crate::cingulate_client::desk::{
    Apply, ApplyFailed, Ending, InCall, LetGo, NoCard, RaisedCard,
};
use crate::cingulate_client::wire::{Execution, ExecutionReason, Record};
use crate::consent_drain::{AppliedSettlement, ConsentEffects};
use crate::{AcceptedBindFacts, Planes};
use cerebellum_computer::platform::vocabulary::CapabilityResultValidationError;

/// The card's declining option, which is also its default.
pub(crate) const DECLINE: &str = "decline";

/// Pause between two questions to a vault that is asking the person itself.
/// Most answers come soon after the card; later the vault is asked less often.
const VAULT_PAUSE: Duration = Duration::from_secs(2);
const VAULT_LATER_PAUSE: Duration = Duration::from_secs(5);
const VAULT_LATER_AFTER: Duration = Duration::from_secs(120);

/// Stop asking this long before the vault's card runs out: a question that
/// reaches the vault after that files a new card nobody waits for.
const VAULT_CARD_MARGIN: Duration = Duration::from_secs(5);

/// After a no the vault files no card for this long, and says so when it is
/// asked. After a longer silence that answer may have been missed, and the next
/// question would put a new card before a person who has just said no.
const VAULT_REMEMBERS_A_NO: Duration = Duration::from_secs(60);

/// How long to ask again when the vault names no card. It then couldn't save
/// one, for example because the person's group of computers has no name yet, and
/// nobody is asked. That can change within seconds.
const VAULT_NO_CARD_AFTER: Duration = Duration::from_secs(10);

/// A program can't be suspended on a card that isn't cerebellum's, so its call
/// gets an answer soon even when the person hasn't given one.
const VAULT_PROGRAM_WAIT: Duration = Duration::from_secs(20);

/// The approval card for one vault request.
///
/// The dedicated kind permits only the vault's bytes. Cingulate derives its
/// display and expiry from the statement, and the phone or the Alfonso app
/// grants at the vault before it answers this card. The answer itself releases
/// no login: the vault is asked again.
pub(crate) fn secret_use_card(approval: &Approval) -> Value {
    json!({"params": {"kind": "secret_use", "secret_use": {"items": [{
        "request_id": approval.request_id, "statement_b64url": approval.statement_b64url,
    }]}}})
}

/// Late answers to approval cards need nothing stored here: the vault keeps
/// the approval. The card stays counted as pending so the session's drain
/// never withdraws a card the person may still answer.
struct SecretUseEffects;

impl ConsentEffects for SecretUseEffects {
    fn has_pending(&self, _card: &RaisedCard) -> bool {
        true
    }

    fn apply(
        &self,
        _card: &RaisedCard,
        _record: &Record,
        _ending: &Ending,
    ) -> Result<AppliedSettlement, ApplyFailed> {
        Ok(AppliedSettlement {
            effect: Apply::Applied,
            completion: None,
        })
    }
}

pub(crate) fn register(planes: &Planes) {
    planes
        .consent_drain
        .register(CardKind::SecretUse, Arc::new(SecretUseEffects));
}

struct VaultQuestion<'a> {
    source: &'a dyn LoginMaterialSource,
    request: SecretUseRequest,
    can_edit_login: bool,
}

impl VaultQuestion<'_> {
    async fn ask(&self) -> Result<SecretUseAnswer, SourceUnavailable> {
        self.source.secret_use(&self.request).await
    }

    fn refused(&self, reason: Option<SecretUseRefusalReason>) -> FillRefusal {
        if self.can_edit_login && reason == Some(SecretUseRefusalReason::OtherDestination) {
            FillRefusal::OtherDestinationWithEdit
        } else {
            FillRefusal::LoginUnavailable { reason }
        }
    }
}

/// Serve one `browser.fill_login` call.
pub(crate) async fn serve(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    request: (u16, u32, u64),
    arguments: &Value,
    park_limit: Duration,
) -> Result<Value, CapabilityResultValidationError> {
    let mut origin = None;
    let reply = Box::pin(serve_inner(
        planes,
        facts,
        request,
        arguments,
        park_limit,
        &mut origin,
    ))
    .await;
    let outcome = reply
        .as_ref()
        .ok()
        .and_then(|reply| reply["outcome"].as_str())
        .unwrap_or("internal_failure")
        .to_string();
    let filled = reply
        .as_ref()
        .ok()
        .and_then(|reply| reply["filled"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|field| match field.as_str()? {
            "username" => Some(crate::journal::LoginFillField::Username),
            "password" => Some(crate::journal::LoginFillField::Password),
            "otp" => Some(crate::journal::LoginFillField::Otp),
            _ => None,
        })
        .collect();
    if let Err(error) = planes
        .browser
        .journal_login_fill(
            &facts.identity,
            crate::journal::LoginFillPayload {
                outcome,
                origin,
                filled,
            },
        )
        .await
    {
        return planes.browser.finish_fill_reply(
            planes
                .browser
                .fill_reply(
                    &facts.identity,
                    Err(BrowserError::Internal {
                        reason_code: error.reason_code,
                    }),
                )
                .await,
        );
    }
    reply
}

async fn serve_inner(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    request: (u16, u32, u64),
    arguments: &Value,
    park_limit: Duration,
    origin: &mut Option<String>,
) -> Result<Value, CapabilityResultValidationError> {
    let browser = &planes.browser;
    let identity = &facts.identity;
    let Some(source) = browser.login_material_source() else {
        return refuse(planes, facts, FillRefusal::VaultUnavailable).await;
    };
    let plan = match browser.plan_fill_login(identity, arguments).await {
        Ok(plan) => plan,
        Err(error) => {
            return browser.finish_fill_reply(browser.fill_reply(identity, Err(error)).await)
        }
    };
    *origin = Some(plan.origin.clone());
    // The scope the call arrived on, the head's for a codemode run: the vault
    // decides who is asking from it alone.
    let Some(stamp) = facts
        .head_context()
        .scope
        .as_ref()
        .and_then(|stamp| serde_json::to_value(stamp).ok())
    else {
        // Without a scope stamp the vault is never asked, so it names no reason.
        return refuse(
            planes,
            facts,
            FillRefusal::LoginUnavailable { reason: None },
        )
        .await;
    };
    if let Err(error) = browser.check_planned_login(identity, &plan).await {
        return browser.finish_fill_reply(browser.fill_reply(identity, Err(error)).await);
    }
    // Keep the coverage and wording from one catalog read, including while
    // asking again after the person answers.
    let features = source.features().await;
    let coverage = if features.workers_choice && crate::browser::login_press::in_own_chat(facts) {
        SecretUseCoverage::AgentAndWorkers
    } else {
        SecretUseCoverage::Scope
    };
    let question = VaultQuestion {
        source: source.as_ref(),
        request: SecretUseRequest {
            name: plan.secret.clone(),
            coverage,
            stamp,
            origin: plan.origin.clone(),
        },
        can_edit_login: features.edit,
    };
    let result = match question.ask().await {
        Ok(SecretUseAnswer::Released(material)) => {
            fill_released(planes, facts, plan, material).await
        }
        Ok(SecretUseAnswer::ApprovalRequired(approval)) => {
            return Box::pin(approve_then_fill(
                planes,
                facts,
                request,
                (plan, &question),
                approval,
                park_limit,
            ))
            .await;
        }
        Ok(SecretUseAnswer::VaultAsksPerson(card)) => {
            return Box::pin(wait_for_vault_then_fill(
                planes,
                facts,
                request,
                (plan, &question),
                card,
                park_limit,
            ))
            .await;
        }
        Ok(SecretUseAnswer::PendingLimit { reason }) => Err(BrowserError::FillRefused(
            pending_limit(reason == Some(PendingLimitReason::Declined)),
        )),
        Ok(SecretUseAnswer::Refused { reason }) => {
            Err(BrowserError::FillRefused(question.refused(reason)))
        }
        Err(SourceUnavailable) => Err(BrowserError::FillRefused(FillRefusal::VaultUnavailable)),
    };
    browser.finish_fill_reply(browser.fill_reply(identity, result).await)
}

async fn fill_released(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    plan: FillPlan,
    material: LoginMaterial,
) -> Result<Value, BrowserError> {
    // Credentials can reach the page even if insertion later aborts or the
    // person never submits. Retain privacy evidence before dispatch, not only
    // after a successful reply. A failed write makes the evidence fail closed.
    let identity = &facts.identity;
    let profile = crate::browser_signed_in::SignedInDomains::profile_name(identity);
    planes
        .signed_in
        .record(&identity.agent_project_id, &profile, &plan.origin)
        .map_err(|_| BrowserError::Internal {
            reason_code: crate::journal::JournalReasonCode::InternalFailure,
        })?;
    planes
        .browser
        .fill_planned_login(
            identity,
            plan,
            material,
            crate::browser::login_press::may_press(facts),
        )
        .await
}

async fn refuse(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    refusal: FillRefusal,
) -> Result<Value, CapabilityResultValidationError> {
    planes.browser.finish_fill_reply(
        planes
            .browser
            .fill_reply(&facts.identity, Err(BrowserError::FillRefused(refusal)))
            .await,
    )
}

async fn not_approved(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    ending: &Ending,
) -> Result<Value, CapabilityResultValidationError> {
    if let Ending::NoCard(NoCard::SecretUseRefused(reason)) = ending {
        return refuse(planes, facts, FillRefusal::ApprovalServiceRefused(*reason)).await;
    }
    refuse(
        planes,
        facts,
        FillRefusal::ApprovalNotGiven {
            decision: crate::browser_consent::word(ending, DECLINE),
            asked: !matches!(ending, Ending::NoCard(_)),
        },
    )
    .await
}

/// The refusal for a vault that can't ask the person now.
fn pending_limit(declined: bool) -> FillRefusal {
    FillRefusal::ApprovalNotGiven {
        decision: if declined {
            "declined"
        } else {
            "too_many_open"
        },
        asked: declined,
    }
}

/// The vault has saved no card, so the person doesn't know of the question.
const NOT_ASKED: FillRefusal = FillRefusal::ApprovalNotGiven {
    decision: "not_asked",
    asked: false,
};

/// The vault's own card as this call knows it, with the time it must no longer
/// be asked about.
struct KnownCard {
    card: VaultCard,
    /// The same moment as `card.expires_at_ms` less the margin, on the
    /// runtime's clock. The wall clock is read as well, because this one can
    /// stand still while the computer sleeps.
    stop_at: Option<tokio::time::Instant>,
}

impl KnownCard {
    fn new(card: VaultCard) -> Self {
        let left = Duration::from_millis(card.expires_at_ms.saturating_sub(crate::wall_clock_ms()));
        Self {
            stop_at: tokio::time::Instant::now()
                .checked_add(left.saturating_sub(VAULT_CARD_MARGIN)),
            card,
        }
    }

    fn running_out(&self) -> bool {
        let margin = VAULT_CARD_MARGIN.as_millis() as u64;
        self.stop_at
            .is_some_and(|stop| tokio::time::Instant::now() >= stop)
            || crate::wall_clock_ms().saturating_add(margin) > self.card.expires_at_ms
    }
}

/// When the vault last answered. Both clocks are kept, because the runtime's one
/// can stand still while the computer sleeps.
struct Heard {
    at: tokio::time::Instant,
    wall_ms: u64,
}

impl Heard {
    fn now() -> Self {
        Self {
            at: tokio::time::Instant::now(),
            wall_ms: crate::wall_clock_ms(),
        }
    }

    fn longer_ago_than(&self, limit: Duration) -> bool {
        self.at.elapsed() >= limit
            || crate::wall_clock_ms().saturating_sub(self.wall_ms) >= limit.as_millis() as u64
    }
}

/// How waiting for the person's answer to the vault's own card ended.
enum VaultWait {
    Released(LoginMaterial),
    Refused(BrowserError),
    /// The caller stopped the call.
    Cancelled,
}

impl VaultWait {
    fn ended(decision: &'static str) -> Self {
        Self::Refused(BrowserError::FillRefused(FillRefusal::ApprovalNotGiven {
            decision,
            asked: true,
        }))
    }
}

/// Repeat the question to a vault that is asking the person itself, until it
/// answers with the login or a refusal or the wait has to end.
///
/// The planned page is checked right before every question. The vault spends a
/// permission for one use when it releases the login, so it must not be asked
/// for a page that changed while the person was deciding.
async fn wait_for_vault(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    (plan, question): (&FillPlan, &VaultQuestion<'_>),
    first: Option<VaultCard>,
    limit: Duration,
    stopped: impl std::future::Future<Output = VaultWait>,
) -> VaultWait {
    let started = tokio::time::Instant::now();
    let give_up = started + limit;
    let mut known = first.map(KnownCard::new);
    let mut heard = Heard::now();
    tokio::pin!(stopped);
    loop {
        let pause = if started.elapsed() < VAULT_LATER_AFTER {
            VAULT_PAUSE
        } else {
            VAULT_LATER_PAUSE
        };
        let next = (tokio::time::Instant::now() + pause).min(give_up);
        tokio::select! {
            biased;
            end = &mut stopped => return end,
            () = tokio::time::sleep_until(next) => {}
        }
        if tokio::time::Instant::now() >= give_up {
            return VaultWait::ended(WAITING);
        }
        if let Err(error) = planes
            .browser
            .check_planned_login(&facts.identity, plan)
            .await
        {
            return VaultWait::Refused(error);
        }
        // The page check waits for other work in this conversation, so the time
        // may be up now although it wasn't before.
        if tokio::time::Instant::now() >= give_up {
            return VaultWait::ended(WAITING);
        }
        if known.as_ref().is_some_and(KnownCard::running_out)
            || heard.longer_ago_than(VAULT_REMEMBERS_A_NO)
        {
            return VaultWait::ended("expired");
        }
        // A question cut off here drops whatever its answer held.
        let answer = tokio::select! {
            biased;
            end = &mut stopped => return end,
            answer = tokio::time::timeout_at(give_up, question.ask()) => answer,
        };
        if matches!(answer, Ok(Ok(_))) {
            heard = Heard::now();
        }
        match answer {
            Err(_) => return VaultWait::ended(WAITING),
            Ok(Ok(SecretUseAnswer::Released(material))) => return VaultWait::Released(material),
            Ok(Ok(SecretUseAnswer::VaultAsksPerson(Some(card)))) => {
                // Another card before the end of the known one is a new question
                // to the person: another call of this Fonso has used up a yes for
                // one use. The wait goes on for it. After that end, the known
                // card ran out.
                if known.as_ref().is_some_and(|known| {
                    known.card.request_id != card.request_id && known.running_out()
                }) {
                    return VaultWait::ended("expired");
                }
                // The end of a card moves while the vault checks an answer.
                if known.as_ref().is_none_or(|known| known.card != card) {
                    known = Some(KnownCard::new(card));
                }
            }
            Ok(Ok(SecretUseAnswer::VaultAsksPerson(None))) => {
                if known.is_some() {
                    return VaultWait::ended("expired");
                }
                if started.elapsed() >= VAULT_NO_CARD_AFTER {
                    return VaultWait::Refused(BrowserError::FillRefused(NOT_ASKED));
                }
            }
            // This question was open a moment ago, so a vault that gives no
            // reason means the person's no.
            Ok(Ok(SecretUseAnswer::PendingLimit { reason })) => {
                return VaultWait::Refused(BrowserError::FillRefused(pending_limit(
                    reason != Some(PendingLimitReason::Other),
                )));
            }
            // The vault went back to leaving the question to this module, so
            // the card it had filed is over. The agent's next call files one.
            Ok(Ok(SecretUseAnswer::ApprovalRequired(_))) => return VaultWait::ended("expired"),
            Ok(Ok(SecretUseAnswer::Refused { reason })) => {
                return VaultWait::Refused(BrowserError::FillRefused(question.refused(reason)));
            }
            // The vault may be restarting; its card stays open meanwhile.
            Ok(Err(SourceUnavailable)) => {}
        }
    }
}

/// Hold the call while the vault asks the person itself, and fill only if the
/// vault releases the login while the call waits.
async fn wait_for_vault_then_fill(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    request: (u16, u32, u64),
    (plan, question): (FillPlan, &VaultQuestion<'_>),
    card: Option<VaultCard>,
    park_limit: Duration,
) -> Result<Value, CapabilityResultValidationError> {
    let browser = &planes.browser;
    let identity = &facts.identity;
    // Nobody follows such a call who could use a later answer. The vault has
    // filed its card all the same, so the refusal says that the person was asked.
    let without_waiting = if card.is_some() {
        FillRefusal::ApprovalNotGiven {
            decision: "asked_without_waiting",
            asked: true,
        }
    } else {
        NOT_ASKED
    };
    if crate::codemode::legacy_run(facts) || facts.flow_id.is_some() {
        return refuse(planes, facts, without_waiting).await;
    }
    let Some(cancel) = planes.cancellations.get(request) else {
        return not_approved(planes, facts, &Ending::NoCard(NoCard::CallEnded)).await;
    };
    match crate::browser_consent::live(facts, planes, request.0, request.1) {
        Ok(_) => {}
        Err(Ending::NoCard(NoCard::NoAgentSession)) => {
            return refuse(planes, facts, without_waiting).await;
        }
        Err(ending) => return not_approved(planes, facts, &ending).await,
    }
    let limit = if crate::codemode::active() {
        park_limit.min(VAULT_PROGRAM_WAIT)
    } else {
        park_limit
    };
    let mut drain = planes.drain_signal.subscribe();
    let stopped = async {
        tokio::select! {
            biased;
            _ = drain.wait_for(|value| *value) => VaultWait::ended("module_draining"),
            _ = cancel.cancelled() => VaultWait::Cancelled,
            () = planes.routes.closed(request.0, request.1) => VaultWait::ended("route_closed"),
        }
    };
    let end = {
        if let Some(terminal) = crate::terminal_arbiter::TerminalArbiter::current() {
            terminal.set_step(crate::terminal_arbiter::CallStep::Consent);
        }
        // The call waits for a person, as on a card of ours, so it counts
        // neither as busy work nor toward the time shown for its own work.
        let guard = crate::call_context::ROUTE_GUARD.try_with(Arc::clone).ok();
        let _parked = guard.as_ref().map(|guard| guard.park_on_consent());
        let _person_wait = crate::tool_display::PersonWait::start();
        Box::pin(wait_for_vault(
            planes,
            facts,
            (&plan, question),
            card,
            limit,
            stopped,
        ))
        .await
    };
    let result = match end {
        VaultWait::Released(material) => fill_released(planes, facts, plan, material).await,
        VaultWait::Refused(BrowserError::FillRefused(FillRefusal::ApprovalNotGiven {
            decision: WAITING,
            ..
        })) => {
            // Read only now, so that no other fill waits for it.
            let announced = tokio::select! {
                biased;
                _ = cancel.cancelled() => false,
                announced = question.source.announces_answers() => announced,
            };
            Err(BrowserError::FillRefused(if announced {
                FillRefusal::ApprovalWillBeAnnounced
            } else {
                FillRefusal::ApprovalNotGiven {
                    decision: WAITING,
                    asked: true,
                }
            }))
        }
        VaultWait::Refused(error) => Err(error),
        // Stopping the call didn't answer the question.
        VaultWait::Cancelled => Ok(json!({"outcome": "cancelled"})),
    };
    browser.finish_fill_reply(browser.fill_reply(identity, result).await)
}

/// File the vault's approval card, hold the call on it, and fill only if the
/// person approves while the call waits.
async fn approve_then_fill(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    request: (u16, u32, u64),
    (plan, question): (FillPlan, &VaultQuestion<'_>),
    approval: Approval,
    park_limit: Duration,
) -> Result<Value, CapabilityResultValidationError> {
    let browser = &planes.browser;
    let identity = &facts.identity;
    if crate::codemode::legacy_run(facts) {
        return not_approved(planes, facts, &Ending::NoCard(NoCard::NoAgentSession)).await;
    }
    if facts.flow_id.is_some() {
        // An unattended flow has nobody to ask.
        return not_approved(planes, facts, &Ending::NoCard(NoCard::NoAgentSession)).await;
    }
    let Some(cancel) = planes.cancellations.get(request) else {
        return not_approved(planes, facts, &Ending::NoCard(NoCard::CallEnded)).await;
    };
    let live = match crate::browser_consent::live(facts, planes, request.0, request.1) {
        Ok(live) => live,
        Err(ending) => return not_approved(planes, facts, &ending).await,
    };
    let mut session = match planes.consent.session(&live).await {
        Ok(session) => session,
        Err(error) => return not_approved(planes, facts, &Ending::of_refusal(&error)).await,
    };
    if !session.supports_secret_use_approval() {
        return refuse(
            planes,
            facts,
            FillRefusal::ApprovalServiceRefused(
                crate::cingulate_client::desk::SecretUseRefusal::MissingCapability,
            ),
        )
        .await;
    }
    let Ok(card) = CardRequest::secret_use(&secret_use_card(&approval)) else {
        return not_approved(planes, facts, &Ending::DeliveryFailed).await;
    };
    let subject = crate::cingulate_client::subject::secret_use(
        &identity.conversation_key,
        &approval.request_id,
    );
    let detached = crate::codemode::active();
    // A drain must not acknowledge the answer before a program's call is
    // recorded as held on the card.
    let serialization = planes.consent.settlement_lock(live.session());
    let settlement = if crate::codemode::accepts_held() {
        Some(serialization.lock().await)
    } else {
        None
    };
    let raised = match planes.consent.open_card_for(live.session(), &subject) {
        Some(open) => Ok(open.elicitation_id),
        None if crate::codemode::ends_on_card() => session.raise_detached(card, &subject).await,
        None => session.raise(card, &subject).await,
    };
    let id = match raised {
        Ok(id) => id,
        Err(ending) => return not_approved(planes, facts, &ending).await,
    };
    if let Err(ending) = session.hold_for_program(&id, CardKind::SecretUse).await {
        return not_approved(planes, facts, &ending).await;
    }
    drop(settlement);
    let pending = || {
        let reply = crate::cingulate_client::desk::pending_reply(&id);
        async move { browser.finish_fill_reply(browser.fill_reply(identity, Ok(reply)).await) }
    };
    if detached {
        return pending().await;
    }
    let mut drain = planes.drain_signal.subscribe();
    let mut draining = false;
    let cancelled = async {
        tokio::select! {
            biased;
            _ = drain.wait_for(|value| *value) => { draining = true; LetGo::Withdraw },
            _ = cancel.cancelled() => if planes.routes.get(request.0, request.1).is_some() && planes.routes.carries_conversation(&identity.conversation_key) { LetGo::Detach } else { LetGo::Withdraw },
        }
    };
    let guard = crate::call_context::ROUTE_GUARD.try_with(Arc::clone).ok();
    let parked = guard.as_ref().map(|guard| guard.park_on_consent());
    let ending = session.park(&id, park_limit, cancelled).await;
    drop(parked);
    match ending {
        InCall::Settled(Ending::Granted { .. }) => {
            let _ = planes.consent.mark_applied(&id);
            // The vault recorded the approval from the person's answer; asked
            // again, it releases the login.
            let result = match browser.check_planned_login(identity, &plan).await {
                Err(error) => Err(error),
                Ok(()) => match question.ask().await {
                    Ok(SecretUseAnswer::Released(material)) => {
                        fill_released(planes, facts, plan, material).await
                    }
                    Ok(SecretUseAnswer::Refused { reason }) => {
                        Err(BrowserError::FillRefused(question.refused(reason)))
                    }
                    Ok(_) => Err(BrowserError::FillRefused(question.refused(None))),
                    Err(SourceUnavailable) => {
                        Err(BrowserError::FillRefused(FillRefusal::VaultUnavailable))
                    }
                },
            };
            let (execution, reason) = if result.is_ok() {
                (Execution::Executed, None)
            } else {
                (
                    Execution::ApprovedNotExecuted,
                    Some(ExecutionReason::RefusedAtDispatch),
                )
            };
            let _ = session
                .report_execution_reason(&id, execution, reason)
                .await;
            browser.finish_fill_reply(browser.fill_reply(identity, result).await)
        }
        InCall::Pending { .. } => pending().await,
        InCall::Cancelled if !draining => {
            // Stopping the call did not decline the approval.
            let reply = browser
                .fill_reply(identity, Ok(json!({"outcome": "cancelled"})))
                .await;
            browser.finish_fill_reply(reply)
        }
        InCall::Settled(ending) => {
            let _ = planes.consent.mark_applied(&id);
            not_approved(planes, facts, &ending).await
        }
        InCall::LeftToProgram(ending) => not_approved(planes, facts, &ending).await,
        InCall::Cancelled => {
            refuse(
                planes,
                facts,
                FillRefusal::ApprovalNotGiven {
                    decision: "module_draining",
                    asked: true,
                },
            )
            .await
        }
        InCall::RouteClosed => {
            refuse(
                planes,
                facts,
                FillRefusal::ApprovalNotGiven {
                    decision: "route_closed",
                    asked: true,
                },
            )
            .await
        }
    }
}
