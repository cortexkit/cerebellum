//! Browser permission questions are sent to Cingulate, the consent service,
//! only while an agent call is live. Answers arriving after the reply are
//! applied by a later call, not by a task waiting after the caller has left.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::sync::watch;

use crate::cingulate_client::card::{CardDetails, CardKind, CardRequest, GrantCardRequest};
use crate::cingulate_client::desk::{
    agent_website_kind, Apply, ApplyFailed, ConsentDesk, DeskSession, Ending, InCall, LetGo,
    NoCard, RaisedCard, WebsiteEffect,
};
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::BoxFuture;
use crate::cingulate_client::wire::{CardState as State, Record};
use crate::consent_drain::{AppliedSettlement, ConsentEffects};
use crate::fleet_permissions::Enclosed;
use crate::management::{ManagementPlane, PreparedConsent, Question};
use crate::website_grants::{BrowserGrantSettlement, WebsiteAnswer};
use crate::{AcceptedBindFacts, BoundRoute, Planes};

#[derive(Default)]
pub(crate) struct BrowserCards {
    pub creation: tokio::sync::Mutex<()>,
    state: Mutex<CardState>,
}

#[derive(Default)]
struct CardState {
    /// A later call may read the new card before its request returns locally.
    /// This marker prevents that call from withdrawing it as an abandoned card
    /// while its returned id is being attached to the pending record.
    creating: BTreeSet<String>,
    open: BTreeMap<String, Arc<Completion>>,
}

impl BrowserCards {
    /// A card's question ended with its chat. What was saved with the card brings it
    /// back if its answer still counts.
    pub(crate) fn forget(&self, ids: &[String]) {
        let mut state = self.state.lock().unwrap();
        state.open.retain(|id, _| !ids.contains(id));
    }
}

pub(crate) struct Completion {
    done: Arc<watch::Sender<bool>>,
    result: Mutex<Option<(Ending, BrowserGrantSettlement)>>,
    applying: Mutex<bool>,
}

impl Completion {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            done: Arc::new(watch::channel(false).0),
            result: Mutex::new(None),
            applying: Mutex::new(false),
        })
    }
}

pub(crate) fn live(
    facts: &AcceptedBindFacts,
    routes: &Arc<crate::RouteBindings>,
    channel: u16,
    epoch: u32,
) -> Result<LiveCall, Ending> {
    live_for_conversation(
        facts,
        routes,
        channel,
        epoch,
        &facts.identity.conversation_key,
    )
}

pub(crate) fn live_for_conversation(
    facts: &AcceptedBindFacts,
    routes: &Arc<crate::RouteBindings>,
    channel: u16,
    epoch: u32,
    conversation_key: &str,
) -> Result<LiveCall, Ending> {
    let stamp = crate::permission_scope::card_stamp(facts);
    if stamp.is_none() {
        return Err(Ending::NoCard(NoCard::NoAgentSession));
    }
    let guard = crate::call_context::ROUTE_GUARD
        .try_with(Arc::clone)
        .map_err(|_| Ending::NoCard(NoCard::CallEnded))?;
    LiveCall::from_accepted(
        facts,
        &guard,
        Arc::new(BoundRoute {
            routes: Arc::clone(routes),
            channel,
            epoch,
            conversation_key: conversation_key.to_owned(),
        }),
    )
    .map_err(|error| Ending::NoCard(NoCard::of_not_live(error)))
}

pub(crate) fn word(ending: &Ending, decline: &str) -> &'static str {
    match ending {
        Ending::Granted { .. } => "allow",
        Ending::Declined { choice_id } if choice_id == decline => "declined",
        Ending::Declined { .. } => "unrecognized_answer",
        Ending::NoAnswer => "no_answer",
        Ending::NotPutToAnyone => "not_put_to_anyone",
        Ending::DeliveryFailed => "undeliverable",
        Ending::Withdrawn => "question_withdrawn",
        Ending::NoCard(reason) => reason.reason().unwrap_or("cancelled"),
    }
}

pub(crate) fn unavailable(reply: &mut Value, ending: &Ending, decline: &str) {
    reply["outcome"] = json!("consent_unavailable");
    reply.as_object_mut().unwrap().remove("ask_id");
    reply["detail"]["reason"] = json!(word(ending, decline));
    if let Ending::NoCard(reason) = ending {
        reply["remedy"] = json!(reason.remedy());
    } else if let Some(remedy) = crate::in_call_grant_remedy(word(ending, decline)) {
        reply["remedy"] = json!(remedy);
    }
}

pub(crate) fn in_call_refusal(reply: &mut Value, ending: &Ending) {
    if matches!(ending, Ending::NoCard(_)) {
        unavailable(reply, ending, crate::website_grants::BROWSER_GRANT_DECLINE);
    } else {
        let decision = word(ending, crate::website_grants::BROWSER_GRANT_DECLINE);
        reply["detail"]["decision"] = json!(decision);
        if let Some(remedy) = crate::in_call_grant_remedy(decision) {
            reply["remedy"] = json!(remedy);
        }
    }
}

