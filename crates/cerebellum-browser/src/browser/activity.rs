use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use cerebellum_computer::dispatch::{may_act, MayAct, MayNotAct, MutationGate, OpenGate};
use cerebellum_core::activity::{ActivityLog, Begun, CallLog, Code, Detail, Place, Who};
use cerebellum_core::dispatch_witness::DispatchWitness;
use cerebellum_core::identity::RouteIdentity;
use serde_json::Value;

use cerebellum_core::call::{Call as InFlightCall, CURRENT_CALL};
use cerebellum_permissions::grant_enforcement::{self, CallGrants};

tokio::task_local! {
    static ACTIVITY: Weak<Call>;
}

#[doc(hidden)]
pub struct Call {
    records: Mutex<Option<Records>>,
    witness: DispatchWitness,
}

struct Records {
    call: CallLog,
    effects: Vec<Begun>,
    details: Vec<Detail>,
}

#[doc(hidden)]
pub trait ReplyOutcome {
    fn outcome(&self) -> Code;
}

impl ReplyOutcome for Value {
    fn outcome(&self) -> Code {
        Code::new(self["outcome"].as_str().unwrap_or("internal_failure"))
    }
}

impl<E> ReplyOutcome for Result<Value, E> {
    fn outcome(&self) -> Code {
        self.as_ref()
            .map_or_else(|_| Code::new("internal_failure"), Value::outcome)
    }
}

#[doc(hidden)]
pub async fn record<T: ReplyOutcome>(
    log: &ActivityLog,
    identity: &RouteIdentity,
    flow: Option<&str>,
    what: &str,
    detail: Option<Detail>,
    future: impl Future<Output = T>,
) -> T {
    if current().strong_count() != 0 {
        return future.await;
    }
    let records = Records {
        call: CallLog::new(
            log,
            Who::for_call(
                &identity.agent_project_id,
                &identity.conversation_key,
                "first_party",
                &identity.origin,
                flow,
            ),
            Code::new(what),
        ),
        effects: Vec::new(),
        details: detail.into_iter().collect(),
    };
    let scope = Arc::new(Call {
        records: Mutex::new(Some(records)),
        witness: identity.witness.clone(),
    });
    let reply = ACTIVITY.scope(Arc::downgrade(&scope), future).await;
    if let Some(records) = scope
        .records
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        let how = reply.outcome();
        for mut effect in records.effects {
            for detail in &records.details {
                effect.with(detail.clone());
            }
            effect.end(how.clone());
        }
        records.call.end(how, &records.details);
    }
    reply
}

#[doc(hidden)]
pub fn action_label(capability: super::BrowserCapability) -> (&'static str, Option<Detail>) {
    match super::keys::PRESS_KEY.try_with(|key| key.name()) {
        Ok(key) => ("browser.press_key", Some(Detail::Key(key))),
        Err(_) => (capability.name(), None),
    }
}

#[doc(hidden)]
pub fn at(site: &str) {
    if let Some(scope) = current().upgrade() {
        if let Some(records) = scope
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            records.call.at(Place::site(site));
        }
    }
}

/// A blocking driver or detached extension task does not own its call's log.
/// On cancellation, dropping the call closes its outstanding effect records.
#[doc(hidden)]
pub fn current() -> Weak<Call> {
    ACTIVITY.try_with(Weak::clone).unwrap_or_default()
}

#[doc(hidden)]
pub fn current_witness() -> Option<DispatchWitness> {
    current().upgrade().map(|call| call.witness.clone())
}

#[doc(hidden)]
pub fn inherit_blocking<T>(work: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let scope = current();
    move || ACTIVITY.sync_scope(scope, work)
}

#[doc(hidden)]
pub fn begin(call: &Weak<Call>) {
    if let Some(call) = call.upgrade() {
        if let Some(records) = call
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            let mut effect = records.call.begin();
            for detail in &records.details {
                effect.with(detail.clone());
            }
            records.effects.push(effect);
        }
    }
}

#[doc(hidden)]
pub fn detail(detail: Detail) {
    if let Some(call) = current().upgrade() {
        if let Some(records) = call
            .records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
        {
            records.details.push(detail);
        }
    }
}

pub(crate) fn perform<T>(_admission: MayAct, effect: impl FnOnce() -> T) -> T {
    begin(&current());
    effect()
}

struct BrowserGate<'a>(&'a dyn InFlightCall);

impl MutationGate for BrowserGate<'_> {
    fn begin_mutation(&self) -> bool {
        !self.0.stopped() && self.0.begin_mutation().is_ok()
    }

    fn stopped(&self) -> bool {
        self.0.stopped()
    }
}

