//! This test needs its own process because it installs a process-wide tracing subscriber.
#![cfg(all(app_commands_test_support, app_commands_reviewed))]

#[path = "mail_privacy/address.rs"]
mod address;

use std::{
    io::{self, Write},
    path::Path,
    sync::{Arc, Mutex},
};

use cerebellum::{
    cingulate_client::{wire, Reply},
    control_flags, handle_frame_for_test,
    test_support::{
        mail_privacy::{self, Fixture, ACCOUNT, CHANNEL, MESSAGE, SCOPE},
        HANG_GUARD,
    },
};
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::sync::{mpsc, oneshot};

const SEND: &str = r#"{"from":"From@example.net","to":["test@example.com","other@example.com"],"subject":"private-message-marker","body":"private-body-marker\n日本語\n"}"#;
const REQUEST: &str = wire::CONSENT_REQUEST;
const BLOCKING_CONTROL: &str = "mail-blocking-trace-control";
const LATE_DEBUG_CONTROL: &str = "mail-late-debug-trace-control";

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn apple_mail_command_recordings_and_marker_scan() {
    let log = Log::default();
    let output = log.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || output.clone())
            .finish(),
    )
    .expect("the Mail privacy binary owns its global subscriber");
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            scan(log.clone()).await;
            address::scan(&log).await;
        });
}

async fn scan(log: Log) {
    let rules_dir = cortexkit_test_support::ScratchDir::new("apple-mail-markers");
    let rules_file = rules_dir.join("email-rules.json");
    let caller = std::thread::current().id();
    let f = Fixture::new(rules_file.clone(), move || {
        assert_ne!(std::thread::current().id(), caller);
        tracing::debug!("{BLOCKING_CONTROL}");
    })
    .await;

    let (waiting, approval) = scripted_file(&f);
    let (_writer, mut outgoing) = start(&f, command("send", SEND, "send-key")).await;
    tokio::time::timeout(HANG_GUARD, waiting)
        .await
        .unwrap()
        .unwrap();
    let card = f
        .service
        .calls()
        .into_iter()
        .find(|(method, _)| method == REQUEST)
        .unwrap()
        .1;
    f.assert_waiting_for_approval();
    assert_eq!(card["transient_preview"]["text"],
        "From: From@example.net\nTo: test@example.com, other@example.com\nSubject: private-message-marker\n\nprivate-body-marker\n日本語\n");
    for marker in MESSAGE {
        assert!(SEND.contains(marker));
        assert!(card["transient_preview"]["text"]
            .as_str()
            .unwrap()
            .contains(marker));
    }
    let rules = std::fs::read(rules_file).unwrap();
    let raw_rules = std::str::from_utf8(&rules).unwrap();
    assert!(raw_rules.contains(SCOPE));
    assert!(raw_rules.contains(ACCOUNT[0]));

    approval.send(requester_approve(&card)).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["result"]["status"], "sent");
    let held_send = replay(&f, command("send", SEND, "send-key"), &reply).await;

    let unknown_from = "caller-selected@example.test";
    let refused_request = command(
        "send",
        &SEND.replace("From@example.net", unknown_from),
        "refused-key",
    );
    let (_, refusal) = wire_call(&f, refused_request.as_str()).await;
    assert_eq!(
        refusal,
        json!({"outcome":"sender_not_configured","from":unknown_from})
    );
    let held_refusal = replay(&f, refused_request, &refusal).await;
    f.assert_only_one_send();

    let envelope =
        r#"{"name":"ability_use","call_key":"unused","call_\u006bey":"send-key","arguments":{}}"#;
    let refused_envelope = wire_call(&f, envelope).await;
    assert_envelope_error(&refused_envelope);
    assert_eq!(f.record_count(), 2);

    let draft_request = command("create_draft", SEND, "draft-key");
    let draft = wire_call(&f, draft_request.clone()).await.1;
    assert_eq!(draft["result"]["status"], "created");
    let held_draft = replay(&f, draft_request, &draft).await;
    assert_eq!(f.record_count(), 3);

    let audit = f.planes.activity_lines_for_test();
    let durable_calls = f.call_file.contents().unwrap();
    // First register this callsite on a thread outside the runtime, after the Mail flows.
    std::thread::spawn(|| tracing::debug!("{LATE_DEBUG_CONTROL}"))
        .join()
        .unwrap();
    let logs = log.0.lock().unwrap().clone();
    let trace = std::str::from_utf8(&logs).unwrap();
    for control in [BLOCKING_CONTROL, LATE_DEBUG_CONTROL] {
        assert!(trace.contains(control), "tracing missed {control}");
    }
    assert!(audit.contains("sender_not_configured") && audit.contains("sent"));
    assert!(audit.contains("created"));
    let calls = std::str::from_utf8(&durable_calls).unwrap();
    assert!(
        calls.contains("send-key") && calls.contains("refused-key") && calls.contains("draft-key")
    );
    let mut card_without_text = card.clone();
    assert!(card_without_text["transient_preview"]
        .as_object_mut()
        .unwrap()
        .remove("text")
        .is_some());
    for (surface, bytes) in [
        ("journal", audit.into_bytes()),
        ("durable call records", durable_calls),
        ("held send body", held_send),
        ("held refusal body", held_refusal),
        ("held draft body", held_draft),
        ("tracing output", logs),
        (
            "send card outside preview text",
            serde_json::to_vec(&card_without_text).unwrap(),
        ),
        ("send reply", serde_json::to_vec(&reply).unwrap()),
        ("draft reply", serde_json::to_vec(&draft).unwrap()),
        ("sender refusal", serde_json::to_vec(&refusal).unwrap()),
        (
            "envelope refusal",
            serde_json::to_vec(&refused_envelope.1).unwrap(),
        ),
    ] {
        mail_privacy::excludes(surface, &bytes, MESSAGE);
        mail_privacy::excludes(surface, &bytes, ACCOUNT);
        mail_privacy::excludes(
            surface,
            &bytes,
            &[SCOPE, "From@example.net", "From@EXAMPLE.net"],
        );
    }
    mail_privacy::excludes("whole send card", card.to_string().as_bytes(), &[SCOPE]);
    mail_privacy::excludes("whole send card", card.to_string().as_bytes(), ACCOUNT);
    mail_privacy::excludes("email rule rows", &rules, MESSAGE);

    let mut normalized = card;
    let id = normalized["requester_ref"].as_str().unwrap();
    assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    normalized["requester_ref"] = json!("00000000000000000000000000000001");
    let expiry = normalized["expires_in_ms"].as_u64().unwrap();
    assert!(expiry > 1_000 && expiry <= 600_000);
    normalized["expires_in_ms"] = json!(30_000);
    mail_privacy::recording(
        "send-card.json",
        &json!({"method":REQUEST,"params":normalized}),
    );
    mail_privacy::recording(
        "tool-envelope-refusal.json",
        &json!({
            "request_body":envelope,"reply_frame":"error","reply_body":refused_envelope.1
        }),
    );
}

