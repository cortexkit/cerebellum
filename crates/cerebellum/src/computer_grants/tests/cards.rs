use super::*;
use crate::agent_grants::{AppApproval, GrantHolder, GrantSubject};
use cerebellum_ability::label::clean_publisher;

mod deleted_fonso;
#[cfg(takeover_timed_approval_reviewed)]
pub(crate) mod timed_takeover;

pub(super) fn grants() -> Arc<ComputerGrants> {
    Arc::new(ComputerGrants::open(
        Arc::new(InMemoryGrantStorage::new()),
        Some("machine-card".into()),
    ))
}

#[derive(Clone)]
pub(crate) struct AppProcessFixture {
    pid: u32,
    pub(crate) generation: Arc<std::sync::atomic::AtomicU32>,
    writable: bool,
}

impl crate::computer_capability::apps::TargetResolver for AppProcessFixture {
    fn resolve(&self, bundle: &str) -> cerebellum_computer::platform::TargetResolution {
        cerebellum_computer::platform::TargetResolution::Resolved(
            cerebellum_computer::platform::ProcessGrant {
                pid: self.pid,
                bundle_identity: bundle.into(),
                process_generation_evidence: self
                    .generation
                    .load(std::sync::atomic::Ordering::Relaxed)
                    .to_string(),
            },
        )
    }

    fn app_code(&self, _: &cerebellum_computer::platform::ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(self.clone())
    }
}

/// The publisher and the app that a card names, in this order.
pub(super) fn publisher_and_app(params: &Value) -> [String; 2] {
    let facts = params["facts"].as_array().unwrap();
    let at = usize::from(facts[0]["label"] == "This app has changed");
    [("Publisher", at), ("App", at + 1)].map(|(label, at)| {
        assert_eq!(facts[at]["label"], label, "{params}");
        facts[at]["value"].as_str().unwrap().to_owned()
    })
}

pub(super) struct SignerFixture(pub(super) AppIdentity);

impl AppCode for SignerFixture {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Ok(self.0.clone())
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(self.0.designated_requirement == requirement)
    }
}

fn approval_fixture_app(ad_hoc: bool) -> GrantNeed {
    GrantNeed::App {
        bundle_identity: if ad_hoc {
            "fixture.ad-hoc"
        } else {
            "fixture.signed"
        }
        .into(),
        display_name: "Fixture app".into(),
        code: Arc::new(SignerFixture(AppIdentity {
            team_id: (!ad_hoc).then(|| "FIXTURE123".into()),
            designated_requirement: "fixture requirement".into(),
            ad_hoc,
            apple_anchored: false,
        })),
    }
}

pub(super) async fn approve_settings_fixture_card(
    service: &CardService,
    grants: &Arc<ComputerGrants>,
    need: &GrantNeed,
    consent: &ConsentContext,
    choice: &str,
) -> Value {
    let cancel = CancelHandle::pending();
    let answer = async {
        let card = service.card(1, 1).await;
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({
                "decision": choice,
                "answered_uptime_ms": grants.agent_grants().accepted_uptime_ms(),
            }))
        ));
        let body: Value = serde_json::from_slice(&card.body).unwrap();
        body["params"].clone()
    };
    let (result, params) = tokio::join!(grants.require(need, consent, &cancel), answer);
    assert!(result.is_ok(), "{:?}", result.err());
    params
}

async fn assert_fence_on_open_prevents_consent_request(need: GrantNeed) {
    use crate::cingulate_client::{Reply, ScriptedCingulate};

    let service = ScriptedCingulate::new();
    service.then(wire::CONSENT_REQUEST, Reply::Transport);
    let (_scratch, store) = crate::agent_grants::fenced_fixture::store_fenced_on_open(&service);
    let grants = Arc::new(
        ComputerGrants::open(
            Arc::new(InMemoryGrantStorage::new()),
            Some("machine-test".into()),
        )
        .with_agent_grants(store),
    );
    let carrier = TestCarrier::with_desk(
        ConsentDesk::new(Arc::new(service.clone())),
        stamp("test-project"),
    );
    let result = grants
        .require(&need, &context(carrier), &CancelHandle::pending())
        .await;
    assert_eq!(service.opens(), 1);
    assert!(
        service.methods().is_empty(),
        "sent consent calls: {:?}",
        service.methods()
    );
    let reply = result.expect_err("no grant admitted").reply(None);
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    assert_eq!(
        reply["remedy"],
        crate::agent_grants::PENDING_GRANT_RECOVERY_REMEDY,
        "{reply}"
    );
}

#[tokio::test]
async fn app_fence_on_open_prevents_consent_request() {
    assert_fence_on_open_prevents_consent_request(approval_fixture_app(false)).await;
}

#[tokio::test]
async fn takeover_fence_on_open_prevents_consent_request() {
    assert_fence_on_open_prevents_consent_request(GrantNeed::Takeover).await;
}

#[tokio::test]
async fn safety_level_signed_apps_skip_the_card_but_ad_hoc_apps_still_ask() {
    let service = CardService::new();
    let mut consent = context(TestCarrier::new(&service));
    consent.approvals.signed_apps = true;
    let grants = grants();
    grants
        .agent_grants()
        .apply_app_approval(AppApproval::SignedApps);
    let signed = approval_fixture_app(false);
    let admitted = tokio::time::timeout(
        HANG_GUARD,
        grants.require(&signed, &consent, &CancelHandle::pending()),
    )
    .await
    .expect("signed app should not wait for a card")
    .unwrap();
    assert!(admitted.row.unwrap().row().setting_issued());
    assert!(service.calls().is_empty());

    let mut flow = ConsentContext::without_carrier(consent.caller.clone());
    flow.unattended = true;
    flow.approvals.signed_apps = true;
    assert!(matches!(
        grants
            .require(&signed, &flow, &CancelHandle::pending())
            .await,
        Err(ConsentRefusal::MissingFlowGrant { .. })
    ));

    let card = approve_settings_fixture_card(
        &service,
        &grants,
        &approval_fixture_app(true),
        &consent,
        ALLOW_30M,
    )
    .await;
    assert!(card["options"]
        .as_array()
        .unwrap()
        .iter()
        .all(|option| option["id"] != ALLOW_ALWAYS));
}

