use super::*;
use crate::{
    journal::call_records::{CallRecords, InMemoryCallRecordStorage},
    test_support::mail_vectors::{self, ACCOUNT, MESSAGE, SCOPE},
};
use std::{
    cell::RefCell,
    io::{self, Write},
};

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

thread_local! {
    static THREAD_TRACE: RefCell<Option<tracing::dispatcher::DefaultGuard>> = const { RefCell::new(None) };
}

#[test]
fn apple_mail_command_recordings_and_marker_scan() {
    let log = Log::default();
    let output = log.clone();
    let trace = tracing::Dispatch::new(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(move || output.clone())
            .finish(),
    );
    let _trace = tracing::dispatcher::set_default(&trace);
    // A parallel test may have cached this callsite's interest before this
    // scoped dispatcher existed. Rebuild after installing it on every thread.
    tracing::callsite::rebuild_interest_cache();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .on_thread_start(move || {
            THREAD_TRACE
                .with(|slot| *slot.borrow_mut() = Some(tracing::dispatcher::set_default(&trace)));
            tracing::callsite::rebuild_interest_cache();
        })
        .on_thread_stop(|| THREAD_TRACE.with(|slot| drop(slot.borrow_mut().take())))
        .build()
        .unwrap();
    runtime.block_on(scan(log));
}

async fn scan(log: Log) {
    let fake = Fake::default();
    let mut f = rig_for(&fake, true);
    with_adapter(
        &mut f,
        fake.driver_with(|_| tracing::info!("mail-worker-trace-control")),
    );
    let call_file = InMemoryCallRecordStorage::new();
    f.planes.calls = Arc::new(CallRecords::open(
        Box::new(call_file.clone()),
        crate::wall_clock_ms(),
    ));
    let rules_dir = cortexkit_test_support::ScratchDir::new("apple-mail-markers");
    let rules_file = rules_dir.join("email-rules.json");
    Arc::get_mut(&mut f.planes.management).unwrap().email_rules =
        crate::email_rules::Store::isolated_disk(rules_file.clone());
    f.planes
        .management
        .email_rules
        .add(
            Add {
                agent_id: AGENT,
                computer: &ComputerId::from_connected_devices_self(MACHINE.into()).unwrap(),
                accounts: &[ReviewedAccount {
                    mail_account_id: ACCOUNT[0].into(),
                    addresses: vec!["From@EXAMPLE.net".into()],
                }],
                recipients: &RecipientScope::parse("exact", Some(SCOPE)).unwrap(),
                effect: Effect::Allow,
                replaces: None,
            },
            || true,
        )
        .await
        .unwrap();

    let (waiting, approval) = scripted_file(&f);
    let (_writer, mut outgoing) = start(&f, SEND).await;
    entered(waiting).await;
    let card = filed(&f);
    assert_eq!(fake.steps(), [Accounts]);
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

    approval
        .send(requester_approve(&card, "phone.json"))
        .unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["result"]["status"], "sent");
    let held_send = replay(&f, command("send", SEND, "", Some("send-key")), &reply).await;

    let unknown_from = "caller-selected@example.test";
    let refused_request = command(
        "send",
        &SEND.replace("From@example.net", unknown_from),
        "",
        Some("refused-key"),
    );
    let (_, refusal) = wire_call(&f, refused_request.as_str()).await;
    assert_eq!(
        refusal,
        json!({"outcome":"sender_not_configured","from":unknown_from})
    );
    let held_refusal = replay(&f, refused_request, &refusal).await;
    writes(&fake, 1, 0);

    let envelope =
        r#"{"name":"ability_use","call_key":"unused","call_\u006bey":"send-key","arguments":{}}"#;
    let refused_envelope = wire_call(&f, envelope).await;
    assert_envelope_error(
        refused_envelope.clone(),
        "escaped duplicate call key with held reply",
    );
    assert_eq!(f.planes.calls.record_count(), 2);

    let draft_request = command("create_draft", SEND, "", Some("draft-key"));
    let draft = wire_call(&f, draft_request.clone()).await.1;
    assert_eq!(draft["result"]["status"], "created");
    let held_draft = replay(&f, draft_request, &draft).await;
    assert_eq!(f.planes.calls.record_count(), 3);

    let logs = log.0.lock().unwrap().clone();
    let audit = f.planes.browser.journal_export_for_test().await;
    let durable_calls = call_file.contents().unwrap();
    assert!(std::str::from_utf8(&logs)
        .unwrap()
        .contains("mail-worker-trace-control"));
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
        mail_vectors::excludes(surface, &bytes, MESSAGE);
        mail_vectors::excludes(surface, &bytes, ACCOUNT);
        mail_vectors::excludes(
            surface,
            &bytes,
            &[SCOPE, "From@example.net", "From@EXAMPLE.net"],
        );
    }
    mail_vectors::excludes("whole send card", card.to_string().as_bytes(), &[SCOPE]);
    mail_vectors::excludes("whole send card", card.to_string().as_bytes(), ACCOUNT);
    mail_vectors::excludes("email rule rows", &rules, MESSAGE);

    let mut normalized = card;
    let id = normalized["requester_ref"].as_str().unwrap();
    assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    normalized["requester_ref"] = json!("00000000000000000000000000000001");
    let expiry = normalized["expires_in_ms"].as_u64().unwrap();
    assert!(expiry > 1_000 && expiry <= 600_000);
    normalized["expires_in_ms"] = json!(30_000);
    mail_vectors::recording(
        "send-card.json",
        &json!({"method":REQUEST,"params":normalized}),
    );
    mail_vectors::recording(
        "tool-envelope-refusal.json",
        &json!({
            "request_body":envelope,"reply_frame":"error","reply_body":refused_envelope.1
        }),
    );
}

async fn replay(f: &Fixture, body: String, expected: &Value) -> Vec<u8> {
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(raw(CHANNEL, 7, body), &writer, &f.planes)
        .await
        .unwrap();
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
