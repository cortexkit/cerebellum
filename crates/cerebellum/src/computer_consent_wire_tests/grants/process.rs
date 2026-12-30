use super::{app_request, install_cards, wire_reply};
use crate::cingulate_client::ScriptedAnswer;
use crate::computer_grants::tests::cards::{
    grants, writable_code, AppProcessFixture, PROCESS_BUNDLE,
};
use crate::computer_grants::tests::until;
#[cfg(windows)]
use crate::computer_grants::tests::{context, CardService, TestCarrier};
use crate::computer_grants::{AppCode, GrantNeed};
use crate::test_support::HANG_GUARD;
use crate::{CancelHandle, Frame, FrameType, Planes};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use subc_protocol::{Flags, Priority, PROTOCOL_VERSION};

pub(super) struct ProcessResolver(pub(super) Arc<AppProcessFixture>);

impl crate::computer_capability::apps::TargetResolver for ProcessResolver {
    fn resolve(&self, bundle: &str) -> cerebellum_computer::platform::TargetResolution {
        cerebellum_computer::platform::TargetResolution::Resolved(
            cerebellum_computer::platform::ProcessGrant {
                pid: self.0.pid,
                bundle_identity: bundle.into(),
                process_generation_evidence: self
                    .0
                    .generation
                    .load(std::sync::atomic::Ordering::Relaxed)
                    .to_string(),
            },
        )
    }

    fn app_code(&self, _: &cerebellum_computer::platform::ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new((*self.0).clone())
    }
}

#[cfg(windows)]
#[tokio::test]
async fn windows_exact_process_admission_does_not_depend_on_principal_inventory() {
    use crate::computer_capability::apps::TargetResolver;
    use crate::management::ManagementPlane;
    use cerebellum_computer::platform::{ProcessGrant, TargetResolution, UnreadableReason};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

    const TARGET: &str = "com.example.Editor";
    struct Resolver {
        fixture: ProcessResolver,
        partial: AtomicBool,
        exact_reads: AtomicU32,
    }
    impl TargetResolver for Resolver {
        fn resolve(&self, target: &str) -> TargetResolution {
            if self.partial.load(Relaxed) {
                TargetResolution::Unreadable(UnreadableReason::PartialWindowList {
                    unreadable_owners: 1,
                })
            } else {
                self.fixture.resolve(target)
            }
        }

        fn prove_exact_process(&self, expected: &ProcessGrant) -> Result<(), Value> {
            assert_eq!(
                Some(expected.clone()),
                self.fixture.0.process_approval().unwrap()
            );
            self.exact_reads.fetch_add(1, Relaxed);
            Ok(())
        }

        fn app_code(&self, grant: &ProcessGrant) -> Arc<dyn AppCode> {
            self.fixture.app_code(grant)
        }
    }

    let service = CardService::new();
    let grants = grants();
    let consent = Arc::new(context(TestCarrier::new(&service)));
    let resolver = Arc::new(Resolver {
        fixture: ProcessResolver(Arc::new(AppProcessFixture {
            pid: 23,
            generation: Arc::new(1.into()),
            writable: true,
        })),
        partial: AtomicBool::new(false),
        exact_reads: AtomicU32::new(0),
    });
    let management = Arc::new(ManagementPlane::with_computer_grants(
        resolver.clone(),
        grants,
    ));
    let task = tokio::spawn({
        let (management, consent) = (management.clone(), consent.clone());
        async move {
            management
                .apps
                .admit_app(TARGET, &consent, &CancelHandle::pending())
                .await
        }
    });
    let card = service.card(1, 1).await;
    resolver.partial.store(true, Relaxed);
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
    ));
    let (approved, admission) = task.await.unwrap().expect("exact recheck after consent");
    assert!(admission.is_process_bound());
    assert!(admission.commit());
    let (again, admission) = management
        .apps
        .admit_app(TARGET, &consent, &CancelHandle::pending())
        .await
        .expect("existing exact process approval");
    assert_eq!(again, approved);
    assert!(admission.is_process_bound());
    assert_eq!(resolver.exact_reads.load(Relaxed), 2);
    assert_eq!(
        management.apps.resolve_process(TARGET).unwrap_err()["outcome"],
        "targets_unreadable"
    );
}

pub(crate) fn writable_app_planes(code: &Arc<AppProcessFixture>) -> Planes {
    let mut planes = crate::tests::management_bound_planes_with_admission_facts(
        1,
        1,
        Some(&json!({"agentProjectId": "test-project", "sessionKind": "primary"})),
    );
    planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
        Arc::new(ProcessResolver(code.clone())),
        grants(),
    ));
    install_cards(planes, 1, 1)
}

