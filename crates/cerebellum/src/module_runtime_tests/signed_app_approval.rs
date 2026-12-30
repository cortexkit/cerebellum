//! Tool frames over a scripted app-state source and two scripted services.

use super::*;
use crate::agent_grants::{AgentGrants, GrantSubject};
use crate::cingulate_client::ScriptedAnswer;
use crate::computer_capability::{self, ComputerPlane};
use crate::computer_grants::{
    AppCode, AppIdentity, AppIdentityUnreadable, ConsentContext, GrantCaller, GrantNeed,
    SignedByFixtureTeam,
};
use crate::test_support::HANG_GUARD;
use crate::CancelHandle;
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, RawAppState, ReadBounds, RunningApp,
};
use cerebellum_computer::platform::{
    PermissionLiveness, PermissionLivenessReport, PermissionProbeResult, PermissionService,
    ProcessGrant, TargetResolution,
};
#[cfg(any(target_os = "macos", windows))]
use cerebellum_desktop::for_tests::root::ComputerPlaneFixture;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use subc_protocol::session::OperatorConfirmRequest;

const CHANNEL: u16 = 7;
const EPOCH: u32 = 1;
const FONSO: &str = "fixture-fonso";
const APPS: [&str; 3] = [
    "com.example.Editor",
    "com.example.Reader",
    "com.example.Notes",
];

#[derive(Default)]
struct Desktop {
    reads: AtomicUsize,
    editor_has_former_signer: AtomicBool,
}

struct FormerEditorSigner;

impl AppCode for FormerEditorSigner {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Ok(AppIdentity {
            team_id: Some("FORMERTEAM".into()),
            designated_requirement: "former signer".into(),
            ad_hoc: false,
            apple_anchored: false,
        })
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(requirement == "former signer")
    }
}

impl crate::computer_capability::apps::TargetResolver for Desktop {
    fn resolve(&self, bundle_identity: &str) -> TargetResolution {
        APPS.iter().position(|app| *app == bundle_identity).map_or(
            TargetResolution::NotRunning,
            |index| {
                TargetResolution::Resolved(ProcessGrant {
                    pid: 40_000 + index as u32,
                    bundle_identity: bundle_identity.into(),
                    process_generation_evidence: format!("fixture-{index}"),
                })
            },
        )
    }

    fn app_code(&self, process: &ProcessGrant) -> Arc<dyn AppCode> {
        if process.bundle_identity == APPS[0]
            && self.editor_has_former_signer.load(Ordering::Relaxed)
        {
            Arc::new(FormerEditorSigner)
        } else {
            Arc::new(SignedByFixtureTeam)
        }
    }
}

impl AppStateSource for Desktop {
    fn running_apps(&self) -> Result<Vec<RunningApp>, AppStateReadError> {
        Ok(APPS
            .iter()
            .enumerate()
            .map(|(index, app)| RunningApp {
                name: app.rsplit('.').next().unwrap().into(),
                bundle_identity: (*app).into(),
                pid: 40_000 + index as u32,
                frontmost: false,
            })
            .collect())
    }

    fn read_app_state(
        &self,
        _: &ProcessGrant,
        _: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        Ok(RawAppState {
            roots: vec![],
            focused: None,
            unreadable_subtrees: 0,
            limits_hit: Default::default(),
        })
    }
}

struct Script {
    planes: Planes,
    writer: mpsc::Sender<Frame>,
    outgoing: mpsc::Receiver<Frame>,
    desktop: Arc<Desktop>,
}