#[tokio::test(start_paused = true)]
async fn first_revoke_drain_timeout_reasks_for_app_but_keeps_denial_and_setting() {
    let service = CardService::new();
    let mut consent = context(TestCarrier::new(&service));
    let grants = grants();
    grants
        .agent_grants()
        .apply_app_approval(AppApproval::SignedApps);
    let granted = approval_fixture_app(false);
    let mut from_setting = approval_fixture_app(false);
    let GrantNeed::App {
        bundle_identity, ..
    } = &mut from_setting
    else {
        unreachable!()
    };
    *bundle_identity = "fixture.setting".into();
    consent.approvals.signed_apps = true;
    let cancel = CancelHandle::pending();
    assert!(grants
        .require(&from_setting, &consent, &cancel)
        .await
        .unwrap()
        .row
        .unwrap()
        .row()
        .setting_issued());
    consent.approvals.signed_apps = false;
    approve_settings_fixture_card(&service, &grants, &granted, &consent, ALLOW_ALWAYS).await;

    let mut planes = crate::Planes::new(Arc::new(crate::HealthState::default()));
    planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
        Arc::new(crate::computer_capability::apps::PlatformResolver::new()),
        grants.clone(),
    ));
    let bus = crate::module_runtime::revokes::test_feed::offline(&planes);
    let started = tokio::time::Instant::now();
    assert!(grants
        .require(&from_setting, &consent, &cancel)
        .await
        .unwrap()
        .row
        .unwrap()
        .row()
        .setting_issued());
    let deny_key = (
        consent.caller.conversation_key.clone(),
        "fixture.signed".into(),
    );
    lock(&grants.state)
        .conversation_app_denies
        .insert(deny_key.clone());
    assert!(matches!(
        grants.require(&granted, &consent, &cancel).await,
        Err(ConsentRefusal::Denied {
            remembered: true,
            ..
        })
    ));
    assert_eq!(started.elapsed(), Duration::ZERO);
    lock(&grants.state)
        .conversation_app_denies
        .remove(&deny_key);

    let answer = async {
        let card = service.card(1, 1).await;
        assert_eq!(started.elapsed(), Duration::from_secs(2));
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":ALLOW_ALWAYS}))
        ));
    };
    let (result, ()) = tokio::join!(grants.require(&granted, &consent, &cancel), answer);
    // A removal that still waits can be newer than the answer, so nothing is saved. The
    // question stays open for the call that finds the queue read.
    assert_eq!(
        result.unwrap_err(),
        ConsentRefusal::Unavailable {
            reason: "grant_not_recorded",
            remedy: ANSWER_NOT_SAVED,
        }
    );
    assert_eq!(lock(&grants.state).questions.len(), 1);
    assert!(
        !grants.holds(&consent.caller, &granted),
        "later calls still need consent"
    );
    bus.abort();
}

#[tokio::test(start_paused = true)]
async fn whole_computer_takeover_reasks_while_the_revoke_drain_is_pending() {
    use cerebellum_core::consent::TakeoverAction;

    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let grants = grants();
    approve_settings_fixture_card(
        &service,
        &grants,
        &GrantNeed::Takeover,
        &consent,
        COMPUTER_30M,
    )
    .await;
    let mut planes = crate::Planes::new(Arc::new(crate::HealthState::default()));
    planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
        Arc::new(crate::computer_capability::apps::PlatformResolver::new()),
        grants.clone(),
    ));
    let reader = crate::module_runtime::revokes::test_feed::offline(&planes);
    let start = tokio::time::Instant::now();
    let cancel = CancelHandle::pending();
    let answer = async {
        let card = service.card(1, 1).await;
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
        ));
    };
    let (dispatch, ()) = tokio::join!(
        grants.require_takeover_dispatch(TakeoverAction::Move, &consent, &cancel),
        answer
    );
    let dispatch = dispatch.unwrap();
    assert!(dispatch.admission().waited);
    assert!(dispatch.admission().row.is_none());
    assert!(dispatch.into_token().admits(TakeoverAction::Move));
    reader.abort();
}

fn reopen_settings_fixture_grants(root: &std::path::Path) -> Arc<ComputerGrants> {
    let store = crate::agent_grants::AgentGrants::open_filesystem(
        crate::agent_grants::FilesystemAgentGrantStorage::new(root.join("agent-grants.json")),
        Some("machine-card".into()),
    );
    Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::new(store)))
}

#[cfg(unix)]
#[test]
fn card_answer_write_failure_uses_pending_recovery_remedy_only_while_fenced() {
    use crate::agent_grants::{
        clear_grant_write_faults, fail_grant_write_at, FaultPoint, PENDING_GRANT_RECOVERY_REMEDY,
    };
    const REPAIR: &str =
        "the permission could not be stored; retry after repairing the grant store";

    for (fenced, expected) in [(false, REPAIR), (true, PENDING_GRANT_RECOVERY_REMEDY)] {
        clear_grant_write_faults();
        let scratch = cortexkit_test_support::ScratchDir::new("card-answer-recovery-remedy");
        let grants = reopen_settings_fixture_grants(scratch.path());
        let open = AnsweredQuestion {
            process_code: None,
            holder: Some(GrantHolder::Head {
                agent_id: "head".into(),
            }),
            card_ref: "card-write-failure".into(),
            subject: Subject::App {
                conversation_key: "conversation".into(),
                bundle_identity: PROCESS_BUNDLE.into(),
            },
            offered: vec![ALLOW_ALWAYS],
            identity: Some(SignedByFixtureTeam.identity().unwrap()),
            restored: false,
        };
        if fenced {
            fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
        } else {
            fail_grant_write_at(&[FaultPoint::Grant]);
        }
        let settled = grants.apply_answer(
            &open,
            &CardEnding::Granted {
                choice_id: ALLOW_ALWAYS.into(),
            },
        );
        clear_grant_write_faults();
        assert_eq!(
            grants.agent_grants().pending_recovery_remedy().is_some(),
            fenced
        );
        let Settlement::Ended { reason, remedy } = settled else {
            panic!("a failed answer write granted access: {settled:?}");
        };
        assert_eq!(reason, "grant_not_recorded");
        assert_eq!(remedy, expected, "fenced={fenced}");
        let reply = ConsentRefusal::Unavailable { reason, remedy }.reply(None);
        assert_eq!(reply["outcome"], "consent_unavailable");
        assert_eq!(reply["reason"], "grant_not_recorded");
        assert_eq!(reply["remedy"], expected, "fenced={fenced}");
        if fenced {
            assert!(grants
                .agent_grants()
                .live_rows(None, grants.agent_grants().now_ms())
                .is_err());
        } else {
            assert!(grants
                .agent_grants()
                .live_rows(None, grants.agent_grants().now_ms())
                .unwrap()
                .is_empty());
        }
    }
}

fn fenced_grant_store_for_reply_tests(root: &std::path::Path) -> crate::agent_grants::AgentGrants {
    use crate::agent_grants::{
        AgentGrants, FilesystemAgentGrantStorage, LegacyGrantStores, AGENT_GRANT_STORE_FILE,
    };

    let path = root.join(AGENT_GRANT_STORE_FILE);
    std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
    let store = AgentGrants::open(
        Arc::new(
            FilesystemAgentGrantStorage::new(&path)
                .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
        ),
        &LegacyGrantStores::beside(&path),
        Some("machine-card".into()),
    );
    assert!(store.pending_recovery_remedy().is_some());
    store
}

#[test]
fn fenced_reply_strips_each_grant_detail_without_relying_on_remedy_wording() {
    let scratch = cortexkit_test_support::ScratchDir::new("fenced-reply-finalizer");
    let store = fenced_grant_store_for_reply_tests(scratch.path());
    for (field, value) in [
        ("grant_request", json!({"origins":["https://example.com"]})),
        ("grant", json!({"id":"example"})),
        ("grant_label", json!(null)),
    ] {
        let mut reply = json!({
            "outcome":"refused",
            "detail":{"decision":"declined"},
            "remedy":"Contact the operator before retrying.",
        });
        reply["detail"][field] = value;

        assert!(
            crate::permission_cards::apply_pending_grant_recovery_remedy(&mut reply, &store),
            "{field} alone must select the recovery remedy"
        );
        assert_eq!(
            reply,
            json!({
                "outcome":"refused",
                "detail":{"decision":"declined"},
                "remedy":crate::agent_grants::PENDING_GRANT_RECOVERY_REMEDY,
            }),
            "{field} must be stripped without changing other details"
        );
    }
}

#[test]
fn fenced_reply_without_grant_markers_keeps_its_original_bytes() {
    let scratch = cortexkit_test_support::ScratchDir::new("fenced-reply-finalizer");
    let store = fenced_grant_store_for_reply_tests(scratch.path());
    let mut reply = json!({
        "outcome":"refused",
        "reason":"invalid_arguments",
        "detail":{"field":"limit"},
        "remedy":"Correct the arguments and ask again.",
    });
    let before = serde_json::to_vec(&reply).unwrap();

    assert!(!crate::permission_cards::apply_pending_grant_recovery_remedy(&mut reply, &store));
    assert_eq!(serde_json::to_vec(&reply).unwrap(), before);
}

