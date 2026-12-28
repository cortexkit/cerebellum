//! Shared dispatch of direct and nested computer and browser calls.

use crate::ability::call::ABILITY_CALL;
use crate::*;

use crate::ability_grants::{invocation::CommitRefused, GuardRefusal, InvocationGuard};
use crate::computer_grants::{ConsentContext, ExpectedApp};
use crate::flat_tools::FlatDispatch;
use crate::private_content::ReplyPlane;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    OnceLock,
};

pub(crate) fn plane_consent_context(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    (channel, epoch): (u16, u32),
    call_key: Option<String>,
    expected_app: Option<ability_grants::invocation::AppCall<computer_grants::ExpectedApp>>,
) -> computer_grants::ConsentContext {
    let carrier: Option<Arc<dyn computer_grants::QuestionCarrier>> = Some(Arc::new(RouteCarrier {
        desk: Arc::clone(&planes.consent),
        facts: facts.clone(),
        route: Arc::new(BoundRoute {
            routes: Arc::clone(&planes.routes),
            channel,
            epoch,
            conversation_key: facts.identity.conversation_key.clone(),
        }),
        guard: call_context::ROUTE_GUARD.try_with(Arc::clone).ok(),
        call_key,
    }));
    let mut context = computer_grants::ConsentContext::new(
        computer_grants::GrantCaller {
            holder: permission_scope::authorizing_holder(facts),
            conversation_key: facts.identity.conversation_key.clone(),
            scope: facts.scope.as_ref().map(scope_watch::ScopeKey::from_stamp),
            agent_project_id: facts.identity.agent_project_id.clone(),
            durable_identity_attested: facts.agent_project_id_attested
                && facts.session_kind_attested
                && facts.acts_as_agent
                && !permission_scope::is_worker(facts),
        },
        carrier,
        Arc::new(BoundRoute {
            routes: Arc::clone(&planes.routes),
            channel,
            epoch,
            conversation_key: facts.identity.conversation_key.clone(),
        }),
        planes.drain_signal.subscribe(),
        call_context::ROUTE_GUARD.try_with(Arc::clone).ok(),
    );
    #[cfg(test)]
    if let Ok(limit) = COMPUTER_CONSENT_PARK_LIMIT_FOR_TEST.try_with(|limit| *limit) {
        context.park_limit = limit;
    }
    context.unattended = facts.flow_id.is_some();
    context.expected_app = expected_app;
    context.agent_run = codemode::legacy_run(facts);
    context.approvals = planes.approval_settings();
    context.agent_names = planes
        .management
        .abilities
        .ability_fleet_identity()
        .cloned();
    #[cfg(takeover_timed_approval_reviewed)]
    {
        context.timed_worker_scopes = Some(Arc::clone(&planes.scopes));
        context.program_chat = chat_of_program(facts);
    }
    if context.unattended {
        context.caller.conversation_key.clear();
    }
    context
}

/// The chat that a program runs for, if the Fonso runs it in its own chat.
#[cfg(takeover_timed_approval_reviewed)]
fn chat_of_program(facts: &AcceptedBindFacts) -> Option<scope_watch::ScopeKey> {
    let head = facts.codemode_head.as_deref()?;
    browser::login_press::in_own_chat(facts)
        .then(|| head.scope.as_ref().map(scope_watch::ScopeKey::from_stamp))
        .flatten()
}

tokio::task_local! {
    pub(crate) static BLOCK_COMMIT: Arc<CommitFacts>;
}

#[derive(Default)]
pub(crate) struct CommitFacts {
    refusal: OnceLock<CommitRefused>,
    mutation_committed: AtomicBool,
}

impl CommitFacts {
    pub(crate) fn mutation_committed(&self) -> bool {
        self.mutation_committed.load(Ordering::Acquire)
    }
}

/// A guarded dispatch's typed refusal, carried into the blocking job that
/// checks the live target. The plane still returns its normal reply.
pub(crate) struct CommitRefusals(Option<Arc<CommitFacts>>);

impl CommitRefusals {
    pub(crate) fn current() -> Self {
        Self(BLOCK_COMMIT.try_with(Arc::clone).ok())
    }

    pub(crate) fn record_before_input(&self, refusal: CommitRefused) {
        if let Some(slot) = &self.0 {
            let _ = slot.refusal.set(refusal);
        }
    }

    pub(crate) fn record_mutation_commit(&self) {
        if let Some(slot) = &self.0 {
            slot.mutation_committed.store(true, Ordering::Release);
        }
    }
}

