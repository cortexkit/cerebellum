use super::*;
use cerebellum_ability_service::for_tests::mail_commands::Automation;
use std::sync::atomic::AtomicBool;
use tokio::{sync::oneshot, time::timeout};

async fn start(f: &Fixture) -> mpsc::Receiver<Frame> {
    let (writer, outgoing) = mpsc::channel(8);
    let request = raw(
        CHANNEL,
        7,
        command("create_draft", DRAFT, "", Some("draft")),
    );
    crate::handle_frame_for_test(request, &writer, &f.planes)
        .await
        .unwrap();
    outgoing
}

fn fake_with_permission(state: i32) -> (Fake, Arc<Automation>, oneshot::Sender<i32>) {
    let mut fake = Fake::default();
    let (permission, answer) = Automation::new(state);
    fake.automation = Some(Arc::clone(&permission));
    (fake, permission, answer)
}

#[tokio::test]
async fn two_drafts_wait_for_one_automation_question_before_reading_accounts() {
    let (fake, permission, answer) = fake_with_permission(-1744);
    let (one, two) = (setup(&fake), setup(&fake));
    let mut first = start(&one).await;
    timeout(HANG_GUARD, permission.opened.notified())
        .await
        .unwrap();
    let mut second = start(&two).await;
    timeout(HANG_GUARD, async {
        while permission.waiters() != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(fake.steps().is_empty(), "no events before permission");
    assert!(permission.is_asking());
    answer.send(0).unwrap();
    for outgoing in [&mut first, &mut second] {
        assert_eq!(receive(outgoing).await.1["result"]["status"], "created");
    }
    assert_eq!(permission.asks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_declined_automation_question_refuses_without_reading_accounts() {
    let (fake, permission, answer) = fake_with_permission(-1744);
    let f = setup(&fake);
    let mut outgoing = start(&f).await;
    timeout(HANG_GUARD, permission.opened.notified())
        .await
        .unwrap();
    answer.send(-1743).unwrap();
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "automation_permission_required");
    assert!(reply["message"]
        .as_str()
        .unwrap()
        .contains("System Settings"));
    assert!(fake.steps().is_empty());
}

#[tokio::test]
async fn a_send_with_automation_permission_denied_reaches_neither_mail_nor_the_send_card() {
    let (fake, permission, _answer) = fake_with_permission(-1743);
    let f = setup(&fake);
    let (_, reply) = wire_call(&f, command("send", DRAFT, "", Some("send"))).await;
    assert_eq!(reply["outcome"], "automation_permission_required");
    assert!(!permission.is_asking());
    assert!(fake.steps().is_empty());
    no_card_or_read(&f);
}

#[tokio::test]
async fn unanswered_automation_question_outlives_the_call_and_a_late_allow_counts() {
    let (fake, permission, answer) = fake_with_permission(-1744);
    let mut f = rig();
    with_adapter(
        &mut f,
        fake.driver_with({
            let first = AtomicBool::new(true);
            move |context| {
                if first.swap(false, Ordering::SeqCst) {
                    context.set_deadline_for_test(Instant::now() + Duration::from_secs(2));
                }
            }
        }),
    );
    seed(&f);
    let reply = draft(&f, DRAFT).await;
    assert_eq!(reply["outcome"], "automation_permission_required");
    assert_eq!(
        reply["message"],
        "Choose Allow in macOS's window, then try again."
    );
    assert!(fake.steps().is_empty());
    assert!(permission.is_asking());

    answer.send(0).unwrap();
    assert!(permission.answered().await);
    // This is a new call, not a replay of the saved refusal.
    let reply = wire_call(&f, command("create_draft", DRAFT, "", Some("retry")))
        .await
        .1;
    assert_eq!(reply["result"]["status"], "created", "{reply}");
    assert_eq!(permission.asks.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_draft_for_an_automation_never_opens_the_macos_question() {
    let (fake, permission, _answer) = fake_with_permission(-1744);
    let mut f = rig();
    with_adapter(&mut f, fake.automation_driver());
    seed(&f);
    let reply = draft(&f, DRAFT).await;
    assert_eq!(reply["outcome"], "automation_permission_required");
    assert!(!permission.is_asking());
    assert!(fake.steps().is_empty());
}

#[tokio::test]
async fn withdrawal_ends_the_wait_for_automation_permission() {
    let (fake, permission, _answer) = fake_with_permission(-1744);
    let mut f = rig();
    let guard = Arc::new(Mutex::new(None));
    with_adapter(
        &mut f,
        fake.driver_with({
            let guard = Arc::clone(&guard);
            move |context| *guard.lock().unwrap() = Some(Arc::clone(context.guard()))
        }),
    );
    seed(&f);
    let mut outgoing = start(&f).await;
    timeout(HANG_GUARD, permission.opened.notified())
        .await
        .unwrap();
    guard.lock().unwrap().take().unwrap().end("withdrawn");
    let reply = receive(&mut outgoing).await.1;
    assert_eq!(reply["outcome"], "withdrawn");
    assert!(permission.is_asking());
    assert!(fake.steps().is_empty());
}
