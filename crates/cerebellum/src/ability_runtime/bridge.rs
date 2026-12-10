use std::{future, sync::Arc, time::Duration};

use cerebellum_ability_host::{
    CallHandler, CallKind, Cancel, InvokeError, Module, Outcome, ReplySlot, TrapKind,
};
use serde_json::Value;
use tokio::{sync::mpsc, task::JoinHandle, time::Instant};

#[cfg(test)]
mod tests;

use super::{
    inner::{AdmissionRefusal, AdmittedBlock, Kind},
    reply::packaged::{self, Answer, Ending, Vocabulary},
    request, Failure, Progress,
};
use crate::{
    ability_grants::InvocationGuard, AcceptedBindFacts, CancelHandle, Planes, TerminalArbiter,
};
use cerebellum_core::dispatch_witness::DispatchWitness;

pub(crate) const INFLIGHT_GRACE: Duration = Duration::from_secs(2);

struct Slot(Option<ReplySlot>);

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

struct Request {
    kind: CallKind,
    bytes: Vec<u8>,
    slot: Slot,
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

pub(crate) struct Invocation<'a> {
    pub(crate) planes: &'a Planes,
    pub(crate) facts: &'a AcceptedBindFacts,
    pub(crate) terminal: Arc<TerminalArbiter>,
    pub(crate) guard: Arc<InvocationGuard>,
    pub(crate) cancel: Option<CancelHandle>,
    pub(crate) deadline: Instant,
    pub(crate) acts: bool,
}

