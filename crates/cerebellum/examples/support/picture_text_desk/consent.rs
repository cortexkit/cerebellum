//! Answers the app permission card the way the person running the test
//! would, without printing anything: the terminal shows only rows.
//!
//! The answer is the narrowest grant the card offers for the disposable app:
//! "this running app only" when the card is for exactly the app the driver
//! launched, otherwise "use this app for 30 minutes". Any other card is
//! declined. Each card's options and answer go to the private log.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cerebellum::cingulate_client::live_call::LiveCall;
use cerebellum::cingulate_client::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};
use cerebellum::cingulate_client::{Reply, ScriptedCingulate};
use serde_json::{json, Value};

#[derive(Default)]
pub struct QuietAllowing {
    next: AtomicU64,
    /// The target the driver launched; a process-only card must name it.
    pub target: Arc<Mutex<Option<String>>>,
    pub cards: Arc<Mutex<Vec<Value>>>,
}

/// The answer for one card, given the app the driver launched.
pub fn choose(request: &Value, target: Option<&str>) -> &'static str {
    let offered = |id: &str| {
        request["options"]
            .as_array()
            .is_some_and(|options| options.iter().any(|option| option["id"] == id))
    };
    if target.is_some()
        && request["scope"]["app"].as_str() == target
        && offered("allow_running_app")
    {
        "allow_running_app"
    } else if offered("allow_30m") {
        "allow_30m"
    } else {
        "deny"
    }
}

impl CingulateOpener for QuietAllowing {
    fn open<'a>(
        &'a self,
        live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async move {
            let id = format!(
                "el_picture_text_{}",
                self.next.fetch_add(1, Ordering::Relaxed) + 1
            );
            let script = ScriptedCingulate::new().accept_execution_reports();
            script.then(
                "consent.request",
                Reply::Result(json!({"elicitation_id": id})),
            );
            let inner = script.open(live).await?;
            Ok(Box::new(QuietRoute {
                script,
                inner,
                id,
                target: Arc::clone(&self.target),
                cards: Arc::clone(&self.cards),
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

struct QuietRoute {
    script: Arc<ScriptedCingulate>,
    inner: Box<dyn CingulateRoute>,
    id: String,
    target: Arc<Mutex<Option<String>>>,
    cards: Arc<Mutex<Vec<Value>>>,
}

impl CingulateRoute for QuietRoute {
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
            let target = self.target.lock().unwrap().clone();
            let choice = choose(&params, target.as_deref());
            self.cards.lock().unwrap().push(json!({
                "app": params["scope"]["app"],
                "options": params["options"],
                "answer": choice,
            }));
            self.script.then(
                "consent.await",
                Reply::Result(json!({
                    "elicitation_id": self.id,
                    "state": "answered",
                    "answered_choice_id": choice,
                    "answered_uptime_ms": uptime_ms(),
                })),
            );
        }
        self.inner.call(method, params)
    }
}

#[cfg(test)]
mod tests {
    use super::choose;
    use serde_json::json;

    fn card(app: &str, ids: &[&str]) -> serde_json::Value {
        json!({
            "scope": {"app": app},
            "options": ids.iter().map(|id| json!({"id": id})).collect::<Vec<_>>(),
        })
    }

    #[test]
    fn the_driver_takes_the_narrowest_grant_for_its_own_app_only() {
        let running = card("owned", &["allow_running_app", "allow_30m", "deny"]);
        assert_eq!(choose(&running, Some("owned")), "allow_running_app");
        assert_eq!(choose(&running, Some("other")), "allow_30m");
        assert_eq!(choose(&running, None), "allow_30m");
        assert_eq!(
            choose(&card("owned", &["allow_always", "deny"]), Some("owned")),
            "deny"
        );
    }
}