impl Script {
    fn new() -> Self {
        let mut planes = Planes::with_browser_config_journaling(
            Arc::default(),
            None,
            crate::JournalPersistence::Isolated,
        );
        let desktop = Arc::new(Desktop::default());
        planes.management = Arc::new(
            crate::management::ManagementPlane::new(desktop.clone()).with_agent_grants(Arc::new(
                AgentGrants::in_memory(Some("fixture-machine".into())),
            )),
        );
        #[cfg(target_os = "linux")]
        let driver = computer_capability::linux::driver_for_scripted_app_state;
        #[cfg(not(target_os = "linux"))]
        let driver = computer_capability::NativeComputerPlatformDriver::default;
        let plane = ComputerPlane::with_synthetic_driver(driver)
            .with_permission_liveness(PermissionLivenessReport::from_results([
                PermissionProbeResult {
                    service: PermissionService::Accessibility,
                    liveness: PermissionLiveness::Live,
                    responsible_process: "fixture".into(),
                    off_main: true,
                },
            ]))
            .with_app_state_source(desktop.clone())
            .with_process_executable_reader(|_| Some("FixtureApp".into()));
        #[cfg(not(target_os = "linux"))]
        let plane = plane.with_session_lock_for_test(Some(false));
        #[cfg(windows)]
        let plane = plane.with_wire_dispatch_for_test();
        planes.computer = Ok(Arc::new(plane));
        planes.computer_admitted = Arc::new(["computer.read_state".into()].into());
        planes.routes.insert(CHANNEL, EPOCH, crate::AcceptedBindFacts::from_bind(
            &subc_protocol::BindIdentity::new("test", "fixture-session"),
            crate::session_caller_principal_for_test(),
            Some(&json!({"agentProjectId":FONSO, "sessionKind":"primary", "effectiveCapabilityScope":["*"]})),
            Some(&["elicitation".into()]),
            &subc_protocol::RouteTarget::ToolProvider { module_id: "cerebellum".into() },
        ));
        let planes = crate::computer_grants_wire_tests::install_cards(planes, CHANNEL, EPOCH);
        let (writer, outgoing) = mpsc::channel(16);
        Self {
            planes,
            writer,
            outgoing,
            desktop,
        }
    }

    fn settings(&self, signed_apps: bool, approved: bool) {
        let choice = if signed_apps {
            "signed_apps"
        } else {
            "each_app"
        };
        let status = if approved {
            ConfigStatus::Active
        } else {
            ConfigStatus::Unstamped
        };
        let view = ConfigView::new(
            0,
            json!({"computer_use":{"app_approval":choice}}),
            Default::default(),
            vec![],
            status,
        );
        apply_live(&self.planes, crate::settings::config_apply(&view).unwrap());
    }

    fn grants(&self) -> &Arc<AgentGrants> {
        self.planes.management.agent_grants()
    }

    async fn start(&self, corr: u64, app: &str) {
        let request = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            CHANNEL,
            EPOCH,
            corr,
            serde_json::to_vec(&json!({"name":"computer_use", "arguments":{
                "action":"read_state", "target":app, "include_image":false,
            }}))
            .unwrap(),
        )
        .unwrap();
        crate::handle_frame_for_test(request, &self.writer, &self.planes)
            .await
            .unwrap();
    }

    async fn outgoing(&mut self) -> Frame {
        tokio::time::timeout(HANG_GUARD, self.outgoing.recv())
            .await
            .expect("wire frame")
            .unwrap()
    }

    async fn question(&mut self) -> Frame {
        let request = self.outgoing().await;
        assert_eq!(
            (request.header.channel, request.header.ty),
            (0, FrameType::Request),
            "{}",
            String::from_utf8_lossy(&request.body)
        );
        let body: OperatorConfirmRequest = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body.summary, "Let Fonsos use signed apps without asking");
        assert_eq!((body.route_channel, body.route_epoch), (CHANNEL, EPOCH));
        request
    }

    fn answer(&self, question: &Frame, error: Option<&str>) -> bool {
        let (kind, body) = error.map_or_else(
            || {
                (
                    FrameType::Response,
                    json!({"op":"operator.confirm", "outcome":"confirmed"}),
                )
            },
            |code| {
                (
                    FrameType::Error,
                    json!({"code":code, "message":"fixture refusal"}),
                )
            },
        );
        let reply = Frame::build(
            kind,
            crate::control_flags(),
            0,
            0,
            question.header.corr,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        crate::deliver_control_reply(&reply, &self.planes)
    }

    async fn result(&mut self, corr: u64) -> Value {
        let reply = self.outgoing().await;
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(
            (reply.header.channel, reply.header.corr),
            (CHANNEL, corr),
            "unexpected frame: {body}"
        );
        assert_eq!(reply.header.ty, FrameType::Response, "{body}");
        body
    }

    async fn card(&mut self, app: &str) {
        self.answer_card(app, "allow_30m").await;
    }

    async fn answer_card(&mut self, app: &str, decision: &str) {
        let service = self.planes.consent_test.as_ref().unwrap();
        tokio::select! {
            card = service.card(CHANNEL, EPOCH) => {
                let body: Value = serde_json::from_slice(&card.body).unwrap();
                assert_eq!(body["params"]["target"]["kind"], "app", "{body}");
                assert!(body.to_string().contains(app), "{body}");
                assert!(service.answer(card.header.corr, ScriptedAnswer::Answered(json!({"decision":decision}))));
            }
            frame = self.outgoing.recv() => panic!("expected a card for {app}, got {frame:?}"),
        }
    }

    fn no_cards(&self) {
        assert!(!self
            .planes
            .consent_test
            .as_ref()
            .unwrap()
            .calls()
            .iter()
            .any(|(method, _)| method == crate::cingulate_client::wire::CONSENT_REQUEST));
    }
}

