//! Whole changes with the scripted helper, for what the host decides alone.
//! The same changes with the code of the real helper are in `real_helper`,
//! which needs macOS and a build that serves changes.

use super::*;

/// The scripted helper finds the reminder with this revision, and saves it
/// with the next one.
fn next_saves(rig: &Rig, revision: u32) {
    rig.inspect_replies(inspected_task(&revision.to_string()));
    let saved = (revision + 1).to_string();
    let reply = json!({"status": "done", "id": "task", "revision": saved});
    *rig.helper.on_apply.lock().unwrap() = OnApply::Reply(reply);
}

async fn ready() -> Rig {
    let rig = rig();
    rig.approval_features(true, true);
    rig.list(&[reminder("1", &[])]).await;
    next_saves(&rig, 1);
    rig
}

#[tokio::test]
async fn a_reminder_is_reopened_without_another_read_and_no_resend_is_sent() {
    let mut rig = ready().await;
    let records = InMemoryCallRecordStorage::new();
    rig.restart_records(&records);
    let input = task("home", "1");
    let complete = async {
        rig.call(CHANNEL, REMINDERS, COMPLETE, input.clone(), Some("key"))
            .await
            .1
    };
    let (_, done) = rig.answered(complete, |card| chosen(card, "once")).await;
    assert_eq!(done["result"]["revision"], "2", "{done}");

    next_saves(&rig, 2);
    let reopen = rig.change(REMINDERS, REOPEN, task("home", "2"));
    let (_, reopened) = rig.answered(reopen, |card| chosen(card, "once")).await;
    assert_eq!(reopened["result"]["revision"], "3", "{reopened}");

    let again = rig.call(CHANNEL, REMINDERS, COMPLETE, input.clone(), Some("key"));
    assert_eq!(again.await.1, done);
    rig.restart_records(&records);
    let again = rig.call(CHANNEL, REMINDERS, COMPLETE, input, Some("key"));
    let (ty, reply) = again.await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(reply["code"], "call_result_not_retained", "{reply}");
    assert!(said(&reply).contains("'unrecorded'"), "{reply}");
    assert_eq!(rig.applies().len(), 2);
}

#[tokio::test]
async fn always_allowing_completions_in_one_list_allows_nothing_else() {
    let rig = ready().await;
    let (_, done) = rig.complete_answered("1", "always").await;
    assert_eq!(done["result"]["status"], "done", "{done}");
    next_saves(&rig, 2);
    assert_eq!(rig.complete("2").await["result"]["revision"], "3");
    assert_eq!(rig.cards().len(), 1);

    next_saves(&rig, 3);
    let mut edit = task("home", "3");
    edit["fields"] = json!({"title": "private-new"});
    let deny = |action, input| {
        let change = rig.change(REMINDERS, action, input);
        rig.answered(change, |card| chosen(card, "deny"))
    };
    for (action, input) in [
        (REOPEN, task("home", "3")),
        ("reminders.edit", edit),
        ("reminders.delete", task("home", "3")),
    ] {
        let (_, reply) = deny(action, input).await;
        assert_eq!(reply["outcome"], "declined", "{action}: {reply}");
    }

    // The same change in another list.
    let mut elsewhere = reminder("1", &[]);
    elsewhere["list"] = json!("work");
    rig.list(&[elsewhere]).await;
    let mut inspected = inspected_task("1");
    inspected["inspection"]["store"]["readable"][0]["id"] = json!("work");
    inspected["inspection"]["subject"]["fresh"]["place"] = json!("work");
    rig.inspect_replies(inspected);
    let (_, reply) = deny(COMPLETE, task("work", "1")).await;
    assert_eq!(reply["outcome"], "declined", "{reply}");
    assert_eq!(rig.cards().len(), 5);
    assert_eq!(rig.applies().len(), 2);
}

#[tokio::test]
async fn a_helper_that_does_not_start_changes_nothing() {
    // At the first look nobody has been asked yet.
    let rig = ready().await;
    rig.helper.gone.store(true, Ordering::SeqCst);
    rig.assert_refused("1", "helper_unavailable").await;
    assert!(rig.cards().is_empty());

    // It is gone when the person has answered.
    let rig = ready().await;
    let (_, reply) = rig
        .answered(rig.complete("1"), |card| {
            rig.helper.gone.store(true, Ordering::SeqCst);
            chosen(card, "once")
        })
        .await;
    assert_eq!(reply["outcome"], "helper_unavailable", "{reply}");
    assert!(rig.applies().is_empty());
}
