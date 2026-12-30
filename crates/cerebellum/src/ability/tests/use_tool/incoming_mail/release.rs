use super::*;
use crate::{ability_grants::mail_limit::RecordedMail, test_support::HANG_GUARD};
use std::{num::NonZeroU64, time::Duration};
use tokio::{
    sync::{oneshot, Notify},
    time::Instant,
};

fn rig() -> (Arc<AbilityGrants>, IncomingMail) {
    let store = Arc::new(AbilityGrants::in_memory());
    IncomingMail::save_existing(&store);
    let call = IncomingMail::new(Arc::clone(&store));
    (store, call)
}

fn keyed(corr: u64, key: &str, action: &str) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        CHANNEL,
        1,
        corr,
        serde_json::to_vec(&json!({"name": ABILITY_USE, "call_key": key, "arguments": {
            "ability": MAIL_ADDRESS, "action": action, "input": {},
        }}))
        .unwrap(),
    )
    .unwrap()
}

pub(super) fn pause_after_answer(
    call: &IncomingMail,
) -> (oneshot::Receiver<RecordedMail>, oneshot::Sender<()>) {
    let (answer, answered) = oneshot::channel();
    let (resume, waiting) = oneshot::channel();
    let mut pause = Some((answer, waiting));
    *call
        .fixture
        .planes
        .egress_deadlines
        .mail_before_queue
        .lock()
        .unwrap() = Some(Box::new(move |mail| {
        let (answer, waiting) = pause.take().unwrap();
        Box::pin(async move {
            answer.send(mail).unwrap();
            tokio::time::timeout(HANG_GUARD, waiting)
                .await
                .unwrap()
                .unwrap();
        })
    }));
    (answered, resume)
}

fn arbiter(
    call: &IncomingMail,
    request: Frame,
    writer: mpsc::Sender<Frame>,
    deadline: Instant,
) -> tokio::task::JoinHandle<()> {
    let planes = call.fixture.planes.clone();
    let terminal = Arc::new(crate::TerminalArbiter::new(request.clone()));
    let guard = Arc::new(planes.health.enter_request());
    let cancel = planes
        .cancellations
        .register((CHANNEL, 1, request.header.corr));
    let (proxy, outgoing) = mpsc::channel(8);
    let route_planes = planes.clone();
    tokio::spawn(crate::run_arbitrated_route(
        async move { crate::handle_keyed_tool_request(request, &proxy, &route_planes).await },
        outgoing,
        writer,
        planes,
        cancel,
        guard,
        terminal,
        deadline,
        deadline + Duration::from_secs(2),
    ))
}

