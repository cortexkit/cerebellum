//! A press made in front reports what reached the application, not the log.

use super::*;
use cerebellum_computer::app_state::source::ElementActionError;
use std::io;

/// Press Send in front with a full activity disk. The previous app must
/// return even when the press itself answers with an error.
async fn press_on_a_full_log_disk(answer: Option<ElementActionError>) -> Value {
    struct FullDisk;
    impl io::Write for FullDisk {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut rig = rig(AppUse::Background, mail_desk()).await;
    let log = ActivityLog::with_test_writer(FullDisk);
    log_desktop_activity(Arc::get_mut(&mut rig.plane).unwrap(), log);
    let send = rig.send_id().await;
    rig.desk.state().elements.get_mut(&10).unwrap().enabled = Some(false);
    rig.screen.state().enable_on_front = vec![10];
    rig.desk.state().press_error = answer;
    let reply = rig
        .call_under(
            &under_terminal(),
            "computer.press_element",
            json!({"element_id": send}),
        )
        .await;
    assert_eq!(rig.desk.state().presses, [10], "{reply}");
    assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
    assert_eq!(rig.screen.log(), ["front:4242", "restore:100"]);
    assert!(!rig.lock.held());
    reply
}

/// Send can close its window before the application answers. An agent told
/// that this press was not sent would send the email a second time.
#[tokio::test]
async fn a_press_that_may_have_landed_is_never_called_unsent() {
    for (answer, outcome) in [
        (None, "completed"),
        (
            Some(ElementActionError::Indeterminate),
            "dispatch_outcome_unknown",
        ),
        (Some(ElementActionError::Failed), "no_press_action"),
    ] {
        let reply = press_on_a_full_log_disk(answer).await;
        assert_eq!(reply["outcome"], outcome, "{answer:?}: {reply}");
        if let Some(remedy) = reply["remedy"].as_str() {
            assert!(!remedy.contains("wasn't sent"), "{answer:?}: {reply}");
            assert!(
                remedy.to_ascii_lowercase().contains("read"),
                "{answer:?}: {reply}"
            );
        }
    }
}

/// A press that reached nothing can be repeated safely.
#[tokio::test]
async fn a_press_of_an_element_that_was_gone_is_still_called_unsent() {
    let reply = press_on_a_full_log_disk(Some(ElementActionError::Gone)).await;
    assert_eq!(reply["outcome"], "stale_element", "{reply}");
}
