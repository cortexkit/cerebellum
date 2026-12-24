//! How a text gets into the message, for both commands.

use super::*;

const PREFIX: &str = "Alfonso temporary text ";
const LEFTOVER: &str = "Alfonso temporary text 0f1e2d3c-4b5a-4678-9a0b-c1d2e3f40516";
const COMMANDS: [&str; 2] = ["create_draft", "send"];

async fn allowed(fake: &Fake) -> Fixture {
    let f = rig_for(fake, false);
    add(&f, Effect::Allow).await;
    f
}

async fn call(f: &Fixture, action: &str, input: &str) -> Value {
    wire_call(f, command(action, input, "", Some("text")))
        .await
        .1
}

async fn begin(f: &Fixture, action: &str, corr: u64) -> mpsc::Receiver<Frame> {
    let (writer, outgoing) = mpsc::channel(8);
    let key = format!("text-{corr}");
    let frame = raw(CHANNEL, corr, command(action, SEND, "", Some(&key)));
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    outgoing
}

fn finished(action: &str) -> &'static str {
    match action {
        "send" => "sent",
        _ => "created",
    }
}

fn left_behind(action: &str) -> &'static str {
    match action {
        "send" => NOT_SENT,
        _ => "The draft wasn't finished. An incomplete one may be in Drafts in Apple Mail.",
    }
}

fn assert_given_up(reply: &Value, action: &str, outcome: &str, case: &str) {
    assert_eq!(reply["outcome"], outcome, "{action}, {case}: {reply}");
    assert_eq!(reply["residual_message"], true, "{action}, {case}: {reply}");
    assert_eq!(reply["message"], left_behind(action), "{action}, {case}");
}

#[tokio::test]
async fn another_text_or_another_signature_stops_the_call_and_is_not_left_in_the_list() {
    for action in COMMANDS {
        for (stage, change) in [
            (ReadSignature, Change::OtherText),
            (ReadSignature, Change::SecondSpace),
            (NameSignature, Change::OtherSignature),
        ] {
            let fake = fake_at(stage, change);
            let f = allowed(&fake).await;
            let input = SEND.replace("日本語\\n", "日本語");
            let reply = call(&f, action, &input).await;
            assert_given_up(&reply, action, "content_mismatch", &format!("{stage:?}"));
            assert_eq!(reply["cause"], "content");
            assert!(fake.steps().ends_with(&[stage, DeleteSignature, ListAgain]));
            assert_eq!(fake.signatures(), Vec::<String>::new());
        }
    }
}

#[tokio::test]
async fn the_text_may_come_back_with_the_one_space_that_mail_adds_or_without_it() {
    for change in [None, Some(Change::NoAddedSpace)] {
        let mut fake = Fake::default();
        fake.hook = Some(Arc::new(move |step| {
            change.filter(|_| step == ReadSignature)
        }));
        let f = allowed(&fake).await;
        let input = SEND.replace("日本語\\n", "日本語");
        assert_eq!(call(&f, "send", &input).await["result"]["status"], "sent");
        assert_eq!(fake.texts(), ["private-body-marker\n日本語"]);
    }
}

#[tokio::test]
async fn a_crashed_calls_signature_is_deleted_and_the_persons_own_stay() {
    let own = [
        "Work".to_owned(),
        PREFIX.to_owned(),
        PREFIX.trim_end().to_owned(),
        format!("{PREFIX}notes"),
        format!("{LEFTOVER} 2"),
        format!("My {LEFTOVER}"),
        LEFTOVER.replace("Alfonso", "alfonso"),
        LEFTOVER.replace("text ", "text  "),
        LEFTOVER.replace('-', ""),
        LEFTOVER.replace("0f1e", "0g1e"),
    ];
    for action in COMMANDS {
        let fake = Fake::default();
        for name in &own {
            fake.add_signature(name);
        }
        fake.add_signature(LEFTOVER);
        let f = allowed(&fake).await;
        let reply = call(&f, action, SEND).await;
        assert_eq!(reply["result"]["status"], finished(action), "{reply}");
        assert_eq!(fake.signatures(), own);
        let deleted = |step: &&Step| **step == DeleteSignature;
        assert_eq!(fake.steps().iter().filter(deleted).count(), 2);
        assert_eq!(fake.texts(), ["private-body-marker\n日本語\n"]);
    }
}

#[tokio::test]
async fn a_signature_that_could_not_be_deleted_goes_with_the_next_call() {
    let mut fake = Fake::default();
    let failures = AtomicUsize::new(0);
    fake.hook = Some(Arc::new(move |step| {
        let first = step == DeleteSignature && failures.fetch_add(1, Ordering::SeqCst) == 0;
        first.then_some(Change::LostReply)
    }));
    let f = allowed(&fake).await;
    let mut first = begin(&f, "send", 7).await;
    assert_eq!(receive(&mut first).await.1["result"]["status"], "sent");
    let [left] = &fake.signatures()[..] else {
        panic!("the failed deletion must leave one signature");
    };
    assert!(left.starts_with(PREFIX));
    let mut second = begin(&f, "send", 8).await;
    assert_eq!(receive(&mut second).await.1["result"]["status"], "sent");
    assert_eq!(fake.signatures(), Vec::<String>::new());
}

