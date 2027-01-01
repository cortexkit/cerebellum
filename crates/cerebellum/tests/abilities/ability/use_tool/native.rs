use super::*;
use cerebellum::for_tests::abilities::use_tool::native_event as event;
use cerebellum::for_tests::abilities::use_tool::ABILITY_USE;
use cerebellum_ability::package::{builtin_manifest, parse_builtin};
use cerebellum_ability_service::ability::{Refusal, StoreCall};
use cerebellum_ability_service::for_tests::ability::status::{Block, Release};
use cerebellum_permissions::ability_grants::{
    turn_on::AbilityVersion, AbilityGrants, GrantRow, InvocationGuard, Picks,
};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};

const BUILTINS: [(Token, &str, &str); 5] = [
    (Token::Calendar, CALENDAR, "calendars.list"),
    (
        Token::Reminders,
        "@cortexkit/ability-reminders",
        "lists.list",
    ),
    (
        Token::Contacts,
        "@cortexkit/ability-contacts",
        "groups.list",
    ),
    (
        Token::Messages,
        "@cortexkit/ability-messages",
        "conversations.list",
    ),
    (Token::Mail, "@cortexkit/ability-mail", "mailboxes.list"),
];

#[tokio::test]
async fn message_container_outside_picks_is_refused_before_source_status() {
    let fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
    fixture.flow();
    // Mail picks are mailboxes, so the host can refuse an unpicked one itself.
    // Messages picks are people the host can't map to chats; the Messages
    // reader helper (crates/cerebellum-ability-fda) refuses a chat outside them.
    for (token, ability) in [(Token::Mail, "@cortexkit/ability-mail")] {
        fixture.seed_picks(AGENT, token, &["first"]);
        assert_eq!(
            fixture
                .native(
                    ability,
                    "messages.list",
                    json!({token.info().scope_key: "outside"})
                )
                .await,
            json!({"outcome":"ability_out_of_reach", "detail":{"kind":"store"}})
        );
    }
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

#[tokio::test]
async fn native_builtins_use_platform_tokens_and_the_grants_bound_scope() {
    for (platform, expected_count) in [
        (Platform::MacOs, 5),
        (Platform::Windows, 4),
        (Platform::Linux, 3),
    ] {
        let fixture = Fixture::with_source(platform, FakeStore::default());
        fixture.flow();
        let mut expected = Vec::new();
        for (token, ability, action) in BUILTINS {
            let unavailable = matches!(
                (platform, token),
                (Platform::Windows | Platform::Linux, Token::Messages)
                    | (Platform::Linux, Token::Mail)
            );
            if unavailable {
                // The grant dispatcher cannot turn on a built-in unsupported on this platform.
                let reply = fixture.native(ability, action, json!({})).await;
                assert_eq!(
                    reply["outcome"], "ability_unknown",
                    "{platform:?} {ability}"
                );
                continue;
            }
            fixture.seed_picks(AGENT, token, &["second", "first"]);
            let reply = fixture.native(ability, action, json!({})).await;
            assert_eq!(
                reply,
                json!({"ability":ability, "version":"1.0.0", "action":action, "result":{"items":[]}}),
                "{platform:?}"
            );
            expected.push((token, action));

            // The grant can cover the ability even when this store has no picks.
            fixture.seed_picks(AGENT, token, &[]);
            assert_eq!(
                fixture.native(ability, action, json!({})).await,
                json!({"outcome":"ability_out_of_reach", "detail":{"kind":"store"}})
            );
        }
        let seen = fixture.source.scopes.lock().unwrap();
        assert_eq!(seen.len(), expected_count);
        for ((scope, limit, op), (token, expected_op)) in seen.iter().zip(expected) {
            assert_eq!(scope.token(), token);
            assert_eq!(op, expected_op);
            assert_eq!(
                scope.as_json(),
                json!({token.info().scope_key:["first", "second"]})
            );
            assert_eq!(*limit, 100);
        }
        assert_eq!(
            *fixture.source.steps.lock().unwrap(),
            ["status", "read"].repeat(expected_count)
        );
    }
}

#[tokio::test]
async fn a_builtin_resolves_even_when_its_source_needs_setup() {
    let fixture = Fixture::new(Some("permission_missing"));
    fixture.flow();
    assert_eq!(
        fixture.native(CALENDAR, "calendars.list", json!({})).await["outcome"],
        "ability_grant_required"
    );
    assert!(fixture.source.steps.lock().unwrap().is_empty());

    fixture.seed(AGENT);
    let reply = fixture.native(CALENDAR, "calendars.list", json!({})).await;
    assert_eq!(reply["outcome"], "permission_missing");
    assert_eq!(*fixture.source.steps.lock().unwrap(), ["status"]);
    assert_eq!(fixture.service.opens(), 0);
}

#[tokio::test]
async fn store_scope_can_only_narrow_and_invalid_requests_never_touch_the_source() {
    let fixture = Fixture::new(None);
    fixture.seed_picks(AGENT, Token::Calendar, &["first", "second"]);
    let store = cerebellum::for_tests::abilities::grant_store(&fixture.planes).unwrap();
    let version =
        AbilityVersion::from_package(&parse_builtin(builtin_manifest(Token::Calendar)).unwrap());
    let snapshot = store.snapshot(AGENT, CALENDAR).unwrap();
    let guard = InvocationGuard::bind(
        store,
        &snapshot.row.unwrap(),
        snapshot.stamp,
        version,
        None,
        None,
    )
    .unwrap();
    async fn read(
        fixture: &Fixture,
        guard: &Arc<InvocationGuard>,
        call: StoreCall<'_>,
    ) -> Result<Option<Value>, (&'static str, &'static str)> {
        abilities(&fixture.planes)
            .abilities
            .read_guarded(route_terminal(request(json!({}))), call, guard, || {})
            .await
    }

    for (scope, code) in [
        (
            json!({"calendar":["first","outside"]}),
            "ability_out_of_reach",
        ),
        (json!({"calendar":[]}), "ability_request_invalid"),
        (json!({"calendar":"first"}), "ability_request_invalid"),
    ] {
        let call = StoreCall::prepare(Token::Calendar, "calendars.list", &json!({}), Some(&scope))
            .unwrap();
        assert_eq!(read(&fixture, &guard, call).await.unwrap_err().0, code);
    }
    for (op, args) in [
        ("lists.list", json!({})),
        ("calendars.list", json!({"limit":0})),
    ] {
        assert!(matches!(
            StoreCall::prepare(Token::Calendar, op, &args, None),
            Err(("ability_request_invalid", _))
        ));
    }
    assert!(fixture.source.steps.lock().unwrap().is_empty());

    let narrower = json!({"calendar":["first"]});
    for scope in [None, Some(&narrower)] {
        let call =
            StoreCall::prepare(Token::Calendar, "calendars.list", &json!({}), scope).unwrap();
        assert_eq!(
            read(&fixture, &guard, call).await.unwrap(),
            Some(json!({"items":[]}))
        );
    }
    let seen = fixture.source.scopes.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].0.as_json(), json!({"calendar":["first","second"]}));
    assert_eq!(seen[1].0.as_json(), narrower);
}

