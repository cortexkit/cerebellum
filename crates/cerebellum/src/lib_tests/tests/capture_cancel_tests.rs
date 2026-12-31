//! A capture_login cancelled before its window is handed over ends without
//! presenting a handed-over window, storing a login, or leaving its
//! throwaway profile, whichever step the Cancel interrupts. Only fakes are
//! used: the fake launcher and vault, never a real credential or profile.

use super::HANG_GUARD;
use super::*;
use cerebellum_browser::for_tests::capture_fixture::{fixture, BlockingGate, Fixture};
use journal::call_records::{
    CallRecordError, CallRecordStorage, CallRecords, InMemoryCallRecordStorage,
};
use std::sync::atomic::Ordering;

fn cancel_frame(corr: u64) -> Frame {
    Frame::build_with_version(
        subc_protocol::PROTOCOL_VERSION,
        FrameType::Cancel,
        Flags::new(false, Priority::Interactive, false),
        4,
        1,
        corr,
        Vec::new(),
    )
    .unwrap()
}

/// Wait for the capture's cancellation to appear in the activity stream.
pub(super) async fn wait_for_cancelled_capture(planes: &Planes) {
    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let log = planes.activity_lines_for_test();
            if log.contains("\"how\":\"cancelled\"") {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "no end of the capture in:\n{}",
            planes.activity_lines_for_test()
        )
    })
}

async fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    tokio::time::timeout(HANG_GUARD, async {
        while !ready() {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

fn assert_nothing_stored_and_profile_gone(fixture: &Fixture) {
    assert_eq!(
        fixture.vault.calls(),
        0,
        "a cancelled capture stored a login"
    );
    let placement = fixture.launcher.placements.lock().unwrap()[0].clone();
    assert!(
        !fixture.fs.exists(placement.profile_directory()),
        "the cancelled capture left its throwaway profile"
    );
    let events = fixture.events.snapshot();
    assert!(
        events.contains(&"profile_deleted".to_string()),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|event| event.starts_with("cookie_header:")),
        "a cancelled capture read the login: {events:?}"
    );
}

/// The first reply only says that the window is open. Check the words the
/// Fonso actually gets after the window disappears, not the driver's reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_window_does_not_claim_a_capture_or_instruct_an_automatic_retry() {
    let fixture = fixture();
    fixture
        .launcher
        .script
        .lock()
        .unwrap()
        .closes_window_at_poll = Some(1);
    let consent = ScriptedConsent::new();
    consent
        .raises("el_closed")
        .answered_in_call("el_closed", "allow");
    let planes = consent.planes(&fixture);
    let (tx, mut rx) = mpsc::channel(8);
    let first = capture_initial_reply(&planes, &tx, &mut rx, 384, ollama_capture_params()).await;
    assert_eq!(first["outcome"], "capture_pending", "{first}");
    let entry = capture_late(&planes, 384).await;
    let result = &entry["result"];
    assert_eq!(result["outcome"], "session_invalid", "{result}");
    assert_nothing_stored_and_profile_gone(&fixture);
    let bytes = crate::tool_result::encode(result.clone()).unwrap();
    let wire: Value = serde_json::from_slice(&bytes).unwrap();
    let text = wire["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("nothing was saved"), "{text}");
    assert!(text.contains("window may have closed"), "{text}");
    assert!(!text.contains("Call capture_login again"), "{text}");
}

/// The browser launch runs on the blocking pool. A Cancel that chooses the
/// reply while it runs must stop the capture once the launch returns: the
/// window is never shown, nothing is handed over or stored, and the profile
/// is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_the_browser_launch_ends_the_capture_before_presenting() {
    let fixture = fixture();
    let gate = Arc::new(BlockingGate::default());
    *fixture.launcher.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let cingulate = ScriptedConsent::new();
    cingulate
        .raises("el_cap_launch")
        .answered_in_call("el_cap_launch", "allow");
    let planes = cingulate.planes(&fixture);
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame_for_test(
        capture_request_frame(361, ollama_capture_params()),
        &tx,
        &planes,
    )
    .await
    .unwrap();
    wait_until("the launch to start", || gate.entered()).await;

    handle_frame_for_test(cancel_frame(361), &tx, &planes)
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&next_frame(&mut rx).await.body).unwrap();
    assert_eq!(reply, json!({"context":null,"outcome":"cancelled"}));

    gate.open();
    wait_for_cancelled_capture(&planes).await;
    let events = fixture.events.snapshot();
    assert!(
        !events
            .iter()
            .any(|event| event == "present" || event.starts_with("navigate:")),
        "the window was shown after the Cancel: {events:?}"
    );
    assert!(events.contains(&"browser_closed".to_string()), "{events:?}");
    assert_nothing_stored_and_profile_gone(&fixture);
    assert!(!cerebellum_browser::for_tests::capture_is_detached(
        &planes.capture
    ));
    assert_eq!(fixture.launcher.launches.load(Ordering::SeqCst), 1);
}

