use std::{future, sync::Arc, time::Duration};

use cerebellum_ability_host::{
    CallHandler, CallKind, Cancel, InvokeError, Module, Outcome, ReplySlot, TrapKind,
};
use serde_json::Value;
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};

#[cfg(any(test, ability_fixtures))]
pub(super) mod for_tests;
#[cfg(test)]
mod tests;

#[cfg(any(test, ability_fixtures))]
tokio::task_local! {
    pub static AFTER_BLOCK_REPLY: Box<dyn Fn() + Send>;
}

use super::{
    inner::{
        AdmissionRefusal, AdmittedBlock, Host, InvocationMarks, Kind, Request as InnerRequest,
    },
    own_browser::{self, BrowserRun, OwnBrowser},
    reply::packaged::{self, Answer, Ending, Vocabulary},
    request, Failure, Progress, SeamOutcome,
};
use crate::ability::call::AbilityCall;
use crate::ability_grants::invocation::commit::{CommitFacts, BLOCK_COMMIT};
use crate::{
    ability_catalog::copy_store::LoadedCopy, ability_grants::InvocationGuard, AcceptedBindFacts,
    CancelHandle,
};

pub const INFLIGHT_GRACE: Duration = Duration::from_secs(2);

pub struct Slot(pub Option<ReplySlot>);

impl Slot {
    fn abort(mut self, code: &'static str) {
        self.0.take().expect("unused slot").abort(code);
    }

    fn send(mut self, bytes: Vec<u8>) {
        self.0.take().expect("unused slot").send(bytes);
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // A disappearing receiver, or a task unwinding, still answers the
        // sandbox explicitly rather than reporting ability_reply_dropped.
        if let Some(slot) = self.0.take() {
            slot.abort("ability_suppressed");
        }
    }
}

pub struct Request {
    pub kind: CallKind,
    pub bytes: Vec<u8>,
    pub slot: Slot,
}

struct Handler(mpsc::UnboundedSender<Request>);

impl CallHandler for Handler {
    fn call(&self, kind: CallKind, bytes: Vec<u8>, slot: ReplySlot) {
        let request = Request {
            kind,
            bytes,
            slot: Slot(Some(slot)),
        };
        if let Err(mpsc::error::SendError(request)) = self.0.send(request) {
            request.slot.abort("ability_suppressed");
        }
    }
}

#[derive(Clone)]
pub struct InvocationServices {
    pub host: Host,
    pub routes: Arc<dyn crate::ability::routes::AbilityRoutes>,
    pub browser: own_browser::BrowserServices,
    pub store_reader: Arc<crate::ability::AbilityPlane>,
    pub apps: Arc<cerebellum_desktop::computer_capability::apps::Apps>,
    pub computer: Option<Arc<cerebellum_desktop::computer_capability::RunningComputerPlane>>,
    #[cfg(all(any(test, ability_fixtures), target_os = "macos"))]
    scripted_computer: Option<Arc<cerebellum_desktop::computer_capability::ScriptedComputerPlane>>,
    #[cfg(all(ability_fixtures, target_os = "macos"))]
    desktop_fixture: bool,
}

impl InvocationServices {
    pub fn new(
        host: Host,
        routes: Arc<dyn crate::ability::routes::AbilityRoutes>,
        browser: own_browser::BrowserServices,
        store_reader: Arc<crate::ability::AbilityPlane>,
        apps: Arc<cerebellum_desktop::computer_capability::apps::Apps>,
        computer: Option<Arc<cerebellum_desktop::computer_capability::RunningComputerPlane>>,
    ) -> Self {
        Self {
            host,
            routes,
            browser,
            store_reader,
            apps,
            computer,
            #[cfg(all(any(test, ability_fixtures), target_os = "macos"))]
            scripted_computer: None,
            #[cfg(all(ability_fixtures, target_os = "macos"))]
            desktop_fixture: false,
        }
    }

    #[cfg(all(any(test, ability_fixtures), target_os = "macos"))]
    pub(crate) fn set_scripted_computer(
        &mut self,
        plane: Option<Arc<cerebellum_desktop::computer_capability::ScriptedComputerPlane>>,
    ) {
        self.scripted_computer = plane;
    }