/// A timed-out event still reaches Mail, so a signature whose making timed out
/// must be deleted as well.
#[tokio::test]
async fn a_timeout_at_each_event_says_what_is_true() {
    for action in COMMANDS {
        for stage in [
            Accounts,
            Make,
            SetSender,
            SetSubject,
            AddTo,
            ListSignatures,
            MakeSignature,
            ReadSignature,
            NameBefore,
            SetSignature,
            NameSignature,
            DeleteSignature,
            ListAgain,
            ReadBack,
            ReReadAccounts,
            SaveBeforeSend,
            FinalReadBack,
            FinalSignature,
            Save,
            Send,
            Id,
        ] {
            let other = if action == "send" {
                matches!(stage, Save | Id)
            } else {
                matches!(stage, SaveBeforeSend | Send)
            };
            if other {
                continue;
            }
            let fake = fake_at(stage, Change::TimedOut);
            let f = allowed(&fake).await;
            let reply = call(&f, action, SEND).await;
            match stage {
                Accounts => assert_eq!(
                    reply,
                    json!({
                        "outcome": "mail_failed",
                        "message": "No draft was created and no email was sent in Apple Mail.",
                    })
                ),
                ListSignatures => assert_eq!(
                    reply,
                    json!({"outcome": "mail_failed", "message": order::NOT_CLEANED_UP})
                ),
                DeleteSignature | ListAgain => {
                    assert_eq!(reply["result"]["status"], finished(action), "{stage:?}");
                    // Whether the text is gone stays open.
                    assert!(reply["message"].is_string(), "{stage:?}");
                }
                Save | Send | Id => {
                    assert_eq!(reply["result"]["status"], "uncertain", "{stage:?}");
                }
                // Mail may still make it after it was asked for the names, so
                // that it names none now proves nothing.
                MakeSignature => {
                    assert_eq!(reply["outcome"], "mail_failed", "{action}");
                    assert_eq!(reply["residual_message"], true, "{action}");
                    let message = reply["message"].as_str().unwrap();
                    let left = message.strip_prefix(left_behind(action)).unwrap();
                    assert!(
                        left.starts_with(" Its text may still be in Mail's list of signatures"),
                        "{action}: {message}"
                    );
                }
                _ => assert_given_up(&reply, action, "mail_failed", &format!("{stage:?}")),
            }
            let left = usize::from(stage == DeleteSignature);
            assert_eq!(fake.signatures().len(), left, "{action}, {stage:?}");
            let committed = matches!(stage, DeleteSignature | ListAgain | Save | Send | Id);
            assert_eq!(
                fake.terminal().witness_committed.load(Ordering::SeqCst),
                committed,
                "{action}, {stage:?}"
            );
        }
    }
}

/// Start a second call, and wait until it waits for the first one. It has its
/// copy of Mail and of the lock then.
async fn begin_second(f: &Fixture, fake: &Fake, action: &str) -> mpsc::Receiver<Frame> {
    let users = fake.lock_users();
    let outgoing = begin(f, action, 8).await;
    tokio::time::timeout(HANG_GUARD, async {
        while fake.lock_users() < users + 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // Long enough for a call that doesn't wait to go on.
    tokio::time::sleep(Duration::from_millis(100)).await;
    outgoing
}

fn text_steps(fake: &Fake) -> Vec<Step> {
    let mut steps = fake.steps();
    steps.retain(|step| TEXT.contains(step));
    steps
}

#[tokio::test]
async fn two_calls_put_their_texts_in_one_after_the_other() {
    let (fake, entered, release) = pause_at(MakeSignature);
    let f = allowed(&fake).await;
    let mut first = begin(&f, "send", 7).await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    let steps = fake.steps();
    let mut second = begin_second(&f, &fake, "create_draft").await;
    // The second one has only looked up its sender.
    assert_eq!(fake.steps(), [&steps[..], &[Accounts]].concat());
    release.send(()).unwrap();
    release.send(()).unwrap();
    assert_eq!(receive(&mut first).await.1["result"]["status"], "sent");
    assert_eq!(receive(&mut second).await.1["result"]["status"], "created");
    assert_eq!(text_steps(&fake), [TEXT, TEXT].concat());
    assert_eq!(fake.signatures(), Vec::<String>::new());
}

#[tokio::test]
async fn a_withdrawal_reaches_a_call_that_waits_for_another_calls_text() {
    let (fake, entered, release) = pause_at(MakeSignature);
    let f = allowed(&fake).await;
    let mut first = begin(&f, "send", 7).await;
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    let steps = fake.steps();
    let mut second = begin_second(&f, &fake, "create_draft").await;
    f.store().revoke(AGENT, MAIL_DRAFTS).unwrap().unwrap();
    let reply = receive(&mut second).await.1;
    assert_eq!(reply, json!({"outcome": "withdrawn"}));
    assert_eq!(fake.steps(), [&steps[..], &[Accounts]].concat());
    release.send(()).unwrap();
    let reply = receive(&mut first).await.1;
    assert_given_up(&reply, "send", "withdrawn", "making the signature");
    let expected = [MakeSignature, DeleteSignature, ListAgain];
    assert_eq!(text_steps(&fake), expected);
    assert_eq!(fake.signatures(), Vec::<String>::new());
}
