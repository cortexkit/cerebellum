//! An Approvals that keeps its cards, for tests that go on across calls,
//! sessions and restarts of the module.
//!
//! It follows the rules of `consent-requester-v2` for a module's own cards: a
//! session reads only its own answers, the module's own route reads them all
//! with `all_scopes`, and an acknowledgement on one side takes them from the
//! other.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::Notify;

use super::refusal;
use crate::cingulate_client::features::CingulateFeatures;
use crate::cingulate_client::live_call::{LiveCall, SessionKey};
use crate::cingulate_client::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};
use crate::cingulate_client::wire;

struct Card {
    session: SessionKey,
    record: Value,
    /// Its place among the answers, once it is settled.
    place: Option<i64>,
    acknowledged: bool,
}

#[derive(Default)]
struct State {
    features: CingulateFeatures,
    away: bool,
    lose: Option<&'static str>,
    hold_awaits: bool,
    cards: Vec<Card>,
    answers: i64,
    /// Whether the module or a session called, the method, and its params.
    calls: Vec<(Caller, String, Value)>,
    opened: Vec<Caller>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    Module,
    Session,
}

#[derive(Default)]
pub(crate) struct Approvals {
    state: Mutex<State>,
    changed: Notify,
}

impl Approvals {
    pub(crate) fn new(own_cards: bool) -> Arc<Self> {
        let approvals = Arc::new(Self::default());
        approvals.state().features = CingulateFeatures {
            option_group: true,
            no_expiry: true,
            answer_uptime: true,
            own_cards,
            ..Default::default()
        };
        approvals
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// Another version of Approvals starts.
    pub(crate) fn offer_own_cards(&self, offered: bool) {
        self.state().features.own_cards = offered;
    }

    /// Approvals is stopped, or runs again.
    pub(crate) fn set_away(&self, away: bool) {
        self.state().away = away;
    }

    /// The next call of this method gets no reply and does nothing.
    pub(crate) fn lose_next(&self, method: &'static str) {
        self.state().lose = Some(method);
    }

    /// Whether a waiting call hears of an answer only once this is `false` again.
    pub(crate) fn hold_awaits(&self, hold: bool) {
        self.state().hold_awaits = hold;
        self.changed.notify_waiters();
    }

    /// A card that an earlier process of the module filed.
    pub(crate) fn file(&self, session: &SessionKey, id: &str, agent: &str) {
        self.state().cards.push(Card {
            session: session.clone(),
            record: json!({
                "elicitation_id": id, "state": "pending", "subject": {"agent_id": agent},
            }),
            place: None,
            acknowledged: false,
        });
    }

    /// The person chooses `option` at `at` (wall time and elapsed reading, in ms).
    pub(crate) fn answer(&self, id: &str, option: &str, at: (u64, u64)) {
        {
            let mut state = self.state();
            state.answers += 1;
            let place = state.answers;
            let card = state
                .cards
                .iter_mut()
                .find(|card| card.record["elicitation_id"] == id)
                .unwrap_or_else(|| panic!("no card {id}"));
            assert_eq!(card.record["state"], "pending", "{id} can't be answered");
            card.record["state"] = json!("answered");
            card.record["answered_choice_id"] = json!(option);
            card.record["answered_at_ms"] = json!(at.0);
            card.record["answered_uptime_ms"] = json!(at.1);
            card.place = Some(place);
        }
        self.changed.notify_waiters();
    }

    /// Change what a record says, as another version of Approvals might.
    pub(crate) fn edit(&self, id: &str, change: impl FnOnce(&mut Value)) {
        let mut state = self.state();
        let card = state
            .cards
            .iter_mut()
            .find(|card| card.record["elicitation_id"] == id);
        change(&mut card.unwrap().record);
    }

    /// The feed is as if nobody had acknowledged anything.
    pub(crate) fn forget_acknowledgements(&self) {
        for card in &mut self.state().cards {
            card.acknowledged = false;
        }
    }

    pub(crate) fn record(&self, id: &str) -> Value {
        let state = self.state();
        let card = state
            .cards
            .iter()
            .find(|card| card.record["elicitation_id"] == id);
        card.map_or(Value::Null, |card| card.record.clone())
    }

    /// The cards that the person can still answer.
    pub(crate) fn open(&self) -> Vec<String> {
        self.state()
            .cards
            .iter()
            .filter(|card| card.record["state"] == "pending")
            .map(|card| card.record["elicitation_id"].as_str().unwrap().to_owned())
            .collect()
    }

    pub(crate) fn unacknowledged(&self) -> Vec<String> {
        self.state()
            .cards
            .iter()
            .filter(|card| card.place.is_some() && !card.acknowledged)
            .map(|card| card.record["elicitation_id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The methods that this caller used, in order.
    pub(crate) fn methods(&self, caller: Caller) -> Vec<String> {
        self.state()
            .calls
            .iter()
            .filter(|(by, ..)| *by == caller)
            .map(|(_, method, _)| method.clone())
            .collect()
    }

    pub(crate) fn opened(&self, caller: Caller) -> usize {
        self.state()
            .opened
            .iter()
            .filter(|by| **by == caller)
            .count()
    }

    /// Wait until `done` holds for what Approvals knows.
    pub(crate) async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        tokio::time::timeout(crate::test_support::HANG_GUARD, self.becomes(done))
            .await
            .unwrap_or_else(|_| panic!("Approvals never got to: {what}"));
    }

    async fn becomes(&self, done: impl Fn(&Self) -> bool) {
        loop {
            let mut changed = std::pin::pin!(self.changed.notified());
            changed.as_mut().enable();
            if done(self) {
                return;
            }
            changed.await;
        }
    }

    fn open_route(
        self: &Arc<Self>,
        session: Option<SessionKey>,
    ) -> Result<Box<dyn CingulateRoute>, CallError> {
        let features = {
            let mut state = self.state();
            if state.away {
                return Err(CallError::Transport { code: None });
            }
            state.opened.push(if session.is_some() {
                Caller::Session
            } else {
                Caller::Module
            });
            state.features
        };
        Ok(Box::new(Route {
            approvals: Arc::clone(self),
            session,
            features,
        }))
    }
}

impl CingulateOpener for Arc<Approvals> {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        let opened = self.open_route(Some(live.session().clone()));
        Box::pin(async { opened })
    }

    fn open_own(&self) -> BoxFuture<'_, Result<Box<dyn CingulateRoute>, CallError>> {
        let opened = self.open_route(None);
        Box::pin(async { opened })
    }

    fn features(&self) -> BoxFuture<'_, Option<CingulateFeatures>> {
        let state = self.state();
        let features = (!state.away).then_some(state.features);
        Box::pin(async move { features })
    }
}

