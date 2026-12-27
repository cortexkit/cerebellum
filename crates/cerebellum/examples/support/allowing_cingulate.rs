//! A scripted Cingulate route for desk probes, which answers every card the
//! way the person running the probe would.
//!
//! Running a probe is the person's consent to what it does, but a probe can't
//! name one answer for every card. Each kind offers different choices: an app
//! card offers "Allow <app> for 30 minutes", a takeover card offers "Allow your
//! mouse and keyboard once, only for this one action" and the whole-computer options. So the route reads the
//! options the card actually offers and picks the narrowest reusable grant:
//! 30 minutes on the app, then 30 minutes of the whole computer, then whatever
//! single-call approval is offered. It never picks "always" or "don't allow".
//!
//! Included with `#[path = "support/allowing_cingulate.rs"] mod
//! allowing_cingulate;` at the top level of a probe.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use cerebellum::cingulate_client::live_call::LiveCall;
use cerebellum::cingulate_client::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};
use cerebellum::cingulate_client::{Reply, ScriptedCingulate};
#[cfg(windows)]
use cerebellum_computer::platform::ProcessGrant;
#[cfg(windows)]
use cerebellum_windows::{retain_image_process, ProcessStartTime, RetainedProcessHandle};
use serde_json::{json, Value};
#[cfg(windows)]
use std::sync::Mutex;

/// The choices a probe may take, narrowest reusable grant first.
const PREFERRED: [&str; 3] = ["allow_30m", "computer_30m", "allow_once"];

/// The option a probe answers with, or None when the card offers none of
/// the choices a probe may take.
pub fn probe_choice(request: &Value) -> Option<&'static str> {
    choose(request, &PREFERRED)
}

fn choose(request: &Value, preferred: &[&'static str]) -> Option<&'static str> {
    let offered: Vec<&str> = request["options"]
        .as_array()?
        .iter()
        .filter_map(|option| option["id"].as_str())
        .collect();
    preferred.iter().copied().find(|id| offered.contains(id))
}

#[cfg(windows)]
fn running_app_choice(request: &Value, owned_target: Option<&str>) -> Option<&'static str> {
    let target = owned_target?;
    (request["scope"]["app"].as_str() == Some(target)
        && request["options"]
            .as_array()?
            .iter()
            .any(|option| option["id"] == "allow_running_app"))
    .then_some("allow_running_app")
}

#[cfg(windows)]
struct RunningApp {
    target: String,
    process: RetainedProcessHandle,
}

#[cfg(windows)]
pub struct RunningAppPermit<'a>(&'a Mutex<Option<RunningApp>>);

#[cfg(windows)]
impl Drop for RunningAppPermit<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().take();
    }
}

/// Opens one scripted route per card, naming its card `<prefix><n>`.
pub struct AllowingCingulate {
    prefix: &'static str,
    next: AtomicU64,
    choices: Option<&'static [&'static str]>,
    #[cfg(windows)]
    cards: Arc<Mutex<Vec<Value>>>,
    #[cfg(windows)]
    running_app: Arc<Mutex<Option<RunningApp>>>,
}

impl AllowingCingulate {
    pub fn new(prefix: &'static str) -> Self {
        Self::with_choices(prefix, None)
    }

    pub fn with_choices(prefix: &'static str, choices: Option<&'static [&'static str]>) -> Self {
        Self {
            prefix,
            next: AtomicU64::new(1),
            choices,
            #[cfg(windows)]
            cards: Arc::default(),
            #[cfg(windows)]
            running_app: Arc::default(),
        }
    }

    #[cfg(windows)]
    pub fn cards(&self) -> Arc<Mutex<Vec<Value>>> {
        Arc::clone(&self.cards)
    }

    /// Let the next call answer a process-only card for a fixture the probe owns.
    #[cfg(windows)]
    pub fn allow_running_app(&self, grant: &ProcessGrant) -> Result<RunningAppPermit<'_>, String> {
        let process = retain_image_process(grant.pid)
            .map_err(|error| format!("could not retain owned fixture process: {error:?}"))?;
        if !matches!(process.creation_time(), ProcessStartTime::Started(start)
            if grant.process_generation_evidence.parse::<u64>() == Ok(start))
        {
            return Err("owned fixture process generation changed".into());
        }
        let mut allowed = self.running_app.lock().unwrap();
        if allowed.is_some() {
            return Err("a fixture process is already awaiting approval".into());
        }
        *allowed = Some(RunningApp {
            target: grant.bundle_identity.clone(),
            process,
        });
        Ok(RunningAppPermit(&self.running_app))
    }
}