async fn wire(out: &mut mpsc::Receiver<Frame>) -> (FrameType, Value) {
    let frame = tokio::time::timeout(HANG_GUARD, out.recv())
        .await
        .unwrap()
        .unwrap();
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

#[tokio::test]
async fn mail_release_after_the_proxy_withholds_on_a_limit_that_wins_after_the_answer() {
    // Both routes already have an answer and a reading when paused: one uses
    // the real arbiter and one uses the non-arbitrated call-record proxy.
    for arbitrated in [false, true] {
        let (store, call) = rig();
        let (answered, resume) = pause_after_answer(&call);
        let (writer, mut out) = mpsc::channel(1);
        let req = keyed(1, "queue-race", "messages.list");
        let work = if arbitrated {
            arbiter(&call, req, writer, Instant::now() + HANG_GUARD)
        } else {
            let planes = call.fixture.planes.clone();
            tokio::spawn(async move {
                crate::handle_frame_for_test(req, &writer, &planes)
                    .await
                    .unwrap();
            })
        };
        let recorded = tokio::time::timeout(HANG_GUARD, answered)
            .await
            .unwrap()
            .unwrap();
        assert!(
            out.try_recv().is_err(),
            "the proxy did not release its frame"
        );
        assert_eq!(recorded.flights_for_test(), 1);
        store.observe_mail_limit(AGENT, NonZeroU64::MIN).unwrap();
        resume.send(()).unwrap();
        let (ty, reply) = wire(&mut out).await;
        assert_eq!(ty, FrameType::Response);
        assert_eq!(
            reply,
            json!({"outcome": crate::ability_grants::GuardRefusal::MailLimited.code()})
        );
        tokio::time::timeout(HANG_GUARD, work)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(recorded.flights_for_test(), 0);
        let questions = call.source.questions();
        let (_, replay) = call
            .fixture
            .call(
                CHANNEL,
                MAIL_ADDRESS,
                "messages.list",
                json!({}),
                Some("queue-race"),
            )
            .await;
        assert_eq!(replay, reply);
        assert_eq!(call.source.questions(), questions);
        let rows = activity_endings(
            &call.fixture.planes.activity_lines_for_test(),
            &["messages.list"],
        );
        assert_eq!(rows.len(), 1, "replay added no activity row: {rows:?}");
        assert_eq!(
            rows[0]["how"],
            crate::ability_grants::GuardRefusal::MailLimited.code()
        );
        assert!(rows[0]["with"].get("items").is_none(), "{rows:?}");
    }
}

#[tokio::test]
async fn mail_release_cutoff_sends_safe_while_the_grant_lock_is_still_held() {
    let (store, call) = rig();
    assert!(
        call.list().await.get("result").is_some(),
        "the fixture can read before the race"
    );
    let (answered, resume) = pause_after_answer(&call);
    let busy = Arc::new(Notify::new());
    *call
        .fixture
        .planes
        .egress_deadlines
        .stored_test_barrier
        .lock()
        .unwrap() = Some(Arc::new({
        let busy = busy.clone();
        move |returning_place| {
            if returning_place {
                busy.notify_one();
            }
            Box::pin(async {})
        }
    }));
    let (writer, mut out) = mpsc::channel(1);
    let work = arbiter(
        &call,
        keyed(1, "busy-store", "messages.list"),
        writer.clone(),
        Instant::now() + Duration::from_secs(2),
    );
    let recorded = tokio::time::timeout(HANG_GUARD, answered)
        .await
        .unwrap()
        .unwrap();
    let (locked, holding) = oneshot::channel();
    let (unlock, release) = std::sync::mpsc::channel();
    let locker = std::thread::spawn(move || {
        let _lock = store.hold_process_for_test();
        locked.send(()).unwrap();
        release.recv_timeout(HANG_GUARD).unwrap();
    });
    tokio::time::timeout(HANG_GUARD, holding)
        .await
        .unwrap()
        .unwrap();
    resume.send(()).unwrap();
    // The test can reserve the only place while the grant lock is still busy.
    // Releasing this place lets the eventual safe reply use it at the cutoff.
    tokio::time::timeout(Duration::from_secs(1), busy.notified())
        .await
        .unwrap();
    let place = writer
        .try_reserve()
        .expect("a busy grant lock must not hold the queue place");
    drop(place);
    let (ty, reply) = wire(&mut out).await;
    let unknown = crate::ability_grants::GuardRefusal::MailLimitUnknown { retryable: true };
    assert_eq!(ty, FrameType::Response);
    assert_eq!(reply, json!({"outcome": unknown.code(), "retryable": true}));
    assert_eq!(recorded.flights_for_test(), 0);
    unlock.send(()).unwrap();
    locker.join().unwrap();
    tokio::time::timeout(HANG_GUARD, work)
        .await
        .unwrap()
        .unwrap();
    let questions = call.source.questions();
    let (_, replay) = call
        .fixture
        .call(
            CHANNEL,
            MAIL_ADDRESS,
            "messages.list",
            json!({}),
            Some("busy-store"),
        )
        .await;
    assert_eq!(
        replay, reply,
        "successful one-address reading was not kept, but the refusal is"
    );
    assert_eq!(call.source.questions(), questions);
    assert!(
        call.list().await.get("result").is_some(),
        "new work succeeds after lock release"
    );
}