struct Route {
    approvals: Arc<Approvals>,
    session: Option<SessionKey>,
    features: CingulateFeatures,
}

impl Route {
    fn reaches(&self, card: &Card) -> bool {
        self.session
            .as_ref()
            .is_none_or(|session| *session == card.session)
    }

    async fn settled(&self, id: &str, wait: Duration) {
        let settled = self.approvals.becomes(|approvals| {
            approvals.record(id)["state"] != "pending" && !approvals.state().hold_awaits
        });
        let _ = tokio::time::timeout(wait, settled).await;
    }

    fn answer_to(&self, method: &str, params: &Value) -> Result<Value, CallError> {
        let mut state = self.approvals.state();
        let state = &mut *state;
        let everything = params["all_scopes"] == true;
        if !params["all_scopes"].is_null() && (self.session.is_some() || !everything) {
            return Err(refusal("elicitation_requester_refused"));
        }
        match method {
            wire::CONSENT_REQUEST => {
                let session = self
                    .session
                    .clone()
                    .ok_or_else(|| refusal("elicitation_requester_refused"))?;
                let id = format!("el_{}", state.cards.len() + 1);
                let mut record = params.clone();
                record["elicitation_id"] = json!(id);
                record["state"] = json!("pending");
                state.cards.push(Card {
                    session,
                    record,
                    place: None,
                    acknowledged: false,
                });
                return Ok(json!({"elicitation_id": id}));
            }
            wire::CONSENT_ANSWERS => {
                // On its own route a module without the mark gets only what it
                // filed there, which is nothing.
                let reads = self.session.is_some() || everything;
                let since = params["since"].as_i64().unwrap();
                let mut answers: Vec<_> = state
                    .cards
                    .iter()
                    .filter(|card| reads && self.reaches(card) && !card.acknowledged)
                    .filter_map(|card| Some((card.place?, card.record.clone())))
                    .filter(|(place, _)| *place > since)
                    .collect();
                answers.sort_by_key(|(place, _)| *place);
                let cursor = answers.last().map_or(since, |(place, _)| *place);
                let records: Vec<_> = answers.into_iter().map(|(_, record)| record).collect();
                return Ok(json!({"records": records, "cursor": cursor}));
            }
            wire::CONSENT_ACK => {
                let cursor = params["cursor"].as_i64().unwrap();
                for card in &mut state.cards {
                    if self.reaches(card) && card.place.is_some_and(|place| place <= cursor) {
                        card.acknowledged = true;
                    }
                }
                return Ok(json!({"ok": true}));
            }
            _ => {}
        }
        let id = params["elicitation_id"].as_str().unwrap_or_default();
        let card = state
            .cards
            .iter_mut()
            .find(|card| card.record["elicitation_id"] == id)
            .ok_or_else(|| refusal("elicitation_not_found"))?;
        if !self.reaches(card) {
            return Err(refusal("elicitation_not_owner"));
        }
        let pending = card.record["state"] == "pending";
        match method {
            wire::CONSENT_WITHDRAW if pending => card.record["state"] = json!("withdrawn"),
            wire::CONSENT_REPORT_EXECUTION => {
                card.record["execution"] = params["execution"].clone();
                card.record["execution_reason"] = params["reason"].clone();
            }
            wire::CONSENT_DETACH | wire::CONSENT_GET | wire::CONSENT_WITHDRAW => {}
            wire::CONSENT_AWAIT if self.session.is_some() => {}
            _ => return Err(refusal("elicitation_requester_refused")),
        }
        let mut reply = card.record.clone();
        if method == wire::CONSENT_DETACH && pending {
            reply["detached"] = json!(true);
        }
        Ok(reply)
    }
}

impl CingulateRoute for Route {
    fn features(&self) -> Option<CingulateFeatures> {
        Some(self.features)
    }

    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            {
                let mut state = self.approvals.state();
                if state.away {
                    return Err(CallError::Transport { code: None });
                }
                let caller = if self.session.is_some() {
                    Caller::Session
                } else {
                    Caller::Module
                };
                state
                    .calls
                    .push((caller, method.to_owned(), params.clone()));
                if state.lose.take_if(|lost| *lost == method).is_some() {
                    return Err(CallError::Transport { code: None });
                }
            }
            if method == wire::CONSENT_AWAIT {
                self.approvals.changed.notify_waiters();
                let wait = Duration::from_millis(params["timeout_ms"].as_u64().unwrap());
                let id = params["elicitation_id"].as_str().unwrap_or_default();
                self.settled(id, wait).await;
            }
            let answer = self.answer_to(method, &params);
            self.approvals.changed.notify_waiters();
            answer
        })
    }
}
