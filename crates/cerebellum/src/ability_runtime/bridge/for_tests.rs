use std::{future::Future, pin::Pin};

use super::*;
use crate::{private_content::ReplyPlane, RouteIdentity};

pub(crate) type JobObservation = (CallKind, bool, Arc<CommitFacts>);
pub(crate) type FakeBlock =
    Arc<dyn Fn(Value, RouteIdentity) -> Pin<Box<dyn Future<Output = Value> + Send>> + Send + Sync>;

tokio::task_local! {
    pub(crate) static OBSERVE_JOB: mpsc::UnboundedSender<JobObservation>;
    pub(crate) static FAKE_WINDOWS_LAUNCH: FakeBlock;
}

pub(super) fn inherit_job_observer<F: Future>(job: F) -> impl Future<Output = F::Output> {
    let observe = OBSERVE_JOB.try_with(Clone::clone).ok();
    async move {
        match observe {
            Some(observe) => OBSERVE_JOB.scope(observe, job).await,
            None => job.await,
        }
    }
}

pub(super) fn observe_job(kind: CallKind) {
    let _ = OBSERVE_JOB.try_with(|out| {
        let worker = crate::permission_scope::WORKER_HOLDER
            .try_with(Option::is_some)
            .unwrap_or(false);
        out.send((kind, worker, BLOCK_COMMIT.with(Arc::clone)))
            .unwrap();
    });
}

pub(super) async fn fake_windows_reply(
    fake: FakeBlock,
    args: Value,
    identity: RouteIdentity,
) -> BlockReply {
    let command = if args["action"] == "keys" {
        "computer.keys"
    } else {
        "computer.open_app"
    };
    let value = fake(args, identity.clone()).await;
    BlockReply {
        dispatched: identity.witness.committed(),
        answer: packaged::seam(
            SeamOutcome::Reply {
                value: value.clone(),
                plane: None,
            },
            Vocabulary::Computer(command),
            "app",
        ),
        delivered: Some((identity, ReplyPlane::DesktopApp, value)),
    }
}

/// Keeps one real browser session across all blocks in the observed invocation.
pub(crate) struct ObservedBrowser(BrowserRun);

impl ObservedBrowser {
    pub(crate) fn new(invocation: &Invocation<'_>) -> Self {
        Self(
            BrowserRun::new(
                invocation.services.browser.clone(),
                invocation.facts.identity.clone(),
            )
            .unwrap(),
        )
    }

    pub(crate) async fn run(
        &self,
        invocation: &Invocation<'_>,
        kind: CallKind,
        args: Value,
    ) -> Arc<CommitFacts> {
        let mut job = invocation
            .start(
                Request {
                    kind,
                    bytes: serde_json::to_vec(&args).unwrap(),
                    slot: Slot(None),
                },
                &self.0 .0,
            )
            .await
            .unwrap_or_else(|(_, reason)| panic!("job did not start: {reason:?}"));
        let reply = (&mut job.task).await.unwrap();
        job.record_result(
            Some(invocation.terminal.as_ref()),
            &mut Progress::default(),
            &reply,
        );
        Arc::clone(&job.commit)
    }
}

pub(crate) async fn finish_unanswered_acting_block(
    commit: Arc<CommitFacts>,
    progress: &mut Progress,
) {
    let job = Pending {
        slot: None,
        task: tokio::spawn(future::pending()),
        acting: true,
        commit,
    };
    let abort_task = job.task.abort_handle();
    job.finish(None, progress).await;
    abort_task.abort();
}

#[derive(Debug)]
pub(crate) struct TestEnding {
    pub(crate) code: &'static str,
    pub(crate) failure: Failure,
}

#[derive(Debug)]
pub(crate) enum TestAnswer {
    Ok(Value),
    Error(Value),
    Abort(TestEnding),
}

pub(crate) struct BrowserFixture(BrowserRun);

impl BrowserFixture {
    pub(crate) fn new(services: own_browser::BrowserServices, identity: RouteIdentity) -> Self {
        Self(BrowserRun::new(services, identity).unwrap())
    }

    pub(crate) fn identity(&self) -> &RouteIdentity {
        &self.0 .0.identity
    }

    pub(crate) async fn block(
        &self,
        services: &InvocationServices,
        call: InnerRequest<'_>,
        guard: &Arc<InvocationGuard>,
        args: &Value,
    ) -> (TestAnswer, bool, bool) {
        let reply = Box::pin(plane(
            services,
            call,
            guard,
            Kind::OwnBrowser,
            args,
            &self.0 .0,
        ))
        .await;
        let answer = match reply.answer {
            Answer::Ok(value) => TestAnswer::Ok(value),
            Answer::Error(value) => TestAnswer::Error(value),
            Answer::Abort(Ending { code, failure }) => {
                TestAnswer::Abort(TestEnding { code, failure })
            }
        };
        (answer, reply.dispatched, reply.delivered.is_some())
    }

    pub(crate) async fn finish(self, terminal: &dyn AbilityCall) {
        self.0.finish(terminal, false).await;
    }
}