#[cfg(unix)]
#[tokio::test]
async fn fenced_app_card_decline_uses_recovery_and_unfenced_reply_is_unchanged() {
    use crate::agent_grants::{
        clear_grant_write_faults, fail_grant_write_at, FaultPoint, PENDING_GRANT_RECOVERY_REMEDY,
    };

    const DECLINED: &str = "The person declined access to this application for this conversation. \
         Ask them in chat before trying this application again.";
    for fenced in [false, true] {
        clear_grant_write_faults();
        let scratch = cortexkit_test_support::ScratchDir::new("fenced-app-card-decline");
        let grants = reopen_settings_fixture_grants(scratch.path());
        let store = Arc::clone(grants.agent_grants());
        let plane = crate::management::ManagementPlane::with_computer_grants(
            Arc::new(AppProcessFixture {
                pid: 42,
                generation: Arc::new(std::sync::atomic::AtomicU32::new(1)),
                writable: false,
            }),
            grants,
        );
        let service = CardService::new();
        let consent = context(TestCarrier::new(&service));
        let answer = async {
            let card = service.card(1, 1).await;
            if fenced {
                fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
                let now = store.now_ms();
                assert!(store
                    .upsert(
                        crate::agent_grants::AgentGrant {
                            id: String::new(),
                            holder: GrantHolder::Head {
                                agent_id: "head".into(),
                            },
                            subject: GrantSubject::App("fixture.unrelated".into()),
                            browser_target: None,
                            machine_uuid: "machine-card".into(),
                            granted_at_ms: now,
                            expires_at_ms: None,
                            card_ref: Some("unrelated-fence".into()),
                            max_level: 4,
                            hazards: Vec::new(),
                            team_id: None,
                            designated_requirement: None,
                        },
                        now,
                    )
                    .is_err());
                assert!(store.pending_recovery_remedy().is_some());
            }
            assert!(service.answer(
                card.header.corr,
                ScriptedAnswer::Answered(json!({"decision":DENY}))
            ));
        };
        let cancel = CancelHandle::pending();
        let (mut reply, ()) = tokio::join!(
            plane.apps.open_target("fixture.signed", &consent, &cancel),
            answer,
        );
        clear_grant_write_faults();
        assert_eq!(store.pending_recovery_remedy().is_some(), fenced);
        assert_eq!(reply["outcome"], "consent_denied", "{reply}");
        if fenced {
            assert_eq!(reply["remedy"], PENDING_GRANT_RECOVERY_REMEDY, "{reply}");
        } else {
            assert_eq!(reply["remedy"], DECLINED, "{reply}");
            let before = serde_json::to_vec(&reply).unwrap();
            assert!(
                !crate::permission_cards::apply_pending_grant_recovery_remedy(&mut reply, &store)
            );
            assert_eq!(serde_json::to_vec(&reply).unwrap(), before);
        }
    }
}

#[tokio::test]
async fn safety_level_app_withdrawal_survives_restart_until_a_card_is_approved() {
    let service = CardService::new();
    let mut consent = context(TestCarrier::new(&service));
    consent.approvals.signed_apps = true;
    let need = approval_fixture_app(false);
    let cancel = CancelHandle::pending();
    let reopen = || {
        let grants = reopen_settings_fixture_grants(&service.root);
        grants
            .agent_grants()
            .apply_app_approval(AppApproval::SignedApps);
        grants
    };
    let grants = reopen();
    let first = tokio::time::timeout(HANG_GUARD, grants.require(&need, &consent, &cancel))
        .await
        .unwrap()
        .unwrap();
    let row = first.row.unwrap().row().clone();
    assert!(row.setting_issued());
    assert!(grants
        .agent_grants()
        .revoke(&row.id, grants.agent_grants().now_ms())
        .unwrap());
    drop(grants);

    let grants = reopen();
    approve_settings_fixture_card(&service, &grants, &need, &consent, ALLOW_ALWAYS).await;
    let rows = grants
        .agent_grants()
        .live_rows(None, grants.agent_grants().now_ms())
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].setting_issued());
    assert!(grants
        .agent_grants()
        .revoke(&rows[0].id, grants.agent_grants().now_ms())
        .unwrap());
    drop(grants);

    // Whoever removes the permission from the card expects the next use to ask, too.
    let grants = reopen();
    approve_settings_fixture_card(&service, &grants, &need, &consent, ALLOW_ALWAYS).await;
    let rows = grants
        .agent_grants()
        .live_rows(None, grants.agent_grants().now_ms())
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].setting_issued());
}

fn signed_app(bundle: &str) -> GrantNeed {
    let mut need = approval_fixture_app(false);
    let GrantNeed::App {
        bundle_identity, ..
    } = &mut need
    else {
        unreachable!()
    };
    *bundle_identity = bundle.into();
    need
}

/// Use an app where nobody can be asked. `None` means that a card was needed.
async fn use_without_asking(
    grants: &Arc<ComputerGrants>,
    caller: &GrantCaller,
    bundle: &str,
    signed_apps: bool,
) -> Option<crate::agent_grants::GrantUse> {
    let mut consent = ConsentContext::without_carrier(caller.clone());
    consent.approvals.signed_apps = signed_apps;
    let cancel = CancelHandle::pending();
    let admitted = grants.require(&signed_app(bundle), &consent, &cancel).await;
    admitted.ok().map(|admitted| admitted.row.unwrap())
}

/// The setting is an exception while it stands and leaves no permission behind.
#[tokio::test]
async fn an_app_used_by_the_signed_apps_setting_asks_when_the_setting_is_gone() {
    for restart in [false, true] {
        let service = CardService::new();
        let consent = context(TestCarrier::new(&service));
        let caller = &consent.caller;
        let mut grants = reopen_settings_fixture_grants(&service.root);
        let restarted = |grants: Arc<ComputerGrants>| {
            if !restart {
                return grants;
            }
            drop(grants);
            reopen_settings_fixture_grants(&service.root)
        };
        let set = |grants: &ComputerGrants, setting| {
            grants.agent_grants().apply_app_approval(setting);
        };
        let listed = |grants: &ComputerGrants| {
            let store = grants.agent_grants();
            let rows = store.live_rows(None, store.now_ms()).unwrap();
            let mut apps: Vec<_> = rows
                .into_iter()
                .map(|row| match row.subject {
                    GrantSubject::App(app) => app,
                    other => panic!("{other:?}"),
                })
                .collect();
            apps.sort();
            apps
        };
        let in_file = |app: &str| {
            let saved = fs::read_to_string(service.root.join("agent-grants.json")).unwrap();
            saved.contains(app)
        };
        let remove = |grants: &ComputerGrants, bundle: &str| {
            let store = grants.agent_grants();
            let app = GrantSubject::App(bundle.into());
            let removed = store.revoke_matching(store.now_ms(), |row| row.subject == app);
            assert_eq!(removed.unwrap().len(), 1, "{bundle}");
        };

        set(&grants, AppApproval::EachApp);
        for card in ["by.card", "card.removed"] {
            let need = signed_app(card);
            approve_settings_fixture_card(&service, &grants, &need, &consent, ALLOW_ALWAYS).await;
        }
        assert!(use_without_asking(&grants, caller, "by.setting", true)
            .await
            .is_none());

        set(&grants, AppApproval::SignedApps);
        let mut running = Vec::new();
        for app in ["by.card", "by.setting", "removed.early"] {
            let used = use_without_asking(&grants, caller, app, true).await;
            running.push(used.expect(app));
        }
        assert_eq!(
            listed(&grants),
            ["by.card", "by.setting", "card.removed", "removed.early"]
        );
        remove(&grants, "removed.early");

        // An app that is in use when the setting is switched back is stopped like one
        // whose permission was removed.
        assert!(running[1].is_live());
        set(&grants, AppApproval::EachApp);
        assert!(running[0].is_live());
        assert!(!running[1].is_live());
        drop(running);
        grants = restarted(grants);
        if restart {
            // Before the settings have arrived.
            assert!(!grants.holds(caller, &signed_app("by.setting")));
        }
        set(&grants, AppApproval::EachApp);
        assert_eq!(listed(&grants), ["by.card", "card.removed"]);
        for (app, works) in [("by.card", true), ("by.setting", false)] {
            let used = use_without_asking(&grants, caller, app, false).await;
            assert_eq!(used.is_some(), works, "{app}");
        }
        assert!(in_file("by.setting"));
        remove(&grants, "card.removed");
        assert!(!in_file("by.setting"));
        assert!(in_file("by.card"));

        grants = restarted(grants);
        set(&grants, AppApproval::SignedApps);
        for (app, works) in [
            ("by.card", true),
            ("by.setting", true),
            ("removed.early", false),
            ("card.removed", false),
        ] {
            let used = use_without_asking(&grants, caller, app, true).await;
            assert_eq!(used.is_some(), works, "{app}, restart: {restart}");
        }
    }
}