async fn replay(f: &Fixture, body: String, expected: &Value) -> Vec<u8> {
    let (_writer, mut outgoing) = start(f, body).await;
    let frame = tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        &serde_json::from_slice::<Value>(&frame.body).unwrap(),
        expected
    );
    assert!(outgoing.try_recv().is_err());
    frame.body
}

fn command(action: &str, input: &str, key: &str) -> String {
    format!(
        r#"{{"name":"ability_use","arguments":{{"ability":"@cortexkit/ability-mail-drafts","action":"{action}","input":{input}}},"call_key":"{key}"}}"#
    )
}

fn preview_vector(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors/transient-preview-once-v1")
        .join(name);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn scripted_file(f: &Fixture) -> (oneshot::Receiver<()>, oneshot::Sender<Value>) {
    let vector = preview_vector("local-desktop.json");
    f.service.then(
        REQUEST,
        Reply::Result(vector["new_reader"]["file"]["reply"]["result"].clone()),
    );
    let (called, entered) = oneshot::channel();
    let (answer, reply) = oneshot::channel();
    f.service
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    (entered, answer)
}

fn requester_approve(card: &Value) -> Value {
    let mut record =
        preview_vector("phone.json")["new_reader"]["requester_get"]["reply"]["result"].clone();
    assert_eq!(record["state"], "answered");
    assert_eq!(record["answered_choice_id"], "send");
    // Replace the sample's choice ID and requester reference with the filed card's values.
    record["answered_choice_id"] = card["options"][0]["id"].clone();
    record["requester_ref"] = card["requester_ref"].clone();
    record
}

async fn start(
    f: &Fixture,
    body: impl Into<Vec<u8>>,
) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
    let (writer, outgoing) = mpsc::channel(8);
    let frame = Frame::build(
        FrameType::Request,
        control_flags(),
        CHANNEL,
        1,
        7,
        body.into(),
    )
    .unwrap();
    handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    (writer, outgoing)
}

async fn wire_call(f: &Fixture, body: impl Into<Vec<u8>>) -> (FrameType, Value) {
    let (_writer, mut outgoing) = start(f, body).await;
    let reply = receive(&mut outgoing).await;
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    reply
}

async fn receive(outgoing: &mut mpsc::Receiver<Frame>) -> (FrameType, Value) {
    let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

fn assert_envelope_error((ty, reply): &(FrameType, Value)) {
    assert_eq!(*ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "invalid_request");
    assert_eq!(reply["detail"]["field"], "request");
    assert_eq!(
        reply["message"],
        cortexkit_role_tool_provider::errors::invalid_request(
            "request",
            "tool request must have unique top-level members"
        )
        .message
    );
}
