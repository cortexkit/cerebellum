//! The person locks the screen while a call has an application in front, or is
//! about to bring one there. The call stops at its next step, gives the
//! previous application back as usual, and says what was sent.

use super::*;

/// The lock comes after the call was admitted and before the front: the
/// application is never brought forward and never read.
#[tokio::test]
async fn a_lock_before_a_one_way_front_fronts_and_reads_nothing() {
    let rig = rig(AppUse::Foreground, mail_desk()).await;
    rig.screen.state().lock_after_readings = Some(1);
    let reply = rig.read().await;
    assert_eq!(reply["outcome"], "screen_locked", "{reply}");
    assert!(rig.screen.log().is_empty(), "{:?}", rig.screen.log());
    assert_eq!(rig.desk.state().app_reads, 0);
}

/// The lock comes while a shortcut's target comes forward: no key is posted,
/// and the previous application is put back.
#[tokio::test]
async fn a_lock_during_a_temporary_front_posts_no_key_and_restores() {
    let rig = rig(AppUse::Background, mail_desk()).await;
    rig.read().await;
    rig.screen.state().lock_on_front = true;
    let reply = rig
        .call_under(&under_terminal(), "computer.keys", command_chord())
        .await;
    assert_eq!(reply["outcome"], "screen_locked", "{reply}");
    assert_eq!(reply["posts_returned"], 0, "{reply}");
    assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);
    assert!(!rig.lock.held());
}

/// The lock comes right after a press made in front: the press stands and the
/// previous application is put back, but the hidden interface is not shown
/// as what the press did.
#[tokio::test]
async fn a_lock_after_a_fronted_press_keeps_the_press_and_drops_the_reading() {
    let rig = rig(AppUse::Background, mail_desk()).await;
    let send = rig.send_id().await;
    rig.desk.state().elements.get_mut(&10).unwrap().enabled = Some(false);
    rig.screen.state().enable_on_front = vec![10];
    let (screen, desk) = (rig.screen.clone(), rig.desk.clone());
    rig.desk.state().on_press = Some(support::DeskHook(Arc::new(move || {
        screen.state().locked = true;
        desk.state().roots.clear();
    })));
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.press_element",
            json!({"element_id": send}),
        )
        .await;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    let text = reply["state_text"].as_str().unwrap();
    assert!(text.contains("The screen locked while"), "{reply}");
    assert!(!text.contains("State replaced"), "{reply}");
    assert!(!text.contains("Removed element"), "{reply}");
    assert_eq!(rig.desk.state().presses, [10]);
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);
}

/// An app can close the window of the button it was asked to press, and then
/// answer that the button is gone. If the screen locks at that moment, the
/// reply must not say that nothing was done: a second press could send or buy
/// something twice.
#[tokio::test]
async fn a_press_answered_with_a_gone_element_under_a_lock_may_have_happened() {
    let rig = rig(AppUse::Background, mail_desk()).await;
    let send = rig.send_id().await;
    rig.desk.state().press_error =
        Some(cerebellum_computer::app_state::source::ElementActionError::Gone);
    let screen = rig.screen.clone();
    rig.desk.state().on_press = Some(support::DeskHook(Arc::new(move || {
        screen.state().locked = true;
    })));
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.press_element",
            json!({"element_id": send}),
        )
        .await;
    assert_eq!(rig.desk.state().presses, [10]);
    assert_eq!(reply["outcome"], "screen_locked", "{reply}");
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(!remedy.contains("nothing was done"), "{reply}");
    assert!(remedy.contains("may already have reached"), "{reply}");
    assert!(remedy.contains("read its state"), "{reply}");
}