    #[cfg(all(ability_fixtures, target_os = "macos"))]
    pub(crate) fn set_desktop_fixture(&mut self, desktop_fixture: bool) {
        self.desktop_fixture = desktop_fixture;
    }
}

pub struct Invocation<'a> {
    pub services: InvocationServices,
    pub facts: &'a AcceptedBindFacts,
    pub terminal: Arc<dyn AbilityCall>,
    pub guard: Arc<InvocationGuard>,
    pub cancel: Option<CancelHandle>,
    pub deadline: Instant,
    pub request: (u16, u32, u64),
    pub acts: bool,
}

pub enum GuestModule {
    #[cfg(any(test, ability_fixtures))]
    Fixture(Vec<u8>),
    Installed(Arc<LoadedCopy>),
}

#[cfg(any(test, ability_fixtures))]
impl From<Vec<u8>> for GuestModule {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Fixture(bytes)
    }
}

impl GuestModule {
    fn bytes(&self) -> &[u8] {
        match self {
            #[cfg(any(test, ability_fixtures))]
            Self::Fixture(bytes) => bytes,
            Self::Installed(copy) => copy.package.module_bytes().expect("verified guest module"),
        }
    }
}

impl Invocation<'_> {
    pub async fn run(
        self,
        module: impl Into<GuestModule>,
        action: String,
        input: Value,
        progress: &mut Progress,
    ) -> Result<Value, Failure> {
        self.guard.check_read().await?;
        let browser = BrowserRun::new(self.services.browser.clone(), self.facts.identity.clone())?;
        let (sender, mut requests) = mpsc::unbounded_channel();
        let cancel = Cancel::new();
        let sandbox_cancel = cancel.clone();
        let guard = Arc::clone(&self.guard);
        let deadline = self.deadline.into_std();
        // The worker can outlive the waiting future. Move the copy hold into
        // the worker so retirement waits for the guest even if the caller stops.
        let module = module.into();
        let mut sandbox = tokio::task::spawn_blocking(move || {
            let Ok(compiled) = Module::load(module.bytes()) else {
                super::MODULE_INVALIDS.fetch_add(1, super::Relaxed);
                guard.end(super::MODULE_INVALID);
                return None;
            };
            let input = serde_json::to_vec(&input).expect("JSON values serialize");
            let outcome =
                compiled.invoke(&action, &input, deadline, &sandbox_cancel, &Handler(sender));
            guard.end(match &outcome.result {
                Ok(_) => "ok",
                Err(error) => error.code(),
            });
            Some(outcome)
        });

        let cancelled = async {
            match &self.cancel {
                Some(cancel) => cancel.cancelled().await,
                None => future::pending().await,
            }
        };
        tokio::pin!(cancelled);
        let mut stopped = false;
        let mut requests_open = true;
        let mut pending: Option<Pending> = None;
        let mut ending = None;
        let mut marks = InvocationMarks::default();
        let refusal = self.guard.wait_for_refusal();
        tokio::pin!(refusal);

        let outcome = loop {
            tokio::select! {
                biased;
                _ = &mut cancelled, if !stopped => {
                    stopped = true;
                    cancel.cancel();
                    self.guard.end("cancelled");
                }
                outcome = &mut sandbox => break outcome,
                reason = &mut refusal, if pending.as_ref().is_some_and(|job| job.slot.is_some()) => {
                    let job = pending.as_mut().expect("in-flight call");
                    ending = Some(abort(&self.guard, job.slot.take().expect("unused slot"), reason.into()));
                }
                finished = Pending::join(&mut pending), if pending.is_some() => {
                    let mut job = pending.take().expect("in-flight call");
                    let result = finished.unwrap_or_else(|_| BlockReply {
                         dispatched: job.commit.mutation_committed(),
                        answer: Answer::error("internal_failure", "the inner call worker did not finish"),
                        delivered: None,
                    });
                    job.record_result(Some(self.terminal.as_ref()), progress, &result);
                    if let Some(slot) = job.slot.take() {
                        let authority = if self.guard.mail_call().is_some() {
                            tokio::select! {
                                biased;
                                reason = &mut refusal => Err(reason),
                                check = self.guard.check_read() => check,
                            }
                        } else {
                            Ok(())
                        };
                        ending = match authority {
                            Err(reason) => Some(abort(&self.guard, slot, reason.into())),
                            Ok(()) => complete_slot(&self.guard, slot, result.answer),
                        };
                         if let (None, Some((identity, plane, value))) = (&ending, result.delivered) {
                             marks.delivered(&self.services.host, &identity, plane, &value);
                         }
                         #[cfg(any(test, ability_fixtures))]
                         if ending.is_none() {
                             let _ = AFTER_BLOCK_REPLY.try_with(|after_reply| after_reply());
                         }
                    }
                }
                request = requests.recv(), if requests_open && pending.is_none() => {
                    match request {
                        Some(request) => match self.start(request, &browser.0).await {
                            Ok(job) => pending = Some(job),
                            Err((slot, reason)) => ending = Some(abort(&self.guard, slot, reason)),
                        },
                        None => requests_open = false,
                    }
                }
            }
        };

        // Protect commits even if the sandbox thread panicked. Drain queued
        // slots before waiting for a worker that may not be able to return.
        self.guard.end("ability_suppressed");
        requests.close();
        while let Ok(request) = requests.try_recv() {
            request.slot.abort("ability_suppressed");
        }
        let grace_expired = match pending {
            Some(job) => job.finish(Some(self.terminal.as_ref()), progress).await,
            None => false,
        };
        browser.finish(self.terminal.as_ref(), grace_expired).await;
        marks.finish(&self.services.host, self.facts, ()).await;

        if let Ok(Some(outcome)) = &outcome {
            progress.host_calls = outcome.host_calls;
        }
        if stopped
            || self.cancel.as_ref().is_some_and(CancelHandle::is_cancelled)
            || self.terminal.stopped()
        {
            return Err(Failure::Stopped);
        }
        match outcome {
            Ok(Some(Outcome {
                result: Ok(bytes), ..
            })) => {
                if let Some(reason) = self.guard.grant_loss() {
                    return Err(reason.into());
                }
                packaged::envelope(&bytes)
            }
            Ok(Some(Outcome {
                result: Err(error), ..
            })) => Err(packaged::failed(error, ending, &self.guard)),
            Ok(None) => Err(super::refusal(super::MODULE_INVALID)),
            Err(_) => Err(packaged::failed(
                InvokeError::Trapped {
                    kind: TrapKind::Runtime,
                },
                ending,
                &self.guard,
            )),
        }
    }

    pub async fn start(
        &self,
        request: Request,
        browser: &Arc<OwnBrowser>,
    ) -> Result<Pending, (Slot, Ending)> {
        let Request { kind, bytes, slot } = request;
        let prepared = self
            .guard
            .check_read()
            .await
            .map_err(Ending::from)
            .and_then(|()| {
                let args: Value = serde_json::from_slice(&bytes)
                    .map_err(|_| Ending::invalid("arguments", "invalid_json"))?;
                let acting = match kind {
                    CallKind::Computer => request::acting(Kind::Computer, &args, self.acts)?,
                    CallKind::Browser => request::acting(Kind::OwnBrowser, &args, self.acts)?,
                    CallKind::Store => false,
                };
                Ok((args, acting))
            });
        let (args, acting) = match prepared {
            Ok(prepared) => prepared,
            Err(reason) => return Err((slot, reason)),
        };

        let services = self.services.clone();
        let browser = Arc::clone(browser);
        let mut facts = self.facts.clone();
        let conversation_key = facts.identity.conversation_key.clone();
        if matches!(kind, CallKind::Browser) {
            facts.identity = browser.identity.clone();
        }
        facts.identity.witness = facts.identity.witness.linked();
        if !self
            .terminal
            .begin_ability_block(facts.identity.witness.clone())
        {
            return Err((slot, Ending::from_code("cancelled")));
        }
        let commit = Arc::new(CommitFacts::default());
        let terminal = Arc::clone(&self.terminal);
        let guard = Arc::clone(&self.guard);
        let request_key = self.request;
        let route_guard = crate::call_context::ROUTE_GUARD.try_with(Arc::clone).ok();
        let worker_holder = crate::permission_scope::WORKER_HOLDER
            .try_with(Clone::clone)
            .unwrap_or_default();
        use cerebellum_browser::browser::budgets::{
            BROWSER_CONSENT_PARK_LIMIT, DEFAULT_CONSENT_PARK_LIMIT,
        };
        let browser_park_limit = BROWSER_CONSENT_PARK_LIMIT
            .try_with(|limit| *limit)
            .unwrap_or(DEFAULT_CONSENT_PARK_LIMIT);
        #[cfg(any(test, ability_fixtures))]
        let computer_park_limit = crate::for_tests::COMPUTER_CONSENT_PARK_LIMIT_FOR_TEST
            .try_with(|limit| *limit)
            .ok();
        #[cfg(any(test, ability_fixtures))]
        let fake_windows_launch = for_tests::FAKE_WINDOWS_LAUNCH.try_with(Arc::clone).ok();
        let job = terminal.clone().scope_block(Box::pin(BLOCK_COMMIT.scope(
            Arc::clone(&commit),
            crate::call_context::CALL_DEADLINE.scope(self.deadline, async move {
                match kind {
                    CallKind::Store => BlockReply::answer(
                        Box::pin(store(&services.store_reader, terminal, &guard, &args)).await,
                    ),
                    CallKind::Computer | CallKind::Browser => {
                        #[cfg(any(test, ability_fixtures))]
                        if let Some(fake) = fake_windows_launch {
                            return for_tests::fake_windows_reply(fake, args, facts.identity).await;
                        }
                        let kind = if matches!(kind, CallKind::Computer) {
                            Kind::Computer
                        } else {
                            Kind::OwnBrowser
                        };
                        let observation = cerebellum_core::call::CallObservation::default();
                        let call = InnerRequest {
                            conversation_key: &conversation_key,
                            facts: &facts,
                            address: request_key,
                            observation: &observation,
                        };
                        if matches!(kind, Kind::OwnBrowser) {
                            crate::call_context::CALL_MODE
                                .scope(
                                    facts.call_mode.clone(),
                                    BROWSER_CONSENT_PARK_LIMIT.scope(
                                        browser_park_limit,
                                        crate::permission_scope::WORKER_HOLDER.scope(
                                            worker_holder,
                                            Box::pin(plane(
                                                &services, call, &guard, kind, &args, &browser,
                                            )),
                                        ),
                                    ),
                                )
                                .await
                        } else {
                            let block =
                                Box::pin(plane(&services, call, &guard, kind, &args, &browser));
                            #[cfg(any(test, ability_fixtures))]
                            if let Some(limit) = computer_park_limit {
                                return crate::for_tests::COMPUTER_CONSENT_PARK_LIMIT_FOR_TEST
                                    .scope(limit, block)
                                    .await;
                            }
                            block.await
                        }
                    }
                }
            }),
        )));
        #[cfg(any(test, ability_fixtures))]
        let job = for_tests::inherit_job_observer(job);
        Ok(Pending {
            slot: Some(slot),
            task: match route_guard {
                Some(route_guard) => {
                    tokio::spawn(crate::call_context::ROUTE_GUARD.scope(route_guard, job))
                }
                None => tokio::spawn(job),
            },
            acting,
            commit,
        })
    }
}