fn completed(reply: &Value) {
    assert_eq!(reply["outcome"], "completed", "{reply}");
}

#[tokio::test]
async fn signed_apps_asks_once_then_spares_cards_for_two_apps() {
    let mut service = Script::new();
    service.settings(true, false);
    service.start(1, APPS[0]).await;
    let question = service.question().await;
    assert_eq!(service.desktop.reads.load(Ordering::Relaxed), 0);
    assert!(service.answer(&question, None));
    completed(&service.result(1).await);

    service.settings(true, false);
    service.start(2, APPS[1]).await;
    completed(&service.result(2).await);
    assert_eq!(service.desktop.reads.load(Ordering::Relaxed), 2);
    service.no_cards();
}

#[tokio::test]
async fn declined_signed_apps_uses_cards_until_the_setting_changes() {
    let mut service = Script::new();
    service.settings(true, false);
    service.start(1, APPS[0]).await;
    let question = service.question().await;
    assert!(service.answer(&question, Some("operator_declined")));
    service.card(APPS[0]).await;
    completed(&service.result(1).await);

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    service.start(2, APPS[1]).await;
    service.card(APPS[1]).await;
    completed(&service.result(2).await);

    service.settings(false, false);
    service.settings(true, false);
    service.start(3, APPS[2]).await;
    let question = service.question().await;
    assert!(service.answer(&question, None));
    completed(&service.result(3).await);
}

#[tokio::test]
async fn signed_apps_falls_back_to_the_same_calls_card_when_confirmation_is_unavailable() {
    for error in ["operator_presence_unavailable", "unsupported_control_frame"] {
        let mut service = Script::new();
        service.settings(true, false);
        service.start(1, APPS[0]).await;
        let question = service.question().await;
        assert!(service.answer(&question, Some(error)));
        service.card(APPS[0]).await;
        completed(&service.result(1).await);

        service.start(2, APPS[1]).await;
        let question = service.question().await;
        assert!(service.answer(&question, None));
        completed(&service.result(2).await);
    }
}

#[tokio::test(start_paused = true)]
async fn signed_apps_uses_the_same_calls_card_when_the_deadline_cannot_fit_confirmation() {
    let mut service = Script::new();
    let reached = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    service.planes.route_test_handler = Some(Arc::new({
        let (reached, release) = (Arc::clone(&reached), Arc::clone(&release));
        move || {
            let (reached, release) = (Arc::clone(&reached), Arc::clone(&release));
            Box::pin(async move {
                reached.notify_one();
                release.notified().await;
            })
        }
    }));
    service.settings(true, false);
    service.start(1, APPS[0]).await;
    reached.notified().await;
    // "Verify it's you" needs 295 seconds, so 290 are too few. The call hasn't waited longer
    // than it may, which is 242 seconds.
    tokio::time::advance(Duration::from_millis(
        crate::budgets::COMPUTER_ENVELOPE_MS - 290_000,
    ))
    .await;
    tokio::time::resume();
    release.notify_one();
    service.card(APPS[0]).await;
    completed(&service.result(1).await);
}