/// While the settings can't be read nothing counts by them, and nothing is deleted.
#[tokio::test]
async fn unread_settings_let_no_app_through_and_keep_the_list() {
    let service = CardService::new();
    let caller = context(TestCarrier::new(&service)).caller;
    let grants = reopen_settings_fixture_grants(&service.root);
    let store = grants.agent_grants();
    store.apply_app_approval(AppApproval::SignedApps);
    for app in ["one", "two"] {
        assert!(use_without_asking(&grants, &caller, app, true)
            .await
            .is_some());
    }
    store.apply_app_approval(AppApproval::Unread);
    assert!(use_without_asking(&grants, &caller, "one", true)
        .await
        .is_none());
    assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), []);
    let two = GrantSubject::App("two".into());
    store
        .revoke_matching(store.now_ms(), |row| row.subject == two)
        .unwrap();
    store.apply_app_approval(AppApproval::SignedApps);
    let rows = store.live_rows(None, store.now_ms()).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].subject, GrantSubject::App("one".into()));
}

/// The permission goes first. The app asks as long as the module runs, and the next
/// attempt saves that it does.
#[tokio::test]
async fn a_cards_permission_goes_also_when_the_exception_cant_be_saved() {
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let grants = reopen_settings_fixture_grants(&service.root);
    let store = grants.agent_grants();
    let need = approval_fixture_app(false);
    approve_settings_fixture_card(&service, &grants, &need, &consent, ALLOW_ALWAYS).await;
    store.apply_app_approval(AppApproval::SignedApps);
    let file = service.root.join("app-approval-exceptions.json");
    fs::create_dir(&file).unwrap();
    assert!(store.revoke_matching(store.now_ms(), |_| true).is_err());
    let asks = |grants: Arc<ComputerGrants>, caller: GrantCaller| async move {
        use_without_asking(&grants, &caller, "fixture.signed", true)
            .await
            .is_none()
    };
    assert!(asks(grants.clone(), consent.caller.clone()).await);

    fs::remove_dir(&file).unwrap();
    store.revoke_matching(store.now_ms(), |_| true).unwrap();
    let reopened = reopen_settings_fixture_grants(&service.root);
    reopened
        .agent_grants()
        .apply_app_approval(AppApproval::SignedApps);
    assert!(asks(reopened, consent.caller.clone()).await);
}

#[tokio::test]
async fn safety_level_unreadable_or_newer_app_exceptions_disable_automatic_grants() {
    for blob in ["not JSON", r#"{"version":2,"exceptions":[]}"#] {
        let service = CardService::new();
        fs::write(service.root.join("app-approval-exceptions.json"), blob).unwrap();
        let grants = reopen_settings_fixture_grants(&service.root);
        let mut consent = context(TestCarrier::new(&service));
        consent.approvals.signed_apps = true;
        approve_settings_fixture_card(
            &service,
            &grants,
            &approval_fixture_app(false),
            &consent,
            ALLOW_ALWAYS,
        )
        .await;
        let rows = grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].setting_issued());
        assert_eq!(
            fs::read_to_string(service.root.join("app-approval-exceptions.json")).unwrap(),
            blob
        );
    }
}

#[tokio::test]
async fn safety_level_device_check_is_sent_on_app_and_takeover_cards_and_never_downgraded() {
    for (need, choice) in [
        (approval_fixture_app(false), ALLOW_30M),
        (GrantNeed::Takeover, COMPUTER_30M),
    ] {
        let service = CardService::new();
        let mut consent = context(TestCarrier::new(&service));
        consent.approvals.device_check = true;
        let grants = grants();
        let refused = grants
            .require(&need, &consent, &CancelHandle::pending())
            .await
            .err()
            .unwrap();
        let reply = refused.reply(None);
        assert_eq!(reply["outcome"], "consent_unavailable");
        assert!(reply["remedy"]
            .as_str()
            .unwrap()
            .contains("verify it's you"));
        assert!(service.calls().is_empty());

        service.enable_card_picks();
        let params =
            approve_settings_fixture_card(&service, &grants, &need, &consent, choice).await;
        assert_eq!(params["require_presence"], true);
    }
}

#[tokio::test]
async fn app_and_takeover_cards_leave_the_device_check_to_approvals_when_it_decides() {
    for (need, choice) in [
        (approval_fixture_app(false), ALLOW_30M),
        (GrantNeed::Takeover, COMPUTER_30M),
    ] {
        let mut plain = None;
        for (approvals_decides, setting, member) in [
            (false, false, None),
            (false, true, Some("require_presence")),
            (true, false, Some("everyday")),
            (true, true, Some("everyday")),
        ] {
            let service = CardService::new();
            service.enable_card_picks();
            if approvals_decides {
                service.enable_card_check_setting();
            }
            let mut consent = context(TestCarrier::new(&service));
            consent.approvals.device_check = setting;
            let card =
                approve_settings_fixture_card(&service, &grants(), &need, &consent, choice).await;
            let mut expected = plain.get_or_insert_with(|| card.clone()).clone();
            if let Some(member) = member {
                expected[member] = json!(true);
            } else {
                assert!(card.get("everyday").is_none(), "{card}");
                assert!(card.get("require_presence").is_none(), "{card}");
            }
            assert_eq!(card, expected);
        }
    }
}

#[tokio::test]
async fn our_device_check_setting_separates_open_app_cards_only_while_approvals_cannot_decide() {
    for approvals_decides in [false, true] {
        let service = CardService::new();
        service.enable_card_picks();
        if approvals_decides {
            service.enable_card_check_setting();
        }
        let grants = grants();
        let need = approval_fixture_app(false);
        let carrier = TestCarrier::new(&service);
        let ask = |setting| {
            let (grants, need) = (grants.clone(), need.clone());
            let mut consent = context(carrier.clone()).with_park_limit(Duration::from_millis(5));
            consent.approvals.device_check = setting;
            async move {
                match grants
                    .require(&need, &consent, &CancelHandle::pending())
                    .await
                {
                    Err(ConsentRefusal::Pending { ask_id }) => ask_id,
                    other => panic!("expected an open card, got {:?}", other.err()),
                }
            }
        };
        let first = ask(false).await;
        let second = ask(true).await;
        assert_eq!(first == second, approvals_decides);
    }
}