struct Creating<'a> {
    cards: &'a BrowserCards,
    subject: String,
}
impl Drop for Creating<'_> {
    fn drop(&mut self) {
        self.cards
            .state
            .lock()
            .unwrap()
            .creating
            .remove(&self.subject);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum WebsiteTiming {
    InCall,
    InAdvance,
}

impl WebsiteTiming {
    pub(crate) fn build(
        self,
        body: &Value,
        deadline: Duration,
        requester_ref: Option<&str>,
    ) -> Result<GrantCardRequest, crate::cingulate_client::card::NotACard> {
        let build = match self {
            Self::InCall => GrantCardRequest::website_access_in_call,
            Self::InAdvance => GrantCardRequest::website_access_in_advance,
        };
        build(body, deadline, requester_ref, None)
    }
}

/// File the permission snapshot under the consent service's returned id before
/// waiting for its answer. Serializing creation prevents two calls asking about
/// the same conversation and origins from raising separate questions.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn raise(
    management: &ManagementPlane,
    desk: &crate::cingulate_client::desk::ConsentDesk,
    live: &LiveCall,
    session: &mut DeskSession<'_>,
    website_timing: WebsiteTiming,
    question: &Question,
    detached: bool,
    device_check_setting: bool,
) -> Result<(String, Arc<Completion>), Ending> {
    // Only website cards are everyday cards. The profile questions raised here
    // follow no device check setting.
    let device_check = matches!(question.prepared, PreparedConsent::Browser(_))
        && session.everyday_device_check(device_check_setting)?;
    // A caller that suspends on the card is held on it instead (see
    // `DeskSession::hold_for_program`).
    let detached = detached && !crate::codemode::accepts_held();
    let serialization = desk.settlement_lock(live.session());
    let _settlement = if crate::codemode::accepts_held() {
        Some(serialization.lock().await)
    } else {
        None
    };
    let _creation = management.websites.browser_consent.creation.lock().await;
    management
        .websites
        .browser_consent
        .state
        .lock()
        .unwrap()
        .open
        .retain(|id, completion| !*completion.done.borrow() && desk.raised(id).is_some());
    let subject =
        crate::cingulate_client::subject::with_device_check(question.subject(), device_check);
    enum Request {
        Website(GrantCardRequest),
        Ordinary(CardRequest),
    }
    let body = &question.body;
    let deadline = question.deadline;
    let requester = crate::call_context::current_call_key();
    let reference = requester.as_deref();
    let request = match &question.prepared {
        PreparedConsent::Browser(_) => website_timing
            .build(body, deadline, reference)
            .map(|card| Request::Website(card.everyday(device_check_setting))),
        PreparedConsent::Rebind(_) => {
            CardRequest::profile_reidentification(body, deadline, reference, None)
                .map(Request::Ordinary)
        }
        PreparedConsent::Clear(_) => {
            CardRequest::stuck_profile_clearance(body, deadline, reference, None)
                .map(Request::Ordinary)
        }
    }
    .map_err(|_| Ending::DeliveryFailed)?;
    let card: &CardDetails = match &request {
        Request::Website(card) => card,
        Request::Ordinary(card) => card,
    };
    let kind = card.kind;
    let grant_ids = session.delivered_grant_ids(card);
    if !question.matches_delivered_browser_grants(&grant_ids) {
        return Err(Ending::DeliveryFailed);
    }
    #[cfg(windows)]
    let saved_rebind = management.profiles.uses_saved_windows_rebind(kind);
    let open = if matches!(request, Request::Website(_)) {
        desk.unapplied(live.session()).into_iter().find(|card| {
            !card.lifecycle.ended
                && !desk.is_lost_to_a_call(card)
                && !card.lifecycle.answer_lost
                && card.subject == subject
                && card.grant_ids == grant_ids
                && crate::cingulate_client::desk::agent_website_kind(card.kind)
                && management
                    .websites
                    .same_browser_offer(question, &card.elicitation_id)
        })
    } else {
        desk.open_card_for(live.session(), &subject)
    };
    if let Some(card) = open {
        #[cfg(windows)]
        let may_join = !saved_rebind || management.profiles.has_saved_windows_rebind(&card);
        #[cfg(not(windows))]
        let may_join = true;
        let completion = management
            .websites
            .browser_consent
            .state
            .lock()
            .unwrap()
            .open
            .get(&card.elicitation_id)
            .cloned();
        if let Some(completion) = completion.filter(|_| may_join) {
            management.rekey_consent(kind, &question.ask_id, None);
            session.hold_for_program(&card.elicitation_id, kind).await?;
            return Ok((card.elicitation_id, completion));
        }
        #[cfg(windows)]
        if saved_rebind {
            if may_join {
                session.hold_for_program(&card.elicitation_id, kind).await?;
                return Ok((card.elicitation_id, Completion::new()));
            }
            // A card with no usable preview cannot approve this request.
            if let Err(ending) = session.withdraw(&card.elicitation_id).await {
                if desk.raised(&card.elicitation_id).is_some() {
                    return Err(ending);
                }
            }
        } else {
            return Err(Ending::DeliveryFailed);
        }
        #[cfg(not(windows))]
        return Err(Ending::DeliveryFailed);
    }
    management
        .websites
        .browser_consent
        .state
        .lock()
        .unwrap()
        .creating
        .insert(subject.clone());
    let _creating = Creating {
        cards: &management.websites.browser_consent,
        subject: subject.clone(),
    };
    let observation = management.websites.begin_agent_website(
        desk,
        live.session(),
        question,
        &subject,
        &grant_ids,
    )?;
    #[cfg(windows)]
    let delivered_deadline_ms = saved_rebind
        .then(|| session.delivered_rebind_deadline_ms(card))
        .flatten();
    let ask_id = match request {
        Request::Website(card) => {
            session
                .raise_grant(card, &subject, management.agent_grants(), detached)
                .await
        }
        Request::Ordinary(card) if detached => session.raise_detached(card, &subject).await,
        Request::Ordinary(card) => session.raise(card, &subject).await,
    }?;
    session.hold_for_program(&ask_id, kind).await?;
    #[cfg(windows)]
    if saved_rebind {
        // The returned id and the preview must both survive before reporting
        // that this detached question can be answered after a restart.
        let recorded = desk.save().is_ok()
            && desk.raised(&ask_id).is_some_and(|raised| {
                management
                    .profiles
                    .save_windows_rebind(&raised, question, delivered_deadline_ms)
                    .is_ok()
            });
        if !recorded {
            let _ = session.withdraw(&ask_id).await;
            return Err(Ending::DeliveryFailed);
        }
    }
    if let Some(observation) = observation {
        let current = desk.raised(&ask_id).ok_or(Ending::DeliveryFailed)?;
        if let Err(ending) =
            management
                .websites
                .register_agent_website(question, current, observation)
        {
            let _ = session.withdraw(&ask_id).await;
            return Err(ending);
        }
        if let Some(write) = management.websites.write_of_agent_website(&ask_id) {
            desk.save_write(&ask_id, write);
        }
    } else {
        #[cfg(windows)]
        if !saved_rebind {
            management.record_prepared_consent(question, &ask_id);
        }
        #[cfg(not(windows))]
        management.record_prepared_consent(question, &ask_id);
    }
    let completion = Completion::new();
    management
        .websites
        .browser_consent
        .state
        .lock()
        .unwrap()
        .open
        .insert(ask_id.clone(), Arc::clone(&completion));
    Ok((ask_id, completion))
}

/// Take in the permission that the person's device signed with this answer, if there is
/// one, and write down in the record what became of it. The card's own history gets it from
/// [`note_enclosed`], once the answer is settled.
async fn take_in(
    management: &ManagementPlane,
    card: &RaisedCard,
    record: &mut Record,
    waits: bool,
) {
    let answer = record.answered_choice_id.as_ref();
    let Some(choice) = answer.filter(|id| card.grant_ids.contains(id)) else {
        return;
    };
    if record.state != State::Answered || !agent_website_kind(card.kind) {
        return;
    }
    let Some(containers) = record.grant_containers() else {
        return;
    };
    let offered = crate::website_grants::lasting_choice_on(card, choice);
    let enclosed = management
        .agent_grants()
        .take_in_answer(containers, offered.as_ref(), waits)
        .await;
    record.enclosed = Some(enclosed);
}

/// Note with the card what the signed permission of a settled answer did. A card keeps the
/// first note, so only whoever settles the answer may make it.
pub(crate) fn note_enclosed(desk: &ConsentDesk, record: &Record) {
    let effect = match &record.enclosed {
        Some(Enclosed::InForce(rows)) => WebsiteEffect::applied(rows),
        Some(Enclosed::Refused | Enclosed::RemovedSince) => Some(WebsiteEffect::NotApplied),
        // The rows for 30 minutes are noted where they are written. A permission that only
        // waits can come into force at any moment, so nothing is known of it here.
        Some(Enclosed::ThirtyMinutes(_) | Enclosed::Later) | None => None,
    };
    if let Some((effect, card)) = effect.zip(desk.raised(&record.elicitation_id)) {
        desk.note_website_effect(&card, effect);
    }
}

fn settle(
    management: &ManagementPlane,
    kind: CardKind,
    id: &str,
    ending: &Ending,
    answer: Option<WebsiteAnswer<'_>>,
) -> Result<BrowserGrantSettlement, ApplyFailed> {
    match kind {
        CardKind::WebsiteAccessInCall | CardKind::WebsiteAccessInAdvance => {
            let result = management
                .websites
                .settle_browser_grant_sync(id, Some(ending), answer);
            if result.is_ok() {
                management.websites.forget_agent_website(id);
            }
            result
        }
        CardKind::ProfileReidentification => Ok(
            if management
                .profiles
                .settle_profile_root_rebind_sync(id, Some(ending))
            {
                BrowserGrantSettlement::NotGranted
            } else {
                BrowserGrantSettlement::UnknownAsk
            },
        ),
        CardKind::StuckProfileClearance => {
            management
                .profiles
                .settle_launch_recovery_clear_sync(id, ending, Instant::now());
            Ok(BrowserGrantSettlement::NotGranted)
        }
        _ => Err(ApplyFailed("not a browser consent kind".into())),
    }
}

pub(crate) fn settle_failed(
    management: &ManagementPlane,
    kind: CardKind,
    question: &Question,
    ending: &Ending,
) {
    management.record_prepared_consent(question, &question.ask_id);
    let _ = settle(management, kind, &question.ask_id, ending, None);
}

fn elect(
    management: &ManagementPlane,
    kind: CardKind,
    id: &str,
    ending: &Ending,
    completion: &Completion,
    answer: Option<WebsiteAnswer<'_>>,
) -> Result<bool, ApplyFailed> {
    {
        let mut applying = completion.applying.lock().unwrap();
        if *applying {
            return Err(ApplyFailed(
                "the elected browser caller is still storing the effect".into(),
            ));
        }
        if completion.result.lock().unwrap().is_some() {
            return Ok(false);
        }
        *applying = true;
    }
    let enclosed = answer.as_ref().map(|answer| (answer.desk, answer.record));
    let result = settle(management, kind, id, ending, answer);
    if let Ok(result) = &result {
        match enclosed {
            Some((desk, record)) if *result == BrowserGrantSettlement::RemovedSince => {
                if let Some(card) = desk.raised(&record.elicitation_id) {
                    desk.note_website_effect(&card, WebsiteEffect::NotApplied);
                }
            }
            Some((desk, record)) => note_enclosed(desk, record),
            None => {}
        }
        *completion.result.lock().unwrap() = Some((ending.clone(), result.clone()));
    }
    *completion.applying.lock().unwrap() = false;
    result.map(|_| true)
}

