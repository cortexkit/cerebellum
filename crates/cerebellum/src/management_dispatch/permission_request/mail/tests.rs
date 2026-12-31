use std::sync::{
    atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering::SeqCst},
    mpsc as std_mpsc, Mutex,
};
use std::thread;

use tokio::{
    sync::{mpsc, Notify},
    time::timeout,
};

use super::*;
use crate::{
    management_dispatch::permission_status::tests::{desktop, request},
    test_support::HANG_GUARD,
    AcceptedBindFacts,
};

const REQUEST: &[u8] =
    include_bytes!("../../../../tests/vectors/permission-mail-automation-v1/request.json");
const STATUS: &[u8] =
    include_bytes!("../../../../tests/vectors/permission-mail-automation-v1/status-request.json");
const REQUESTED: &[u8] = include_bytes!(
    "../../../../tests/vectors/permission-mail-automation-v1/requested-response.json"
);
const GRANTED: &[u8] =
    include_bytes!("../../../../tests/vectors/permission-mail-automation-v1/granted-response.json");
const DENIED: &[u8] =
    include_bytes!("../../../../tests/vectors/permission-mail-automation-v1/denied-response.json");
const UNKNOWN: &[u8] = include_bytes!(
    "../../../../tests/vectors/permission-mail-automation-v1/mail-not-running-response.json"
);

pub(super) struct Process;

#[derive(Clone)]
pub(super) struct Backend(Arc<Fake>);

struct Fake {
    question: Arc<Question>,
    status: AtomicI32,
    running: AtomicBool,
    finds: AtomicUsize,
    reads: AtomicUsize,
    asks: AtomicUsize,
    asked: Notify,
    answers: Mutex<std_mpsc::Receiver<i32>>,
    after_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

tokio::task_local! {
    static FIXTURE: Backend;
}

pub(super) fn backend() -> Option<(Arc<Question>, Backend)> {
    FIXTURE
        .try_with(|fake| (Arc::clone(&fake.0.question), fake.clone()))
        .ok()
}

impl Backend {
    fn new(status: i32, running: bool) -> (Self, std_mpsc::Sender<i32>) {
        let (send, answers) = std_mpsc::channel();
        (
            Self(Arc::new(Fake {
                question: Arc::default(),
                status: AtomicI32::new(status),
                running: AtomicBool::new(running),
                finds: AtomicUsize::new(0),
                reads: AtomicUsize::new(0),
                asks: AtomicUsize::new(0),
                asked: Notify::new(),
                answers: Mutex::new(answers),
                after_read: Mutex::default(),
            })),
            send,
        )
    }

    pub(super) fn find(&self, _: Instant) -> Option<Process> {
        self.0.finds.fetch_add(1, SeqCst);
        self.0.running.load(SeqCst).then_some(Process)
    }

    pub(super) fn read(&self, _: &Process) -> State {
        self.0.reads.fetch_add(1, SeqCst);
        let state = observe(Some(self.0.status.load(SeqCst)));
        if let Some(after) = self.0.after_read.lock().unwrap().take() {
            after();
        }
        state
    }

    pub(super) fn ask(&self, _: Process) -> State {
        assert_eq!(thread::current().name(), Some("mail-automation-question"));
        self.0.asks.fetch_add(1, SeqCst);
        self.0.asked.notify_one();
        let answer = self.0.answers.lock().unwrap().recv().ok();
        if let Some(answer) = answer {
            self.0.status.store(answer, SeqCst);
        }
        observe(answer)
    }