#[tokio::test]
async fn reader_errors_keep_the_old_codes_and_audit_the_started_read() {
    for (error, code) in [
        (Refusal::SourceFailed, "ability_source_failed"),
        (Refusal::ItemNotFound, "ability_item_not_found"),
        (Refusal::ScopeStale, "ability_scope_stale"),
        (
            Refusal::RecurrenceUnsupported,
            "ability_recurrence_unsupported",
        ),
    ] {
        let fixture = Fixture::with_source(
            Platform::Linux,
            FakeStore {
                read_error: Some(error),
                ..Default::default()
            },
        );
        fixture.flow();
        fixture.seed(AGENT);
        let reply = fixture.native(CALENDAR, "calendars.list", json!({})).await;
        assert_eq!(reply["outcome"], code);
        assert_eq!(
            reply["ability_progress"],
            json!({"host_calls":1,"acted":false})
        );
        let rows = activity_notes(&fixture);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["how"], code);
        assert!(rows[0]["with"].is_null());
    }
}

#[tokio::test(start_paused = true)]
async fn a_blocked_source_returns_the_reader_timeout() {
    let blocked = Arc::new(Block::default());
    let _release = Release(blocked.clone());
    let fixture = Fixture::with_source(
        Platform::Linux,
        FakeStore {
            block_read: Some(blocked.clone()),
            ..Default::default()
        },
    );
    fixture.flow();
    fixture.seed(AGENT);
    let call = fixture.call_with_timeout(
        CHANNEL,
        CALENDAR,
        "calendars.list",
        json!({}),
        None,
        std::time::Duration::from_secs(30),
    );
    tokio::pin!(call);
    tokio::select! {
        () = blocked.started.notified() => {},
        reply = &mut call => panic!("a blocked source must start before replying: {reply:?}"),
    }
    tokio::time::advance(cerebellum_ability_service::ability_source::SOURCE_LIMIT).await;
    let (kind, reply) = call.await;
    assert_eq!(kind, FrameType::Response);
    assert_eq!(reply["outcome"], "ability_source_timeout");
    assert_eq!(
        reply["ability_progress"],
        json!({"host_calls":1,"acted":false})
    );
    let rows = activity_notes(&fixture);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["how"], "ability_source_timeout");
    assert!(rows[0]["with"].is_null());
}