pub(crate) async fn park(
    planes: &Planes,
    session: &mut DeskSession<'_>,
    id: &str,
    completion: Arc<Completion>,
    limit: Duration,
    cancelled: impl std::future::Future<Output = LetGo>,
) -> (InCall, BrowserGrantSettlement) {
    let end = tokio::time::Instant::now() + limit;
    let mut done = completion.done.subscribe();
    // Longer than the wait itself: the answer is only settled below, and taking in what the
    // person signed can take a second.
    let _waiting = planes.consent.wait_in_place(id);
    let result = tokio::select! {
        result = session.park_recording(id, limit, cancelled) => Some(result),
        _ = done.wait_for(|done| *done) => None,
    };
    let result = match (result, planes.consent.raised(id)) {
        (Some((InCall::Settled(_), Some(mut record))), Some(card)) => {
            Box::pin(take_in(&planes.management, &card, &mut record, true)).await;
            let ending = Ending::of_record(&record, &card).unwrap_or(Ending::NoAnswer);
            Some((InCall::Settled(ending), Some(record)))
        }
        (result, _) => result,
    };
    match result {
        Some((InCall::Settled(ref ending), record)) => {
            let removals = &planes.management.agent_grants().revoke_drain;
            removals.wait().await;
            loop {
                let serialization = session.settlement_lock();
                let lock = serialization.lock().await;
                let result = elect(
                    &planes.management,
                    CardKind::WebsiteAccessInCall,
                    id,
                    ending,
                    &completion,
                    record.as_ref().map(|record| WebsiteAnswer {
                        desk: &planes.consent,
                        record,
                        store: planes.management.agent_grants(),
                    }),
                );
                match result {
                    Ok(true) => {
                        if let Some((card, record)) = planes.consent.raised(id).zip(record.as_ref())
                        {
                            planes.consent.note_website_answer(&card, record);
                        }
                        use crate::cingulate_client::wire::{Execution, ExecutionReason};
                        let refusal = match completion.result.lock().unwrap().as_ref() {
                            Some((
                                Ending::Granted { .. },
                                BrowserGrantSettlement::NotRecorded { .. },
                            )) => Some(ExecutionReason::GrantStoreUnavailable),
                            Some((Ending::Granted { .. }, settlement))
                                if !matches!(settlement, BrowserGrantSettlement::Granted(_)) =>
                            {
                                Some(ExecutionReason::RefusedAtDispatch)
                            }
                            Some((
                                Ending::Declined { .. },
                                BrowserGrantSettlement::UnrecognizedAnswer
                                | BrowserGrantSettlement::RemovedSince,
                            )) => Some(ExecutionReason::RefusedAtDispatch),
                            _ => None,
                        };
                        if let Some(reason) = refusal {
                            let _ = planes.consent.finish_execution(
                                id,
                                Execution::ApprovedNotExecuted,
                                Some(reason),
                            );
                        }
                        let _ = planes.consent.mark_applied(id);
                        completion.done.send_replace(true);
                        break;
                    }
                    Ok(false) => break,
                    // The next call finds the answer as it was. This one hears what it would
                    // hear if the permission couldn't be saved.
                    Err(_) if !removals.ready() => {
                        let reason = "grant_storage_unavailable";
                        return (
                            InCall::Settled(ending.clone()),
                            BrowserGrantSettlement::NotRecorded { reason },
                        );
                    }
                    Err(_) if tokio::time::Instant::now() < end => {
                        drop(lock);
                        tokio::task::yield_now().await;
                    }
                    Err(_) => {
                        drop(lock);
                        let _ = session.detach(id).await;
                        return (
                            InCall::Pending { ask_id: id.into() },
                            BrowserGrantSettlement::NotGranted,
                        );
                    }
                }
            }
        }
        Some((result, _)) => {
            if planes.consent.raised(id).is_none() {
                planes
                    .management
                    .rekey_consent(CardKind::WebsiteAccessInCall, id, None);
                completion.done.send_replace(true);
            }
            return (result, BrowserGrantSettlement::NotGranted);
        }
        None => {}
    }
    if !*done.borrow()
        && tokio::time::timeout_at(end, done.wait_for(|done| *done))
            .await
            .is_err()
    {
        let _ = session.detach(id).await;
        return (
            InCall::Pending { ask_id: id.into() },
            BrowserGrantSettlement::NotGranted,
        );
    }
    let result = completion.result.lock().unwrap().clone();
    result.map_or(
        (
            InCall::Settled(Ending::Withdrawn),
            BrowserGrantSettlement::NotGranted,
        ),
        |(ending, settled)| (InCall::Settled(ending), settled),
    )
}

struct BrowserEffects(
    Weak<ManagementPlane>,
    Weak<crate::cingulate_client::desk::ConsentDesk>,
);
impl ConsentEffects for BrowserEffects {
    #[cfg(windows)]
    fn check_remote_pending(&self, card: &RaisedCard) -> bool {
        self.0.upgrade().is_some_and(|management| {
            management.profiles.uses_saved_windows_rebind(card.kind)
                && !management
                    .websites
                    .browser_consent
                    .state
                    .lock()
                    .unwrap()
                    .creating
                    .contains(&card.subject)
        })
    }

    #[cfg(windows)]
    fn discard_pending(&self, card: &RaisedCard) {
        if let Some(management) = self.0.upgrade() {
            management.profiles.discard_saved_windows_rebind(card);
        }
    }

    fn has_pending(&self, card: &RaisedCard) -> bool {
        self.0.upgrade().is_some_and(|management| {
            #[cfg(windows)]
            if management.profiles.uses_saved_windows_rebind(card.kind) {
                // Include expired previews so settlement can remove them.
                return true;
            }
            let state = management.websites.browser_consent.state.lock().unwrap();
            state.creating.contains(&card.subject) || state.open.contains_key(&card.elicitation_id)
        })
    }
    fn restore(&self, card: &RaisedCard) -> bool {
        let Some(management) = self.0.upgrade() else {
            return false;
        };
        let restored =
            agent_website_kind(card.kind) && management.websites.restore_agent_website(card);
        if restored {
            let mut state = management.websites.browser_consent.state.lock().unwrap();
            state
                .open
                .insert(card.elicitation_id.clone(), Completion::new());
        }
        restored
    }
    fn take_in<'a>(
        &'a self,
        card: &'a RaisedCard,
        record: &'a mut Record,
        waits: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Some(management) = self.0.upgrade() {
                take_in(&management, card, record, waits).await;
            }
        })
    }
    fn apply(
        &self,
        card: &RaisedCard,
        record: &Record,
        ending: &Ending,
    ) -> Result<AppliedSettlement, ApplyFailed> {
        let Some(management) = self.0.upgrade() else {
            return Ok(AppliedSettlement {
                effect: Apply::NoRecord,
                completion: None,
            });
        };
        #[cfg(windows)]
        if management.profiles.uses_saved_windows_rebind(card.kind) {
            let state = management.websites.browser_consent.state.lock().unwrap();
            if state.creating.contains(&card.subject) {
                return Err(ApplyFailed(
                    "the browser card is still being recorded".into(),
                ));
            }
            drop(state);
            let effect = management
                .profiles
                .settle_saved_windows_rebind(card, ending);
            let completion = management
                .websites
                .browser_consent
                .state
                .lock()
                .unwrap()
                .open
                .remove(&card.elicitation_id);
            return Ok(AppliedSettlement {
                effect,
                completion: completion.map(|completion| Arc::clone(&completion.done)),
            });
        }
        let completion = management
            .websites
            .browser_consent
            .state
            .lock()
            .unwrap()
            .open
            .get(&card.elicitation_id)
            .cloned();
        let Some(completion) = completion else {
            return Err(ApplyFailed(
                "the browser card is still being recorded".into(),
            ));
        };
        let desk = self.1.upgrade();
        let elected = elect(
            &management,
            card.kind,
            &card.elicitation_id,
            ending,
            &completion,
            desk.as_deref().map(|desk| WebsiteAnswer {
                desk,
                record,
                store: management.agent_grants(),
            }),
        )?;
        if !elected && !*completion.done.borrow() {
            return Err(ApplyFailed(
                "the elected browser caller has not marked its effect applied".into(),
            ));
        }
        let failed_website = crate::cingulate_client::desk::agent_website_kind(card.kind)
            && matches!(
                record.state,
                crate::cingulate_client::wire::CardState::Answered
            )
            && card
                .grant_ids
                .iter()
                .any(|id| Some(id) == record.answered_choice_id.as_ref())
            && !matches!(
                completion.result.lock().unwrap().as_ref(),
                Some((_, BrowserGrantSettlement::Granted(_)))
            );
        let removed_since = matches!(
            completion.result.lock().unwrap().as_ref(),
            Some((_, BrowserGrantSettlement::RemovedSince))
        );
        Ok(AppliedSettlement {
            effect: if removed_since {
                Apply::RemovedSince
            } else if failed_website {
                Apply::NoRecord
            } else {
                Apply::Applied
            },
            completion: elected.then(|| Arc::clone(&completion.done)),
        })
    }
}