impl Invocation<'_> {
    pub(crate) async fn run(
        self,
        module: Vec<u8>,
        action: String,
        input: Value,
        progress: &mut Progress,
    ) -> Result<Value, Failure> {
        self.guard.check()?;
        let (sender, mut requests) = mpsc::unbounded_channel();
        let cancel = Cancel::new();
        let sandbox_cancel = cancel.clone();
        let guard = Arc::clone(&self.guard);
        let deadline = self.deadline.into_std();
        let mut sandbox = tokio::task::spawn_blocking(move || {
            let Ok(module) = Module::load(&module) else {
                guard.end("ability_module_invalid");
                return None;
            };
            let input = serde_json::to_vec(&input).expect("JSON values serialize");
            let outcome =
                module.invoke(&action, &input, deadline, &sandbox_cancel, &Handler(sender));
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

        let outcome = loop {
            tokio::select! {
                biased;
                _ = &mut cancelled, if !stopped => {
                    stopped = true;
                    cancel.cancel();
                    self.guard.end("cancelled");
                }
                outcome = &mut sandbox => break outcome,
                refusal = self.guard.wait_for_refusal(), if pending.as_ref().is_some_and(|job| job.slot.is_some()) => {
                    let job = pending.as_mut().expect("in-flight call");
                    ending = Some(abort(&self.guard, job.slot.take().expect("unused slot"), refusal.into()));
                }
                finished = Pending::join(&mut pending), if pending.is_some() => {
                    let mut job = pending.take().expect("in-flight call");
                    let result = finished.unwrap_or_else(|_| BlockReply {
                        dispatched: job.witness.committed(),
                        answer: Answer::error("internal_failure", "the inner call worker did not finish"),
                    });
                    progress.acted |= job.acting && result.dispatched;
                    if let Some(slot) = job.slot.take() {
                        ending = complete_slot(&self.guard, slot, result.answer);
                    }
                }
                request = requests.recv(), if requests_open && pending.is_none() => {
                    match request {
                        Some(request) => match self.start(request) {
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
        if let Some(job) = pending {
            job.finish(progress).await;
        }

        if let Ok(Some(outcome)) = &outcome {
            progress.host_calls = outcome.host_calls;
        }
        if stopped
            || self.cancel.as_ref().is_some_and(CancelHandle::is_cancelled)
            || self.terminal.gate.stopped()
        {
            return Err(Failure::Stopped);
        }
        match outcome {
            Ok(Some(Outcome {
                result: Ok(bytes), ..
            })) => packaged::envelope(&bytes),
            Ok(Some(Outcome {
                result: Err(error), ..
            })) => Err(packaged::failed(error, ending, &self.guard)),
            Ok(None) => Err(super::refusal("ability_module_invalid")),
            Err(_) => Err(packaged::failed(
                InvokeError::Trapped {
                    kind: TrapKind::Runtime,
                },
                ending,
                &self.guard,
            )),
        }
    }

    fn start(&self, request: Request) -> Result<Pending, (Slot, Ending)> {
        let Request { kind, bytes, slot } = request;
        let prepared = self.guard.check().map_err(Ending::from).and_then(|()| {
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

        let planes = self.planes.clone();
        let mut facts = self.facts.clone();
        let witness = facts.identity.witness.linked();
        facts.identity.witness = witness.clone();
        let terminal = Arc::clone(&self.terminal);
        let guard = Arc::clone(&self.guard);
        let job = crate::grant_enforcement::inherit(crate::CALL_TERMINAL.scope(
            Arc::clone(&terminal),
            crate::call_context::CALL_DEADLINE.scope(self.deadline, async move {
                let answer = match kind {
                    CallKind::Store => {
                        Box::pin(store(&planes, &facts, terminal, &guard, &args)).await
                    }
                    CallKind::Computer => plane(&planes, &facts, Kind::Computer, &args),
                    CallKind::Browser => plane(&planes, &facts, Kind::OwnBrowser, &args),
                };
                BlockReply {
                    dispatched: facts.identity.witness.committed(),
                    answer,
                }
            }),
        ));
        Ok(Pending {
            slot: Some(slot),
            task: tokio::spawn(job),
            acting,
            witness,
        })
    }
}

fn abort(guard: &InvocationGuard, slot: Slot, ending: Ending) -> Ending {
    guard.end(ending.code);
    slot.abort(ending.code);
    ending
}

fn complete_slot(guard: &InvocationGuard, slot: Slot, answer: Answer) -> Option<Ending> {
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

struct BlockReply {
    dispatched: bool,
    answer: Answer,
}

struct Pending {
    slot: Option<Slot>,
    task: JoinHandle<BlockReply>,
    acting: bool,
    witness: DispatchWitness,
}

impl Pending {
    async fn join(pending: &mut Option<Self>) -> Result<BlockReply, tokio::task::JoinError> {
        (&mut pending.as_mut().expect("in-flight call").task).await
    }

    async fn finish(mut self, progress: &mut Progress) {
        if let Some(slot) = self.slot.take() {
            slot.abort("ability_suppressed");
        }
        let dispatched = match tokio::time::timeout(INFLIGHT_GRACE, &mut self.task).await {
            Ok(Ok(reply)) => reply.dispatched,
            _ => self.witness.committed(),
        };
        progress.acted |= self.acting && dispatched;
    }
}

fn plane(planes: &Planes, facts: &AcceptedBindFacts, kind: Kind, args: &Value) -> Answer {
    let reach = match kind {
        Kind::Computer => "app",
        Kind::OwnBrowser => "site",
    };
    match AdmittedBlock::admit(planes, facts, kind, args) {
        // Until the host can resolve the actual app or document and bind the
        // result to the commit point, shape and route admission are not enough.
        Ok(_) => Answer::Abort(Ending::out_of_reach(reach)),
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
    }
}

async fn store(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    terminal: Arc<TerminalArbiter>,
    guard: &InvocationGuard,
    args: &Value,
) -> Answer {
    let call = match request::store(args) {
        Ok(call) => call,
        Err(reason) => return Answer::Abort(reason),
    };
    match planes
        .management
        .abilities
        .read_guarded(&planes.browser, facts, terminal, call, guard, || {})
        .await
    {
        Ok(Some(reply)) => Answer::Ok(reply),
        Ok(None) => Answer::Abort(Ending::from_code("ability_suppressed")),
        Err((code, message)) => match code {
            "ability_out_of_reach" => Answer::Abort(Ending::out_of_reach("store")),
            "ability_args_invalid" => Answer::Abort(Ending::invalid("cursor", "invalid_value")),
            "ability_request_invalid" => Answer::Abort(Ending::invalid("scope", "invalid_value")),
            "ability_grant_required"
            | "ability_grants_unavailable"
            | "ability_deadline"
            | "cancelled" => Answer::Abort(Ending::from_code(code)),
            _ => Answer::error(code, message),
        },
    }
}
