use super::*;

const ONCE: &str = "transient-preview-once-v1";
const PREVIEW: &str = "transient-preview-v1";
pub(super) const OPTION_PRESENCE: &str = "option-presence-v1";

fn vectors(set: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors")
        .join(set)
}

pub(super) fn vector(set: &str, name: &str) -> Value {
    serde_json::from_slice(&std::fs::read(vectors(set).join(name)).unwrap()).unwrap()
}

#[test]
fn published_preview_vectors_are_unchanged() {
    use sha2::{Digest, Sha256};
    for (set, expected) in [
        (
            PREVIEW,
            "fb26be03292820dd1f8b4aa1cc54e8c59d1742d9cc8d8e58893f9c132ec9ec69",
        ),
        (
            ONCE,
            "beca936614abbe66010c44e329e5c92a4a97173af29c52bea46b71e04ef1a55b",
        ),
        (
            OPTION_PRESENCE,
            "34ccdcaaddd8cb0f2d6d2ea4b21db4f09a8915792740e6435bd2e64c3835824c",
        ),
    ] {
        let directory = vectors(set);
        let sums = std::fs::read(directory.join("SHA256SUMS")).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(&sums)), expected);
        let mut files = vec!["SHA256SUMS".to_owned()];
        for line in std::str::from_utf8(&sums).unwrap().lines() {
            let (digest, file) = line.split_once("  ").unwrap();
            let bytes = std::fs::read(directory.join(file)).unwrap();
            assert_eq!(
                format!("{:x}", Sha256::digest(bytes)),
                digest,
                "{set}/{file}"
            );
            files.push(file.into());
        }
        files.sort();
        let mut present: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        present.sort();
        assert_eq!(files, present);
    }
}

pub(super) fn filed(f: &Fixture) -> Value {
    f.service
        .calls()
        .into_iter()
        .find(|(method, _)| method == REQUEST)
        .unwrap()
        .1
}

pub(super) fn requester_approve(card: &Value, surface: &str) -> Value {
    let vectors = vector(ONCE, surface);
    let mut record = vectors["new_reader"]["requester_get"]["reply"]["result"].clone();
    assert_eq!(record["state"], "answered");
    assert_eq!(record["answered_choice_id"], "send");
    // The sample uses the requester's `send` option and no requester_ref.
    // Rebind its service record to the option and review id we actually filed.
    record["answered_choice_id"] = card["options"][0]["id"].clone();
    record["requester_ref"] = card["requester_ref"].clone();
    record
}

pub(super) fn scripted_file(f: &Fixture) -> (oneshot::Receiver<()>, oneshot::Sender<Value>) {
    let v = vector(ONCE, "local-desktop.json");
    f.service.then(
        REQUEST,
        Reply::Result(v["new_reader"]["file"]["reply"]["result"].clone()),
    );
    controlled(f, AWAIT)
}

pub(super) async fn start(f: &Fixture, body: &str) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
    let (writer, outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(
        raw(CHANNEL, 7, command("send", body, "", Some("send-key"))),
        &writer,
        &f.planes,
    )
    .await
    .unwrap();
    (writer, outgoing)
}

pub(in super::super) async fn cancel(f: &Fixture, writer: &mpsc::Sender<Frame>) {
    let frame = Frame::build(
        FrameType::Cancel,
        crate::control_flags(),
        CHANNEL,
        1,
        7,
        Vec::new(),
    )
    .unwrap();
    crate::handle_frame_for_test(frame, writer, &f.planes)
        .await
        .unwrap();
}

fn full_size() -> (String, Vec<String>, String, String) {
    let to: Vec<String> = (0..50)
        .map(|id| format!("recipient-{id}@example.com"))
        .collect();
    let subject = "🧪".repeat(200);
    let content = "内容\n".repeat(9_362) + "ab"; // 65,536 bytes
    assert_eq!(content.len(), 65_536);
    let input =
        json!({"from":"From@example.net", "to":to, "subject":subject, "body":content}).to_string();
    (input, to, subject, content)
}