pub(crate) fn register(planes: &Planes) {
    let adapter = Arc::new(BrowserEffects(
        Arc::downgrade(&planes.management),
        Arc::downgrade(&planes.consent),
    ));
    for kind in [
        CardKind::WebsiteAccessInCall,
        CardKind::WebsiteAccessInAdvance,
        CardKind::ProfileReidentification,
        CardKind::StuckProfileClearance,
    ] {
        planes.consent_drain.register(kind, adapter.clone());
    }
}

#[cfg(all(test, windows))]
pub(crate) fn register_rebind_fixture(
    drain: &crate::consent_drain::ConsentDrain,
    management: &Arc<ManagementPlane>,
) {
    drain.register(
        CardKind::ProfileReidentification,
        Arc::new(BrowserEffects(Arc::downgrade(management), Weak::new())),
    );
}

#[cfg(test)]
mod tests {
    mod website_reader;
    mod website_writer;
    use super::*;
    use crate::agent_grants::{
        AgentGrant, AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, AgentGrants,
        BrowserTarget, FilesystemAgentGrantStorage, GrantHolder, GrantSubject, GrantWriteDirection,
        GrantWriteFailure, LegacyGrantSource, PendingGrantHealth,
    };
    use crate::browser_standing_grants::ManualWallClock;
    use crate::cingulate_client::desk::FileRegistryStore;
    use crate::cingulate_client::double::{Reply, ScriptedCingulate};
    use crate::test_support::HANG_GUARD;
    use crate::{Frame, FrameType, JournalPersistence};
    use cerebellum_core::health::HealthState;
    use subc_protocol::{BindIdentity, Flags, Priority, RouteTarget, PROTOCOL_VERSION};

