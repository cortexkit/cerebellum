use cerebellum::for_tests::abilities::readers::request;
use cerebellum::for_tests::{
    abilities::{
        abilities, abilities_mut,
        use_tool::{answer, Fixture, ABILITY_USE_CAPABILITY, AGENT, ASK, CALENDAR, CHANNEL},
    },
    route_terminal,
};
use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin},
    tokens::{Platform, Token},
};
use cerebellum_ability_service::{
    ability_source::SourceUnit,
    for_tests::ability::stores::{self, FakeStore},
};
use cerebellum_permissions::cingulate_client::{features::CingulateFeatures, wire, Reply};
use serde_json::json;
use std::sync::Arc;
use subc_protocol::FrameType;

mod native;
mod packaged;
mod permission_ended;
mod runner;

#[tokio::test]
async fn native_events_read_rechecks_its_original_grant_before_reading() {
    let mut fixture = Fixture::new(None);
    fixture.head();
    fixture.seed(AGENT);
    let abilities = abilities_mut(&mut fixture.planes);
    let store = abilities.ability_grants.as_ref().unwrap().clone();
    stores::before_read(Arc::get_mut(&mut abilities.abilities).unwrap(), move || {
        let mut row = store.snapshot(AGENT, CALENDAR).unwrap().row.unwrap();
        store.revoke(AGENT, CALENDAR).unwrap();
        row.picks
            .stores
            .insert(Token::Calendar.as_str().into(), vec!["first".into()]);
        let stamp = store.snapshot(AGENT, CALENDAR).unwrap().stamp;
        store.compare_and_write(row, stamp).unwrap().unwrap();
    });

    let (kind, reply) = fixture
        .call(
            CHANNEL,
            CALENDAR,
            "events.list",
            json!({"from_ms":0, "to_ms":60_000}),
            None,
        )
        .await;
    assert_eq!(kind, FrameType::Response);
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert!(
        fixture.source.steps.lock().unwrap().is_empty(),
        "the old picks must not reach the source"
    );
}

fn calendar_unit(fixture: &Fixture) -> &SourceUnit {
    stores::unit(&abilities(&fixture.planes).abilities, Token::Calendar).unwrap()
}

async fn hold_calendar(
    unit: &SourceUnit,
) -> cerebellum_ability_service::ability_source::SourceLease {
    unit.arrive_for_test(route_terminal(request(json!({}))))
        .unwrap()
        .wait()
        .await
        .unwrap()
}

fn regrant_first_calendar(fixture: &Fixture, ability: &str) {
    let store = fixture.store();
    let mut row = store.snapshot(AGENT, ability).unwrap().row.unwrap();
    let token = Token::Calendar.as_str();
    assert_eq!(row.picks.stores[token], ["second"]);
    store.revoke(AGENT, ability).unwrap().unwrap();
    row.picks.stores.insert(token.into(), vec!["first".into()]);
    store
        .compare_and_write(row, store.snapshot(AGENT, ability).unwrap().stamp)
        .unwrap()
        .unwrap();
}

async fn wait_for_queued_calendar(unit: &SourceUnit) {
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while !unit.has_users_for_test(2) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the ability read must queue behind the held calendar lease");
}

