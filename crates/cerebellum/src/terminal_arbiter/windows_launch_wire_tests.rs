use super::arbiter_egress_tests::open_app_request;
use super::consent_execution_tests::approved_launch_card;
use super::*;
use crate::cingulate_client::wire::Execution;
use cerebellum_computer::app_state::source::WindowsResumeFailure;
use cerebellum_computer::audit::{
    redaction::ExcludeApplicationText, ComputerAudit, ComputerCapability, ComputerPlaneDescriptor,
    ObservationState, TypedCaptureDispatch,
};
use cerebellum_computer::capture_custody::{
    CaptureCustody, CustodyBounds, InMemoryCustodyStorage, InMemoryGrantAuthority,
};
use cerebellum_computer::grounding::ContainmentRung;
use cerebellum_core::journal::{
    DurableState, InMemoryJournalStorage, JournalConfig, JournalIdentity, JournalStorage,
    StorageError,
};
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::time::Instant;

#[derive(Clone, Default)]
struct FailCompletion {
    journal: InMemoryJournalStorage,
    fail_save: Arc<AtomicBool>,
}

impl JournalStorage for FailCompletion {
    fn load(&self) -> Result<DurableState, StorageError> {
        self.journal.load()
    }

    fn save(&self, state: &DurableState) -> Result<(), StorageError> {
        if self.fail_save.swap(false, Ordering::SeqCst) {
            return Err(StorageError::LockPoisoned {
                binding: "open-app completion fixture".into(),
            });
        }
        self.journal.save(state)
    }

    fn raise_format(
        &self,
        format: cerebellum_core::format_floor::DurableFormat,
    ) -> Result<(), StorageError> {
        self.journal.raise_format(format)
    }
}

#[tokio::test]
async fn windows_launch_audit_failure_keeps_indeterminate_resume_on_wire_and_card() {
    let (body, execution) = audit_failure(Err(WindowsResumeFailure::AlreadyRunnable), true).await;
    assert_eq!(execution, Execution::OutcomeUnknown, "{body}");
    assert_eq!(body["detail"]["dispatched"], true, "{body}");
    assert_eq!(body["effect_status"], "effect_indeterminate", "{body}");
    assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
}

#[tokio::test]
async fn windows_launch_audit_failure_keeps_no_resume_on_wire_and_card() {
    let (body, execution) = audit_failure(Err(WindowsResumeFailure::NotResumed), true).await;
    assert_eq!(execution, Execution::ApprovedNotExecuted, "{body}");
    assert_eq!(body["detail"]["dispatched"], false, "{body}");
    assert_eq!(body["detail"]["exit_confirmed"], false, "{body}");
}

#[tokio::test]
async fn windows_launch_audit_failure_keeps_confirmed_resume_on_wire_and_card() {
    let (body, execution) = audit_failure(Ok(()), false).await;
    assert_eq!(execution, Execution::Executed, "{body}");
    assert_eq!(body["detail"]["dispatched"], true, "{body}");
    assert!(body.get("effect_status").is_none(), "{body}");
    assert!(body["detail"].get("exit_confirmed").is_none(), "{body}");
}

async fn audit_failure(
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
        let (audit, storage) = audit_fixture();
        let permit = terminal.prepare_windows_launch();
        let token = {
            let capability = ComputerCapability::OpenApp;
            let reservation = audit
                .reserve(
                    None,
                    JournalIdentity {
                        witness: crate::fixture_dispatch_witness(),
                        principal: "prefrontal".into(),
                        conversation_key: "conversation".into(),
                        agent_project_id: "project".into(),
                        session_kind: cerebellum_core::identity::SessionKind::Primary,
                        origin: Default::default(),
                        computer_order: None,
                    },
                    ComputerPlaneDescriptor::new(
                        capability,
                        ContainmentRung::GlobalNone,
                        ObservationState::HumanUnobserved,
                    ),
                    |audit, handle| audit.finalize_rejected(handle, b"null".to_vec()).map(drop),
                )
                .receive()
                .await
                .unwrap()
                .take();
            assert!(terminal.gate.begin_mutation());
            let dispatch = TypedCaptureDispatch::new(
                capability,
                ContainmentRung::GlobalNone,
                ObservationState::HumanUnobserved,
            )
            .dispatch_material(capability.capability_id().as_bytes().to_vec());
            audit
                .commit_intent(
                    None,
                    reservation,
                    move |audit| {
                        audit.commit_dispatched(reservation, &dispatch, b"app_grant".to_vec(), None)
                    },
                    b"null".to_vec(),
                    b"null".to_vec(),
                )
                .receive()
                .await
                .unwrap()
                .take()
        };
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
            Err(WindowsResumeFailure::NotResumed) => windows_launch::resume_failure_reply(),
            Err(WindowsResumeFailure::AlreadyRunnable) => unknown_open_app_dispatch_reply(),
        };
        let summary = json!({"app":{"name":"test app"},"outcome":reply["outcome"], "detail":{
            "dispatched": native != Err(WindowsResumeFailure::NotResumed)
        }});
        storage.fail_save.store(true, Ordering::SeqCst);
        crate::computer_capability::finalize_open_app_audit(
            &audit,
            token,
            summary,
            &mut reply,
            exit_unconfirmed,
        )
        .await;
        assert!(
            !storage.fail_save.load(Ordering::SeqCst),
            "completion did not attempt a save"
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
    assert_eq!(body["outcome"], "audit_unavailable", "{body}");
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

fn audit_fixture() -> (
    cerebellum_computer::audit::SharedAudit<
        ExcludeApplicationText,
        cerebellum_core::journal::severity::ValidatedSeverityTaxonomy,
        FailCompletion,
    >,
    FailCompletion,
) {
    let storage = FailCompletion::default();
    let custody = CaptureCustody::new(
        CustodyBounds {
            maximum_verification_duration_ms: 100,
            maximum_pin_lifetime_ms: 100,
            maximum_concurrently_pinned_artifacts: 2,
            maximum_total_pinned_artifact_bytes: 1_000,
            maximum_custody_attachment_bytes: 1_000,
        },
        InMemoryGrantAuthority::default(),
        InMemoryCustodyStorage::new(),
    )
    .unwrap();
    let audit = ComputerAudit::new(
        ExcludeApplicationText,
        cerebellum_computer::platform::severity::load_severity_taxonomy().unwrap(),
        JournalConfig {
            journal_retention_bytes: 20_000,
            journal_max_entry_bytes: 4_000,
        },
        storage.clone(),
        custody,
    )
    .unwrap();
    (
        cerebellum_computer::audit::AuditWriter::start(audit),
        storage,
    )
}
