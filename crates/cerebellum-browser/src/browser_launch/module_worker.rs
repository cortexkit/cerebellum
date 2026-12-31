use crate::{
    browser::BrowserPlane, browser_config::BrowserConfig, browser_session, profile_custody,
};
use cerebellum_core::{clock::SystemClock, identity::AcceptedBindFacts};
use serde_json::{json, Value};
use std::sync::Arc;

/// Start the admitted launch. The module checks who may launch before calling this.
#[doc(hidden)]
pub fn start_browser_launch(
    plane: Arc<BrowserPlane>,
    sessions: browser_session::BrowserSessions,
    clock: Arc<SystemClock>,
    accepted: &AcceptedBindFacts,
    config: &BrowserConfig,
    session_id: &str,
    service: Arc<dyn browser_session::BrowserSessionLauncher>,
) -> tokio::task::JoinHandle<Value> {
    let invocation = cerebellum_permissions::grant_enforcement::current_invocation();
    let identity = accepted.identity.clone();
    let accepted = accepted.clone();
    let config = config.clone();
    let worker_config = config.clone();
    let id = session_id.to_owned();
    let session_id = id.clone();
    let launch = tokio::task::spawn_blocking(move || {
        let holder = accepted
            .flow_id
            .as_ref()
            .map_or_else(cortexkit_resource_busy::Holder::head, |flow_id| {
                cortexkit_resource_busy::Holder::flow(flow_id.clone())
            });
        profile_custody::with_lease_holder(holder, || {
            service.launch_cancellable(&accepted, &id, &|| {
                invocation
                    .as_ref()
                    .is_some_and(|guard| guard.check().is_err())
            })
        })
        .map(|browser| browser_session::PendingBrowser::new(browser, &worker_config))
    });
    // Dropping the caller releases its provisional slot, not responsibility
    // for the process the blocking launcher may still return.
    tokio::spawn(async move {
        match launch
            .await
            .unwrap_or_else(|_| Err(json!({"outcome":"internal_failure"})))
        {
            Ok(browser) => {
                publish_browser_launch(
                    &plane,
                    &sessions,
                    &clock,
                    &identity,
                    &config,
                    &session_id,
                    browser,
                )
                .await
            }
            Err(outcome) => {
                sessions.abandon_launch_attempt(&identity.conversation_key, &session_id);
                outcome
            }
        }
    })
}

async fn publish_browser_launch(
    plane: &BrowserPlane,
    sessions: &browser_session::BrowserSessions,
    clock: &SystemClock,
    identity: &cerebellum_core::identity::RouteIdentity,
    config: &BrowserConfig,
    session_id: &str,
    mut browser: browser_session::PendingBrowser,
) -> Value {
    let executable_identity_checkpoints = browser.executable_identity_checkpoints;
    let key = &identity.conversation_key;
    let established = plane
        .publish_session_context(identity.clone(), session_id, || {
            browser.establish(sessions, identity, session_id, config, clock)
        })
        .await;
    let (id, lease, cancelled) = match established {
        Ok(ready) => ready,
        Err(()) => {
            let refusal = browser.reap().await;
            sessions.abandon_launch_attempt(key, session_id);
            return refusal;
        }
    };
    if cancelled {
        let sessions = sessions.clone();
        let route_key = key.clone();
        let cancelled_id = id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            sessions.wait_for_retirement(&route_key, Some(&cancelled_id));
        })
        .await;
        plane.end_session_context(key, session_id).await;
        return json!({"outcome": "launch_cancelled", "browser_session_id": id});
    }
    json!({
        "outcome": "launched",
        "browser_session_id": id,
        "profile_disposition": identity.profile_disposition.as_str(),
        "executable_identity_checkpoints": executable_identity_checkpoints,
        "lease": lease.as_json(clock, std::time::SystemTime::now()),
    })
}

#[cfg(any(test, browser_fixtures))]
pub(crate) mod fixtures {
    use super::*;

    pub struct PendingBrowserFixture(browser_session::PendingBrowser);

    impl PendingBrowserFixture {
        pub fn new(browser: browser_session::LaunchedBrowser, config: &BrowserConfig) -> Self {
            Self(browser_session::PendingBrowser::new(browser, config))
        }
    }

    pub async fn publish_pending_browser(
        plane: &BrowserPlane,
        sessions: &browser_session::BrowserSessions,
        clock: &SystemClock,
        identity: &cerebellum_core::identity::RouteIdentity,
        config: &BrowserConfig,
        session_id: &str,
        browser: PendingBrowserFixture,
    ) -> Value {
        super::publish_browser_launch(
            plane, sessions, clock, identity, config, session_id, browser.0,
        )
        .await
    }
}