fn abort(guard: &InvocationGuard, slot: Slot, ending: Ending) -> Ending {
    guard.end(ending.code);
    slot.abort(ending.code);
    ending
}

pub fn complete_slot(guard: &InvocationGuard, slot: Slot, answer: Answer) -> Option<Ending> {
    let bytes = guard
        .check()
        .map_err(Ending::from)
        .and_then(|()| match answer {
            Answer::Abort(ending) => Err(ending),
            reply => reply.bytes(),
        });
    match bytes {
        Ok(bytes) => {
            slot.send(bytes);
            None
        }
        Err(ending) => Some(abort(guard, slot, ending)),
    }
}

pub struct BlockReply {
    dispatched: bool,
    answer: Answer,
    delivered: Option<(
        crate::RouteIdentity,
        cerebellum_core::private_content::ReplyPlane,
        Value,
    )>,
}

impl BlockReply {
    fn answer(answer: Answer) -> Self {
        Self {
            dispatched: false,
            answer,
            delivered: None,
        }
    }

    pub fn body(&self) -> Option<&Value> {
        self.delivered
            .as_ref()
            .map(|(_, _, value)| value)
            .or(match &self.answer {
                Answer::Ok(value)
                | Answer::Abort(Ending {
                    failure: Failure::Reply(value),
                    ..
                }) => Some(value),
                _ => None,
            })
    }
}

