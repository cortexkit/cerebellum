//! A press made in front whose journal row could not be finished.

use super::*;
use cerebellum_computer::app_state::source::ElementActionError;
use cerebellum_computer::audit::{AuditShutdown, AuditWriter};

/// Press Send in front, where the application answers with `answer` and the
/// journal fails as soon as the press was made.
async fn press_as_the_journal_fails(answer: Option<ElementActionError>) -> Value {
    let mut rig = rig(AppUse::Background, mail_desk()).await;
    let shutdown = Arc::new(AuditShutdown::default());
    Arc::get_mut(&mut rig.plane).unwrap().audit =
        AuditWriter::with_shutdown(support::audit(), shutdown.clone());
    let send = rig.send_id().await;
    rig.desk.state().elements.get_mut(&10).unwrap().enabled = Some(false);
    rig.screen.state().enable_on_front = vec![10];
    rig.desk.state().press_error = answer;
    rig.desk.state().on_press = Some(support::DeskHook(Arc::new(move || shutdown.stop_waiting())));
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.press_element",
            json!({"element_id": send}),
        )
        .await;
    assert_eq!(rig.desk.state().presses, [10], "{reply}");
    assert_eq!(reply["outcome"], "audit_unavailable", "{reply}");
    reply
}

/// Send can close its window before the application answers. An agent told
/// that this press was not sent would send the email a second time.
#[tokio::test]
async fn a_press_that_may_have_landed_is_never_called_unsent() {
    for answer in [
        None,
        Some(ElementActionError::Indeterminate),
        Some(ElementActionError::Failed),
    ] {
        let reply = press_as_the_journal_fails(answer).await;
        assert_eq!(
            reply["reason"], "outcome_not_recorded",
            "{answer:?}: {reply}"
        );
        let remedy = reply["remedy"].as_str().unwrap();
        assert!(!remedy.contains("wasn't sent"), "{answer:?}: {reply}");
        assert!(remedy.contains("Don't repeat it"), "{answer:?}: {reply}");
        assert!(remedy.contains("Call read_state"), "{answer:?}: {reply}");
    }
}

/// A press that reached nothing can be repeated safely.
#[tokio::test]
async fn a_press_of_an_element_that_was_gone_is_still_called_unsent() {
    let reply = press_as_the_journal_fails(Some(ElementActionError::Gone)).await;
    assert!(reply.get("reason").is_none(), "{reply}");
    assert!(
        reply["remedy"].as_str().unwrap().contains("wasn't sent"),
        "{reply}"
    );
}
