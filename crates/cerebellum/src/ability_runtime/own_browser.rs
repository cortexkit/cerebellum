use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{
    inner::{AdmittedBlock, Request},
    plane::SeamResult,
    reply::packaged::{Answer, Ending},
    Failure, InvocationServices, SeamOutcome,
};
use crate::ability::call::AbilityCall;
use crate::{
    ability_grants::{invocation::CommitRefused, InvocationGuard},
    browser::{navigate_request::NavigateRequest, BrowserError, NAVIGATE},
    flat_tools::FlatDispatch,
    RouteIdentity,
};

#[derive(Clone)]
pub(crate) struct BrowserServices {
    pub(crate) browser: Arc<crate::BrowserPlane>,
    pub(crate) browser_config: Option<crate::BrowserConfig>,
    pub(crate) sessions: crate::browser_session::BrowserSessions,
}

pub(super) struct BrowserRun(pub(super) Arc<OwnBrowser>);

impl BrowserRun {
    pub(super) fn new(
        services: BrowserServices,
        mut identity: RouteIdentity,
    ) -> Result<Self, Failure> {
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce).map_err(|_| super::refusal("internal_failure"))?;
        identity.conversation_key = format!(
            "{}/ability/{:032x}",
            identity.conversation_key,
            u128::from_be_bytes(nonce)
        );
        Ok(Self(Arc::new(OwnBrowser {
            services,
            identity,
            session: Mutex::new(Session::Unlaunched),
        })))
    }

    pub(super) async fn finish(self, terminal: &dyn AbilityCall, grace_expired: bool) {
        if grace_expired {
            // Terminal selection stops the dispatch gate, so the registry can
            // recognize the stuck operation and take its quarantined close.
            // Waiting here would prevent the reply from being selected.
            let chosen = terminal.watch_reply();
            tokio::spawn(async move {
                let _ = chosen.await;
                self.close().await;
            });
        } else {
            self.close().await;
        }
    }

    async fn close(&self) {
        if let Some(id) = self.0.end() {
            let _ = Arc::clone(&self.0).start_close(id).await;
        }
    }
}

impl Drop for BrowserRun {
    fn drop(&mut self) {
        if let Some(id) = self.0.end() {
            Arc::clone(&self.0).start_close(id);
        }
    }
}

enum Session {
    Unlaunched,
    Open { id: String, navigated: bool },
    Ended,
}

pub(super) struct OwnBrowser {
    services: BrowserServices,
    pub(super) identity: RouteIdentity,
    session: Mutex<Session>,
}

impl OwnBrowser {
    fn end(&self) -> Option<String> {
        match std::mem::replace(&mut *self.session.lock().unwrap(), Session::Ended) {
            Session::Open { id, .. } => Some(id),
            _ => None,
        }
    }

