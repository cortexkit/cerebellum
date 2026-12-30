use super::{json, Arc, CingulateOpener, DoubleState, Mutex, Value};
use crate::browser_standing_grants::{ManualWallClock, WallClock};
use crate::cingulate_client::live_call::LiveCall;
use crate::cingulate_client::route::{BoxFuture, CallError, CingulateRoute};
use crate::cingulate_client::{features::CingulateFeatures, wire};

/// A consent service double that answers a site card with the chosen option
/// and keeps both the request and its answer available for assertions.
pub(crate) struct SiteCingulate {
    state: Arc<Mutex<DoubleState>>,
    pub(super) decision: Mutex<String>,
    pub(crate) cards: Mutex<Vec<Value>>,
    pub(super) next_id: Mutex<Option<String>>,
    pub(super) answers: Mutex<Vec<Value>>,
    pub(crate) clock: Mutex<Option<Arc<ManualWallClock>>>,
    /// The grant store whose suspend-inclusive clock the computer reads when it
    /// accepts an answer. When set, each answer reports that reading.
    pub(super) uptime: Mutex<Option<Arc<crate::agent_grants::AgentGrants>>>,
    /// A suspend-inclusive test clock that advances with `clock`, so the
    /// millisecond an answer takes passes on both clocks.
    pub(crate) elapsed: Mutex<Option<Arc<crate::agent_grants::TestWebsiteClock>>>,
    pub(crate) features: Mutex<CingulateFeatures>,
}

impl SiteCingulate {
    pub(super) fn new(state: Arc<Mutex<DoubleState>>) -> Self {
        Self {
            state,
            decision: Mutex::default(),
            cards: Mutex::default(),
            next_id: Mutex::default(),
            answers: Mutex::default(),
            clock: Mutex::default(),
            uptime: Mutex::default(),
            elapsed: Mutex::default(),
            features: Mutex::default(),
        }
    }
}

pub(super) struct SiteOpener(pub(super) Arc<SiteCingulate>);
struct SiteCingulateRoute(Arc<SiteCingulate>);

impl CingulateOpener for SiteOpener {
    fn open<'a>(
        &'a self,
        _live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        let route = SiteCingulateRoute(Arc::clone(&self.0));
        Box::pin(async move { Ok(Box::new(route) as Box<dyn CingulateRoute>) })
    }
}

impl CingulateRoute for SiteCingulateRoute {
    fn features(&self) -> Option<CingulateFeatures> {
        Some(*self.0.features.lock().unwrap())
    }

    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            let id = params["elicitation_id"].clone();
            match method {
                wire::CONSENT_REQUEST => {
                    let mut cards = self.0.cards.lock().unwrap();
                    cards.push(params);
                    let mut state = self.0.state.lock().unwrap();
                    if state.human_during_card {
                        state.human_during_card = false;
                        for tab in state.tabs.values_mut().filter(|tab| tab.owner.is_some()) {
                            tab.interaction += 1;
                        }
                    }
                    if state.remove_group_on_card {
                        state.remove_group_on_card = false;
                        state.tabs.get_mut("handed").unwrap().group = false;
                    }
                    let id = self
                        .0
                        .next_id
                        .lock()
                        .unwrap()
                        .take()
                        .unwrap_or_else(|| format!("el_site_{}", cards.len()));
                    Ok(json!({"elicitation_id": id}))
                }
                wire::CONSENT_AWAIT => {
                    let delay = self.0.state.lock().unwrap().consent_delay;
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let choice = self.0.decision.lock().unwrap().clone();
                    let answered_at_ms = if let Some(clock) = self.0.clock.lock().unwrap().as_ref()
                    {
                        clock.advance_ms(1);
                        if let Some(elapsed) = self.0.elapsed.lock().unwrap().as_ref() {
                            elapsed.advance_ms(1);
                        }
                        clock.now_ms()
                    } else {
                        crate::wall_clock_ms()
                    };
                    let mut answer = json!({"elicitation_id":id,"state":"answered",
                        "answered_choice_id":choice,"answered_at_ms":answered_at_ms});
                    if let Some(accepted) = self
                        .0
                        .uptime
                        .lock()
                        .unwrap()
                        .as_ref()
                        .and_then(|store| store.accepted_uptime_ms())
                    {
                        answer["answered_uptime_ms"] = json!(accepted);
                    }
                    self.0.answers.lock().unwrap().push(answer.clone());
                    Ok(answer)
                }
                wire::CONSENT_ANSWERS => {
                    let answers = self.0.answers.lock().unwrap();
                    Ok(json!({"records":*answers,"cursor":answers.len()}))
                }
                wire::CONSENT_ACK => {
                    let mut answers = self.0.answers.lock().unwrap();
                    let cursor = params["cursor"].as_u64().unwrap() as usize;
                    answers.drain(..cursor);
                    Ok(params)
                }
                wire::CONSENT_WITHDRAW => Ok(json!({"elicitation_id":id,"state":"withdrawn"})),
                wire::CONSENT_DETACH => {
                    Ok(json!({"elicitation_id":id,"state":"pending","detached":true}))
                }
                wire::CONSENT_REPORT_EXECUTION => Ok(
                    json!({"elicitation_id":id,"state":"answered","execution":params["execution"]}),
                ),
                _ => panic!("a site card made an unexpected Cingulate call: {method}"),
            }
        })
    }
}
