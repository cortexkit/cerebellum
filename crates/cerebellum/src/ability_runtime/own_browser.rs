use std::sync::{Arc, Mutex};

use serde_json::json;

use super::{
    inner::AdmittedBlock,
    plane::{InnerChecks, SeamResult},
    reply::packaged::{Answer, Ending},
    Failure, PlaneCall, SeamOutcome,
};
use crate::{
    ability_grants::{invocation::CommitRefused, InvocationGuard},
    browser::{navigate_request::NavigateRequest, BrowserError, NAVIGATE},
    browser_session::BROWSER_LAUNCH,
    flat_tools::FlatDispatch,
    Planes, RouteIdentity, TerminalArbiter,
};

pub(super) struct BrowserRun(pub(super) Arc<OwnBrowser>);

impl BrowserRun {
    pub(super) fn new(planes: &Planes, mut identity: RouteIdentity) -> Result<Self, Failure> {
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce).map_err(|_| super::refusal("internal_failure"))?;
        identity.conversation_key = format!(
            "{}/ability/{:032x}",
            identity.conversation_key,
            u128::from_be_bytes(nonce)
        );
        Ok(Self(Arc::new(OwnBrowser {
            planes: planes.clone(),
            identity,
            session: Mutex::new(Session::Unlaunched),
        })))
    }

    pub(super) async fn finish(self, terminal: &TerminalArbiter, grace_expired: bool) {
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
    planes: Planes,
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
            if let Some(config) = &self.planes.browser_config {
                loop {
                    let registry = self.planes.sessions.clone();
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
            self.planes
                .browser
                .end_session_context(&self.identity.conversation_key, &id)
                .await;
        })
    }

    pub(super) async fn prepare(
        self: &Arc<Self>,
        call: &PlaneCall<'_>,
        guard: &Arc<InvocationGuard>,
        block: &AdmittedBlock,
    ) -> Result<(), Answer> {
        if call.suppressed(true) {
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
        let request = NavigateRequest::parse(&call.planes.browser, arguments)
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
            self.launch(call, guard).await?;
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
        self.planes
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
            .planes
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
        call: &PlaneCall<'_>,
        guard: &Arc<InvocationGuard>,
    ) -> Result<(), Answer> {
        crate::grant_enforcement::track_invocation(guard);
        let reply = crate::tool_dispatch::handle_browser_control(
            BROWSER_LAUNCH,
            &json!({}),
            call.facts,
            call.planes,
        )
        .await;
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

pub(super) fn inner_call<'a>(
    call: &PlaneCall<'a>,
    guard: &'a Arc<InvocationGuard>,
) -> PlaneCall<'a> {
    PlaneCall {
        planes: call.planes,
        facts: call.facts,
        request: call.request,
        conversation_key: call.conversation_key,
        observation: call.observation,
        inner: Some(InnerChecks {
            guard,
            expected_app: None,
        }),
    }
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