pub(crate) enum PlaneDispatch<'a> {
    Flat(&'a FlatDispatch),
    Legacy { name: &'a str, arguments: &'a Value },
}

#[derive(Debug)]
pub(crate) enum SeamOutcome {
    Reply {
        value: Value,
        plane: Option<ReplyPlane>,
    },
    RouteError(ErrorBody),
    Suppressed,
    OutOfReach,
    #[allow(
        dead_code,
        reason = "the packaged bridge will forward the refusal reason"
    )]
    GuardRefused(GuardRefusal),
}

impl SeamOutcome {
    fn reply(value: Value, plane: Option<ReplyPlane>) -> Self {
        Self::Reply { value, plane }
    }

    pub(crate) fn error(code: &str, message: impl Into<String>) -> Self {
        Self::RouteError(ErrorBody {
            code: code.to_owned(),
            message: message.into(),
            detail: None,
        })
    }

    fn from_plane(
        result: Result<
            Value,
            cerebellum_computer::platform::vocabulary::CapabilityResultValidationError,
        >,
        plane: Option<ReplyPlane>,
        error_code: &str,
    ) -> Self {
        match result {
            Ok(value) => Self::reply(value, plane),
            Err(error) => Self::error(
                error_code,
                format!(
                    "the capability reply violated its frozen result schema ({error}); the \
                 operation may already have completed, so do not retry it based on this \
                 response"
                ),
            ),
        }
    }
}

pub(crate) struct SeamResult {
    #[allow(dead_code, reason = "the packaged bridge will count acting blocks")]
    pub(crate) dispatched: bool,
    pub(crate) outcome: SeamOutcome,
}

pub(crate) struct InnerChecks<'a> {
    pub(crate) guard: &'a Arc<InvocationGuard>,
    pub(crate) expected_app: Option<ExpectedApp>,
}

pub(crate) struct PlaneCall<'a> {
    pub(crate) planes: &'a Planes,
    pub(crate) facts: &'a AcceptedBindFacts,
    pub(crate) request: (u16, u32, u64),
    pub(crate) conversation_key: &'a str,
    pub(crate) observation: &'a CallObservation,
    pub(crate) inner: Option<InnerChecks<'a>>,
}

pub(crate) fn suppressed(
    routes: &RouteBindings,
    (channel, epoch, _): (u16, u32, u64),
    conversation_key: &str,
    inner: bool,
    browser: bool,
) -> bool {
    routes.get(channel, epoch).is_none()
        || (inner && !routes.carries_conversation(conversation_key))
        // Cancel already chose the outer reply. A browser site's cancelled
        // reply has a different context, so must not compete with it.
        || ((browser || inner) && ABILITY_CALL.try_with(|terminal| terminal.answered_by_cancel()).unwrap_or(false))
}

impl<'a> PlaneCall<'a> {
    pub(crate) fn direct(
        planes: &'a Planes,
        facts: &'a AcceptedBindFacts,
        request: (u16, u32, u64),
        observation: &'a CallObservation,
    ) -> Self {
        Self {
            planes,
            facts,
            request,
            conversation_key: &facts.identity.conversation_key,
            observation,
            inner: None,
        }
    }

    pub(crate) fn suppressed(&self, browser: bool) -> bool {
        suppressed(
            &self.planes.routes,
            self.request,
            self.conversation_key,
            self.inner.is_some(),
            browser,
        )
    }

    pub(crate) fn computer_consent(&self) -> ConsentContext {
        let (channel, epoch, _) = self.request;
        let (call_key, expected_app) = match &self.inner {
            Some(inner) => (
                None,
                inner
                    .expected_app
                    .clone()
                    .map(|app| inner.guard.for_app(app)),
            ),
            None => (call_context::current_call_key(), None),
        };
        let mut context = plane_consent_context(
            self.planes,
            self.facts,
            (channel, epoch),
            call_key,
            expected_app,
        );
        context.ability_apps = self
            .inner
            .as_ref()
            .map(|inner| inner.guard.reach().apps().unwrap_or_default().to_vec());
        // An ability acts under its own approval, whoever uses it.
        #[cfg(takeover_timed_approval_reviewed)]
        if self.inner.is_some() {
            context.program_chat = None;
        }
        context
    }

    pub(crate) async fn dispatch(self, dispatch: PlaneDispatch<'_>) -> SeamResult {
        self.dispatch_with(self.serve(dispatch)).await
    }