#[tokio::test]
async fn signed_apps_rows_sleep_without_confirmation_and_return_unchanged() {
    let mut service = Script::new();
    service.settings(true, true);
    service.start(1, APPS[0]).await;
    completed(&service.result(1).await);
    let saved = service
        .grants()
        .live_rows(None, service.grants().now_ms())
        .unwrap()
        .pop()
        .unwrap();
    assert!(saved.setting_issued());

    service.settings(true, false);
    assert!(service
        .grants()
        .live_rows(None, service.grants().now_ms())
        .unwrap()
        .is_empty());
    service.start(2, APPS[1]).await;
    let question = service.question().await;
    assert!(service.answer(&question, Some("operator_presence_unavailable")));
    // Saving a different permission must not sweep the dormant row away.
    service.answer_card(APPS[1], "allow_always").await;
    completed(&service.result(2).await);
    assert_eq!(
        service
            .grants()
            .live_rows(None, service.grants().now_ms())
            .unwrap()
            .len(),
        1
    );

    service.start(3, APPS[0]).await;
    let question = service.question().await;
    assert!(service.answer(&question, None));
    completed(&service.result(3).await);
    let rows = service
        .grants()
        .live_rows(None, service.grants().now_ms())
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter().any(|row| row == &saved),
        "original setting row was replaced: {rows:?}"
    );
}

#[tokio::test]
async fn changing_signed_apps_or_losing_settings_withdraws_confirmation_and_ignores_late_yes() {
    for unreadable in [false, true] {
        let mut service = Script::new();
        service.settings(true, false);
        service.start(1, APPS[0]).await;
        let question = service.question().await;
        if unreadable {
            settings_unreadable(&service.planes);
        } else {
            service.settings(false, false);
        }
        let withdrawn = service.outgoing().await;
        assert_eq!(
            (withdrawn.header.ty, withdrawn.header.corr),
            (FrameType::Cancel, question.header.corr)
        );
        assert!(!service.answer(&question, None));
        service.card(APPS[0]).await;
        completed(&service.result(1).await);

        service.settings(true, false);
        service.start(2, APPS[1]).await;
        let fresh = service.question().await;
        assert_ne!(fresh.header.corr, question.header.corr);
        assert!(service.answer(&fresh, None));
        completed(&service.result(2).await);
    }
}

#[tokio::test]
async fn signed_apps_does_not_prompt_with_approved_settings_or_without_a_person() {
    let mut service = Script::new();
    service.settings(true, true);
    service.start(1, APPS[0]).await;
    completed(&service.result(1).await);

    service.settings(true, false);
    let head = service.planes.routes.get(CHANNEL, EPOCH).unwrap();
    let mut flow = head.clone();
    flow.flow_id = Some("fixture-flow".into());
    flow.scope.as_mut().unwrap().attributes.flow_id = flow.flow_id.clone();
    flow.principal = Some(subc_protocol::Principal::Reserved {
        module_id: "basal".into(),
    });
    let mut unattended = head.clone();
    unattended.scope.as_mut().unwrap().attributes.run_id = Some("fixture-run".into());
    let no_session = head.clone().with_scope(None);
    for (index, (facts, reason)) in [
        (flow, "unattended_flow"),
        (unattended, "agent_run"),
        (no_session, "no_agent_session"),
    ]
    .into_iter()
    .enumerate()
    {
        service.planes.routes.insert(CHANNEL, EPOCH, facts);
        let corr = 2 + index as u64;
        service.start(corr, APPS[1]).await;
        let result = service.result(corr).await;
        assert_eq!(result["outcome"], "consent_unavailable", "{result}");
        assert_eq!(result["reason"], reason, "{result}");
    }
    assert_eq!(service.desktop.reads.load(Ordering::Relaxed), 1);
    service.no_cards();

    service.planes.routes.insert(CHANNEL, EPOCH, head);
    service.start(5, APPS[1]).await;
    let question = service.question().await;
    assert!(service.answer(&question, None));
    completed(&service.result(5).await);
}