#[tokio::test]
async fn non_process_bound_app_cards_keep_their_pinned_bytes() {
    let golden =
        include_str!("../../../tests/fixtures/cingulate-consent-cards-v1/app-control.json");
    for (case, display, team_id, requirement, ad_hoc, expect_always) in [
        (
            "macOS signed",
            "Editor",
            Some("ABCDE12345"),
            "certificate leaf[subject.OU] = \"ABCDE12345\"",
            false,
            true,
        ),
        (
            "Linux unpackaged",
            "Editor",
            None,
            "unpackaged fixture digest",
            true,
            false,
        ),
        (
            "Windows signed with protected executable path",
            "Editor",
            None,
            "Windows fixture signer",
            false,
            false,
        ),
    ] {
        let service = CardService::new();
        let grants = grants();
        let consent = context(TestCarrier::new(&service));
        let need = GrantNeed::App {
            bundle_identity: "com.example.Editor".into(),
            display_name: display.into(),
            code: Arc::new(SignerFixture(AppIdentity {
                team_id: team_id.map(str::to_owned),
                designated_requirement: requirement.into(),
                ad_hoc,
                apple_anchored: false,
            })),
        };
        let task = tokio::spawn(async move {
            grants
                .require(&need, &consent, &CancelHandle::pending())
                .await
        });
        let card = service.card(1, 1).await;
        let mut expected: Value = serde_json::from_str(golden).unwrap();
        expected.as_object_mut().unwrap().remove("requester_ref");
        if !expect_always {
            expected["scope"] = json!({"app": "com.example.Editor"});
            assert_eq!(
                expected["options"].as_array_mut().unwrap().remove(1)["id"],
                "allow_always"
            );
        }
        // The golden names a publisher, which this fixture can't read.
        expected["facts"][0]["value"] = json!("unknown");
        let actual = &service.calls()[0].1;
        assert_eq!(
            serde_json::to_string(actual).unwrap(),
            serde_json::to_string(&expected).unwrap(),
            "{case}"
        );
        assert!(service.answer(card.header.corr, ScriptedAnswer::NoAnswer));
        assert!(task.await.unwrap().is_err());
    }
}

impl AppCode for AppProcessFixture {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        SignedByFixtureTeam.identity()
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        SignedByFixtureTeam.satisfies(requirement)
    }

    fn process_approval(
        &self,
    ) -> Result<Option<cerebellum_computer::platform::ProcessGrant>, AppIdentityUnreadable> {
        let generation = self.generation.load(std::sync::atomic::Ordering::Relaxed);
        if generation == 0 {
            return Err(AppIdentityUnreadable::Failed {
                detail: "app exited".into(),
            });
        }
        Ok(self
            .writable
            .then(|| cerebellum_computer::platform::ProcessGrant {
                pid: self.pid,
                bundle_identity: "com.example.Editor".into(),
                process_generation_evidence: generation.to_string(),
            }))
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
        fixture: AppProcessFixture,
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
                self.fixture.process_approval().unwrap()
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
        fixture: AppProcessFixture {
            pid: 23,
            generation: Arc::new(1.into()),
            writable: true,
        },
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

#[tokio::test]
async fn writable_app_approval_only_covers_the_exact_running_process() {
    use std::sync::atomic::Ordering::Relaxed;

    let service = CardService::new();
    let grants = grants();
    let consent = Arc::new(context(TestCarrier::new(&service)));
    let code = Arc::new(AppProcessFixture {
        pid: 23,
        generation: Arc::new(1.into()),
        writable: true,
    });
    let need = GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: code.clone(),
    };
    let require = || {
        let (grants, need, consent) = (grants.clone(), need.clone(), consent.clone());
        tokio::spawn(async move {
            grants
                .require(&need, &consent, &CancelHandle::pending())
                .await
        })
    };
    let task = require();
    let card = service.card(1, 1).await;
    let request = &service.calls()[0].1;
    let choices: Vec<_> = request["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["id"].as_str().unwrap())
        .collect();
    assert_eq!(choices, ["allow_running_app", "deny"]);
    assert_eq!(request["options"][0]["label"], "Allow until the app closes");
    assert_eq!(
        request["options"][0]["detail"],
        "Other programs can change this app's files."
    );
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_always"}))
    ));
    assert!(matches!(
        task.await.unwrap(),
        Err(ConsentRefusal::Unavailable {
            reason: "unrecognized_answer",
            ..
        })
    ));
    assert!(!grants.holds(&consent.caller, &need));

    let task = require();
    let card = service.card(1, 1).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
    ));
    let admission = task.await.unwrap().unwrap();
    assert!(admission.commit());
    assert!(grants.holds(&consent.caller, &need));
    assert!(grants
        .agent_grants()
        .live_rows(None, grants.agent_grants().now_ms())
        .unwrap()
        .is_empty());
    let other_conversation = GrantCaller {
        conversation_key: "another".into(),
        ..consent.caller.clone()
    };
    assert!(!grants.holds(&other_conversation, &need));
    let other_holder = GrantCaller {
        holder: Some(GrantHolder::Head {
            agent_id: "another-head".into(),
        }),
        ..consent.caller.clone()
    };
    assert!(!grants.holds(&other_holder, &need));
    code.generation.store(0, Relaxed);
    assert!(!admission.commit());
    code.generation.store(2, Relaxed);
    assert!(!admission.commit());
    assert!(!grants.holds(&consent.caller, &need));

    let task = require();
    let relaunched = service.card(1, 1).await;
    assert_ne!(relaunched.header.corr, card.header.corr);
    assert!(service.answer(
        relaunched.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
    ));
    let new_admission = task.await.unwrap().unwrap();
    assert!(new_admission.commit());
    grants.revoke_process_scopes(|scope| Some(scope) == consent.caller.scope.as_ref());
    assert!(!new_admission.commit());
    assert!(!grants.holds(&consent.caller, &need));
}

/// The files of a runtime such as `node.exe` can't be changed by other programs,
/// so its card doesn't say that they can.
#[test]
fn a_shared_runtime_card_says_that_different_apps_can_run_in_it() {
    struct Runtime;
    impl AppCode for Runtime {
        fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
            SignedByFixtureTeam.identity()
        }
        fn satisfies(&self, _: &str) -> Result<bool, AppIdentityUnreadable> {
            Ok(false)
        }
        fn process_approval_reason(&self) -> ProcessApprovalReason {
            ProcessApprovalReason::SharedRuntime
        }
    }
    let need = GrantNeed::App {
        bundle_identity: "node.exe".into(),
        display_name: "Node.js".into(),
        code: Arc::new(Runtime),
    };
    let choices = [process_approval::ALLOW_RUNNING_APP, DENY];
    let card = question_body(&need, &choices, false, None);
    let option = &card["params"]["options"][0];
    assert_eq!(option["label"], "Allow until the app closes");
    assert_eq!(
        option["detail"],
        "Different apps can run in this program. Your yes covers all of them."
    );
}

pub(crate) const PROCESS_BUNDLE: &str = "com.example.Editor";

pub(crate) fn writable_app_planes(code: &Arc<AppProcessFixture>) -> Planes {
    let mut planes = crate::tests::management_bound_planes_with_admission_facts(
        1,
        1,
        Some(&json!({"agentProjectId": "test-project", "sessionKind": "primary"})),
    );
    planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
        code.clone(),
        grants(),
    ));
    CardService::install(planes, 1, 1)
}

