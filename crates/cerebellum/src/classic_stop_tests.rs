use crate::cingulate_client::{wire, Reply, ScriptedCingulate};
use crate::test_support::HANG_GUARD;
use crate::*;

pub(crate) const CALL_KEY: &str = "classic-stop";

pub(crate) async fn withdraw(planes: &Planes, call: &Frame, person_stopped: bool) -> Value {
    let mut args = json!({"call_key":CALL_KEY});
    if person_stopped {
        args["reason"] = json!("person_stopped");
    }
    let frame = Frame::build_with_version(
        call.header.ver,
        FrameType::Request,
        control_flags(),
        call.header.channel,
        call.header.epoch,
        call.header.corr + 1,
        serde_json::to_vec(&json!({"name":"tool.withdraw","arguments":args})).unwrap(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    handle_frame_for_test(frame, &writer, planes).await.unwrap();
    let reply = next_reply(&mut outgoing).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    serde_json::from_slice(&reply.body).unwrap()
}

pub(crate) async fn next_reply(outgoing: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .expect("request answered")
        .unwrap()
}

pub(crate) async fn stopped(planes: &Planes, call: &Frame) {
    let address = (call.header.channel, call.header.epoch, call.header.corr);
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let ended = planes.cancellations.1.notified();
            tokio::pin!(ended);
            ended.as_mut().enable();
            if planes.cancellations.get(address).is_none() {
                break;
            }
            ended.await;
        }
    })
    .await
    .expect("request unwound");
}

pub(crate) fn detach_reply(card: &str) -> Reply {
    Reply::Result(json!({"elicitation_id":card,"state":"pending","detached":true}))
}

pub(crate) async fn check_both_stop_frames(
    planes: &Planes,
    script: &Arc<ScriptedCingulate>,
    call: Frame,
    card: &str,
    cancel_first: bool,
) {
    let (channel, epoch, corr) = (call.header.channel, call.header.epoch, call.header.corr);
    let facts = planes.routes.get(channel, epoch).unwrap();
    assert_eq!(facts.call_mode, subc_protocol::call_mode::CallMode::Classic);
    assert!(facts.codemode_head.is_none());

    let (called, waiting) = tokio::sync::oneshot::channel();
    let (_keep_waiting, reply) = tokio::sync::oneshot::channel();
    script.then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let (writer, mut outgoing) = mpsc::channel(8);
    handle_frame_for_test(call.clone(), &writer, planes)
        .await
        .unwrap();
    tokio::time::timeout(HANG_GUARD, waiting)
        .await
        .expect("call awaited its card")
        .unwrap();
    let cancel = planes.cancellations.get((channel, epoch, corr)).unwrap();

    if cancel_first {
        script.then(wire::CONSENT_DETACH, detach_reply(card));
        handle_frame_for_test(turn_stop_vectors::cancel(&call), &writer, planes)
            .await
            .unwrap();
        assert_eq!(next_reply(&mut outgoing).await.header.corr, corr);
        stopped(planes, &call).await;
        assert!(planes.consent.raised(card).is_some());
    }
    script.then(
        wire::CONSENT_WITHDRAW,
        Reply::Result(json!({"elicitation_id":card,"state":"withdrawn"})),
    );
    let answer = withdraw(planes, &call, true).await;
    if cancel_first {
        assert!(
            answer["answer"]
                .as_str()
                .is_some_and(|answer| answer != "unknown_call"),
            "{answer}"
        );
    } else {
        assert_eq!(
            answer,
            json!({"answer":"already_started","outcome":"unknown"})
        );
        assert!(
            cancel.is_cancelled(),
            "Stop must cancel the live Classic call before a Cancel frame arrives"
        );
    }
    if !cancel_first {
        assert_eq!(next_reply(&mut outgoing).await.header.corr, corr);
        stopped(planes, &call).await;
        handle_frame_for_test(turn_stop_vectors::cancel(&call), &writer, planes)
            .await
            .unwrap();
    }
    assert!(planes.consent.raised(card).is_none());
    let methods = script.methods();
    assert_eq!(
        methods
            .iter()
            .filter(|m| *m == wire::CONSENT_DETACH)
            .count(),
        usize::from(cancel_first)
    );
    assert_eq!(
        methods
            .iter()
            .filter(|m| *m == wire::CONSENT_WITHDRAW)
            .count(),
        1
    );
}

pub(crate) async fn check_late_answer_ignored(
    planes: &Planes,
    script: &Arc<ScriptedCingulate>,
    route: (u16, u32),
    yes: Value,
) {
    let id = yes["elicitation_id"].as_str().unwrap().to_owned();
    script
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[yes],"cursor":1})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})));
    call_context::ROUTE_GUARD
        .scope(Arc::new(planes.health.enter_request()), async {
            let facts = planes.routes.get(route.0, route.1).unwrap();
            let live = consent_drain::live_call_on(&facts, planes, route).unwrap();
            let mut session = planes.consent.session(&live).await.unwrap();
            let report = session
                .drain_answers(&mut |_, _, _| panic!("a stopped card cannot grant"))
                .await
                .unwrap();
            assert_eq!(report.ignored, [id]);
        })
        .await;
}