#[tokio::test(start_paused = true)]
async fn full_size_once_card_waits_over_adapter_budget_then_sends_exact_preview_once() {
    let fake = Fake::default();
    let f = rig_for(&fake, true);
    let (waiting, approval) = scripted_file(&f);
    let (input, to, subject, content) = full_size();
    let (_writer, mut outgoing) = start(&f, &input).await;
    entered(waiting).await;
    assert_eq!(fake.steps(), [Accounts]);
    assert_eq!(snapshot(&f, "send-key").state, CallState::Started);
    assert_eq!(send(&f, &input).await["code"], "call_in_flight");
    let card = filed(&f);
    assert_eq!(
        card["transient_preview"],
        json!({
            "label":"Email", "complete":true,
            "text":format!("From: From@example.net\nTo: {}\nSubject: {subject}\n\n{content}", to.join(", ")),
        })
    );
    assert_eq!(
        card["options"],
        json!([
            {"id":"approve", "label":"Send", "effect":"grant", "once":true},
            {"id":"deny", "label":"Don't send", "effect":"decline"},
        ])
    );
    assert_eq!(card["kind"], "consent");
    assert_eq!(card["default"], "deny");
    assert_eq!(card["on_expiry"], "deny");
    assert_eq!(card["late_execution"], "notify_only");
    assert!(card.get("dedup_key").is_none());
    assert!(card.get("require_presence").is_none());
    let id = card["requester_ref"].as_str().unwrap();
    assert!(id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(card["expires_in_ms"].as_u64().unwrap() > 21_000);
    let non_preview = card
        .as_object()
        .unwrap()
        .iter()
        .filter(|(k, _)| *k != "transient_preview")
        .collect::<std::collections::BTreeMap<_, _>>();
    let other_card_fields = serde_json::to_string(&non_preview).unwrap();
    for marker in [
        "From@example.net",
        "recipient-49",
        "private-account-id",
        &subject,
    ] {
        assert!(!other_card_fields.contains(marker));
    }
    assert_eq!(f.service.scopes().len(), 1);
    // Use a near-expiry answer, after at least twenty seconds of human wait.
    tokio::time::advance(Duration::from_millis(
        card["expires_in_ms"].as_u64().unwrap() - 250,
    ))
    .await;
    let mut record = requester_approve(&card, "phone.json");
    // Mail still accepts a send-once answer without presence or a preview digest.
    let fields = record.as_object_mut().unwrap();
    fields.remove("presence");
    fields.remove("preview_digest");
    approval.send(record).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["result"]["status"], "sent", "{reply}");
    assert_eq!(send(&f, &input).await, reply);
    assert_eq!(fake.steps().iter().filter(|&&s| s == AddTo).count(), 50);
    writes(&fake, 1);
    evidence(&fake, true, true);
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );
    assert_eq!(f.service.methods(), [REQUEST, AWAIT]);
    assert_audit(&f, "sent", Some(id)).await;
}

#[tokio::test]
async fn old_route_or_insufficient_budget_cannot_file_a_card() {
    let fake = Fake::default();
    let f = rig_for(&fake, false);
    let reply = send(&f, SEND).await;
    assert_eq!(reply["outcome"], "consent_unavailable");
    assert_eq!(reply["retryable"], true);
    assert_eq!(fake.steps(), [Accounts]);
    assert!(f.service.methods().is_empty());
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );

    for input in [SEND.to_owned(), full_size().0] {
        let fake = fake_at(Accounts, Change::SpendBudget);
        let f = rig_for(&fake, true);
        let reply = send(&f, &input).await;
        assert_eq!(reply["outcome"], "expired", "{reply}");
        assert_eq!(fake.steps(), [Accounts]);
        assert!(f.service.methods().is_empty());
        assert_eq!(
            f.planes
                .management
                .abilities
                .email_rules
                .open_review_count()
                .await,
            0
        );
    }
}