/// Only asks whether the call was stopped, and leaves no sign that it acted.
struct TakenBackGate<'a>(&'a dyn InFlightCall);

impl MutationGate for TakenBackGate<'_> {
    fn begin_mutation(&self) -> bool {
        !self.stopped()
    }

    fn stopped(&self) -> bool {
        self.0.stopped()
    }
}

#[doc(hidden)]
pub fn admit(
    terminal: Option<&dyn InFlightCall>,
    grants: Option<&CallGrants>,
    witness: &DispatchWitness,
    permitted: impl FnOnce() -> bool,
) -> Result<MayAct, MayNotAct> {
    let permitted = || grants.is_none_or(CallGrants::is_live) && permitted();
    match terminal {
        Some(terminal) => may_act(&BrowserGate(terminal), permitted, witness),
        None => may_act(&OpenGate, permitted, witness),
    }
}

#[cfg(any(test, browser_fixtures))]
pub(crate) fn admit_current(identity: &RouteIdentity) -> Result<MayAct, MayNotAct> {
    admit(
        CURRENT_CALL.try_with(Arc::clone).ok().as_deref(),
        grant_enforcement::current_grants().as_deref(),
        &identity.witness,
        || true,
    )
}

#[derive(Clone)]
#[doc(hidden)]
pub struct EffectContext {
    terminal: Option<Arc<dyn InFlightCall>>,
    grants: Option<Arc<CallGrants>>,
    witness: DispatchWitness,
    activity: Weak<Call>,
    taken_back: bool,
}

impl EffectContext {
    #[doc(hidden)]
    pub fn capture(identity: &RouteIdentity) -> Self {
        Self {
            terminal: CURRENT_CALL.try_with(Arc::clone).ok(),
            grants: grant_enforcement::current_grants(),
            witness: identity.witness.clone(),
            activity: current(),
            taken_back: false,
        }
    }

    /// For effects that the call itself takes back before it ends, such as the browser of a
    /// sign-in capture: a call that is stopped after them was cancelled and left nothing.
    pub(crate) fn taken_back_by_the_call(mut self) -> Self {
        self.taken_back = true;
        self
    }

    #[doc(hidden)]
    pub fn admit(&self) -> Result<MayAct, MayNotAct> {
        if self.taken_back {
            let permitted = || self.grants.as_deref().is_none_or(CallGrants::is_live);
            let nothing_stays = DispatchWitness::outside_tool_calls();
            return match self.terminal.as_deref() {
                Some(terminal) => may_act(&TakenBackGate(terminal), permitted, &nothing_stays),
                None => may_act(&OpenGate, permitted, &nothing_stays),
            };
        }
        admit(
            self.terminal.as_deref(),
            self.grants.as_deref(),
            &self.witness,
            || true,
        )
    }

    #[doc(hidden)]
    pub fn perform<T>(&self, _admission: MayAct, effect: impl FnOnce() -> T) -> T {
        begin(&self.activity);
        effect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn panic_and_cancel_close_begun_browser_effects() {
        let log = ActivityLog::in_memory();
        for panic in [true, false] {
            let log = log.clone();
            let (started, ready) = tokio::sync::oneshot::channel();
            let task = tokio::spawn(async move {
                let mut identity = RouteIdentity::from_bind(
                    &subc_protocol::BindIdentity::new("test", "conversation"),
                    &Some(subc_protocol::Principal::Direct),
                );
                identity.witness = DispatchWitness::armed();
                record(&log, &identity, None, "browser.click", None, async {
                    at("https://example.test/PRIVATE_PATH");
                    let admission = admit_current(&identity).unwrap();
                    perform(admission, || started.send(()).unwrap());
                    assert!(!panic, "test panic after dispatch");
                    std::future::pending::<Value>().await
                })
                .await
            });
            ready.await.unwrap();
            if !panic {
                task.abort();
            }
            assert_eq!(task.await.unwrap_err().is_panic(), panic);
        }
        assert!(log.flush(std::time::Duration::from_secs(2)));
        let lines = log.lines();
        let rows: Vec<Value> = lines
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 4, "{lines}");
        for pair in rows.as_chunks::<2>().0 {
            assert_eq!(pair[0]["do"], "begin");
            assert_eq!(pair[0]["where"], "https://example.test");
            assert_eq!(pair[1]["do"], "end");
            assert_eq!(pair[1]["id"], pair[0]["id"]);
            assert_eq!(pair[1]["how"], "not_finished");
        }
        let marker = "PRIVATE_PATH";
        assert!(json!({"url":format!("https://example.test/{marker}")})
            .to_string()
            .contains(marker));
        assert!(!lines.contains(marker));
    }
}