    pub(crate) async fn dispatch_with(
        &self,
        serve: impl std::future::Future<Output = SeamOutcome>,
    ) -> SeamResult {
        let (outcome, refused_before_input) = if let Some(inner) = &self.inner {
            if self.suppressed(false) {
                (SeamOutcome::Suppressed, false)
            } else if let Err(reason) = inner.guard.check() {
                (SeamOutcome::GuardRefused(reason), false)
            } else {
                let refusal = BLOCK_COMMIT.try_with(Arc::clone).unwrap_or_default();
                let outcome = BLOCK_COMMIT
                    .scope(Arc::clone(&refusal), async {
                        let outcome = serve.await;
                        if matches!(outcome, SeamOutcome::Suppressed) || self.suppressed(false) {
                            return SeamOutcome::Suppressed;
                        }
                        match refusal.refusal.get().copied() {
                            Some(CommitRefused::OutOfReach) => SeamOutcome::OutOfReach,
                            Some(CommitRefused::Guard(reason)) => SeamOutcome::GuardRefused(reason),
                            None => match inner.guard.check() {
                                Ok(()) => outcome,
                                Err(reason) => SeamOutcome::GuardRefused(reason),
                            },
                        }
                    })
                    .await;
                // A later press can be refused after an earlier press in
                // the same batch already crossed its mutation gate.
                (
                    outcome,
                    refusal.refusal.get().is_some() && !refusal.mutation_committed(),
                )
            }
        } else {
            (serve.await, false)
        };
        SeamResult {
            // The browser commits its journal before the blocking job's last
            // origin check. Only that check can prove no input was sent after
            // the commitment. The enclosing request's witness stays marked for Cancel.
            dispatched: !refused_before_input && self.facts.identity.witness.committed(),
            outcome,
        }
    }

    async fn serve_browser_control(&self, name: &str, arguments: &Value) -> SeamOutcome {
        // Check operation authority even when launch is part of navigation.
        // Refusals and successes go through the control's own result schema.
        let result = match crate::tool_dispatch::browser_control_route_refusal(self.facts, name) {
            Some(refusal) => refusal,
            None => handle_browser_control(name, arguments, self.facts, self.planes).await,
        };
        let result = if name == crate::browser_session::BROWSER_LAUNCH {
            crate::browser_choice::launch::explain_refusal(result, &self.planes.browser_choice)
        } else {
            result
        };
        SeamOutcome::from_plane(
            self.planes.browser.finish_reply(name, result),
            None,
            browser::RESULT_SCHEMA_VIOLATION_CODE,
        )
    }

    async fn start_browser_for_navigation(&self) -> Result<(), SeamOutcome> {
        let terminal = ABILITY_CALL.try_with(Arc::clone).ok();
        let stopped = || {
            terminal.as_ref().is_some_and(|terminal| {
                if crate::call_context::CALL_DEADLINE
                    .try_with(|deadline| tokio::time::Instant::now() >= *deadline)
                    .unwrap_or(false)
                {
                    terminal.stop(crate::TerminalCause::Deadline);
                }
                terminal.stopped()
            })
        };
        if self.suppressed(true)
            || stopped()
            || terminal
                .as_ref()
                .is_some_and(|terminal| !terminal.begin_own_browser_startup())
        {
            return Err(SeamOutcome::Suppressed);
        }
        let reply =
            Box::pin(self.serve_browser_control(browser_session::BROWSER_LAUNCH, &json!({}))).await;
        let value = match &reply {
            SeamOutcome::Reply { value, .. } => Some(value),
            _ => None,
        };
        if let Some(terminal) = &terminal {
            terminal.finish_own_browser_startup(value);
        }
        if stopped() || self.suppressed(true) {
            return Err(SeamOutcome::Suppressed);
        }
        if value.is_some_and(|value| value["outcome"] == "launched") {
            Ok(())
        } else {
            Err(reply)
        }
    }