#[tokio::test]
async fn simultaneous_signed_apps_calls_share_one_confirmation() {
    let mut service = Script::new();
    service.settings(true, false);
    service.start(1, APPS[0]).await;
    let question = service.question().await;
    service.start(2, APPS[1]).await;

    tokio::time::timeout(HANG_GUARD, async {
        loop {
            let ModuleControlResponse::HealthCheck { metrics: Some(metrics), .. } = service.planes.health.report() else {
                panic!("health counters missing");
            };
            if metrics["awaitingConsent"] == 2 {
                break;
            }
            tokio::select! {
                frame = service.outgoing.recv() => panic!("call did not join the waiting question: {frame:?}"),
                () = tokio::time::sleep(Duration::from_millis(1)) => {},
            }
        }
    }).await.expect("both calls should wait on one confirmation");
    assert_eq!(service.desktop.reads.load(Ordering::Relaxed), 0);
    assert!(service.answer(&question, None));
    let mut correlations = Vec::new();
    for _ in 0..2 {
        let reply = service.outgoing().await;
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(
            (reply.header.channel, reply.header.ty),
            (CHANNEL, FrameType::Response),
            "{body}"
        );
        completed(&body);
        correlations.push(reply.header.corr);
    }
    correlations.sort_unstable();
    assert_eq!(correlations, [1, 2]);
    assert_eq!(service.desktop.reads.load(Ordering::Relaxed), 2);
    service.no_cards();
}

#[tokio::test]
async fn removed_apps_and_changed_signers_go_straight_to_their_cards() {
    let mut service = Script::new();
    service.settings(true, true);
    service
        .desktop
        .editor_has_former_signer
        .store(true, Ordering::Relaxed);
    let apps = &service.planes.management.apps;
    let editor = apps.resolve_process(APPS[0]).unwrap();
    let need = GrantNeed::App {
        bundle_identity: APPS[0].into(),
        display_name: "Editor".into(),
        code: apps.resolver.app_code(&editor),
    };
    let caller = GrantCaller::new("fixture-conversation".into(), FONSO.into(), true);
    let mut context = ConsentContext::without_carrier(caller);
    context.approvals.signed_apps = true;
    apps.computer_grants()
        .require(&need, &context, &CancelHandle::pending())
        .await
        .unwrap();
    let store = service.grants();
    let former = store
        .live_rows(Some(FONSO), store.now_ms())
        .unwrap()
        .into_iter()
        .find(|row| row.subject == GrantSubject::App(APPS[0].into()))
        .unwrap();
    assert!(former.setting_issued());
    assert_eq!(former.team_id.as_deref(), Some("FORMERTEAM"));
    assert_eq!(
        former.designated_requirement.as_deref(),
        Some("former signer")
    );
    service
        .desktop
        .editor_has_former_signer
        .store(false, Ordering::Relaxed);
    let current = apps.resolver.app_code(&editor);
    assert!(!current
        .satisfies(former.designated_requirement.as_deref().unwrap())
        .unwrap());
    service.start(1, APPS[1]).await;
    completed(&service.result(1).await);
    let store = service.grants();
    let removed = store
        .live_rows(None, store.now_ms())
        .unwrap()
        .into_iter()
        .find(|row| row.subject == GrantSubject::App(APPS[1].into()))
        .unwrap();
    assert!(store.revoke(&removed.id, store.now_ms()).unwrap());

    service.settings(true, false);
    for (corr, app) in [(2, APPS[0]), (3, APPS[1])] {
        service.start(corr, app).await;
        service.answer_card(app, "deny").await;
        let reply = service.result(corr).await;
        assert_eq!(reply["outcome"], "consent_denied", "{reply}");
    }
    service.start(4, APPS[2]).await;
    let question = service.question().await;
    assert!(service.answer(&question, None));
    completed(&service.result(4).await);
}