#[tokio::test]
async fn native_events_read_does_not_use_old_picks_after_its_lease_wait() {
    let fixture = Fixture::new(None);
    fixture.head();
    fixture.seed(AGENT);
    let unit = calendar_unit(&fixture);
    let lease = hold_calendar(unit).await;
    let call = fixture.call(
        CHANNEL,
        CALENDAR,
        "events.list",
        json!({"from_ms":0,"to_ms":60_000}),
        None,
    );
    tokio::pin!(call);
    tokio::select! {
        () = wait_for_queued_calendar(unit) => {},
        reply = &mut call => panic!("the call must wait on its lease: {reply:?}"),
    }
    regrant_first_calendar(&fixture, CALENDAR);
    drop(lease);

    let (kind, reply) = call.await;
    assert_eq!(kind, FrameType::Response);
    assert_eq!(reply["outcome"], "ability_grant_required", "{reply}");
    assert!(reply.get("ability_progress").is_none());
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[tokio::test]
async fn missing_or_unattested_agent_refuses_before_loading_grants() {
    for (flow, agent, delegates) in [
        (false, None, true),
        (true, Some(AGENT), false),
        (true, None, false),
    ] {
        let fixture = Fixture::new(None);
        fixture.bind(
            CHANNEL,
            "agent-admission",
            flow,
            agent,
            delegates,
            ABILITY_USE_CAPABILITY,
        );
        assert_eq!(
            fixture.calendar(None).await,
            json!({"outcome": "ability_agent_required"})
        );
        assert_eq!(fixture.store().load_count(), 0);
        assert_eq!(fixture.service.opens(), 0);
    }
}

#[tokio::test]
async fn flow_miss_has_settings_remedy_and_never_touches_a_source() {
    let fixture = Fixture::new(Some("permission_missing"));
    fixture.bind(
        CHANNEL,
        "delegated-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    let reply = fixture.calendar(None).await;
    assert_eq!(
        reply,
        json!({"outcome":"ability_grant_required", "remedy":"Turn on this ability in this Fonso's settings."})
    );
    assert!(fixture.source.steps.lock().unwrap().is_empty());
    assert_eq!(fixture.service.opens(), 0);
}

#[tokio::test]
async fn retired_ability_is_indistinguishable_from_an_unknown_ability() {
    let fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
    fixture.head();
    let (kind, reply) = fixture
        .call(
            CHANNEL,
            cerebellum_ability::package::MAIL_ADDRESS,
            "messages.list",
            json!({}),
            None,
        )
        .await;
    assert_eq!(kind, FrameType::Response);
    let expected = fixture
        .call(
            CHANNEL,
            "@example/ability-unknown",
            "messages.list",
            json!({}),
            None,
        )
        .await;
    assert_eq!((kind, reply), expected);
    assert!(fixture.source.steps.lock().unwrap().is_empty());
    assert_eq!(fixture.service.opens(), 0);
}

#[tokio::test]
async fn capability_scope_denial_precedes_the_grants_store() {
    let fixture = Fixture::new(None);
    fixture.bind(
        CHANNEL,
        "flow-scope",
        true,
        Some(AGENT),
        true,
        "browser.use/v1",
    );
    let (ty, reply) = fixture
        .call(CHANNEL, CALENDAR, "calendars.list", json!({}), None)
        .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "capability_denied");
    assert_eq!(fixture.store().load_count(), 0);
}

#[tokio::test]
async fn unknown_lists_installed_builtins_and_never_audits_untrusted_names() {
    let fixture = Fixture::new(None);
    fixture.head();
    fixture.seed(AGENT);
    let (_, reply) = fixture
        .call(
            CHANNEL,
            "@example/ability-name-marker",
            "action-marker",
            json!({}),
            None,
        )
        .await;
    assert_eq!(reply["outcome"], "ability_unknown");
    let abilities = reply["detail"]["abilities"].as_array().unwrap();
    assert_eq!(
        abilities
            .iter()
            .map(|ability| ability["ability"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            CALENDAR,
            "@cortexkit/ability-contacts",
            "@cortexkit/ability-reminders"
        ]
    );
    assert_eq!(
        abilities
            .iter()
            .map(|ability| ability["turned_on"].as_bool().unwrap())
            .collect::<Vec<_>>(),
        [true, false, false]
    );
    let (_, reply) = fixture
        .call(CHANNEL, CALENDAR, "action-marker", json!({}), None)
        .await;
    assert_eq!(reply["outcome"], "ability_unknown_action");
    assert_eq!(
        reply["detail"]["operations"],
        json!(["calendars.list", "events.list", "events.get"])
    );
    let export = fixture.planes.activity_lines_for_test();
    assert!(
        !export.contains("marker"),
        "unknown names or actions are not audited"
    );
    assert!(export.contains("ability_unknown_action"));
    assert!(export.contains(CALENDAR));
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[tokio::test]
async fn organizer_changes_call_never_falls_through_to_the_reader() {
    for platform in [Platform::MacOs, Platform::Linux] {
        let fixture = Fixture::with_source(platform, FakeStore::default());
        fixture.head();
        let (_, reply) = fixture
            .call(
                CHANNEL,
                "@cortexkit/ability-reminders",
                "reminders.complete",
                json!({"list": "list-id", "id": "reminder-id", "revision": "revision"}),
                None,
            )
            .await;
        if cfg!(organizer_changes_reviewed) && platform == Platform::MacOs {
            assert_eq!(reply["outcome"], "call_key_required");
        } else {
            assert_eq!(reply["outcome"], "ability_unknown_action");
            assert_eq!(
                reply["detail"]["operations"],
                json!(["lists.list", "reminders.list", "reminders.get"])
            );
        }
        assert!(fixture.source.steps.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn input_failures_do_not_open_a_desk_session_or_read_a_source() {
    let fixture = Fixture::new(None);
    fixture.head();
    let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let operations = package.manifest()["operations"].as_array().unwrap();
    for (action, input, field) in [
        (
            "calendars.list",
            json!({"limit": "private-marker"}),
            "limit",
        ),
        (
            "events.list",
            json!({"from_ms":0, "to_ms":8_000_000_000_i64}),
            "from_ms/to_ms",
        ),
    ] {
        let (_, reply) = fixture.call(CHANNEL, CALENDAR, action, input, None).await;
        let operation = operations.iter().find(|op| op["name"] == action).unwrap();
        assert_eq!(reply["outcome"], "ability_input_invalid", "{reply}");
        assert_eq!(reply["detail"]["schema"], "input");
        assert_eq!(reply["detail"]["input_schema"], operation["input"]);
        assert_eq!(reply["detail"]["field"], field);
        assert!(!reply["detail"]["problem"].as_str().unwrap().is_empty());
    }
    assert_eq!(fixture.service.opens(), 0);
    assert!(fixture.source.steps.lock().unwrap().is_empty());
    assert!(!fixture
        .planes
        .activity_lines_for_test()
        .contains("private-marker"));
}

#[tokio::test]
async fn checked_card_feature_is_tested_before_source_status() {
    let fixture = Fixture::new(None);
    fixture.head();
    fixture.service.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: false,
        ..Default::default()
    }));
    assert_eq!(
        fixture.calendar(None).await["outcome"],
        "ability_card_unsupported"
    );
    assert_eq!(fixture.service.opens(), 1);
    assert!(fixture.service.methods().is_empty());
    assert!(fixture.source.steps.lock().unwrap().is_empty());

    fixture.seed(AGENT);
    assert_eq!(fixture.calendar(None).await["result"], json!({"items": []}));
    assert_eq!(
        fixture.service.opens(),
        1,
        "a covered call does not check card features"
    );
}

#[tokio::test]
async fn in_call_allow_runs_once_with_the_saved_pick_decline_runs_nothing() {
    for decision in ["allow", "decline"] {
        let fixture = Fixture::new(None);
        fixture.head();
        let (called, started) = tokio::sync::oneshot::channel();
        let (finish, reply) = tokio::sync::oneshot::channel();
        fixture
            .service
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id": ASK})),
            )
            .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
        let respond = async {
            started.await.unwrap();
            assert_eq!(*fixture.source.steps.lock().unwrap(), ["status", "choices"]);
            assert!(fixture
                .store()
                .snapshot(AGENT, CALENDAR)
                .unwrap()
                .row
                .is_none());
            finish.send(answer(&fixture.service, decision)).unwrap();
        };
        let (reply, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(fixture.calendar(Some("held-ability-test")), respond)
        })
        .await
        .unwrap();
        let row = fixture.store().snapshot(AGENT, CALENDAR).unwrap().row;
        if decision == "allow" {
            assert_eq!(
                reply,
                json!({"ability": CALENDAR, "version": "1.0.0", "action": "calendars.list", "result": {"items": []}})
            );
            let scopes = fixture.source.scopes.lock().unwrap();
            assert_eq!(scopes.len(), 1);
            assert_eq!(scopes[0].0.as_json(), json!({"calendar":["second"]}));
            assert_eq!(scopes[0].1, 100);
            assert_eq!(
                row.unwrap().picks.stores[Token::Calendar.as_str()],
                ["second"]
            );
        } else {
            assert_eq!(
                reply,
                json!({"outcome":"consent_denied", "grant":"ability"})
            );
            assert!(row.is_none());
            assert!(fixture.source.scopes.lock().unwrap().is_empty());
        }
    }
}

#[tokio::test]
async fn keyed_replay_cannot_cross_alfonso_scopes_or_a_revoke() {
    let fixture = Fixture::new(None);
    fixture.bind(
        CHANNEL,
        "first-flow",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    fixture.bind(
        CHANNEL + 1,
        "other-flow",
        true,
        Some("other-alfonso"),
        true,
        ABILITY_USE_CAPABILITY,
    );
    fixture.seed(AGENT);
    fixture.seed("other-alfonso");
    let key = Some("shared-ability-replay-key");
    let original = fixture.calendar(key).await;
    assert_eq!(original["result"], json!({"items":[]}));
    assert_eq!(fixture.calendar(key).await, original);
    let (ty, other) = fixture
        .call(CHANNEL + 1, CALENDAR, "calendars.list", json!({}), key)
        .await;
    assert_eq!(ty, FrameType::Error, "{other}");
    assert_eq!(other["code"], "call_result_not_retained");
    fixture.store().revoke(AGENT, CALENDAR).unwrap().unwrap();
    assert_eq!(
        fixture.calendar(key).await["outcome"],
        "ability_grant_required"
    );
    fixture.seed(AGENT);
    assert_eq!(
        fixture.calendar(key).await["outcome"],
        "ability_grant_required",
        "a regrant cannot reopen an older pick set"
    );
    assert_eq!(fixture.source.scopes.lock().unwrap().len(), 1);
}
