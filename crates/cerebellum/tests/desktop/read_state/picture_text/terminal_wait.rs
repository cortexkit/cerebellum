use cerebellum::for_tests::route_terminal;
use cerebellum_desktop::computer_capability::call::DesktopCall;
use cerebellum_desktop::computer_capability::picture_slot::{PictureTextSlot, PICTURE_TEXT};
use cerebellum_desktop::for_tests::picture_text::{
    assert_slot_empty, dispatch_end, returns_now, Fixture, Passes, MAX_RECOGNITION_TIME,
};
use std::sync::{atomic::Ordering, Arc};
use std::time::Duration;

enum EndWait {
    Cancel,
    TerminalChoice,
    Expiry,
    Drop,
}

async fn end_wait_while_text_is_held(end: EndWait) {
    let (passes, entry, release) = Passes::held();
    let fixture = Fixture::new(passes);
    let terminal = matches!(end, EndWait::TerminalChoice).then(|| {
        route_terminal(
            subc_protocol::Frame::build_with_version(
                subc_protocol::PROTOCOL_VERSION,
                subc_protocol::FrameType::Request,
                cerebellum::wire::control_flags(),
                1,
                1,
                1,
                br#"{"name":"computer_use","arguments":{"action":"read_state"}}"#.to_vec(),
            )
            .unwrap(),
        )
    });
    PICTURE_TEXT
        .scope(PictureTextSlot::default(), async {
            let call = terminal.clone().map(|call| call as Arc<dyn DesktopCall>);
            let mut waiting = Box::pin(fixture.run(dispatch_end(), call.as_ref()));
            tokio::select! {
                result = entry => result.unwrap(),
                () = &mut waiting => panic!("caller returned before the pass started"),
            }
            assert_slot_empty();
            assert_eq!(fixture.permit.available_permits(), 0);
            assert!(returns_now(fixture.run(dispatch_end(), None)));
            assert_eq!(fixture.recorder.timing.admitted.lock().unwrap().len(), 2);
            assert_eq!(fixture.recorder.submitted.load(Ordering::Relaxed), 1);
            assert_eq!(fixture.passes.calls(), (1, 0));

            match end {
                EndWait::Cancel => fixture.cancel.cancel(),
                EndWait::TerminalChoice => {
                    assert!(terminal
                        .as_ref()
                        .unwrap()
                        .stop(cerebellum::TerminalCause::Draining));
                    assert!(!fixture.cancel.is_cancelled());
                }
                EndWait::Expiry => {
                    tokio::time::advance(MAX_RECOGNITION_TIME + Duration::from_secs(1)).await;
                }
                EndWait::Drop => {}
            }
            if !matches!(end, EndWait::Drop) {
                assert!(returns_now(waiting.as_mut()));
            }
            drop(waiting);
            assert_slot_empty();
            assert_eq!(fixture.permit.available_permits(), 0);
            release.send(()).unwrap();
            let _drained = fixture.permit.acquire().await.unwrap();
            assert_eq!(fixture.passes.outline_calls.load(Ordering::Relaxed), 0);
            assert_slot_empty();
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn cancel_ends_the_wait_but_does_not_release_the_workers_permit() {
    end_wait_while_text_is_held(EndWait::Cancel).await;
}

#[tokio::test(start_paused = true)]
async fn managed_terminal_choice_wakes_the_caller_without_a_cancel_signal() {
    end_wait_while_text_is_held(EndWait::TerminalChoice).await;
}

#[tokio::test(start_paused = true)]
async fn expiry_ends_the_wait_and_latches_out_the_outline_pass() {
    end_wait_while_text_is_held(EndWait::Expiry).await;
}

#[tokio::test(start_paused = true)]
async fn dropping_the_future_latches_out_the_outline_pass() {
    end_wait_while_text_is_held(EndWait::Drop).await;
}
