use super::arbiter_egress_tests::open_app_request;
use super::consent_execution_tests::approved_launch_card;
use super::*;
use crate::cingulate_client::wire::Execution;
use cerebellum_computer::app_state::source::WindowsResumeFailure;
use tokio::time::Instant;

#[tokio::test]
async fn windows_launch_keeps_indeterminate_resume_on_wire_and_card() {
    let (body, execution) = resume_result(Err(WindowsResumeFailure::AlreadyRunnable), true).await;
    assert_eq!(execution, Execution::OutcomeUnknown, "{body}");
    assert_eq!(body["detail"]["dispatched"], true, "{body}");
    assert_eq!(body["effect_status"], "effect_indeterminate", "{body}");
    assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
}

#[tokio::test]
async fn windows_launch_keeps_no_resume_on_wire_and_card() {
    let (body, execution) = resume_result(Err(WindowsResumeFailure::NotResumed), true).await;
    assert_eq!(execution, Execution::ApprovedNotExecuted, "{body}");
    assert_eq!(body["detail"]["dispatched"], false, "{body}");
    assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
}

#[tokio::test]
async fn windows_launch_keeps_confirmed_resume_on_wire_and_card() {
    let (body, execution) = resume_result(Ok(()), false).await;
    assert_eq!(execution, Execution::Executed, "{body}");
    assert_eq!(body["detail"]["dispatched"], true, "{body}");
    assert!(body.get("effect_status").is_none(), "{body}");
    assert!(body["detail"].get("exit_confirmed").is_none(), "{body}");
}

async fn resume_result(
    native: Result<(), WindowsResumeFailure>,
    exit_unconfirmed: bool,
) -> (Value, Execution) {
    let planes = crate::tests::management_bound_planes(1, 1);
    let terminal = Arc::new(TerminalArbiter::new(open_app_request()));
    let desk = approved_launch_card();
    terminal.track_consent(Arc::clone(&desk), "el_launch");
    let cancellation = planes.cancellations.register((1, 1, 1));
    let guard = Arc::new(planes.health.enter_request());
    let (proxy, outgoing) = mpsc::channel(8);
    let (writer, mut reader) = mpsc::channel(8);
    let worker = async move {
        let terminal = TerminalArbiter::current().unwrap();
        let permit = terminal.prepare_windows_launch();
        assert!(terminal.begin_windows_creation(permit));
        assert_eq!(
            terminal.resume_windows_launch(permit, || native),
            Some(native)
        );
        if exit_unconfirmed {
            terminal.note_unconfirmed_windows_exit(permit);
        } else {
            terminal.release_windows_creation(permit);
        }
        let mut reply = match native {
            Ok(()) => json!({"outcome":"launched_no_window","pid":1,"has_window":false}),
            Err(WindowsResumeFailure::NotResumed) => {
                cerebellum_desktop::for_tests::app_launch::resume_failure_reply()
            }
            Err(WindowsResumeFailure::AlreadyRunnable) => {
                crate::computer_capability::stop_reply::unknown_open_app_dispatch_reply()
            }
        };
        cerebellum_desktop::for_tests::app_launch::apply_open_app_resume_evidence(
            &mut reply,
            native != Err(WindowsResumeFailure::NotResumed),
            exit_unconfirmed,
        );
        proxy
            .send(rebuild_body(
                Frame::build(
                    FrameType::Response,
                    control_flags(),
                    1,
                    1,
                    1,
                    b"{}".to_vec(),
                )
                .unwrap(),
                |body| *body = reply,
            ))
            .await
            .unwrap();
        Ok(())
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    run_arbitrated_route(
        worker,
        outgoing,
        writer,
        planes,
        cancellation,
        guard,
        terminal,
        deadline,
        deadline,
    )
    .await;
    let response = reader.recv().await.unwrap();
    assert_eq!(response.header.ty, FrameType::Response);
    let body: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(
        body["outcome"],
        match native {
            Ok(()) => "launched_no_window",
            Err(WindowsResumeFailure::NotResumed) => "launch_failed",
            Err(WindowsResumeFailure::AlreadyRunnable) => "dispatch_outcome_unknown",
        },
        "{body}"
    );
    cerebellum_computer::platform::vocabulary::validate_capability_result(
        "computer.open_app",
        &body,
    )
    .unwrap_or_else(|error| panic!("{body}: {error}"));
    let execution = desk
        .raised("el_launch")
        .unwrap()
        .lifecycle
        .final_report
        .unwrap()
        .execution;
    (body, execution)
}