fn activity_notes(fixture: &Fixture) -> Vec<Value> {
    fixture
        .planes
        .activity_lines_for_test()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["do"] == "note")
        .collect()
}

struct DataHome(std::path::PathBuf);

impl DataHome {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "ability-use-journal-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&home).unwrap();
        Self(home)
    }

    fn grants_path(&self) -> std::path::PathBuf {
        self.0
            .join("cortexkit/cerebellum/journal/ability-grants.json")
    }
}

impl Drop for DataHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn activity_has_one_note_per_call_and_no_requested_or_read_text() {
    let home = DataHome::new();
    let mut fixture = Fixture::with_source(
        Platform::Linux,
        FakeStore {
            events: vec![event("page-private-marker", "second", 10)],
            ..Default::default()
        },
    );
    let path = home.grants_path();
    let corrupt_before_read = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let abilities = abilities_mut(&mut fixture.planes);
    abilities.ability_grants = Some(Arc::new(AbilityGrants::at_data_home(
        &home.0,
        Some("fixture-machine".into()),
    )));
    stores::before_read(Arc::get_mut(&mut abilities.abilities).unwrap(), {
        let path = path.clone();
        let corrupt_before_read = corrupt_before_read.clone();
        move || {
            if corrupt_before_read.load(Ordering::Relaxed) {
                std::fs::write(&path, "store-private-marker").unwrap();
            }
        }
    });
    fixture.flow();
    fixture.seed(AGENT);

    assert_eq!(
        fixture
            .native(
                "@fixture/ability-name-private-marker",
                "action-private-marker",
                json!({"text":"typed-private-marker"})
            )
            .await["outcome"],
        "ability_unknown"
    );
    assert_eq!(
        fixture
            .native(CALENDAR, "action-private-marker", json!({}))
            .await["outcome"],
        "ability_unknown_action"
    );
    assert_eq!(
        fixture
            .native(CALENDAR, "events.get", json!({"id":"page-private-marker"}))
            .await["result"]["item"]["title"],
        "Fixture page-private-marker"
    );

    let readable = std::fs::read(&path).unwrap();
    std::fs::write(&path, "store-private-marker").unwrap();
    assert_eq!(
        fixture.native(CALENDAR, "calendars.list", json!({})).await["outcome"],
        "ability_grants_unavailable"
    );
    std::fs::write(&path, readable).unwrap();
    corrupt_before_read.store(true, Ordering::Relaxed);
    assert_eq!(
        fixture.native(CALENDAR, "calendars.list", json!({})).await["outcome"],
        "ability_grants_unavailable"
    );
    assert_eq!(*fixture.source.steps.lock().unwrap(), ["status", "read"]);