pub struct Pending {
    pub slot: Option<Slot>,
    pub task: JoinHandle<BlockReply>,
    acting: bool,
    pub commit: Arc<CommitFacts>,
}

impl Pending {
    fn record_progress(&self, progress: &mut Progress, dispatched: bool, guarded_launch: bool) {
        // Admission groups open_app with reads, but a runnable child is
        // still an effect the caller must know about.
        progress.acted |= (self.acting || guarded_launch) && dispatched;
    }

    fn record_result(
        &self,
        terminal: Option<&dyn AbilityCall>,
        progress: &mut Progress,
        result: &BlockReply,
    ) {
        // After the guest loses its slot, only the final mutation marker
        // counts toward guest progress. A later stop also needs the plane's
        // evidence of possible dispatch, even if the guest got no reply.
        let progress_dispatched = if self.slot.is_some() {
            result.dispatched
        } else {
            self.commit.mutation_committed()
        };
        let (dispatched, guarded_launch) =
            terminal.map_or((progress_dispatched, false), |terminal| {
                terminal.finish_ability_block(result.body(), progress_dispatched, result.dispatched)
            });
        self.record_progress(progress, dispatched, guarded_launch);
    }

    async fn join(pending: &mut Option<Self>) -> Result<BlockReply, tokio::task::JoinError> {
        (&mut pending.as_mut().expect("in-flight call").task).await
    }

