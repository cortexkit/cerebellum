//! Which emails were already answered, as the next card says it.

use super::*;
use crate::mail_replies::FILE;

fn note(card: &Value) -> Option<&str> {
    card["facts"][0]["value"].as_str()
}

const ANSWERED: &str = "This email was already answered.";
const UNCHECKED: &str = "This email couldn't be checked.";

fn failing_at(step: Step, change: Change) -> Fake {
    hooked(move |at| (at == step).then_some(change))
}

#[tokio::test]
async fn a_second_reply_says_that_the_email_was_answered_also_after_a_restart() {
    let home = ScratchDir::new("mail-reply-memory");
    // Mail may have sent the first one, so it counts.
    let rig = Replies::with_disk(failing_at(Send, Change::LostReply), &home);
    let shown = rig.shown().await;
    assert_eq!(note(&shown.card), None);
    let reply = shown.answer("approve").await;
    assert_eq!(reply["result"]["status"], "uncertain");

    let rig = Replies::with_disk(Fake::default(), &home);
    let shown = rig.shown().await;
    assert_eq!(note(&shown.card), Some(ANSWERED));
    assert_eq!(shown.answer("approve").await["result"]["status"], "sent");
}

#[tokio::test]
async fn a_reply_that_never_left_is_not_remembered() {
    let home = ScratchDir::new("mail-reply-memory");
    for (step, change) in [
        (FinalSignature, Change::OtherSignature),
        (Send, Change::Identity),
    ] {
        let rig = Replies::with_disk(failing_at(step, change), &home);
        let reply = rig.approved().await;
        assert!(reply["outcome"].is_string(), "{reply}");
        assert_eq!(rig.sent(), 0);
        let rig = Replies::with_disk(Fake::default(), &home);
        assert_eq!(note(&rig.shown().await.card), None, "{step:?}");
    }
}

#[tokio::test]
async fn a_lost_or_damaged_file_is_said_on_the_card_before_the_reply_goes_out() {
    for damaged in [false, true] {
        let home = ScratchDir::new("mail-reply-memory");
        let rig = Replies::with_disk(Fake::default(), &home);
        assert_eq!(rig.approved().await["result"]["status"], "sent");
        let file = home.join("journal").join(FILE);
        if damaged {
            std::fs::write(&file, "{").unwrap();
        } else {
            std::fs::remove_file(&file).unwrap();
        }
        let rig = Replies::with_disk(Fake::default(), &home);
        let shown = rig.shown().await;
        assert_eq!(note(&shown.card), Some(UNCHECKED));
        assert_eq!(shown.answer("approve").await["result"]["status"], "sent");
        assert_eq!(rig.journal().await[0]["card_note"], "unchecked");
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_file_that_cannot_be_written_stops_the_reply_before_anything_is_made() {
    use std::os::unix::fs::PermissionsExt;

    let home = ScratchDir::new("mail-reply-memory");
    let rig = Replies::with_disk(Fake::default(), &home);
    assert_eq!(rig.approved().await["result"]["status"], "sent");
    let file = home.join("journal").join(FILE);
    // Every account on this computer can change it now.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();

    let rig = Replies::with_disk(Fake::default(), &home);
    let shown = rig.shown().await;
    assert_eq!(note(&shown.card), Some(UNCHECKED));
    let reply = shown.answer("approve").await;
    assert_eq!(reply["outcome"], "mail_failed");
    let message = reply["message"].as_str().unwrap();
    assert!(message.starts_with("Nothing was sent, because Alfonso couldn't save a file"));
    rig.assert_nothing_made();
}

#[cfg(unix)]
#[tokio::test]
async fn a_disk_that_fails_at_the_commit_stops_the_reply() {
    use std::os::unix::fs::PermissionsExt;

    let home = ScratchDir::new("mail-reply-memory");
    let journal = home.join("journal");
    let folder = journal.clone();
    let fake = hooked(move |at| {
        if at == FinalSignature {
            // From here on no file can be made in the folder.
            let closed = std::fs::Permissions::from_mode(0o500);
            std::fs::set_permissions(&folder, closed).unwrap();
        }
        None
    });
    let rig = Replies::with_disk(fake, &home);
    let reply = rig.approved().await;
    let open = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(&journal, open).unwrap();
    // Root isn't stopped by a folder's permissions.
    if rustix::process::geteuid().is_root() {
        return;
    }
    assert_eq!(reply["outcome"], "mail_failed", "{reply}");
    assert_eq!(reply["residual_message"], true);
    let message = reply["message"].as_str().unwrap();
    assert!(message.ends_with("A draft of it may be in Drafts in Apple Mail."));
    assert_eq!(rig.sent(), 0);
}