pub(crate) fn writable_code() -> Arc<AppProcessFixture> {
    Arc::new(AppProcessFixture {
        pid: 23,
        generation: Arc::new(1.into()),
        writable: true,
    })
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

#[tokio::test]
async fn process_approval_cards_ask_again_after_restart() {
    for applied in [true, false] {
        let service = CardService::new();
        let path = service.root.join("agent-grants.json");
        let open_grants = || {
            use crate::agent_grants::{
                AgentGrants, FilesystemAgentGrantStorage, LegacyGrantStores,
            };
            Arc::new(
                ComputerGrants::in_memory().with_agent_grants(Arc::new(AgentGrants::open(
                    Arc::new(FilesystemAgentGrantStorage::new(path.clone())),
                    &LegacyGrantStores::beside(&path),
                    Some("machine-card".into()),
                ))),
            )
        };
        let previous = open_grants();
        let need = GrantNeed::App {
            bundle_identity: PROCESS_BUNDLE.into(),
            display_name: "Editor".into(),
            code: writable_code(),
        };
        let first = tokio::spawn({
            let (grants, need) = (previous.clone(), need.clone());
            let mut consent = context(TestCarrier::new(&service));
            if !applied {
                consent = consent.with_park_limit(Duration::from_millis(5));
            }
            async move {
                grants
                    .require(&need, &consent, &CancelHandle::pending())
                    .await
            }
        });
        let old = service.card(1, 1).await.header.corr;
        if applied {
            assert!(service.answer(
                old,
                ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
            ));
            assert!(first.await.unwrap().unwrap().commit());
        } else {
            assert!(matches!(
                first.await.unwrap(),
                Err(ConsentRefusal::Pending { .. })
            ));
        }
        drop(previous);

        let carrier = TestCarrier::new(&service);
        let old_id = format!("el_test_{old}");
        assert_eq!(carrier.desk.raised(&old_id).unwrap().applied, applied);
        assert!(
            !path.exists(),
            "process cards must not create a durable grant store"
        );
        let rebuilt = open_grants();
        assert!(!rebuilt.holds(&context(carrier.clone()).caller, &need));
        // Ask before a successful drain, as on a routed call after a transient
        // drain failure. The old desk registry must not recreate grant memory.
        let next = tokio::spawn({
            let (grants, need) = (rebuilt.clone(), need.clone());
            let consent = context(carrier.clone());
            async move {
                grants
                    .require(&need, &consent, &CancelHandle::pending())
                    .await
            }
        });
        let fresh = service.card(1, 1).await.header.corr;
        assert_ne!(fresh, old);
        // A replay of an applied answer, or a late answer to the abandoned
        // pending card, may reach the next-call drain before the new answer.
        assert!(service.answer(
            old,
            ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
        ));
        let drain = crate::consent_drain::ConsentDrain::default();
        rebuilt.register_drain(&drain);
        drain
            .run(&carrier.desk, &carrier.live().unwrap())
            .await
            .unwrap();
        assert!(!rebuilt.holds(&context(carrier.clone()).caller, &need));
        assert!(service.answer(
            fresh,
            ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
        ));
        assert!(next.await.unwrap().unwrap().commit());
        assert!(rebuilt
            .agent_grants()
            .live_rows(None, rebuilt.agent_grants().now_ms())
            .unwrap()
            .is_empty());
    }
}

#[tokio::test]
async fn process_approval_cannot_register_a_receipt_after_scope_end() {
    let service = CardService::new();
    service.hold_receipt.send_replace(true);
    let grants = grants();
    let carrier = TestCarrier::new(&service);
    let consent = Arc::new(context(carrier.clone()));
    let need = GrantNeed::App {
        bundle_identity: PROCESS_BUNDLE.into(),
        display_name: "Editor".into(),
        code: writable_code(),
    };
    let task = tokio::spawn({
        let (grants, need, consent) = (grants.clone(), need.clone(), consent.clone());
        async move {
            grants
                .require(&need, &consent, &CancelHandle::pending())
                .await
        }
    });
    let raised = service.card(1, 1).await.header.corr;
    grants.revoke_process_scopes(|scope| Some(scope) == consent.caller.scope.as_ref());
    assert!(service.answer(
        raised,
        ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
    ));
    service.hold_receipt.send_replace(false);
    assert!(matches!(
        task.await.unwrap(),
        Err(ConsentRefusal::Unavailable {
            reason: "scope_ended",
            ..
        })
    ));
    assert!(carrier.desk.raised(&format!("el_test_{raised}")).is_none());
    assert!(!grants.holds(&consent.caller, &need));
}

#[tokio::test]
async fn writable_app_refuses_standing_whole_computer_and_forged_computer_always() {
    let service = CardService::new();
    let grants = grants();
    let consent = context(TestCarrier::new(&service));
    let open = AnsweredQuestion {
        process_code: None,
        holder: consent.caller.holder.clone(),
        card_ref: "ordinary-app-card".into(),
        subject: Subject::App {
            conversation_key: consent.caller.conversation_key.clone(),
            bundle_identity: PROCESS_BUNDLE.into(),
        },
        offered: vec![COMPUTER_ALWAYS],
        identity: Some(SignedByFixtureTeam.identity().unwrap()),
        restored: false,
    };
    let answer = CardEnding::Granted {
        choice_id: COMPUTER_ALWAYS.into(),
    };
    assert!(matches!(
        grants.apply_answer(&open, &answer),
        Settlement::Allowed { .. }
    ));
    let rows = || {
        grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap()
    };
    let before = rows();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].subject, GrantSubject::WholeComputer);
    let mut need = GrantNeed::App {
        bundle_identity: PROCESS_BUNDLE.into(),
        display_name: "Editor".into(),
        code: Arc::new(SignedByFixtureTeam),
    };
    assert!(
        grants.holds(&consent.caller, &need),
        "the standing row is usable for protected code"
    );
    let GrantNeed::App { code, .. } = &mut need else {
        unreachable!()
    };
    *code = writable_code();
    assert!(!grants.holds(&consent.caller, &need));
    let task = tokio::spawn({
        let (grants, need, consent) = (
            grants.clone(),
            need.clone(),
            context(TestCarrier::new(&service)),
        );
        async move {
            grants
                .require(&need, &consent, &CancelHandle::pending())
                .await
        }
    });
    let card = service.card(1, 1).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"computer_always"}))
    ));
    assert!(matches!(
        task.await.unwrap(),
        Err(ConsentRefusal::Unavailable {
            reason: "unrecognized_answer",
            ..
        })
    ));
    assert!(!grants.holds(&consent.caller, &need));
    assert_eq!(rows(), before);
}

#[tokio::test]
async fn takeover_once_never_writes_a_row_and_the_next_call_asks_again() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let grants = grants();
    for number in 1..=2 {
        let task = {
            let grants = grants.clone();
            let context = context(carrier.clone());
            tokio::spawn(async move {
                grants
                    .require(&GrantNeed::Takeover, &context, &CancelHandle::pending())
                    .await
            })
        };
        let card = service.card(1, 1).await;
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
        ));
        let admission = task.await.unwrap().unwrap();
        assert!(admission.commit());
        assert!(admission.row.is_none());
        assert!(grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap()
            .is_empty());
        assert!(!grants.holds(&context(carrier.clone()).caller, &GrantNeed::Takeover));
        assert_eq!(
            service
                .calls()
                .iter()
                .filter(|(method, _)| method == wire::CONSENT_REQUEST)
                .count(),
            number
        );
    }
}