    let rows = activity_notes(&fixture);
    assert_eq!(rows.len(), 5);
    for (entry, (outcome, package, operation, count)) in rows.into_iter().zip([
        ("ability_unknown", "other", ABILITY_USE, None),
        ("ability_unknown_action", CALENDAR, ABILITY_USE, None),
        ("ok", CALENDAR, "events.get", Some(1)),
        ("ability_grants_unavailable", "other", ABILITY_USE, None),
        (
            "ability_grants_unavailable",
            CALENDAR,
            "calendars.list",
            None,
        ),
    ]) {
        assert_eq!(entry["how"], outcome);
        assert_eq!(entry["where"], package);
        assert_eq!(entry["what"], operation);
        assert_eq!(entry["with"]["items"], json!(count));
    }
    let has_private = |text: &str| text.contains("private-marker");
    assert!(has_private(r#"{"title":"Fixture page-private-marker"}"#));
    assert!(!has_private(&fixture.planes.activity_lines_for_test()));
}

/// A grant file as an earlier macOS build wrote it: Mail mailbox picks and
/// Messages chat-id picks under the public tokens. One chat id is literally
/// `all`, and another is the id a fresh grant picks, so only the saved meaning
/// tells them apart.
fn earlier_macos_grants() -> Vec<u8> {
    let rows: Vec<_> = [
        (Token::Mail, &["first"][..]),
        (Token::Messages, &["all", "first"][..]),
    ]
    .into_iter()
    .map(|(token, ids)| {
        let version =
            AbilityVersion::from_package(&parse_builtin(builtin_manifest(token)).unwrap());
        GrantRow {
            agent_id: AGENT.into(),
            ability: version.ability,
            reach_digest: version.reach_digest,
            acts_allowed: version.acts,
            reach: version.reach,
            granted_at_ms: 1,
            machine_uuid: Some("fixture-machine".into()),
            picks: Picks {
                apps: vec![],
                sites: vec![],
                stores: [(
                    token.as_str().into(),
                    ids.iter().map(|&id| id.into()).collect(),
                )]
                .into(),
            },
        }
    })
    .collect();
    serde_json::to_vec(&json!({"format": 1, "rows": rows})).unwrap()
}

#[tokio::test]
async fn an_earlier_macos_messages_grant_must_be_picked_again_and_a_mail_grant_keeps_working() {
    let home = DataHome::new();
    let mut fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
    abilities_mut(&mut fixture.planes).ability_grants = Some(Arc::new(
        AbilityGrants::at_data_home_on(&home.0, Some("fixture-machine".into()), Platform::MacOs),
    ));
    std::fs::create_dir_all(home.grants_path().parent().unwrap()).unwrap();
    std::fs::write(home.grants_path(), earlier_macos_grants()).unwrap();
    fixture.store().enable_unrestricted_mail_fixture(AGENT);
    fixture.flow();
    let (messages, mail) = (BUILTINS[3], BUILTINS[4]);
    let ran = |(_, ability, action): (Token, &str, &str)| json!({"ability":ability, "version":"1.0.0", "action":action, "result":{"items":[]}});
    assert_eq!(
        fixture.native(messages.1, messages.2, json!({})).await,
        json!({"outcome":"ability_grant_required",
            "remedy":"Turn on this ability in this Fonso's settings."})
    );
    let saved = fixture.store().snapshot(AGENT, messages.1).unwrap().row;
    assert!(saved.is_some(), "the earlier row is kept");
    assert!(fixture.source.steps.lock().unwrap().is_empty());

    // The saved mailbox runs unchanged, with nothing picked again.
    assert_eq!(fixture.native(mail.1, mail.2, json!({})).await, ran(mail));
    // A fresh Messages grant of an id the earlier row also held runs with it.
    fixture.seed_picks(AGENT, messages.0, &["first"]);
    assert_eq!(
        fixture.native(messages.1, messages.2, json!({})).await,
        ran(messages)
    );
    let seen = fixture.source.scopes.lock().unwrap();
    assert_eq!(
        seen.iter()
            .map(|(scope, _, _)| scope.as_json())
            .collect::<Vec<_>>(),
        [
            json!({"mailbox":["first"]}),
            json!({"conversation":["first"]})
        ]
    );
}