    async fn serve(&self, dispatch: PlaneDispatch<'_>) -> SeamOutcome {
        let planes = self.planes;
        let accepted_facts = self.facts;
        let (channel, epoch, corr) = self.request;
        let call = self.observation;
        let (name, arguments) = match dispatch {
            PlaneDispatch::Flat(
                FlatDispatch::Computer {
                    capability,
                    arguments,
                }
                | FlatDispatch::Browser {
                    capability,
                    arguments,
                },
            ) => (capability.as_str(), arguments),
            PlaneDispatch::Flat(FlatDispatch::BrowserOpenTab { arguments }) => {
                (browser::NAVIGATE, arguments)
            }
            PlaneDispatch::Flat(FlatDispatch::BrowserKey { arguments, .. }) => {
                (browser::CLICK, arguments)
            }
            PlaneDispatch::Flat(
                FlatDispatch::Management { .. } | FlatDispatch::UserBrowser { .. },
            ) => {
                return SeamOutcome::error(
                    "ability_action_not_allowed",
                    "this action is not available to abilities",
                )
            }
            PlaneDispatch::Legacy { name, arguments } => (name, arguments),
        };
        if let Some(mut refusal) =
            crate::tool_dispatch::plane_action_route_refusal(accepted_facts, name)
        {
            crate::permission_cards::apply_pending_grant_recovery_remedy(
                &mut refusal,
                planes.management.agent_grants(),
            );
            return SeamOutcome::reply(refusal, None);
        }
        if browser_session::CONTROL_TOOLS.contains(&name) {
            return Box::pin(self.serve_browser_control(name, arguments)).await;
        }

        // Routed by which plane serves the capability, before the browser handler
        // sees it. The two planes share a request envelope and nothing else, so a
        // computer capability reaching the browser handler would be reported as an
        // unknown method -- a refusal that describes the wrong subsystem.
        #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
        if let Some(servable) = computer_capability::servable(name) {
            let clock = planes.lease_clock.as_ref();

            // Use the same admitted set as the manifest. Hiding a capability
            // from the manifest alone does not stop someone from naming it.
            #[cfg(not(target_os = "linux"))]
            if !planes.computer_admitted.contains(name) {
                let withheld = CapabilityWithheld::NotAdmitted;
                return SeamOutcome::error(
                    withheld.reason_code(),
                    format!("'{name}' is not served here: {}", withheld.remedy()),
                );
            }

            // Distinct from withheld: the capability IS admitted, and this host
            // could not build the plane that serves it (an audit journal that will
            // not open, for instance). A caller can do nothing about a build that
            // withholds; an operator can do something about a host that cannot.
            let plane = match planes.computer.as_ref() {
                Ok(plane) => plane,
                Err(reason) => {
                    return SeamOutcome::error(
                        "computer_plane_unavailable",
                        format!("the computer plane could not be built on this host: {reason}"),
                    );
                }
            };
            // Every production request registers its cancellation entry before the
            // task that reaches here is spawned, so the absent case is a module bug
            // rather than anything a caller can cause. It is a refusal and not an
            // `expect` because the invariant lives at a DIFFERENT call site than the
            // one that depends on it: a second entry point added later would satisfy
            // the compiler, panic in a spawned task, and leave an indeterminate
            // audit record instead of saying what was wrong. Refusing also cannot be
            // mistaken for the other repair: handing out a never-cancels handle here
            // would make the request uninterruptible and look like success.
            let Some(cancel) = planes.cancellations.get((channel, epoch, corr)) else {
                return SeamOutcome::error(
                    "request_not_interruptible",
                    "this request was not registered for interruption before dispatch; \
                     it was refused rather than served without a way to stop it",
                );
            };
            // Every computer capability passes the audit journal's dispatch
            // commitment before its first input, so an unmarked witness after this
            // point means nothing was dispatched.
            call.commit_point_follows();
            let setup_cancel = cancel.clone();
            let context = computer_capability::ServeContext {
                cancel,
                // The durable agent identity, taken from the accepted bind
                // rather than from the request: an identity a caller could
                // choose is a lease granted to whoever asks for it.
                grantee: &accepted_facts.identity.agent_project_id,
                identity: cerebellum_core::journal::JournalIdentity {
                    witness: accepted_facts.identity.witness.clone(),
                    principal: crate::principal_label(&accepted_facts.principal),
                    conversation_key: accepted_facts.identity.conversation_key.clone(),
                    agent_project_id: accepted_facts.identity.agent_project_id.clone(),
                    session_kind: accepted_facts.identity.session_kind,
                    origin: accepted_facts.identity.origin.clone(),
                    computer_order: None,
                },
                management: &planes.management,
                consent: self.computer_consent(),
                clock,
                // Wall-clock rather than the lease clock: this stamps a
                // journal entry a person may later read against other
                // records, where the lease clock only answers whether one
                // moment came after another inside this process.
                now_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|since| since.as_millis() as u64)
                    .unwrap_or_default(),
            };
            #[cfg(all(test, target_os = "macos"))]
            let result = if let Some(scripted) = &planes.computer_for_test {
                scripted
                    .serve(servable, arguments, context, |_grant| {
                        computer_capability::native_capture_backend()
                    })
                    .await
            } else {
                plane
                    .serve(servable, arguments, context, |_grant| {
                        computer_capability::native_capture_backend()
                    })
                    .await
            };
            #[cfg(not(all(test, target_os = "macos")))]
            let result = plane
                .serve(servable, arguments, context, |_grant| {
                    computer_capability::native_capture_backend()
                })
                .await;
            #[cfg(target_os = "macos")]
            let (result, restart_needed) = {
                let mut result = result;
                let restart_needed = match &mut result {
                    Ok(reply) if !self.suppressed(false) => {
                        Box::pin(plane.explain_pending_restart(
                            &planes.permission_setup.restart,
                            servable.capability(),
                            reply,
                            &setup_cancel,
                            |permission, seen| async move {
                                planes
                                    .permission_setup
                                    .restart
                                    .saw(planes, &[(permission, seen)])
                                    .await
                            },
                        ))
                        .await
                    }
                    _ => false,
                };
                (result, restart_needed)
            };
            #[cfg(not(target_os = "macos"))]
            let restart_needed = false;
            if self.suppressed(false) {
                return SeamOutcome::Suppressed;
            }
            if !restart_needed && self.inner.is_none() && !setup_cancel.is_cancelled() {
                if let Ok(reply) = &result {
                    planes.permission_setup.observe(
                        accepted_facts,
                        crate::permission_setup::Feature::ComputerUse,
                        || computer_capability::setup_observation(servable.capability(), reply),
                    );
                }
            }
            return SeamOutcome::from_plane(
                result,
                Some(ReplyPlane::DesktopApp),
                "computer_result_schema_violation",
            );
        }