#[tokio::test]
async fn the_filing_reserve_counts_each_recipient_event() {
    // Both calls have plenty of wall time. Spending this much in a read leaves
    // budget for a two-recipient send, but not for 50 recipient writes. Those
    // share a limit, so the two reserves are only one second apart.
    let read = Change::Spend(Duration::from_millis(8_100));
    let fake = fake_at(Accounts, read);
    let f = rig_for(&fake, true);
    let (waiting, approval) = scripted_file(&f);
    let (_writer, mut outgoing) = start(&f, SEND).await;
    entered(waiting).await;
    let card = filed(&f);
    approval
        .send(requester_approve(&card, "local-desktop.json"))
        .unwrap();
    assert_eq!(receive(&mut outgoing).await.1["result"]["status"], "sent");
    writes(&fake, 1);

    let fake = fake_at(Accounts, read);
    let f = rig_for(&fake, true);
    assert_eq!(send(&f, &full_size().0).await["outcome"], "expired");
    assert_eq!(fake.steps(), [Accounts]);
    assert!(f.service.methods().is_empty());
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );
}

#[tokio::test]
async fn only_an_answered_approve_for_the_filed_review_authorizes_writes() {
    let decline = vector(ONCE, "decline.json");
    let deny = decline
        .pointer("/decline/reply/result/elicitation/answeredChoiceId")
        .unwrap()
        .as_str()
        .unwrap();
    for (state, choice, bound, outcome) in [
        ("answered", deny, true, "declined"),
        ("expired", "approve", true, "expired"),
        ("withdrawn", "approve", true, "withdrawn"),
        ("answered", "approve", false, "consent_unavailable"),
    ] {
        let fake = Fake::default();
        let f = rig_for(&fake, true);
        let (waiting, approval) = scripted_file(&f);
        let withdrawal = (!bound).then(|| controlled(&f, WITHDRAW));
        let (_writer, mut outgoing) = start(&f, SEND).await;
        entered(waiting).await;
        let card = filed(&f);
        approval
            .send(json!({
                "elicitation_id":"el_1", "state":state, "answered_choice_id":choice,
                "requester_ref": if bound { &card["requester_ref"] } else { &Value::Null },
            }))
            .unwrap();
        assert_eq!(receive(&mut outgoing).await.1["outcome"], outcome);
        assert_eq!(fake.steps(), [Accounts]);
        assert_eq!(
            f.planes
                .management
                .abilities
                .email_rules
                .open_review_count()
                .await,
            0
        );
        assert_audit(&f, outcome, card["requester_ref"].as_str()).await;
        if let Some((request, reply)) = withdrawal {
            entered(request).await;
            reply
                .send(json!({"elicitation_id":"el_1", "state":"withdrawn"}))
                .unwrap();
        }
    }
}

#[tokio::test]
async fn add_and_revoke_before_answer_withdraws_even_when_the_rule_set_is_unchanged() {
    let fake = Fake::default();
    let f = rig_for(&fake, true);
    let (waiting, approval) = scripted_file(&f);
    let (withdrawn, withdrawal) = controlled(&f, WITHDRAW);
    let (_writer, mut outgoing) = start(&f, SEND).await;
    entered(waiting).await;
    let card = filed(&f);
    let id = add(&f, Effect::Block).await;
    crate::permissions::remove_local_rule(&f.planes, &id).await;
    approval
        .send(requester_approve(&card, "paired-desktop.json"))
        .unwrap();
    entered(withdrawn).await;
    assert_eq!(receive(&mut outgoing).await.1["outcome"], "withdrawn");
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );
    assert_audit(&f, "withdrawn", card["requester_ref"].as_str()).await;
    assert_eq!(fake.steps(), [Accounts]);
    withdrawal
        .send(json!({"elicitation_id":"el_1", "state":"withdrawn"}))
        .unwrap();
}