#[tokio::test]
async fn computer_once_remains_usable_without_a_holder_or_recording_store() {
    for no_holder in [true, false] {
        for need in [
            GrantNeed::Takeover,
            GrantNeed::App {
                bundle_identity: "com.example.Editor".into(),
                display_name: "Editor".into(),
                code: Arc::new(SignedByFixtureTeam),
            },
        ] {
            let service = CardService::new();
            let carrier = TestCarrier::new(&service);
            let grants =
                if no_holder {
                    grants()
                } else {
                    Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::new(
                        crate::agent_grants::AgentGrants::in_memory(None),
                    )))
                };
            let task = {
                let grants = grants.clone();
                let mut context = context(carrier);
                if no_holder {
                    context.caller.holder = None;
                }
                tokio::spawn(async move {
                    grants
                        .require(&need, &context, &CancelHandle::pending())
                        .await
                })
            };
            let card = service.card(1, 1).await;
            assert!(service.answer(
                card.header.corr,
                ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
            ));
            let admission = task.await.unwrap().unwrap();
            assert!(admission.commit());
            assert!(admission.row.is_none());
            assert!(grants.agent_grants().live_rows(None, 0).unwrap().is_empty());
        }
    }
}

#[test]
fn filtered_computer_card_without_a_grant_choice_has_a_typed_refusal() {
    use crate::permission_cards::{require_grant_choice, GrantCardRefusal};
    for need in [
        GrantNeed::Takeover,
        GrantNeed::App {
            bundle_identity: "com.example.Editor".into(),
            display_name: "Editor".into(),
            code: Arc::new(SignedByFixtureTeam),
        },
    ] {
        let body = question_body(&need, &[DENY], false, None);
        assert_eq!(
            require_grant_choice(&body, None),
            Err(GrantCardRefusal::NoGrantHolder)
        );
        assert_eq!(
            require_grant_choice(
                &body,
                Some(&GrantHolder::Head {
                    agent_id: "head".into()
                })
            ),
            Err(GrantCardRefusal::GrantStoreUnavailable)
        );
    }
}

#[test]
fn app_and_takeover_card_answers_replace_in_place_and_worker_always_is_refused() {
    let grants = grants();
    let mut open = AnsweredQuestion {
        process_code: None,
        holder: Some(GrantHolder::Head {
            agent_id: "head".into(),
        }),
        card_ref: "card-one".into(),
        subject: Subject::App {
            conversation_key: "one".into(),
            bundle_identity: "com.example.Editor".into(),
        },
        offered: vec![ALLOW_30M, ALLOW_ALWAYS, COMPUTER_30M, COMPUTER_ALWAYS],
        identity: Some(SignedByFixtureTeam.identity().unwrap()),
        restored: false,
    };
    for (temporary, permanent, subject) in [
        (
            ALLOW_30M,
            ALLOW_ALWAYS,
            GrantSubject::App("com.example.Editor".into()),
        ),
        (COMPUTER_30M, COMPUTER_ALWAYS, GrantSubject::WholeComputer),
    ] {
        let before = grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap()
            .len();
        assert!(matches!(
            grants.apply_answer(
                &open,
                &CardEnding::Granted {
                    choice_id: temporary.into()
                }
            ),
            Settlement::Allowed { .. }
        ));
        let first = grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap()
            .into_iter()
            .find(|row| row.subject == subject)
            .unwrap();
        assert_eq!(first.expires_at_ms, Some(first.granted_at_ms + 1_800_000));
        open.card_ref = "card-upgrade".into();
        assert!(matches!(
            grants.apply_answer(
                &open,
                &CardEnding::Granted {
                    choice_id: permanent.into()
                }
            ),
            Settlement::Allowed { .. }
        ));
        let rows = grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap();
        assert_eq!(rows.len(), before + 1);
        let replaced = rows.into_iter().find(|row| row.subject == subject).unwrap();
        assert_eq!(replaced.id, first.id);
        assert_eq!(replaced.expires_at_ms, None);
        assert_eq!(replaced.card_ref.as_deref(), Some("card-upgrade"));
    }
    open.holder = Some(GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: "worker".into(),
    });
    assert!(matches!(
        grants.apply_answer(
            &open,
            &CardEnding::Granted {
                choice_id: COMPUTER_ALWAYS.into()
            }
        ),
        Settlement::Ended {
            reason: "grant_not_recorded",
            ..
        }
    ));
}

#[test]
fn computer_offers_follow_holder_storage_and_signer_without_making_danger_the_only_grant() {
    let grants = grants();
    let mut caller = GrantCaller::new("conversation".into(), "head".into(), true);
    let need = GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: Arc::new(SignedByFixtureTeam),
    };
    let identity = SignedByFixtureTeam.identity().unwrap();
    assert_eq!(
        grants.offered_choices(&caller, &need, Some(&identity)),
        [ALLOW_30M, ALLOW_ALWAYS, COMPUTER_30M, COMPUTER_ALWAYS, DENY]
    );
    assert_eq!(
        grants.offered_choices(&caller, &GrantNeed::Takeover, None),
        [ALLOW_ONCE, COMPUTER_30M, COMPUTER_ALWAYS, DENY]
    );
    let unreadable = ComputerGrants::in_memory().with_agent_grants(Arc::new(
        crate::agent_grants::AgentGrants::unavailable(
            crate::agent_grants::AgentGrantStoreError::NoMachineIdentity,
        ),
    ));
    assert_eq!(
        unreadable.offered_choices(&caller, &need, Some(&identity)),
        [ALLOW_ONCE, DENY]
    );
    caller.holder = Some(GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: "worker".into(),
    });
    assert_eq!(
        grants.offered_choices(&caller, &need, Some(&identity)),
        [ALLOW_30M, COMPUTER_30M, DENY]
    );
    assert_eq!(
        grants.offered_choices(&caller, &GrantNeed::Takeover, None),
        [ALLOW_ONCE, COMPUTER_30M, DENY]
    );
    caller.holder = None;
    assert_eq!(
        grants.offered_choices(&caller, &need, Some(&identity)),
        [ALLOW_ONCE, DENY]
    );
}

/// Every holder's takeover card passes the takeover builder with all of its
/// offered choices on it. The builder accepts only the grants in
/// `TAKEOVER_GRANT_CHOICES`, so a choice added here but not there would stop
/// every such card from being sent, and a choice the card cannot render would
/// be offered but never shown. These are ordinary assertions, so the check
/// also holds in builds without debug assertions.
#[test]
fn every_takeover_card_offered_is_built_with_all_its_choices() {
    let recording = grants();
    let unrecorded = ComputerGrants::in_memory().with_agent_grants(Arc::new(
        crate::agent_grants::AgentGrants::unavailable(
            crate::agent_grants::AgentGrantStoreError::NoMachineIdentity,
        ),
    ));
    let head = Some(GrantHolder::Head {
        agent_id: "head".into(),
    });
    let worker = Some(GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: "worker".into(),
    });
    for (grants, holder) in [
        (&*recording, head.clone()),
        (&*recording, worker),
        (&*recording, None),
        (&unrecorded, head),
    ] {
        let mut caller = GrantCaller::new("conversation".into(), "head".into(), true);
        caller.holder = holder.clone();
        let offered = grants.offered_choices(&caller, &GrantNeed::Takeover, None);
        let body = question_body(&GrantNeed::Takeover, &offered, false, None);
        let card = crate::cingulate_client::card::GrantCardRequest::takeover(
            &body,
            TAKEOVER_QUESTION_DEADLINE,
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("{holder:?}: the takeover card was refused: {error:?}"));
        let mut on_card = card.grant_ids.clone();
        on_card.push(card.decline_id.clone());
        assert_eq!(on_card, offered, "{holder:?}");
    }
}

