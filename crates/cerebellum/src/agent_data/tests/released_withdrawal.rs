use super::{durable_planes, released_admission, FakeDoor, Scratch};
use crate::browser::Tracker;
use crate::browser_session::{
    CleanupStage, LaunchSlot, NavigationDriveError, NavigationWait, OwnedBrowserProcess,
    ProcessControlFailure, SessionCleanup, SessionCleanupOutcome,
};
use crate::journal::call_records::{CallState, Lookup};
use crate::permission_scope_dispatch::test_support::describe;
use crate::test_support::HANG_GUARD;
use crate::{Frame, FrameType, Planes, ProfileDisposition};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::sync::mpsc;

const CHANNEL: u16 = 7;
const EPOCH: u32 = 1;
const CARRIER: &str = "reserved:prefrontal";
const CALL_KEY: &str = "worker-navigation";
const ASK_ID: &str = "worker-website-card";

struct Browser {
    navigations: Arc<AtomicUsize>,
    exited: bool,
}

impl OwnedBrowserProcess for Browser {
    fn navigate(
        &mut self,
        _: &str,
        url: &str,
        _: NavigationWait,
        _: u64,
        tracker: &mut Tracker,
    ) -> Result<(), NavigationDriveError> {
        self.navigations.fetch_add(1, Ordering::SeqCst);
        tracker.url_final = Some(url.into());
        tracker.load_observed = true;
        Ok(())
    }

    fn generation_matches(&self) -> bool {
        !self.exited
    }

    fn request_graceful_termination(&mut self) -> Result<(), ProcessControlFailure> {
        self.exited = true;
        Ok(())
    }

    fn wait_for_exit(&mut self, _: Duration) -> Result<bool, ProcessControlFailure> {
        Ok(self.exited)
    }

    fn force_terminate(&mut self) -> Result<(), ProcessControlFailure> {
        self.request_graceful_termination()
    }

    fn wait_until_reaped(&mut self) -> Result<(), ProcessControlFailure> {
        Ok(())
    }
}

struct Cleanup;

impl SessionCleanup for Cleanup {
    fn after_reap(&mut self) -> Result<SessionCleanupOutcome, CleanupStage> {
        Ok(SessionCleanupOutcome::Complete)
    }
}

fn navigation(call_key: &str) -> Value {
    json!({"name":"browser_use","call_key":call_key,"arguments":{
        "action":"navigate","url":"https://example.com/destination","wait":"none",
        "severity":{"tier":3,"credential":false,"financial":false},
        "intent":"read the destination"
    }})
}

async fn invoke(planes: &Planes, corr: u64, body: Value) -> (FrameType, Value) {
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        CHANNEL,
        EPOCH,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    let (writer, mut replies) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, replies.recv())
        .await
        .expect("worker tool route did not reply")
        .unwrap();
    assert_eq!(reply.header.corr, corr);
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

#[tokio::test]
async fn released_parent_only_worker_gets_withdrawn_for_asked_call_but_cannot_retry() {
    let scratch = Scratch::new();
    let consent = crate::tests::ScriptedConsent::new();
    consent.script.advertise_answer_uptime();
    consent.raises(ASK_ID).unanswered(ASK_ID);
    let planes = durable_planes(&scratch, &Arc::new(FakeDoor::default()))
        .with_synthetic_browser_dispatch()
        .with_cingulate(
            Arc::new(Arc::clone(&consent.script)),
            Arc::new(consent.store()),
        );
    let worker = released_admission::worker();
    assert!(worker.codemode_head.is_none());
    let identity = worker.identity.clone();
    planes.routes.insert(CHANNEL, EPOCH, worker);
    let (_, descriptions) = describe(&planes, released_admission::worker_head());

    let navigations = Arc::new(AtomicUsize::new(0));
    assert!(matches!(
        planes
            .sessions
            .acquire_launch_slot(&identity.conversation_key),
        LaunchSlot::Acquired { .. }
    ));
    planes
        .sessions
        .establish_ready(
            &identity.conversation_key,
            ProfileDisposition::Disposable,
            planes.browser_config.as_ref().unwrap(),
            planes.lease_clock.as_ref(),
            Box::new(Browser {
                navigations: navigations.clone(),
                exited: false,
            }),
            Box::new(Cleanup),
        )
        .unwrap();
    planes.browser.open_context(identity).await.unwrap();

    let (kind, reply) = invoke(&planes, 1, navigation(CALL_KEY)).await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    assert_eq!(reply["ask_id"], ASK_ID);
    crate::call_record_supervisor::settled_in_order(&planes).await;
    assert!(matches!(
        planes.calls.lookup_exact(CARRIER, CALL_KEY),
        Lookup::Own(record) if record.state == CallState::Asked
    ));
    assert_eq!(consent.cards().len(), 1);
    // Classic worker calls can leave an Asked record, but retain no browser
    // continuation that could dispatch on a later approval.
    assert_eq!(planes.calls.browser_request_bytes(CARRIER, CALL_KEY), None);
    assert_eq!(navigations.load(Ordering::SeqCst), 0);

    tokio::time::timeout(
        HANG_GUARD,
        released_admission::release_fixture_agent(&planes),
    )
    .await
    .expect("release did not finish after the worker returned consent_pending");
    let opens = consent.script.opens();
    let methods = consent.methods();
    let describes = descriptions.lock().unwrap().len();
    assert_eq!(describes, 1);
    let (kind, reply) = invoke(
        &planes,
        2,
        json!({"name":"tool.withdraw","arguments":{"call_key":CALL_KEY,"carrier":CARRIER}}),
    )
    .await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    assert_eq!(reply, json!({"answer":"withdrawn"}));
    assert!(matches!(
        planes.calls.lookup_exact(CARRIER, CALL_KEY),
        Lookup::Own(record) if record.state == CallState::Asked
    ));
    assert_eq!(descriptions.lock().unwrap().len(), describes);
    assert_eq!(consent.script.opens(), opens);
    assert_eq!(consent.methods(), methods);

    let retry_key = "worker-navigation-retry";
    let (kind, reply) = invoke(&planes, 3, navigation(retry_key)).await;
    assert_eq!(kind, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "agent_moved", "{reply}");
    let descriptions = descriptions.lock().unwrap();
    assert_eq!(descriptions.len(), describes + 1);
    assert_eq!(descriptions[describes]["ref"], "sc_head_alf");
    assert_eq!(consent.script.opens(), opens);
    assert_eq!(consent.methods(), methods);
    assert!(matches!(
        planes.calls.lookup_exact(CARRIER, retry_key),
        Lookup::Unknown
    ));
    assert_eq!(navigations.load(Ordering::SeqCst), 0);
}