/// The person agreed, and then deleted the Fonso while its browser started.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_of_a_deleted_fonso_ends_without_storing_a_login() {
    let fixture = fixture();
    let gate = Arc::new(BlockingGate::default());
    *fixture.launcher.launch_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let cingulate = ScriptedConsent::new();
    cingulate
        .raises("el_cap_deleted")
        .answered_in_call("el_cap_deleted", "allow");
    let planes = cingulate.planes(&fixture);
    let (tx, _rx) = mpsc::channel(8);
    handle_frame_for_test(
        capture_request_frame(363, ollama_capture_params()),
        &tx,
        &planes,
    )
    .await
    .unwrap();
    wait_until("the launch to start", || gate.entered()).await;

    let agent = planes.routes.get(4, 1).unwrap().identity.agent_project_id;
    crate::deleted_fonso::remove_for_test(&planes, &agent).await;
    gate.open();

    wait_for_cancelled_capture(&planes).await;
    assert_nothing_stored_and_profile_gone(&fixture);
}

/// Call records that hold the first write saving a capture's hold until the
/// test releases it.
struct HoldCaptureSave {
    memory: InMemoryCallRecordStorage,
    held: std::sync::atomic::AtomicBool,
    gate: Arc<BlockingGate>,
}

impl HoldCaptureSave {
    fn before_write(&self, bytes: &[u8]) {
        if cerebellum_browser::for_tests::capture_fixture::contains_bytes(bytes, "\"capture\":true")
            && !self.held.swap(true, Ordering::SeqCst)
        {
            self.gate.pass();
        }
    }
}

impl CallRecordStorage for HoldCaptureSave {
    fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError> {
        self.memory.load()
    }
    fn append(&self, bytes: &[u8]) -> Result<(), CallRecordError> {
        self.before_write(bytes);
        self.memory.append(bytes)
    }
    fn replace(&self, bytes: &[u8]) -> Result<(), CallRecordError> {
        self.before_write(bytes);
        self.memory.replace(bytes)
    }
}

/// A Cancel that chooses the reply while the capture's hold is being saved
/// wins over the handover: the saved hold is settled as interrupted, and the
/// window that was already shown is closed with nothing stored.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_while_the_hold_is_saved_settles_it_interrupted_and_stores_nothing() {
    let fixture = fixture();
    let cingulate = ScriptedConsent::new();
    cingulate
        .raises("el_cap_hold")
        .answered_in_call("el_cap_hold", "allow");
    let mut planes = cingulate.planes(&fixture);
    let gate = Arc::new(BlockingGate::default());
    planes.calls = Arc::new(CallRecords::open(
        Box::new(HoldCaptureSave {
            memory: InMemoryCallRecordStorage::new(),
            held: std::sync::atomic::AtomicBool::new(false),
            gate: Arc::clone(&gate),
        }),
        wall_clock_ms(),
    ));
    let (tx, mut rx) = mpsc::channel(8);
    handle_frame_for_test(
        capture_request_frame(362, ollama_capture_params()),
        &tx,
        &planes,
    )
    .await
    .unwrap();
    wait_until("the hold to be saving", || gate.entered()).await;

    // The wire Cancel's own step: its handle chooses the reply. The frame's
    // other steps wait on the call records this test is holding.
    planes
        .cancellations
        .get((4, 1, 362))
        .expect("the capture is in flight")
        .cancel();
    gate.open();
    let reply: Value = serde_json::from_slice(&next_frame(&mut rx).await.body).unwrap();
    assert_eq!(reply, json!({"context":null,"outcome":"cancelled"}));

    wait_for_cancelled_capture(&planes).await;
    let late = capture_stored_late(&planes, 362).await;
    assert_eq!(late["result"]["outcome"], "handoff_interrupted", "{late}");
    let events = fixture.events.snapshot();
    assert!(events.contains(&"present".to_string()), "{events:?}");
    assert!(events.contains(&"browser_closed".to_string()), "{events:?}");
    assert!(
        !events.iter().any(|event| event.starts_with("verify:")),
        "the cancelled capture kept observing sign-in: {events:?}"
    );
    assert_nothing_stored_and_profile_gone(&fixture);
    assert!(!cerebellum_browser::for_tests::capture_is_detached(
        &planes.capture
    ));
}