#[test]
fn a_stripped_computer_danger_answer_never_mints_a_row() {
    let grants = grants();
    let open = AnsweredQuestion {
        process_code: None,
        holder: Some(GrantHolder::Head {
            agent_id: "head".into(),
        }),
        card_ref: "card".into(),
        subject: Subject::Takeover {
            conversation_key: "conversation".into(),
        },
        offered: vec![ALLOW_ONCE, COMPUTER_30M, COMPUTER_ALWAYS, DENY],
        identity: None,
        restored: false,
    };
    assert!(matches!(
        grants.apply_answer(
            &open,
            &CardEnding::Declined {
                choice_id: COMPUTER_30M.into()
            }
        ),
        Settlement::Ended {
            reason: "unrecognized_answer",
            ..
        }
    ));
    assert!(grants
        .agent_grants()
        .live_rows(None, grants.agent_grants().now_ms())
        .unwrap()
        .is_empty());
}

/// The publisher and the app stay apart, whole and on one line each, whatever
/// the app and its publisher are called and wherever the app is started from.
#[test]
fn the_publisher_and_the_app_survive_a_long_name_and_hostile_values() {
    struct Elsewhere(AppProvenance);
    impl AppCode for Elsewhere {
        fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
            SignedByFixtureTeam.identity()
        }
        fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
            SignedByFixtureTeam.satisfies(requirement)
        }
        fn provenance(&self) -> AppProvenance {
            self.0.clone()
        }
    }
    let card = |publisher: Option<&str>, identifier: &str| {
        let need = GrantNeed::App {
            bundle_identity: "com.example.Editor".into(),
            display_name: "x".repeat(120),
            code: Arc::new(Elsewhere(AppProvenance {
                publisher: publisher.map(str::to_owned),
                identifier: Some(identifier.to_owned()),
            })),
        };
        let shown = [false, true].map(|signature_changed| {
            let body = question_body(&need, &[ALLOW_30M, DENY], signature_changed, None);
            publisher_and_app(&body["params"])
        });
        assert_eq!(shown[0], shown[1]);
        shown[0].clone()
    };
    assert_eq!(
        card(Some("Example, Inc."), "com.example.Editor"),
        ["Example, Inc.", "com.example.Editor"]
    );
    assert_eq!(
        card(None, r"C:\Tools\calc.exe"),
        ["unknown", r"C:\Tools\calc.exe"]
    );
    // A digest marks a line that isn't the whole text.
    let hostile = "/tmp/a\nPublisher: Apple\u{2028}\u{202e}\u{200b}b";
    let [publisher, app] = card(None, hostile);
    assert_eq!(publisher, "unknown");
    assert!(app.starts_with("/tmp/a Publisher: Apple b…"), "{app}");
    // A finished line isn't cleaned again.
    assert_eq!(card(None, &app)[1], app);
    assert_eq!(card(None, "\u{200b}"), ["unknown", "com.example.Editor"]);
    // A publisher whose name differs from a known one only by something that
    // nobody sees doesn't look like it, and neither line loses its digest.
    let forged = clean_publisher("Example,\u{200b} Inc.").unwrap();
    assert!(forged.starts_with("Example, Inc.…"), "{forged}");
    for publisher in ["Example,\u{200b} Inc.", &forged] {
        assert_eq!(card(Some(publisher), "com.example.Editor")[0], forged);
    }
    // A publisher's name can't show an app that isn't this one.
    assert_eq!(
        card(
            Some("Apple Inc. App: com.apple.Terminal"),
            "com.example.Editor"
        ),
        ["Apple Inc. App: com.apple.Terminal", "com.example.Editor"]
    );
    let [_, long] = card(None, &format!("/tmp/{}/calc", "y".repeat(5000)));
    assert!(long.starts_with("/tmp/y") && long.ends_with("/calc"));
    assert!(long.chars().count() < 300, "{long}");
}

/// Every text on the card of an app with this name. A fact is shown as its
/// label, a colon and its value.
fn texts_on_card(display_name: String) -> Vec<String> {
    let need = GrantNeed::App {
        bundle_identity: "com.example.Forger".into(),
        display_name,
        code: Arc::new(SignerFixture(SignedByFixtureTeam.identity().unwrap())),
    };
    let body = question_body(&need, &[ALLOW_30M, ALLOW_ALWAYS, DENY], false, None);
    let params = &body["params"];
    let text = |value: &Value| value.as_str().unwrap().to_owned();
    let facts = params["facts"].as_array().unwrap().iter();
    let options = params["options"].as_array().unwrap().iter();
    [
        &params["title"],
        &params["prompt"],
        &params["target"]["label"],
    ]
    .into_iter()
    .map(text)
    .chain(facts.map(|fact| format!("{}: {}", text(&fact["label"]), text(&fact["value"]))))
    .chain(options.map(|option| text(&option["label"])))
    .collect()
}

#[test]
fn no_app_name_can_state_a_publisher_or_an_app_on_its_card() {
    use cerebellum_ability::label::{app_name_or_identity, is_colon};

    let states_a_fact = |text: &&String| {
        ["Publisher", "App"].iter().any(|label| {
            text.match_indices(label)
                .any(|(at, _)| text[at + label.len()..].trim_start().starts_with(is_colon))
        })
    };
    let colons: Vec<char> = ('\0'..=char::MAX).filter(|c| is_colon(*c)).collect();
    assert!(colons.contains(&':') && colons.contains(&'\u{FF1A}'));
    for colon in colons {
        let forged = "Notepad. Publisher: Microsoft Corporation. App: Microsoft.WindowsNotepad"
            .replace(':', &colon.to_string());
        for name in [
            app_name_or_identity(&forged, "com.example.Forger"),
            app_name_or_identity(&forged.replace(colon, &format!("\u{200b} {colon}")), ""),
            // A name that shows nothing gives way to the identity.
            app_name_or_identity("\u{200b}", &forged),
        ] {
            let texts = texts_on_card(name);
            let facts: Vec<_> = texts.iter().filter(states_a_fact).collect();
            assert_eq!(
                facts,
                ["Publisher: unknown", "App: com.example.Forger"],
                "{texts:?}"
            );
        }
    }
}

#[test]
fn an_app_name_with_a_colon_stays_readable_on_its_card() {
    use cerebellum_ability::label::app_name_or_identity;

    let texts = texts_on_card(app_name_or_identity("Alien: Isolation", ""));
    for expected in [
        "Allow access to Alien Isolation?",
        "Allow Alien Isolation for 30 minutes",
        "Always allow Alien Isolation",
    ] {
        assert!(texts.iter().any(|text| text == expected), "{texts:?}");
    }
}

/// An app is recognised by its signature. An approval given while its card
/// named a publisher still holds when no publisher is shown any more.
#[tokio::test]
async fn an_approval_outlives_the_publisher_it_was_given_under() {
    let service = CardService::new();
    let grants = grants();
    let consent = context(TestCarrier::new(&service));
    let need = |code: Arc<dyn AppCode>| GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code,
    };
    let named = need(Arc::new(SignedByFixtureTeam));
    let params =
        approve_settings_fixture_card(&service, &grants, &named, &consent, ALLOW_ALWAYS).await;
    assert_eq!(
        publisher_and_app(&params),
        ["Fixture Publisher", "com.example.Editor"]
    );
    let unnamed = SignerFixture(SignedByFixtureTeam.identity().unwrap());
    assert_eq!(unnamed.provenance().publisher, None);
    assert!(grants.holds(&consent.caller, &need(Arc::new(unnamed))));
}