        if name == browser::fill::FILL_LOGIN {
            // A fill marks the dispatch commitment before its first browser command,
            // so an unmarked witness proves nothing reached the page.
            call.commit_point_follows();
            let result = Box::pin(login_fill_consent::serve(
                planes,
                accepted_facts,
                (channel, epoch, corr),
                arguments,
                BROWSER_CONSENT_PARK_LIMIT
                    .try_with(|limit| *limit)
                    .unwrap_or(Duration::from_secs(120)),
            ))
            .await;
            if self.suppressed(true) {
                return SeamOutcome::Suppressed;
            }
            return SeamOutcome::from_plane(
                result,
                Some(ReplyPlane::OwnBrowser),
                browser::RESULT_SCHEMA_VIOLATION_CODE,
            );
        }
        // Admission normally rejects unknown names first. Keep the same route
        // error if admission and the browser capability list ever diverge.
        let Some(capability) = browser::BrowserCapability::parse(name) else {
            let withheld = CapabilityWithheld::Unknown;
            return SeamOutcome::error(
                withheld.reason_code(),
                format!("'{name}' is not served here: {}", withheld.remedy()),
            );
        };
        // A missing dispatch witness proves that no page mutation took place.
        // Reads and waits don't mark it, even when they complete successfully.
        if !matches!(
            capability,
            browser::BrowserCapability::WaitFor
                | browser::BrowserCapability::Snapshot
                | browser::BrowserCapability::Screenshot
        ) {
            call.commit_point_follows();
        }
        let serve = || {
            Box::pin(serve_browser_with_consent(
                planes,
                accepted_facts,
                self.conversation_key,
                (channel, epoch, corr),
                capability,
                arguments,
                BROWSER_CONSENT_PARK_LIMIT
                    .try_with(|limit| *limit)
                    .unwrap_or(Duration::from_secs(120)),
            ))
        };
        let mut result = match dispatch {
            PlaneDispatch::Flat(flat_tools::FlatDispatch::BrowserKey { key, .. }) => {
                browser::keys::PRESS_KEY.scope(*key, serve()).await
            }
            _ => serve().await,
        };
        // Let normal navigation validate the request and authorize the site
        // before starting anything. A later `no_session` cannot make a call
        // cold if it arrived while the browser was open.
        if self.inner.is_none()
            && matches!(
                dispatch,
                PlaneDispatch::Flat(
                    FlatDispatch::Browser { .. } | FlatDispatch::BrowserOpenTab { .. }
                )
            )
            && capability == browser::BrowserCapability::Navigate
            && crate::browser_queue::may_cold_navigate()
            && result
                .as_ref()
                .is_ok_and(|reply| reply["outcome"] == "no_session")
            && !accepted_facts.identity.witness.committed()
        {
            if let Err(outcome) = self.start_browser_for_navigation().await {
                return outcome;
            }
            result = serve().await;
        }
        if self.suppressed(true) {
            return SeamOutcome::Suppressed;
        }
        SeamOutcome::from_plane(
            result,
            Some(ReplyPlane::OwnBrowser),
            browser::RESULT_SCHEMA_VIOLATION_CODE,
        )
    }
}