    async fn finish(mut self, terminal: Option<&dyn AbilityCall>, progress: &mut Progress) -> bool {
        if let Some(slot) = self.slot.take() {
            slot.abort("ability_suppressed");
        }
        match tokio::time::timeout(INFLIGHT_GRACE, &mut self.task).await {
            Ok(Ok(reply)) => self.record_result(terminal, progress, &reply),
            Ok(Err(_)) => self.record_result(
                terminal,
                progress,
                &BlockReply::answer(Answer::error(
                    "internal_failure",
                    "the inner call worker did not finish",
                )),
            ),
            Err(_) => {
                let launch = terminal.and_then(AbilityCall::ability_launch_dispatch);
                self.record_progress(
                    progress,
                    launch.unwrap_or_else(|| self.commit.mutation_committed()),
                    launch.is_some(),
                );
                return true;
            }
        }
        false
    }
}

async fn plane(
    services: &InvocationServices,
    call: InnerRequest<'_>,
    guard: &Arc<InvocationGuard>,
    kind: Kind,
    args: &Value,
    browser: &Arc<OwnBrowser>,
) -> BlockReply {
    #[cfg(any(test, ability_fixtures))]
    for_tests::observe_job(match kind {
        Kind::Computer => CallKind::Computer,
        Kind::OwnBrowser => CallKind::Browser,
    });
    let reach = match kind {
        Kind::Computer => "app",
        Kind::OwnBrowser => "site",
    };
    let answer = match AdmittedBlock::admit(&services.host, call.facts, kind, args) {
        Ok(block) if matches!(kind, Kind::OwnBrowser) => {
            if let Err(answer) = Box::pin(browser.prepare(services, call, guard, &block)).await {
                return BlockReply::answer(answer);
            }
            let mut reply = Box::pin(block.dispatch(&services.host, call, guard, None)).await;
            Box::pin(browser.check_action_reply(guard, &block, &mut reply.result)).await;
            if services
                .routes
                .suppress_nested_browser(call.address, call.conversation_key)
            {
                reply.result.outcome = SeamOutcome::Suppressed;
            }
            return plane_reply(reply, Vocabulary::Browser, reach);
        }
        Ok(mut block) => {
            let super::inner::FlatDispatch::Computer {
                capability,
                arguments,
            } = block.translated_mut()
            else {
                return BlockReply::answer(Answer::Abort(Ending::from_code(
                    "ability_action_not_allowed",
                )));
            };
            let Some(plane) = &services.computer else {
                return BlockReply::answer(Answer::error(
                    "computer_plane_unavailable",
                    "the computer plane could not be built on this host",
                ));
            };
            let Some(servable) = cerebellum_desktop::computer_capability::servable(capability)
            else {
                return BlockReply::answer(Answer::Abort(Ending::from_code(
                    "ability_action_not_allowed",
                )));
            };
            let capability_id = servable.capability().capability_id();
            let vocabulary = Vocabulary::Computer(capability_id);
            let picks = guard.reach().apps().unwrap_or_default();
            #[cfg(all(any(test, ability_fixtures), target_os = "macos"))]
            let resolution = if let Some(scripted) = &services.scripted_computer {
                scripted
                    .ability_app_target(
                        &services.apps,
                        call.conversation_key,
                        servable.capability(),
                        arguments,
                        picks,
                    )
                    .await
            } else {
                #[cfg(ability_fixtures)]
                cerebellum_desktop::for_tests::root::assert_substitute_desktop(
                    services.desktop_fixture,
                    plane,
                );
                plane
                    .ability_app_target(
                        &services.apps,
                        call.conversation_key,
                        servable.capability(),
                        arguments,
                        picks,
                    )
                    .await
            };
            #[cfg(not(all(any(test, ability_fixtures), target_os = "macos")))]
            let resolution = plane
                .ability_app_target(
                    &services.apps,
                    call.conversation_key,
                    servable.capability(),
                    arguments,
                    picks,
                )
                .await;
            use cerebellum_desktop::computer_capability::ability_reach::ReachTarget;
            let expected = match resolution {
                Ok(ReachTarget::Ready(expected)) => expected,
                Ok(ReachTarget::Invalid(value)) => {
                    return BlockReply::answer(packaged::seam(
                        SeamOutcome::Reply { value, plane: None },
                        vocabulary,
                        reach,
                    ))
                }
                Err(_) => return BlockReply::answer(Answer::Abort(Ending::out_of_reach(reach))),
            };
            let reply = Box::pin(block.dispatch(&services.host, call, guard, expected)).await;
            return plane_reply(reply, vocabulary, reach);
        }
        Err(AdmissionRefusal::ActionNotAllowed) => {
            Answer::Abort(Ending::from_code("ability_action_not_allowed"))
        }
        Err(AdmissionRefusal::Invalid(invalid)) => {
            Answer::Abort(Ending::invalid(&invalid.field, invalid.reason))
        }
        Err(AdmissionRefusal::Seam(outcome)) => {
            let vocabulary = match kind {
                Kind::Computer => Vocabulary::Computer("computer.read_state"),
                Kind::OwnBrowser => Vocabulary::Browser,
            };
            packaged::seam(outcome, vocabulary, reach)
        }
    };
    BlockReply::answer(answer)
}