    async fn wait_until_idle(&self) {
        timeout(HANG_GUARD, async {
            while self.0.question.check().is_err() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }
}

fn planes(caller: AcceptedBindFacts) -> Planes {
    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    planes.permission_requests = Some(Arc::default());
    planes.routes.insert(19, 2, caller);
    planes
}

async fn call(planes: &Planes, body: &[u8]) -> Vec<u8> {
    let (writer, mut outgoing) = mpsc::channel(2);
    timeout(
        HANG_GUARD,
        Box::pin(crate::handle_route_request(request(body), &writer, planes)),
    )
    .await
    .unwrap()
    .unwrap();
    let reply = outgoing.try_recv().expect("one terminal reply");
    assert!(outgoing.try_recv().is_err());
    reply.body.to_vec()
}

#[tokio::test]
async fn mail_automation_routes_return_the_observed_state_and_never_start_mail() {
    for (running, raw, expected, reads) in [
        (true, 0, GRANTED, 2),
        (true, -1743, DENIED, 2),
        (true, -600, UNKNOWN, 2),
        (false, -1744, UNKNOWN, 0),
    ] {
        let (fake, _answer) = Backend::new(raw, running);
        let planes = planes(desktop());
        FIXTURE
            .scope(fake.clone(), async {
                assert_eq!(call(&planes, REQUEST).await, expected);
                let status = if raw == 0 {
                    include_bytes!("../../../../tests/vectors/permission-mail-automation-v1/status-by-name-response.json").as_slice()
                } else {
                    expected
                };
                assert_eq!(call(&planes, STATUS).await, status);
            })
            .await;
        assert_eq!(fake.0.finds.load(SeqCst), 2);
        assert_eq!(fake.0.reads.load(SeqCst), reads);
        assert_eq!(fake.0.asks.load(SeqCst), 0);
    }
}

#[tokio::test]
async fn mail_automation_pending_question_neither_rechecks_nor_holds_shutdown() {
    let (fake, answer) = Backend::new(-1744, true);
    let planes = planes(desktop());
    FIXTURE
        .scope(fake.clone(), async {
            assert_eq!(call(&planes, STATUS).await, REQUESTED);
            assert_eq!(fake.0.asks.load(SeqCst), 0);
            assert_eq!(call(&planes, REQUEST).await, REQUESTED);
            timeout(HANG_GUARD, fake.0.asked.notified()).await.unwrap();
            assert!(matches!(fake.0.question.check(), Err(Busy::Asking)));
            assert_eq!(call(&planes, REQUEST).await, REQUESTED);
            assert_eq!(call(&planes, STATUS).await, REQUESTED);
            assert_eq!(fake.0.finds.load(SeqCst), 2);
            assert_eq!(fake.0.reads.load(SeqCst), 2);
            assert_eq!(fake.0.asks.load(SeqCst), 1);

            timeout(
                HANG_GUARD,
                crate::ShutdownTeardown::new(&planes, None, None, None).run_or_join(),
            )
            .await
            .unwrap();
            // Teardown returned with the OS question still open. In a real module,
            // exiting the process ends it. Here the fake can still deliver a yes.
            assert!(matches!(fake.0.question.check(), Err(Busy::Asking)));
            answer.send(0).unwrap();
            fake.wait_until_idle().await;
            assert_eq!(call(&planes, STATUS).await, GRANTED);
        })
        .await;
}

#[tokio::test]
async fn mail_automation_denial_and_a_disappearing_process_both_release_the_question() {
    for (answer_status, expected) in [(-1743, DENIED), (-600, UNKNOWN)] {
        let (fake, answer) = Backend::new(-1744, true);
        let planes = planes(desktop());
        FIXTURE
            .scope(fake.clone(), async {
                assert_eq!(call(&planes, REQUEST).await, REQUESTED);
                timeout(HANG_GUARD, fake.0.asked.notified()).await.unwrap();
                answer.send(answer_status).unwrap();
                fake.wait_until_idle().await;
                assert_eq!(call(&planes, STATUS).await, expected);
                assert_eq!(fake.0.asks.load(SeqCst), 1);
            })
            .await;
    }
}

#[tokio::test]
async fn mail_automation_refuses_unattested_automation_and_paired_callers() {
    use cerebellum_core::identity::PairedDevice;

    let (fake, _answer) = Backend::new(-1744, true);
    let callers = [
        AcceptedBindFacts {
            operator_app: None,
            ..desktop()
        },
        AcceptedBindFacts {
            flow_id: Some("fixture".into()),
            ..desktop()
        },
        AcceptedBindFacts {
            paired_device: Some(PairedDevice::ProductionPhone),
            ..desktop()
        },
    ];
    FIXTURE
        .scope(fake.clone(), async {
            for caller in callers {
                let planes = planes(caller);
                for body in [REQUEST, STATUS] {
                    assert_eq!(
                        call(&planes, body).await,
                        br#"{"outcome":"operator_authority_required"}"#
                    );
                }
            }
        })
        .await;
    assert_eq!(fake.0.finds.load(SeqCst), 0);
    assert_eq!(fake.0.asks.load(SeqCst), 0);
}

#[tokio::test]
async fn mail_automation_stop_or_drain_after_the_passive_check_does_not_ask() {
    use crate::TerminalCause;

    for drain in [false, true] {
        let (fake, _answer) = Backend::new(-1744, true);
        let planes = planes(desktop());
        let frame = request(REQUEST);
        let (writer, mut outgoing) = mpsc::channel(2);
        FIXTURE
            .scope(
                fake.clone(),
                TerminalArbiter::scope_for_test(frame.clone(), async {
                    let terminal = TerminalArbiter::current().unwrap();
                    let draining = planes.drain_signal.clone();
                    *fake.0.after_read.lock().unwrap() = Some(Box::new(move || {
                        if drain {
                            draining.send_replace(true);
                        } else {
                            assert!(terminal.stop(TerminalCause::Cancelled));
                        }
                    }));
                    Box::pin(crate::handle_route_request(frame, &writer, &planes))
                        .await
                        .unwrap();
                }),
            )
            .await;
        planes
            .permission_requests
            .as_ref()
            .unwrap()
            .stop_and_join()
            .await;
        if drain {
            assert_eq!(outgoing.try_recv().unwrap().body, UNKNOWN);
        }
        assert!(outgoing.try_recv().is_err());
        assert_eq!(fake.0.reads.load(SeqCst), 1);
        assert_eq!(fake.0.asks.load(SeqCst), 0);
        assert!(fake.0.question.check().is_ok());
    }
}