    struct GrantStorage {
        inner: FilesystemAgentGrantStorage,
        writes: std::sync::atomic::AtomicUsize,
        /// Refuse every write while set.
        refuse: std::sync::atomic::AtomicBool,
        /// Advance this wall clock by 1 ms once, after the next successful save.
        advance_on_save: std::sync::Mutex<Option<Arc<ManualWallClock>>>,
        /// Let 1 ms pass on this elapsed clock once, after the next successful save.
        suspend_on_save: std::sync::Mutex<Option<Arc<crate::agent_grants::TestWebsiteClock>>>,
    }
    impl AgentGrantStorage for GrantStorage {
        fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
            self.inner.load()
        }
        fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
            self.writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(AgentGrantStoreError::WriteFailed {
                    detail: "refused by the test".into(),
                });
            }
            self.inner.save(state)?;
            if let Some(clock) = self.advance_on_save.lock().unwrap().take() {
                clock.advance_ms(1);
            }
            if let Some(clock) = self.suspend_on_save.lock().unwrap().take() {
                clock.suspend_ms(1);
            }
            Ok(())
        }
        fn save_with_recovery(
            &self,
            state: &AgentGrantStoreState,
            direction: GrantWriteDirection,
        ) -> Result<(), GrantWriteFailure> {
            self.writes
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.refuse.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(GrantWriteFailure::NotReplaced(
                    AgentGrantStoreError::WriteFailed {
                        detail: "refused by the test".into(),
                    },
                ));
            }
            let saved = self.inner.save_with_recovery(state, direction);
            if saved.is_ok() {
                if let Some(clock) = self.advance_on_save.lock().unwrap().take() {
                    clock.advance_ms(1);
                }
                if let Some(clock) = self.suspend_on_save.lock().unwrap().take() {
                    clock.suspend_ms(1);
                }
            }
            saved
        }
        fn retry_recovery(&self) -> Result<(), AgentGrantStoreError> {
            self.inner.retry_recovery()
        }
        fn retry_cleanup(&self) -> Result<(), AgentGrantStoreError> {
            self.inner.retry_cleanup()
        }
        fn pending_health(&self) -> Option<PendingGrantHealth> {
            self.inner.pending_health()
        }
    }
    impl LegacyGrantSource for GrantStorage {
        fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
            Ok(AgentGrantStoreState::default())
        }
    }

    struct Fixture {
        planes: Planes,
        guard: Arc<cerebellum_core::dispatch::InFlightGuard>,
        service: Arc<ScriptedCingulate>,
        root: std::path::PathBuf,
        grant_storage: Arc<GrantStorage>,
        clock: Arc<ManualWallClock>,
        /// The suspend-inclusive clock the grant store reads. Tests that let
        /// time pass advance it together with `clock`.
        uptime: Arc<crate::agent_grants::TestWebsiteClock>,
    }
    impl Fixture {
        fn new(unreadable: bool) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let root = std::env::temp_dir().join(format!(
                "browser-cards-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&root).unwrap();
            if unreadable {
                std::fs::write(root.join("registry.json"), br#"{"version":99,"cards":[]}"#)
                    .unwrap();
            }
            let service = ScriptedCingulate::new()
                .accept_execution_reports()
                .advertise_answer_uptime();
            let grant_storage = Arc::new(GrantStorage {
                inner: FilesystemAgentGrantStorage::new(
                    root.join(crate::agent_grants::AGENT_GRANT_STORE_FILE),
                ),
                writes: Default::default(),
                refuse: Default::default(),
                advance_on_save: Default::default(),
                suspend_on_save: Default::default(),
            });
            let clock = Arc::new(ManualWallClock::at(100));
            let uptime = crate::agent_grants::TestWebsiteClock::new();
            let mut planes = Planes::with_browser_config_journaling(
                Arc::new(HealthState::default()),
                None,
                JournalPersistence::Isolated,
            );
            planes.management = Arc::new(
                crate::management::ManagementPlane::new(Arc::new(
                    crate::computer_capability::apps::PlatformResolver::new(),
                ))
                .with_agent_grants(Arc::new(
                    AgentGrants::open(
                        grant_storage.clone(),
                        grant_storage.as_ref(),
                        Some("machine-test".into()),
                    )
                    .with_clock(clock.clone())
                    .with_lease_clock(uptime.clone()),
                )),
            );
            planes.browser = Arc::new(
                Arc::try_unwrap(planes.browser)
                    .ok()
                    .unwrap()
                    .with_shared_grants(planes.management.websites.browser_grants()),
            );
            let planes = planes.with_cingulate(
                Arc::new(service.clone()),
                Arc::new(FileRegistryStore::new(root.join("registry.json"))),
            );
            let facts = AcceptedBindFacts::from_bind(
                &BindIdentity::new("test", "browser-cards"),
                crate::session_caller_principal_for_test(),
                Some(
                    &json!({"agentProjectId":"browser-tests","sessionKind":"primary","effectiveCapabilityScope":["*"]}),
                ),
                None,
                &RouteTarget::ManagementSurface {
                    module_id: "cerebellum".into(),
                },
            );
            planes.routes.insert(
                4,
                1,
                facts.with_scope(Some(crate::computer_grants::tests::stamp("browser-tests"))),
            );
            Self {
                guard: Arc::new(planes.health.enter_request()),
                planes,
                service,
                root,
                grant_storage,
                clock,
                uptime,
            }
        }
        fn live(&self) -> LiveCall {
            let facts = self.planes.routes.get(4, 1).unwrap();
            crate::call_context::ROUTE_GUARD.sync_scope(self.guard.clone(), || {
                live(&facts, &self.planes.routes, 4, 1).unwrap()
            })
        }

        /// Let `ms` pass on both the wall clock and the suspend-inclusive clock.
        fn advance_ms(&self, ms: u64) {
            self.clock.advance_ms(ms);
            self.uptime.advance_ms(ms);
        }
        /// The suspend-inclusive reading an answer accepted now reports.
        fn accepted_now_ms(&self) -> u64 {
            self.uptime.now_ms()
        }
        /// The suspend-inclusive reading an answer reports if it was accepted
        /// at wall time `at`, while both clocks have advanced together since.
        fn accepted_at_ms(&self, at: u64) -> u64 {
            use crate::browser_standing_grants::WallClock as _;
            (self.uptime.now_ms() + at)
                .checked_sub(self.clock.now_ms())
                .unwrap()
        }
        async fn call(&self, method: &str, params: Value) -> Value {
            let frame = Frame::build_with_version(
                PROTOCOL_VERSION,
                FrameType::Request,
                Flags::new(false, Priority::Interactive, false),
                4,
                1,
                100,
                serde_json::to_vec(&json!({"method":method,"params":params})).unwrap(),
            )
            .unwrap();
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            crate::handle_frame_for_test(frame, &tx, &self.planes)
                .await
                .unwrap();
            let frame = tokio::time::timeout(HANG_GUARD, rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_ne!(frame.header.ty, FrameType::Request, "no reverse-lane frame");
            let reply = serde_json::from_slice(&frame.body).unwrap();
            assert!(rx.try_recv().is_err());
            reply
        }
        async fn open(&self) -> Value {
            self.call(
                crate::management::OPEN_GRANT,
                json!({"origins":["https://requested.example.com"],"hazards":[]}),
            )
            .await
        }
        fn grant(&self, subject: GrantSubject, expires_at_ms: Option<u64>) -> AgentGrant {
            let store = self.planes.management.agent_grants();
            let mut row = AgentGrant {
                id: String::new(),
                holder: GrantHolder::Head {
                    agent_id: "browser-tests".into(),
                },
                subject,
                browser_target: Some(BrowserTarget::AgentProfile),
                machine_uuid: "machine-test".into(),
                granted_at_ms: store.now_ms(),
                expires_at_ms,
                card_ref: Some("el_existing".into()),
                max_level: 2,
                hazards: Vec::new(),
                team_id: None,
                designated_requirement: None,
            };
            row.id = store.seed_grant(row.clone(), store.now_ms()).unwrap();
            row
        }
        fn writes(&self) -> usize {
            self.grant_storage
                .writes
                .load(std::sync::atomic::Ordering::SeqCst)
        }
        fn raised(&self, id: &str) {
            self.service.then(
                "consent.request",
                Reply::Result(json!({"elicitation_id":id})),
            );
            self.service.then(
                "consent.detach",
                Reply::Result(json!({"elicitation_id":id,"state":"pending","detached":true})),
            );
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    struct RequestGate {
        inner: Arc<ScriptedCingulate>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    struct GatedRoute {
        inner: Box<dyn crate::cingulate_client::route::CingulateRoute>,
        entered: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    }
    impl crate::cingulate_client::route::CingulateOpener for RequestGate {
        fn open<'a>(
            &'a self,
            live: &'a LiveCall,
        ) -> crate::cingulate_client::route::BoxFuture<
            'a,
            Result<
                Box<dyn crate::cingulate_client::route::CingulateRoute>,
                crate::cingulate_client::route::CallError,
            >,
        > {
            Box::pin(async move {
                Ok(Box::new(GatedRoute {
                    inner: self.inner.open(live).await?,
                    entered: self.entered.clone(),
                    release: self.release.clone(),
                })
                    as Box<dyn crate::cingulate_client::route::CingulateRoute>)
            })
        }
    }
    impl crate::cingulate_client::route::CingulateRoute for GatedRoute {
        fn features(&self) -> Option<crate::cingulate_client::features::CingulateFeatures> {
            self.inner.features()
        }
        fn call<'a>(
            &'a mut self,
            method: &'a str,
            params: Value,
        ) -> crate::cingulate_client::route::BoxFuture<
            'a,
            Result<Value, crate::cingulate_client::route::CallError>,
        > {
            Box::pin(async move {
                if method == "consent.request" {
                    self.entered.notify_one();
                    self.release.notified().await;
                }
                self.inner.call(method, params).await
            })
        }
    }

    #[tokio::test]
    async fn no_pending_record_exists_before_cingulate_returns_the_card_id() {
        let mut fixture = Fixture::new(false);
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        fixture.planes = fixture.planes.clone().with_cingulate(
            Arc::new(RequestGate {
                inner: fixture.service.clone(),
                entered: entered.clone(),
                release: release.clone(),
            }),
            Arc::new(FileRegistryStore::new(fixture.root.join("registry.json"))),
        );
        fixture.raised("el_returned");
        let caller = fixture.open();
        tokio::pin!(caller);
        tokio::select! {
            reply = &mut caller => panic!("request returned before the gate was released: {reply}"),
            _ = entered.notified() => {}
        }
        assert_eq!(
            fixture
                .planes
                .management
                .websites
                .browser_grant_pending_count()
                .await,
            0
        );
        release.notify_one();
        let reply = caller.await;
        assert_eq!(reply["ask_id"], "el_returned");
        assert_eq!(
            fixture
                .planes
                .management
                .websites
                .browser_grant_pending_count()
                .await,
            1
        );
        assert!(fixture
            .planes
            .management
            .consent_subject(CardKind::WebsiteAccessInAdvance, "el_returned")
            .is_some());
    }

    #[tokio::test]
    async fn an_in_flight_detach_is_not_swept_as_a_missing_memory_record() {
        let fixture = Fixture::new(false);
        fixture.service.then(
            "consent.request",
            Reply::Result(json!({"elicitation_id":"el_creating"})),
        );
        fixture.service.then("consent.detach", Reply::Hang);
        fixture.service.then(
            "consent.answers",
            Reply::Result(json!({"records":[],"cursor":1})),
        );
        fixture
            .service
            .then("consent.ack", Reply::Result(json!({"cursor":1})));
        let frame = Frame::build_with_version(PROTOCOL_VERSION, FrameType::Request, Flags::new(false, Priority::Interactive, false), 4, 1, 99, serde_json::to_vec(&json!({"method":"browser.open_grant","params":{"origins":["https://requested.example.com"],"hazards":[]}})).unwrap()).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(4);
        crate::handle_frame_for_test(frame.clone(), &tx, &fixture.planes)
            .await
            .unwrap();
        tokio::time::timeout(HANG_GUARD, async {
            while !fixture
                .service
                .methods()
                .iter()
                .any(|method| method == "consent.detach")
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert_eq!(
            fixture
                .planes
                .management
                .websites
                .browser_grant_pending_count()
                .await,
            0
        );
        fixture.call("test.drain", json!({})).await;
        assert_eq!(
            fixture.service.methods(),
            [
                "consent.request",
                "consent.detach",
                "consent.answers",
                "consent.ack"
            ]
        );
        assert!(fixture.planes.consent.raised("el_creating").is_some());
        assert_eq!(
            fixture
                .planes
                .management
                .websites
                .browser_grant_count()
                .await,
            0
        );
        let mut cancel = frame;
        cancel.header.ty = FrameType::Cancel;
        cancel.body.clear();
        crate::handle_frame_for_test(cancel, &tx, &fixture.planes)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn open_grant_live_domain_covers_subdomains_without_cingulate_or_writes() {
        for expiry in [None, Some(1_800_100)] {
            let fixture = Fixture::new(false);
            let row = fixture.grant(GrantSubject::Domain("example.com".into()), expiry);
            let writes = fixture.writes();
            fixture.raised("el_unexpected");
            let reply = fixture
                .call(
                    crate::management::OPEN_GRANT,
                    json!({"origins":["https://child.example.com"],"severity_tier":2,"hazards":[]}),
                )
                .await;
            assert_eq!(reply["outcome"], "granted", "{reply}");
            assert_eq!(reply["origins"], json!(["https://child.example.com"]));
            assert!(reply.get("ask_id").is_none());
            assert!(fixture.service.methods().is_empty());
            assert_eq!(fixture.writes(), writes);
            let store = fixture.planes.management.agent_grants();
            assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), vec![row]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_bus_outage_reasks_for_both_site_and_all_sites_grants() {
        for subject in [
            GrantSubject::Domain("example.com".into()),
            GrantSubject::AllSites,
        ] {
            let fixture = Fixture::new(false);
            fixture.grant(subject, None);
            fixture.raised("el_drain_pending");
            let bus = crate::grant_revokes::tests::offline(&fixture.planes);
            let start = tokio::time::Instant::now();
            let reply = fixture.open().await;
            assert_eq!(start.elapsed(), std::time::Duration::from_secs(2));
            assert_eq!(reply["outcome"], "consent_pending", "{reply}");
            assert_eq!(reply["ask_id"], "el_drain_pending");
            assert_eq!(
                fixture.service.methods(),
                ["consent.request", "consent.detach"]
            );
            bus.abort();
        }
    }

    #[tokio::test]
    async fn open_grant_all_sites_excludes_non_public_origins_and_hazards() {
        for (origin, hazards, expected) in [
            ("https://example.com", json!([]), "granted"),
            ("http://localhost", json!([]), "consent_pending"),
            ("http://192.168.1.10", json!([]), "consent_pending"),
            ("https://intranet.local", json!([]), "consent_pending"),
            ("https://service.internal", json!([]), "consent_pending"),
            ("https://example.com:8443", json!([]), "consent_pending"),
            (
                "https://example.com",
                json!(["credential_form_submit"]),
                "consent_pending",
            ),
            (
                "https://example.com",
                json!(["financial_form_submit"]),
                "consent_pending",
            ),
            (
                "https://example.com",
                json!(["unverified_form_contents"]),
                "consent_pending",
            ),
        ] {
            let fixture = Fixture::new(false);
            fixture.grant(GrantSubject::AllSites, None);
            let writes = fixture.writes();
            fixture.raised("el_missing");
            let reply = fixture
                .call(
                    crate::management::OPEN_GRANT,
                    json!({"origins":[origin],"severity_tier":2,"hazards":hazards}),
                )
                .await;
            assert_eq!(reply["outcome"], expected, "{origin}: {reply}");
            assert_eq!(fixture.writes(), writes);
            if expected == "granted" {
                assert!(fixture.service.methods().is_empty());
            } else {
                assert_eq!(
                    reply,
                    crate::website_grants::website_offer::website_pending_reply("el_missing")
                );
                assert_eq!(
                    fixture.service.calls()[0].1["scope"]["origins"],
                    json!([origin])
                );
                assert_eq!(
                    fixture.service.methods(),
                    ["consent.request", "consent.detach"]
                );
            }
        }
    }

    #[tokio::test]
    async fn open_grant_expired_thirty_minute_grant_asks_again() {
        let fixture = Fixture::new(false);
        fixture.grant(GrantSubject::Domain("example.com".into()), Some(1_800_100));
        // Thirty minutes pass on the elapsed clock, which alone ends the
        // temporary grant; the wall clock moves with it.
        fixture.clock.advance_ms(1_800_001);
        fixture.uptime.advance_ms(1_800_001);
        fixture.raised("el_expired_retry");
        let reply = fixture.open().await;
        assert_eq!(reply["outcome"], "consent_pending", "{reply}");
        assert_eq!(reply["ask_id"], "el_expired_retry");
        assert_eq!(
            fixture.service.methods(),
            ["consent.request", "consent.detach"]
        );
    }

    #[tokio::test]
    async fn open_grant_partial_coverage_asks_only_for_missing_origins() {
        let fixture = Fixture::new(false);
        fixture.grant(GrantSubject::Domain("example.com".into()), None);
        fixture.raised("el_partial");
        let reply = fixture
            .call(
                crate::management::OPEN_GRANT,
                json!({
                    "origins":["https://child.example.com","https://missing.example.org"],
                    "severity_tier":2,
                    "hazards":[],
                }),
            )
            .await;
        // The covered site is left out of the question, and neither list is
        // repeated in the reply the agent reads while the person decides.
        assert_eq!(
            reply,
            crate::website_grants::website_offer::website_pending_reply("el_partial")
        );
        assert_eq!(
            fixture.service.methods(),
            ["consent.request", "consent.detach"]
        );
        assert_eq!(
            fixture.service.calls()[0].1["scope"]["origins"],
            json!(["https://missing.example.org"])
        );
        let request = fixture.service.calls()[0].1.to_string();
        assert!(request.contains("missing.example.org"), "{request}");
        assert!(!request.contains("example.com"), "{request}");
        let raised = fixture.planes.consent.raised("el_partial").unwrap();
        assert_eq!(
            fixture
                .planes
                .management
                .consent_subject(CardKind::WebsiteAccessInAdvance, "el_partial")
                .as_deref(),
            Some(raised.subject.as_str())
        );
        let (base, _) = raised.subject.split_once(":website_access_v1=").unwrap();
        assert_eq!(
            base,
            crate::cingulate_client::subject::website_access_in_call(
                &fixture
                    .planes
                    .routes
                    .get(4, 1)
                    .unwrap()
                    .identity
                    .conversation_key,
                &["https://missing.example.org".into()],
            )
        );
    }

    #[tokio::test]
    async fn open_grant_late_always_answer_never_raises_a_second_card() {
        for acknowledged in [true, false] {
            let fixture = Fixture::new(false);
            fixture.raised("el_late_always");
            assert_eq!(fixture.open().await["outcome"], "consent_pending");
            fixture.service.then(
                "consent.answers",
                Reply::Result(json!({"records":[{
                    "elicitation_id":"el_late_always",
                    "state":"answered",
                    "answered_choice_id":crate::website_grants::BrowserGrantChoice::OriginAlways.option_id(),
                    "answered_at_ms":100,
                }],"cursor":1})),
            );
            fixture.service.then(
                "consent.ack",
                if acknowledged {
                    Reply::Result(json!({"cursor":1}))
                } else {
                    Reply::Refused("elicitation_store_error")
                },
            );
            assert_eq!(fixture.open().await["outcome"], "granted");
            let methods = fixture.service.methods();
            assert_eq!(
                methods,
                [
                    "consent.request",
                    "consent.detach",
                    "consent.answers",
                    "consent.ack"
                ]
            );
            let card = fixture.planes.consent.raised("el_late_always");
            if acknowledged {
                assert!(card.unwrap().lifecycle.acked);
            } else {
                assert!(card.unwrap().applied);
            }
            let writes = fixture.writes();
            let mut expected = methods.clone();
            if !acknowledged {
                // The failed acknowledgement is retried by the next call, which
                // reads the feed again but neither re-applies the answer nor
                // raises a second card.
                fixture.service.then(
                    "consent.answers",
                    Reply::Result(json!({"records":[{
                        "elicitation_id":"el_late_always",
                        "state":"answered",
                        "answered_choice_id":crate::website_grants::BrowserGrantChoice::OriginAlways.option_id(),
                        "answered_at_ms":100,
                    }],"cursor":1})),
                );
                fixture
                    .service
                    .then("consent.ack", Reply::Result(json!({"cursor":1})));
                expected.extend(["consent.answers".to_string(), "consent.ack".to_string()]);
            }
            assert_eq!(fixture.open().await["outcome"], "granted");
            assert_eq!(fixture.service.methods(), expected);
            assert_eq!(fixture.writes(), writes);
            let store = fixture.planes.management.agent_grants();
            let rows = store.live_rows(None, store.now_ms()).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].subject, GrantSubject::Domain("example.com".into()));
            assert_eq!(rows[0].expires_at_ms, None);
            assert_eq!(rows[0].card_ref.as_deref(), Some("el_late_always"));
        }
    }

    #[tokio::test]
    async fn asked_ahead_detaches_without_await_or_reverse_frame() {
        let fixture = Fixture::new(false);
        fixture.raised("el_browser_1");
        let reply = fixture.open().await;
        assert_eq!(reply["outcome"], "consent_pending");
        assert_eq!(reply["ask_id"], "el_browser_1");
        assert_eq!(
            fixture.service.methods(),
            ["consent.request", "consent.detach"]
        );
        let request = &fixture.service.calls()[0].1;
        assert_eq!(request["urgency"], "normal");
        assert_eq!(request["expires_in_ms"], 1_800_000);
        assert!(request.get("dedup_key").is_none());
        assert!(fixture
            .planes
            .management
            .consent_subject(CardKind::WebsiteAccessInAdvance, "el_browser_1")
            .is_some());
    }

    /// One answer covering several sites changes all of their grants or none:
    /// the answer's single durable write fails, so neither site is granted.
    /// Temporary rows are never saved, so the write that succeeds leaves the
    /// file without them while both sites are live in memory.
    #[tokio::test]
    async fn a_multi_site_answer_grants_every_site_or_none() {
        for (refuse, answer_delayed) in [(true, false), (false, false), (false, true)] {
            let fixture = Fixture::new(false);
            let second = GrantSubject::Origin("https://second.example.net".into());
            fixture
                .grant_storage
                .refuse
                .store(refuse, std::sync::atomic::Ordering::SeqCst);
            fixture.raised("el_two_sites");
            let reply = fixture
                .call(
                    crate::management::OPEN_GRANT,
                    json!({"origins":["https://first.example.org","https://second.example.net"],
                        "hazards":[]}),
                )
                .await;
            assert_eq!(reply["outcome"], "consent_pending", "{reply}");
            fixture.advance_ms(29 * 60_000);
            let settled_at = fixture.planes.management.agent_grants().now_ms();
            let answered_at = if answer_delayed { 100 } else { settled_at };
            fixture.service.then(
                "consent.answers",
                Reply::Result(json!({"records":[{"elicitation_id":"el_two_sites",
                    "state":"answered","answered_choice_id":"allow_30m",
                    "answered_at_ms":answered_at,"answered_uptime_ms":fixture.accepted_at_ms(answered_at)}],"cursor":1})),
            );
            fixture
                .service
                .then("consent.ack", Reply::Result(json!({"cursor":1})));
            fixture.call("test.drain", json!({})).await;
            let store = fixture.planes.management.agent_grants();
            let mut live = store.live_rows(None, store.now_ms()).unwrap();
            live.sort_by_key(|row| format!("{:?}", row.subject));
            let visible: Vec<_> = live.iter().map(|row| row.subject.clone()).collect();
            let durable = AgentGrantStorage::load(&fixture.grant_storage.inner).unwrap();
            assert_eq!(
                fixture
                    .grant_storage
                    .writes
                    .load(std::sync::atomic::Ordering::SeqCst),
                1
            );
            if refuse {
                assert!(visible.is_empty(), "{visible:?}");
                assert!(durable.is_none(), "{durable:?}");
            } else {
                assert_eq!(
                    visible,
                    [
                        GrantSubject::Origin("https://first.example.org".into()),
                        second
                    ]
                );
                assert!(live.iter().all(|row| row.granted_at_ms == settled_at
                    && row.expires_at_ms == Some(answered_at + 30 * 60_000)));
                assert_eq!(durable.map(|state| state.grants), Some(Vec::new()));
            }
        }
    }

    #[tokio::test]
    async fn late_browser_endings_are_applied_only_by_the_next_call_drain() {
        for (state, choice, granted) in [
            ("answered", "allow_30m", true),
            ("answered", "deny", false),
            ("expired", "", false),
        ] {
            let fixture = Fixture::new(false);
            fixture.raised("el_browser_late");
            assert_eq!(fixture.open().await["outcome"], "consent_pending");
            let mut record = json!({"elicitation_id":"el_browser_late","state":state,"answered_choice_id":choice});
            if granted {
                record["answered_at_ms"] = json!(100);
                record["answered_uptime_ms"] = json!(fixture.accepted_now_ms());
            }
            fixture.service.then(
                "consent.answers",
                Reply::Result(json!({"records":[record],"cursor":1})),
            );
            fixture
                .service
                .then("consent.ack", Reply::Result(json!({"cursor":1})));
            assert_eq!(
                fixture
                    .planes
                    .management
                    .websites
                    .browser_grant_pending_count()
                    .await,
                1
            );
            assert_eq!(
                fixture
                    .planes
                    .management
                    .websites
                    .browser_grant_count()
                    .await,
                0
            );
            fixture.call("test.drain", json!({})).await;
            assert_eq!(
                fixture
                    .planes
                    .management
                    .websites
                    .browser_grant_pending_count()
                    .await,
                0
            );
            assert_eq!(
                fixture
                    .planes
                    .management
                    .agent_grants()
                    .live_rows(None, fixture.planes.management.agent_grants().now_ms())
                    .unwrap()
                    .len(),
                usize::from(granted)
            );
            assert_eq!(
                fixture.service.methods(),
                [
                    "consent.request",
                    "consent.detach",
                    "consent.answers",
                    "consent.ack"
                ]
            );
            assert!(
                fixture
                    .planes
                    .consent
                    .raised("el_browser_late")
                    .unwrap()
                    .lifecycle
                    .acked
            );
        }
    }

    #[tokio::test]
    async fn refused_asked_ahead_requests_report_each_ending_word() {
        for (code, expected) in [
            ("elicitation_request_too_large", "undeliverable"),
            ("invalid_request", "undeliverable"),
            ("unknown_method", "undeliverable"),
            ("consent_unavailable", "undeliverable"),
            ("elicitation_store_error", "undeliverable"),
            ("cancelled", "undeliverable"),
            ("elicitation_requester_refused", "not_put_to_anyone"),
            ("elicitation_invalid_request", "undeliverable"),
            ("elicitation_unknown_kind", "undeliverable"),
            ("elicitation_fail_closed_required", "not_put_to_anyone"),
            ("consent_retired", "not_put_to_anyone"),
            ("elicitation_not_owner", "no_answer"),
            ("elicitation_not_found", "no_answer"),
            ("elicitation_invalid_execution", "undeliverable"),
            ("future_code", "undeliverable"),
        ] {
            let fixture = Fixture::new(false);
            fixture
                .service
                .then("consent.request", Reply::Refused(code));
            let reply = fixture.open().await;
            assert_eq!(reply["outcome"], "consent_unavailable", "{code}: {reply}");
            assert_eq!(reply["detail"]["reason"], expected, "{code}: {reply}");
            assert_eq!(fixture.service.methods(), ["consent.request"]);
            assert_eq!(
                fixture
                    .planes
                    .management
                    .websites
                    .browser_grant_pending_count()
                    .await,
                0
            );
            fixture.raised("el_retry");
            let conversation = fixture
                .planes
                .routes
                .get(4, 1)
                .unwrap()
                .identity
                .conversation_key;
            let noted = || {
                fixture
                    .planes
                    .management
                    .websites
                    .unreached_browser_grant_for_test(
                        &conversation,
                        "https://requested.example.com",
                    )
            };
            // Only a question nobody was shown is noted for the next request.
            let failed = noted().await;
            assert_eq!(
                failed.is_some(),
                expected == "not_put_to_anyone",
                "{code}: {failed:?}"
            );
            let retry = fixture.open().await;
            // The retry's card reached the consent service, so its reply says
            // only that it waits, under its own id, and what to do next.
            assert_eq!(
                retry,
                json!({
                    "outcome": "consent_pending",
                    "ask_id": "el_retry",
                    "remedy": "Wait for the person's answer. If the request was stopped, re-read before acting.",
                }),
                "{code}"
            );
            // Putting the retry's card up does not show that anyone saw it, so
            // the earlier question's note is kept.
            assert_eq!(noted().await, failed, "{code}");
        }
    }

    #[tokio::test]
    async fn failed_asked_ahead_detach_withdraws_and_reports_undeliverable() {
        let fixture = Fixture::new(false);
        fixture.service.then(
            "consent.request",
            Reply::Result(json!({"elicitation_id":"el_browser_bad_detach"})),
        );
        fixture
            .service
            .then("consent.detach", Reply::Refused("unknown_method"));
        fixture.service.then(
            "consent.withdraw",
            Reply::Result(json!({"elicitation_id":"el_browser_bad_detach","state":"withdrawn"})),
        );
        let reply = fixture.open().await;
        assert_eq!(reply["outcome"], "consent_unavailable");
        assert_eq!(reply["detail"]["reason"], "undeliverable");
        assert_eq!(
            fixture.service.methods(),
            ["consent.request", "consent.detach", "consent.withdraw"]
        );
        assert!(fixture
            .planes
            .consent
            .raised("el_browser_bad_detach")
            .is_none());
        assert_eq!(
            fixture
                .planes
                .management
                .websites
                .browser_grant_pending_count()
                .await,
            0
        );
    }

    #[tokio::test]
    async fn no_agent_or_unreadable_registry_opens_no_consent_route() {
        for unreadable in [false, true] {
            let fixture = Fixture::new(unreadable);
            if !unreadable {
                let facts = fixture.planes.routes.get(4, 1).unwrap();
                fixture.planes.routes.insert(4, 1, facts.with_scope(None));
            }
            let reply = fixture.open().await;
            assert_eq!(reply["outcome"], "consent_unavailable");
            assert_eq!(
                reply["detail"]["reason"],
                if unreadable {
                    "consent_registry_unreadable"
                } else {
                    "no_agent_session"
                }
            );
            assert_eq!(fixture.service.opens(), 0);
            assert_eq!(
                fixture
                    .planes
                    .management
                    .websites
                    .browser_grant_pending_count()
                    .await,
                0
            );
        }
    }

    struct Clearer(Mutex<Vec<String>>);
    impl crate::launch_recovery::LaunchRecoveryClearer for Clearer {
        fn preview(
            &self,
            project: &str,
            sequence: Option<u64>,
        ) -> Result<crate::launch_recovery::ClearPreview, crate::launch_recovery::ClearRefusal>
        {
            use crate::launch_recovery::*;
            Ok(ClearPreview {
                agent_project_id: project.into(),
                profile_uuid: "profile-test".into(),
                sequence: sequence.unwrap_or(7),
                reason: crate::browser_launch::RecoveryPendingReason::AttestationUntrusted,
                launched_at: None,
                evidence: ProfileEvidence {
                    processes: ProcessReading::NoneNamesDirectory { examined: 0 },
                    singleton_lock: SingletonLockReading::Absent,
                },
            })
        }
        fn clear(
            &self,
            _: &crate::launch_recovery::ClearPreview,
            id: &str,
        ) -> Result<(), crate::launch_recovery::ClearFailure> {
            self.0.lock().unwrap().push(id.into());
            Ok(())
        }
    }

    #[tokio::test]
    async fn late_clear_endings_settle_and_report_on_a_later_request() {
        for (state, choice, expected) in [
            ("answered", "clear", "cleared"),
            ("answered", "keep", "kept"),
            ("expired", "", "no_answer"),
        ] {
            let fixture = Fixture::new(false);
            let clearer = Arc::new(Clearer(Mutex::new(Vec::new())));
            fixture
                .planes
                .management
                .profiles
                .launch_recovery_registry()
                .publish(clearer.clone());
            fixture.raised("el_clear");
            let pending = fixture
                .call(
                    crate::management::CLEAR_LAUNCH_RECOVERY,
                    json!({"agent_project_id":"browser-tests","sequence":7}),
                )
                .await;
            assert_eq!(pending["outcome"], "consent_pending");
            assert_eq!(pending["ask_id"], "el_clear");
            assert!(clearer.0.lock().unwrap().is_empty());
            fixture.service.then("consent.answers", Reply::Result(json!({"records":[{"elicitation_id":"el_clear","state":state,"answered_choice_id":choice}],"cursor":1})));
            fixture
                .service
                .then("consent.ack", Reply::Result(json!({"cursor":1})));
            fixture.call("test.drain", json!({})).await;
            assert_eq!(
                clearer.0.lock().unwrap().len(),
                usize::from(choice == "clear")
            );
            fixture.raised("el_clear_retry");
            let retry = fixture
                .call(
                    crate::management::CLEAR_LAUNCH_RECOVERY,
                    json!({"agent_project_id":"browser-tests","sequence":7}),
                )
                .await;
            assert_eq!(retry["previous_answer"]["outcome"], expected);
            assert_eq!(
                fixture
                    .service
                    .methods()
                    .iter()
                    .filter(|method| method.as_str() == "consent.await")
                    .count(),
                0
            );
        }
    }

    #[tokio::test]
    async fn opaque_clear_id_uses_the_pending_incarnation_not_an_id_prefix() {
        let old = Fixture::new(false);
        old.planes
            .management
            .profiles
            .launch_recovery_registry()
            .publish(Arc::new(Clearer(Mutex::new(Vec::new()))));
        old.raised("el_opaque_old");
        assert_eq!(
            old.call(
                crate::management::CLEAR_LAUNCH_RECOVERY,
                json!({"agent_project_id":"browser-tests"})
            )
            .await["ask_id"],
            "el_opaque_old"
        );
        let new = Fixture::new(false);
        new.planes.management.profiles.copy_pending_clear_for_test(
            &old.planes.management.profiles,
            "el_opaque_old",
            "el_no_incarnation_prefix",
        );
        assert_eq!(
            new.planes
                .management
                .profiles
                .settle_launch_recovery_clear(
                    "el_no_incarnation_prefix",
                    Some(&json!({"decision":"clear"}))
                )
                .await,
            crate::profile::managed::ClearSettlement::AskedByEarlierStart
        );
    }

    #[tokio::test]
    async fn direct_clear_with_a_copied_stamp_opens_no_consent_route() {
        let fixture = Fixture::new(false);
        fixture
            .planes
            .management
            .profiles
            .launch_recovery_registry()
            .publish(Arc::new(Clearer(Mutex::new(Vec::new()))));
        let facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "operator"),
            Some(subc_protocol::Principal::Direct),
            Some(
                &json!({"agentProjectId":"browser-tests","sessionKind":"primary","effectiveCapabilityScope":["*"]}),
            ),
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        );
        fixture.planes.routes.insert(
            4,
            1,
            facts.with_scope(Some(crate::computer_grants::tests::stamp("browser-tests"))),
        );
        let reply = fixture
            .call(
                crate::management::CLEAR_LAUNCH_RECOVERY,
                json!({"agent_project_id":"browser-tests"}),
            )
            .await;
        assert_eq!(reply["outcome"], "consent_unavailable");
        assert_eq!(reply["detail"]["reason"], "no_agent_session");
        assert_eq!(fixture.service.opens(), 0);
        assert_eq!(
            fixture
                .planes
                .management
                .profiles
                .launch_recovery_clear_pending_count()
                .await,
            0
        );
    }

    #[tokio::test]
    async fn refused_consent_route_uses_the_refusal_row_remedy() {
        for (code, expected, remedy) in [
            (
                "scope_not_carrier",
                "not_a_carrier",
                "the agent session does not list cerebellum as a carrier; restart the session",
            ),
            (
                "scope_ended",
                "scope_ended",
                "this session has ended; call from the current session",
            ),
        ] {
            let fixture = Fixture::new(false);
            *fixture.service.refuse_open.lock().unwrap() = Some(code);
            let reply = fixture.open().await;
            assert_eq!(reply["outcome"], "consent_unavailable");
            assert_eq!(reply["detail"]["reason"], expected);
            assert_eq!(reply["remedy"], remedy);
            assert!(fixture.service.calls().is_empty());
        }
    }
}
