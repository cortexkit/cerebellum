use super::*;
use crate::{
    ability_grants::{turn_on::AbilityVersion, AppReach, GrantRow, MacosIdentity, Picks, Reach},
    ability_runtime::{test_guest::scripted, Failure, Progress},
    computer_capability,
    computer_grants::{GrantNeed, SignedByFixtureTeam},
    computer_grants_wire_tests::drain_call,
    desktop_tests::turn_stop_driver,
    journal::call_records::CallRecords,
    TerminalArbiter,
};
use cerebellum_ability_service::for_tests::runtime::bridge::Invocation;
use cerebellum_computer::{
    app_state::source::{
        AppStateReadError, AppStateSource, ElementActionError, ElementHandle, RawAppState,
        ReadBounds,
    },
    platform::ProcessGrant,
};
use cerebellum_desktop::for_tests::root::ComputerPlaneFixture;
use std::time::Duration;
use tokio::time::Instant;

const APP: &str = "com.example.Editor";
const APP_REQUEST: (u16, u32, u64) = (7, 1, 42);

struct NoFocusedField;

impl AppStateSource for NoFocusedField {
    fn read_app_state(
        &self,
        _: &ProcessGrant,
        _: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        Ok(RawAppState {
            roots: Vec::new(),
            focused: None,
            unreadable_subtrees: 0,
            limits_hit: Default::default(),
        })
    }

    fn focused_element(
        &self,
        _: &ProcessGrant,
    ) -> Result<Option<ElementHandle>, ElementActionError> {
        Ok(None)
    }
}

#[tokio::test]
async fn late_inner_app_approval_grants_access_without_executing_or_publishing() {
    for (choice, persists) in [("allow_30m", true), ("allow_once", false)] {
        let mut planes = crate::computer_consent_wire_tests::planes();
        Arc::make_mut(&mut planes.computer_admitted).insert("computer.keys".into());
        let sequence = Arc::new(turn_stop_driver::Sequence::default());
        let driver = sequence.clone();
        planes.computer_for_test = Some(Arc::new(
            computer_capability::ComputerPlane::with_synthetic_driver(move || {
                turn_stop_driver::Driver::scripted(driver.clone())
            })
            .with_permission_liveness(cerebellum_desktop::for_tests::permissions::live_for_test())
            .with_session_lock_for_test(Some(false))
            .with_app_state_source(Arc::new(NoFocusedField)),
        ));
        let (events, bus) = crate::event_publish::tests::publisher();
        let mut calls = CallRecords::in_memory();
        calls.events = events;
        planes.calls = Arc::new(calls);

        let (channel, epoch, correlation) = APP_REQUEST;
        let observation = CallObservation::new();
        let mut facts = planes.routes.get(channel, epoch).unwrap();
        facts.identity.witness = observation.dispatch.clone();
        let caller = PlaneCall::direct(&planes, &facts, APP_REQUEST, &observation.request)
            .computer_consent()
            .caller;
        let need = GrantNeed::App {
            bundle_identity: APP.into(),
            display_name: APP.into(),
            code: Arc::new(SignedByFixtureTeam),
        };
        let app = AppReach {
            title: "Editor".into(),
            macos: Some(MacosIdentity {
                bundle_id: APP.into(),
                team_id: Some("FIXTURE001".into()),
            }),
            linux: None,
            windows: None,
        };
        let store = Arc::new(AbilityGrants::in_memory());
        let row = GrantRow {
            agent_id: facts.identity.agent_project_id.clone(),
            ability: "@fixture/ability-editor".into(),
            reach: Reach {
                app_commands: vec![],
                apps: vec![app.clone()],
                sites: vec![],
                stores: vec![],
            },
            reach_digest: "sha256:test".into(),
            acts_allowed: true,
            picks: Picks {
                apps: vec![app.title],
                sites: vec![],
                stores: Default::default(),
            },
            granted_at_ms: 1,
            machine_uuid: None,
        };
        let snapshot = || store.snapshot(&row.agent_id, &row.ability).unwrap();
        assert!(store
            .compare_and_write(row.clone(), snapshot().stamp)
            .unwrap()
            .is_some());
        let deadline = Instant::now() + Duration::from_secs(5);
        let cancel = planes.cancellations.register(APP_REQUEST);
        let guard = InvocationGuard::bind(
            &store,
            &row,
            snapshot().stamp,
            AbilityVersion {
                ability: row.ability.clone(),
                reach: row.reach.clone(),
                reach_digest: row.reach_digest.clone(),
                acts: true,
            },
            Some(deadline),
            Some(cancel.handle().clone()),
        )
        .unwrap();
        let frame = crate::Frame::build(
            crate::FrameType::Request,
            crate::control_flags(),
            channel,
            epoch,
            correlation,
            b"{}".to_vec(),
        )
        .unwrap();
        let mut progress = Progress::default();
        let result = crate::computer_grants::tests::with_live(
            crate::call_context::CALL_KEY.scope(
                "pf:ability-inner-app".into(),
                crate::COMPUTER_CONSENT_PARK_LIMIT_FOR_TEST.scope(
                    Duration::from_millis(50),
                    crate::grant_enforcement::scope(
                        cancel.handle().clone(),
                        Invocation {
                            services: planes.ability_invocation(),
                            facts: &facts,
                            terminal: Arc::new(TerminalArbiter::new(frame)),
                            guard,
                            cancel: Some(cancel.handle().clone()),
                            deadline,
                            request: APP_REQUEST,
                            acts: true,
                        }
                        .run(
                            scripted(&[(
                                "computer",
                                json!({"action":"keys","target":APP,"keys":["a"]}),
                            )]),
                            "echo".into(),
                            json!({}),
                            &mut progress,
                        ),
                    ),
                ),
            ),
        )
        .await;
        let Err(Failure::Reply(mut reply)) = result else {
            panic!("the first acting block must wait for app consent: {result:?}");
        };
        assert_eq!(reply["outcome"], "consent_pending", "{reply}");
        progress.annotate_failure(&mut reply);
        assert_eq!(
            reply["ability_progress"],
            json!({"host_calls":1,"acted":false})
        );
        assert!(!planes
            .management
            .apps
            .computer_grants()
            .holds(&caller, &need));

        let service = planes.consent_test.as_ref().unwrap();
        let card = service.card(channel, epoch).await;
        assert!(service.answer(
            card.header.corr,
            crate::cingulate_client::ScriptedAnswer::Answered(json!({"decision":choice}),)
        ));
        drain_call(&planes, channel, epoch).await;
        crate::event_publish::tests::settle().await;
        assert_eq!(
            planes
                .management
                .apps
                .computer_grants()
                .holds(&caller, &need),
            persists
        );
        assert!(!observation.dispatch.committed());
        assert!(sequence.events.lock().unwrap().is_empty());
        assert!(!bus.writes.lock().unwrap().iter().any(|entry| matches!(
            entry.kind,
            crate::event_publish::Kind::LateResultReady { .. }
        )));
    }
}