    fn start_close(self: Arc<Self>, id: String) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            if let Some(config) = &self.services.browser_config {
                loop {
                    let registry = self.services.sessions.clone();
                    let route = self.identity.conversation_key.clone();
                    let id = id.clone();
                    let config = config.clone();
                    let result =
                        tokio::task::spawn_blocking(move || registry.close(&route, &id, &config))
                            .await;
                    if !result.is_ok_and(|reply| reply["outcome"] == "blocking_capacity_exhausted")
                    {
                        break;
                    }
                    // A concurrent quarantined close temporarily owns the
                    // registry's control permit. Retry without holding a worker.
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
            // Registry close does not acquire the browser lane. Retiring the
            // plane's snapshots and refs can wait for a detached lane holder.
            self.services
                .browser
                .end_session_context(&self.identity.conversation_key, &id)
                .await;
        })
    }

    pub(super) async fn prepare(
        self: &Arc<Self>,
        services: &InvocationServices,
        call: Request<'_>,
        guard: &Arc<InvocationGuard>,
        block: &AdmittedBlock,
    ) -> Result<(), Answer> {
        if suppressed(&services.routes, call) {
            return Err(Answer::Abort(Ending::from_code("ability_suppressed")));
        }
        guard
            .check()
            .map_err(|reason| Answer::Abort(reason.into()))?;

        let FlatDispatch::Browser {
            capability,
            arguments,
        } = block.translated()
        else {
            return self.check_action_site(guard).await;
        };
        if capability != NAVIGATE {
            return self.check_action_site(guard).await;
        }
        let request = NavigateRequest::parse(&self.services.browser, arguments)
            .await
            .map_err(|error| match error {
                BrowserError::InvalidRequest { field, reason_code } => {
                    Answer::Abort(Ending::invalid(&field, reason_code))
                }
                _ => Answer::error(
                    "internal_failure",
                    "could not validate the browser navigation",
                ),
            })?;
        check_url(guard, request.url).map_err(abort_site)?;

        let needs_launch = match &*self.session.lock().unwrap() {
            Session::Unlaunched => true,
            Session::Open { .. } => false,
            Session::Ended => return Err(Answer::Abort(Ending::from_code("ability_suppressed"))),
        };
        if needs_launch {
            self.launch(&services.host, call, guard).await?;
        }
        Ok(())
    }

    async fn check_action_site(&self, guard: &InvocationGuard) -> Result<(), Answer> {
        if !matches!(
            *self.session.lock().unwrap(),
            Session::Open {
                navigated: true,
                ..
            }
        ) {
            return Err(abort_site(CommitRefused::OutOfReach));
        }
        self.services
            .browser
            .check_live_site(&self.identity, guard, false)
            .await
            .map_err(abort_site)
    }

    pub(super) async fn check_action_reply(
        &self,
        guard: &InvocationGuard,
        block: &AdmittedBlock,
        reply: &mut SeamResult,
    ) {
        if matches!(
            reply.outcome,
            SeamOutcome::OutOfReach | SeamOutcome::GuardRefused(_) | SeamOutcome::Suppressed
        ) {
            return;
        }
        let navigate = matches!(block.translated(), FlatDispatch::Browser { capability, .. } if capability == NAVIGATE);
        let initial_blank = match &mut *self.session.lock().unwrap() {
            Session::Open { navigated, .. } => {
                *navigated |= navigate && reply.dispatched;
                !*navigated && navigate
            }
            _ => false,
        };
        let site = self
            .services
            .browser
            .check_live_site(&self.identity, guard, initial_blank)
            .await;
        let site = site.and_then(|()| {
            // A reply can still describe an unapproved landing even after
            // the tab returns to an origin approved for this ability.
            if let SeamOutcome::Reply { value, .. } = &reply.outcome {
                if let Some(url) = value["url_final"].as_str() {
                    return check_url(guard, url);
                }
            }
            Ok(())
        });
        if let Err(refusal) = site {
            reply.outcome = match refusal {
                CommitRefused::Guard(reason) => SeamOutcome::GuardRefused(reason),
                CommitRefused::OutOfReach => SeamOutcome::OutOfReach,
            };
        }
    }

    async fn launch(
        self: &Arc<Self>,
        host: &super::inner::Host,
        call: Request<'_>,
        guard: &Arc<InvocationGuard>,
    ) -> Result<(), Answer> {
        crate::grant_enforcement::track_invocation(guard);
        let reply = (host.launch)(call.facts).await;
        if reply["outcome"] != "launched" {
            // The launcher sees a stopped grant check as cancellation. Use
            // the guard's own reason so a deadline does not read as a cancel.
            if let Err(reason) = guard.check() {
                let mut ending = Ending::from(reason);
                if let ("ability_deadline", Failure::Reply(value), Some(stage)) = (
                    ending.code,
                    &mut ending.failure,
                    crate::browser_launch::diagnostics::Stage::from_reply(&reply),
                ) {
                    value["detail"] = json!({"launch_stage": stage});
                }
                return Err(Answer::Abort(ending));
            }
            return Err(Answer::Abort(Ending::browser_launch(&reply)));
        }
        let Some(id) = reply["browser_session_id"].as_str() else {
            return Err(Answer::Abort(Ending::browser_launch(&json!({
                "outcome": "internal_failure", "stage": "session_id"
            }))));
        };
        // Only one guest request runs at a time, but invocation cleanup can
        // run while the launch is blocked. That late launch owns its close.
        {
            let mut session = self.session.lock().unwrap();
            if !matches!(*session, Session::Ended) {
                *session = Session::Open {
                    id: id.to_owned(),
                    navigated: false,
                };
                return Ok(());
            }
        }
        Arc::clone(self).start_close(id.to_owned());
        Err(Answer::Abort(Ending::from_code("ability_suppressed")))
    }
}

pub(super) fn suppressed(routes: &crate::RouteBindings, call: Request<'_>) -> bool {
    super::plane::suppressed(routes, call.address, call.conversation_key, true, true)
}

fn check_url(guard: &InvocationGuard, url: &str) -> Result<(), CommitRefused> {
    let origin = crate::network::parse_canonical_url(url)
        .ok()
        .filter(crate::network::CanonicalUrl::is_http)
        .map(|url| url.origin());
    guard.check_origin(origin.as_deref())
}

fn abort_site(refusal: CommitRefused) -> Answer {
    Answer::Abort(match refusal {
        CommitRefused::Guard(reason) => reason.into(),
        CommitRefused::OutOfReach => Ending::out_of_reach("site"),
    })
}