fn plane_reply(
    reply: super::inner::InnerReply,
    vocabulary: Vocabulary<'_>,
    reach: &str,
) -> BlockReply {
    let delivered = match &reply.result.outcome {
        SeamOutcome::Reply {
            value,
            plane: Some(plane),
        } => Some((reply.identity, *plane, value.clone())),
        _ => None,
    };
    BlockReply {
        dispatched: reply.result.dispatched,
        answer: packaged::seam(reply.result.outcome, vocabulary, reach),
        delivered,
    }
}

async fn store(
    reader: &crate::ability::AbilityPlane,
    terminal: Arc<dyn AbilityCall>,
    guard: &Arc<InvocationGuard>,
    args: &Value,
) -> Answer {
    #[cfg(any(test, ability_fixtures))]
    for_tests::observe_job(CallKind::Store);
    let call = match request::store(args) {
        Ok(call) => call,
        Err(reason) => return Answer::Abort(reason),
    };
    match reader.read_checked(terminal, call, guard, || {}).await {
        Ok(Some(reply)) => Answer::Ok(reply),
        Ok(None) => Answer::Abort(Ending::from_code("ability_suppressed")),
        Err(crate::ability::Refusal::Guard(reason)) => Answer::Abort(reason.into()),
        Err(error) => {
            let (code, message) = error.wire();
            match code {
                "ability_out_of_reach" => Answer::Abort(Ending::out_of_reach("store")),
                "ability_args_invalid" => Answer::Abort(Ending::invalid("cursor", "invalid_value")),
                "ability_request_invalid" => {
                    Answer::Abort(Ending::invalid("scope", "invalid_value"))
                }
                "ability_grant_required"
                | "ability_grants_unavailable"
                | "ability_deadline"
                | "cancelled" => Answer::Abort(Ending::from_code(code)),
                _ => Answer::error(code, message),
            }
        }
    }
}