pub(crate) async fn approve_writable_app(
    planes: &Planes,
    tx: &tokio::sync::mpsc::Sender<Frame>,
    rx: &mut tokio::sync::mpsc::Receiver<Frame>,
) {
    crate::handle_frame(app_request(1), tx, planes)
        .await
        .unwrap();
    let service = planes.consent_test.as_ref().unwrap();
    let card = service.card(1, 1).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_running_app"})),
    ));
    let reply = wire_reply(rx).await;
    assert_eq!(reply["outcome"], "granted", "{reply}");
}

#[tokio::test]
async fn process_approval_does_not_cross_scope_ref_or_epoch() {
    let code = writable_code();
    let planes = writable_app_planes(&code);
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    approve_writable_app(&planes, &tx, &mut rx).await;
    let facts = planes.routes.get(1, 1).unwrap();
    let need = GrantNeed::App {
        bundle_identity: PROCESS_BUNDLE.into(),
        display_name: "Editor".into(),
        code,
    };
    let holds = |facts| {
        let consent = crate::consent_context(&planes, facts, &tx, 1, 1);
        planes
            .management
            .apps
            .computer_grants()
            .holds(&consent.caller, &need)
    };
    assert!(holds(&facts));
    let mut another_scope = facts.clone();
    another_scope.scope.as_mut().unwrap().scope_ref = "another-scope".into();
    assert!(
        !holds(&another_scope),
        "same holder and conversation in another scope"
    );
    let mut another_epoch = facts.clone();
    another_epoch.scope.as_mut().unwrap().scope_epoch += 1;
    assert!(
        !holds(&another_epoch),
        "same holder, conversation and scope in a newer epoch"
    );
}

#[tokio::test]
async fn process_approval_keeps_watching_after_the_last_route_closes() {
    let code = writable_code();
    let mut planes = writable_app_planes(&code);
    planes.scopes = Arc::new(crate::scope_watch::ScopeRevocation::with_intervals(
        Duration::from_millis(5),
        HANG_GUARD,
    ));
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    approve_writable_app(&planes, &tx, &mut rx).await;
    assert!(planes.consent.awaiting_execution_sessions().is_empty());

    let facts = planes.routes.get(1, 1).unwrap();
    let consent = crate::consent_context(&planes, &facts, &tx, 1, 1);
    let need = GrantNeed::App {
        bundle_identity: PROCESS_BUNDLE.into(),
        display_name: "Editor".into(),
        code,
    };
    let grants = planes.management.apps.computer_grants();
    let terminal = Arc::new(crate::TerminalArbiter::new(app_request(99)));
    let cancel = CancelHandle::pending();
    crate::terminal_arbiter::scope_call(terminal.clone(), crate::grant_enforcement::scope(cancel.clone(), async {
    let admitted = grants.require(&need, &consent, &cancel).await.unwrap();
    assert!(admitted.commit());
    assert!(terminal.gate.begin_mutation());

    let flags = Flags::new(false, Priority::Interactive, false);
    let goodbye = Frame::build_with_version(
        PROTOCOL_VERSION, FrameType::Goodbye, flags, 1, 1, 0, Vec::new(),
    ).unwrap();
    crate::handle_frame(goodbye, &tx, &planes).await.unwrap();
    assert!(planes.routes.get(1, 1).is_none());
    for status in ["live", "ended"] {
        let query = tokio::time::timeout(HANG_GUARD, rx.recv())
            .await.expect("the scope watcher stayed alive for the process approval").unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&query.body).unwrap()["op"], "scope.describe");
        assert!(admitted.commit(), "disconnect and an unresolved verdict do not revoke approval");
        let response = Frame::build_with_version(
            PROTOCOL_VERSION, FrameType::Response, flags, 0, 0, query.header.corr,
            serde_json::to_vec(&json!({"op":"scope.describe","status":status,
                "scope_epoch":facts.scope.as_ref().unwrap().scope_epoch,
                "daemon_incarnation":"process-approval-test","owner_synced":true,"owner_configured":true})).unwrap(),
        ).unwrap();
        crate::handle_frame(response, &tx, &planes).await.unwrap();
    }
    until(|| !admitted.commit()).await;
    assert!(!terminal.gate.begin_mutation(), "scope end stops further effects of the admitted action");
    assert!(!grants.holds(&consent.caller, &need));
    })).await;
}