impl CingulateOpener for AllowingCingulate {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async move {
            let id = format!(
                "{}{}",
                self.prefix,
                self.next.fetch_add(1, Ordering::Relaxed)
            );
            let script = ScriptedCingulate::new();
            // Opening a route can first flush reports for earlier grants.
            #[cfg(any(target_os = "linux", windows))]
            let script = script.accept_execution_reports();
            #[cfg(target_os = "macos")]
            let script = if self.choices.is_some() {
                script.accept_execution_reports()
            } else {
                script
            };
            script.then(
                "consent.request",
                Reply::Result(json!({"elicitation_id": id})),
            );
            let inner = script.open(live).await?;
            Ok(Box::new(AllowingRoute {
                script,
                inner,
                id,
                choices: self.choices,
                #[cfg(windows)]
                cards: Arc::clone(&self.cards),
                #[cfg(windows)]
                running_app: Arc::clone(&self.running_app),
            }) as Box<dyn CingulateRoute>)
        })
    }
}

/// The milliseconds since boot, sleep included, as Approvals records them with an
/// answer.
fn uptime_ms() -> u64 {
    use cerebellum_core::clock::{MonotonicClock, SystemClock};
    SystemClock::new().suspend_inclusive_now().as_nanos() / 1_000_000
}

/// Scripts the card's answer once its request shows what it offers.
struct AllowingRoute {
    script: Arc<ScriptedCingulate>,
    inner: Box<dyn CingulateRoute>,
    id: String,
    choices: Option<&'static [&'static str]>,
    #[cfg(windows)]
    cards: Arc<Mutex<Vec<Value>>>,
    #[cfg(windows)]
    running_app: Arc<Mutex<Option<RunningApp>>>,
}

impl CingulateRoute for AllowingRoute {
    fn features(&self) -> Option<cerebellum::cingulate_client::features::CingulateFeatures> {
        // An answer without the time that passed since boot grants no 30 minutes.
        self.inner.features().map(|features| {
            cerebellum::cingulate_client::features::CingulateFeatures {
                answer_uptime: true,
                ..features
            }
        })
    }

    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        if method == "consent.request" {
            let choice = match self.choices {
                Some(choices) => choose(&params, choices),
                None => probe_choice(&params),
            };
            #[cfg(windows)]
            let choice = {
                let allowed = self.running_app.lock().unwrap();
                let target = allowed
                    .as_ref()
                    .filter(|app| app.process.process_wait_pending())
                    .map(|app| app.target.as_str());
                running_app_choice(&params, target).or(choice)
            };
            #[cfg(windows)]
            self.cards.lock().unwrap().push(json!({
                "options": params["options"],
                "answer": choice.unwrap_or("deny"),
            }));
            let answer = match choice {
                Some(choice) => {
                    #[cfg(not(windows))]
                    println!("  QUESTION {} -> ANSWER {choice}", params["message"]);
                    json!({"elicitation_id": self.id, "state": "answered", "answered_choice_id": choice,
                        "answered_uptime_ms": uptime_ms()})
                }
                None => {
                    #[cfg(not(windows))]
                    println!(
                        "  QUESTION {} offers no probe choice; declining",
                        params["message"]
                    );
                    json!({"elicitation_id": self.id, "state": "answered", "answered_choice_id": "deny"})
                }
            };
            self.script.then("consent.await", Reply::Result(answer));
        }
        self.inner.call(method, params)
    }
}

#[cfg(test)]
mod tests {
    use super::probe_choice;
    use serde_json::json;

    fn card(ids: &[&str]) -> serde_json::Value {
        json!({"options": ids.iter().map(|id| json!({"id": id})).collect::<Vec<_>>()})
    }

    #[test]
    fn the_probe_takes_the_narrowest_grant_each_card_offers() {
        let app = card(&[
            "allow_30m",
            "allow_always",
            "computer_30m",
            "computer_always",
            "deny",
        ]);
        assert_eq!(probe_choice(&app), Some("allow_30m"));
        let takeover = card(&["allow_once", "computer_30m", "computer_always", "deny"]);
        assert_eq!(probe_choice(&takeover), Some("computer_30m"));
        let stripped_takeover = card(&["allow_once", "deny"]);
        assert_eq!(probe_choice(&stripped_takeover), Some("allow_once"));
        assert_eq!(probe_choice(&card(&["allow_always", "deny"])), None);
    }

    #[cfg(windows)]
    #[test]
    fn windows_desk_running_app_choice_requires_the_exact_owned_target_and_offer() {
        use super::running_app_choice;

        let mut request = card(&["allow_running_app", "deny"]);
        request["scope"]["app"] = json!("owned fixture");
        assert_eq!(probe_choice(&request), None);
        assert_eq!(running_app_choice(&request, None), None);
        assert_eq!(running_app_choice(&request, Some("another fixture")), None);
        assert_eq!(
            running_app_choice(&request, Some("owned fixture")),
            Some("allow_running_app")
        );
        request["options"] = card(&["deny"])["options"].clone();
        assert_eq!(running_app_choice(&request, Some("owned fixture")), None);
    }
}