#[tokio::test]
async fn cancelled_unanswered_filing_releases_review_and_guard_while_withdrawing() {
    let fake = Fake::default();
    let mut f = rig_for(&fake, true);
    let guard = Arc::new(std::sync::OnceLock::new());
    let capture = Arc::clone(&guard);
    with_adapter(
        &mut f,
        fake.driver_with(move |context| {
            assert!(capture.set(Arc::clone(context.guard())).is_ok());
        }),
    );
    let (filing, file_reply) = controlled(&f, REQUEST);
    let (withdrawn, withdrawal) = controlled(&f, WITHDRAW);
    let (writer, mut outgoing) = start(&f, SEND).await;
    entered(filing).await;
    let card = filed(&f);
    assert_eq!(fake.steps(), [Accounts]);
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        1
    );
    cancel(&f, &writer).await;
    assert_eq!(receive(&mut outgoing).await.1["outcome"], "cancelled");
    file_reply.send(json!({"elicitation_id":"el_1"})).unwrap();
    entered(withdrawn).await;
    assert_eq!(f.service.methods(), [REQUEST, WITHDRAW]);
    tokio::time::timeout(HANG_GUARD, async {
        while guard.get().unwrap().ending_for_test().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        f.planes
            .management
            .abilities
            .email_rules
            .open_review_count()
            .await,
        0
    );
    assert_eq!(guard.get().unwrap().ending_for_test(), Some("cancelled"));
    tokio::time::timeout(HANG_GUARD, async {
        while audit(&f).await.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_audit(&f, "stopped", card["requester_ref"].as_str()).await;
    withdrawal
        .send(json!({"elicitation_id":"el_1", "state":"withdrawn"}))
        .unwrap();
}

#[tokio::test]
async fn mail_command_c15_limit_while_waiting_for_a_card_is_logged_without_make() {
    let fake = Fake::default();
    let f = rig_for(&fake, true);
    let (waiting, approval) = scripted_file(&f);
    let (_writer, mut outgoing) = start(&f, SEND).await;
    entered(waiting).await;
    let card = filed(&f);
    f.store()
        .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
        .unwrap();
    let code = crate::ability_grants::GuardRefusal::MailLimited.code();
    assert_eq!(receive(&mut outgoing).await.1["outcome"], code);
    assert_eq!(fake.steps(), [Accounts]);
    assert_audit(&f, code, card["requester_ref"].as_str()).await;
    drop(approval);
}

#[tokio::test]
async fn after_approval_rule_changes_preserve_the_decision_but_live_blocks_prevent_send() {
    for (stage, effect, outcome) in [
        (ReReadAccounts, Effect::Allow, "sent"),
        (ReReadAccounts, Effect::Block, "blocked_by_rule"),
        (FinalReadBack, Effect::Allow, "sent"),
        (FinalReadBack, Effect::Block, "blocked_by_rule"),
    ] {
        let (fake, rereading, release) = pause_at(stage);
        let f = rig_for(&fake, true);
        let (waiting, approval) = scripted_file(&f);
        let (_writer, mut outgoing) = start(&f, SEND).await;
        entered(waiting).await;
        let card = filed(&f);
        approval
            .send(requester_approve(&card, "local-desktop.json"))
            .unwrap();
        tokio::time::timeout(HANG_GUARD, rereading.notified())
            .await
            .unwrap();
        // Mail reads don't hold the rules lock. An Allow added after approval
        // doesn't replace the one-shot decision, and a live Block still wins.
        tokio::time::timeout(HANG_GUARD, add(&f, effect))
            .await
            .unwrap();
        release.send(()).unwrap();
        let reply = receive(&mut outgoing).await.1;
        let issued = effect == Effect::Allow;
        assert_eq!(
            if issued {
                &reply["result"]["status"]
            } else {
                &reply["outcome"]
            },
            outcome
        );
        assert_eq!(
            f.planes
                .management
                .abilities
                .email_rules
                .open_review_count()
                .await,
            0
        );
        assert_eq!(f.service.methods(), [REQUEST, AWAIT]);
        writes(&fake, usize::from(issued));
        evidence(&fake, issued || stage == FinalReadBack, issued);
        assert_audit(&f, outcome, card["requester_ref"].as_str()).await;
    }
}
