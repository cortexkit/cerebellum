use super::*;
#[cfg(app_commands_reviewed)]
use crate::ability_use::host_command::Outcome;
use crate::{ability::MAIL_DRAFTS, flat_tools};
#[cfg(app_commands_reviewed)]
use cerebellum_ability::app_command::{AppCommand, CommandArgs};
use cerebellum_ability::package::builtin_mail_drafts_manifest;
#[cfg(not(photoshop_export_reviewed))]
use cerebellum_ability::package::{HOST_BUILTINS, PHOTOSHOP_EXPORT};

#[cfg(app_commands_reviewed)]
const READER: &str = "@cortexkit/ability-mail";

pub(super) fn fixture(platform: Platform) -> Fixture {
    let mut f = Fixture::new();
    f.store().enable_unrestricted_mail_fixture(AGENT);
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .abilities = crate::ability::AbilityPlane::for_access_tests(
        platform,
        Arc::clone(&f.choices),
        Arc::clone(&f.source_calls),
    )
    .into();
    f
}

pub(super) fn stored_version(f: &Fixture, manifest: &[u8]) -> GrantRow {
    let version = AbilityVersion::from_package(&parse_builtin(manifest).unwrap());
    let row = GrantRow {
        agent_id: AGENT.into(),
        ability: version.ability,
        reach: version.reach,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        picks: Picks {
            apps: vec![],
            sites: vec![],
            stores: Default::default(),
        },
        granted_at_ms: 1,
        machine_uuid: Some("machine".into()),
    };
    let stamp = f.store().snapshot(AGENT, &row.ability).unwrap().stamp;
    f.store()
        .compare_and_write(row.clone(), stamp)
        .unwrap()
        .unwrap();
    row
}

pub(super) async fn invoke(
    f: &Fixture,
    ability: &str,
    action: &str,
    input: Value,
    key: Option<&str>,
) -> Value {
    let channel = 20;
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "settings"),
        Some(principal("basal")),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        ScopeStamp::new(
            principal("prefrontal"),
            "command-test",
            1,
            ScopeKind::Ephemeral,
        )
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_delegates(true)
                .with_agent_id(Some(AGENT.into()))
                .with_flow_id(Some("command-test-flow".into())),
        ),
    ));
    facts.identity.agent_project_id = AGENT.into();
    facts.agent_project_id_attested = true;
    facts.acts_as_agent = true;
    facts.flow_id = Some("command-test-flow".into());
    facts.effective_capability_scope = Some(vec![flat_tools::ABILITY_USE_CAPABILITY.into()]);
    assert_eq!(crate::ability_use::agent(&facts), Some(AGENT));
    f.planes.routes.insert(channel, 1, facts);
    let mut request = json!({"name": flat_tools::ABILITY_USE, "arguments": {
        "ability": ability, "action": action, "input": input,
    }});
    if let Some(key) = key {
        request["call_key"] = json!(key);
    }
    let (ty, response) =
        exchange(&f.planes, frame(FrameType::Request, channel, 1, 7, request)).await;
    assert_eq!(ty, FrameType::Response, "{response}");
    response
}

pub(super) fn draft() -> Value {
    json!({"to": ["test@example.com"], "subject": "Subject", "body": "Body"})
}

#[tokio::test]
async fn app_command_review_key_and_platform_control_listing_and_resolution() {
    let key = option_env!("CEREBELLUM_APP_COMMANDS_REVIEW_REVISION")
        .is_some_and(|value| !value.trim().is_empty());
    assert_eq!(cfg!(app_commands_reviewed), key);
    for platform in [Platform::MacOs, Platform::Linux, Platform::Windows] {
        let f = fixture(platform);
        let previous = stored_version(&f, builtin_mail_drafts_manifest());
        let listed = call(&f.planes, LIST, json!({"agent_id": AGENT})).await;
        let command = listed["result"]["abilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["ability"] == MAIL_DRAFTS);
        let guides = call(&f.planes, GUIDES, json!({"agent_id": AGENT})).await;
        let guide = guides["result"]["guides"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["ability"] == MAIL_DRAFTS);
        let response = invoke(&f, MAIL_DRAFTS, "create_draft", draft(), None).await;
        if key && platform == Platform::MacOs {
            let command = command.unwrap();
            assert_eq!(command["namespace"], "mail_drafts");
            assert_eq!(command["operations"], json!(["create_draft", "send"]));
            assert_eq!(guide.unwrap()["namespace"], "mail_drafts");
            assert_eq!(
                response["outcome"], "internal_error",
                "no adapter installed"
            );
        } else {
            assert!(command.is_none());
            assert!(guide.is_none());
            assert_eq!(response["outcome"], "ability_unknown", "{response}");
            let suggestions = response["detail"]["abilities"].as_array().unwrap();
            assert!(suggestions.iter().all(|row| row["ability"] != MAIL_DRAFTS));
            assert!(suggestions.iter().any(|row| row["ability"] == ABILITY));
            assert_eq!(
                call(
                    &f.planes,
                    CHOICES,
                    json!({"agent_id": AGENT, "ability": MAIL_DRAFTS})
                )
                .await,
                refusal("ability_unknown")
            );
        }
        assert_eq!(
            f.store().snapshot(AGENT, MAIL_DRAFTS).unwrap().row,
            Some(previous)
        );
        assert_eq!(f.source_calls.load(Ordering::Relaxed), 0);
    }
}

#[cfg(not(photoshop_export_reviewed))]
#[tokio::test]
async fn unbound_photoshop_is_hidden_even_with_a_saved_grant() {
    let builtin = HOST_BUILTINS
        .iter()
        .find(|row| row.name == PHOTOSHOP_EXPORT)
        .unwrap();
    let f = fixture(Platform::MacOs);
    let saved = stored_version(&f, builtin.manifest);
    for (operation, section) in [(LIST, "abilities"), (GUIDES, "guides")] {
        let response = call(&f.planes, operation, json!({"agent_id": AGENT})).await;
        assert!(response["result"][section]
            .as_array()
            .unwrap()
            .iter()
            .all(
                |row| row["ability"] != PHOTOSHOP_EXPORT && row["namespace"] != "photoshop_export"
            ));
    }
    for (action, input) in [
        ("documents", json!({})),
        ("export", json!({"document": 1, "format": "png"})),
    ] {
        let response = invoke(&f, PHOTOSHOP_EXPORT, action, input, None).await;
        assert_eq!(response["outcome"], "ability_unknown", "{response}");
        assert!(response["detail"]["abilities"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["ability"] != PHOTOSHOP_EXPORT));
    }
    assert_eq!(
        f.store().snapshot(AGENT, PHOTOSHOP_EXPORT).unwrap().row,
        Some(saved)
    );
}

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn app_command_choices_and_confirmed_grant_reach_only_the_guarded_handler() {
    let mut f = fixture(Platform::MacOs);
    let observed = Arc::new(Mutex::new(Vec::new()));
    cerebellum_ability_service::for_tests::ability::set_invoke_app_command(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(Arc::new({
            let observed = Arc::clone(&observed);
            move |_, args| {
                let (command, outcome) = match args {
                    CommandArgs::MailCreateDraft(_) => {
                        (AppCommand::MailCreateDraft, Outcome::Created)
                    }
                    CommandArgs::MailSend(_) => (AppCommand::MailSend, Outcome::Sent),
                    CommandArgs::PhotoshopDocuments | CommandArgs::PhotoshopExport(_) => {
                        panic!("the Mail fixture received a Photoshop command")
                    }
                };
                observed.lock().unwrap().push(command);
                Box::pin(async move { outcome })
            }
        })),
    );

    let reader = stored_version(&f, builtin_manifest(Token::Mail));
    let key = Some("app-command-grants:1");
    assert_eq!(
        invoke(&f, MAIL_DRAFTS, "create_draft", draft(), None).await["outcome"],
        "ability_grant_required"
    );
    assert_eq!(
        invoke(&f, MAIL_DRAFTS, "send", draft(), key).await["outcome"],
        "ability_grant_required"
    );
    assert!(observed.lock().unwrap().is_empty());

    let offer = choices(&f, MAIL_DRAFTS).await;
    let sections = offer["sections"].as_array().unwrap();
    assert_eq!(sections.len(), 1);
    let section = &sections[0];
    assert_eq!(section["key"], "app_commands");
    assert_eq!(section["min"], 2);
    assert_eq!(section["max"], 2);
    assert_eq!(
        section["options"],
        json!([
            {"id":"create_draft", "label":"Create draft emails in Mail"},
            {"id":"send", "label":"Send emails with Mail"},
        ])
    );
    for rejected in [
        json!({}),
        json!({"app_commands": ["create_draft"]}),
        json!({"app_commands": ["create_draft", "create_draft"]}),
        json!({"app_commands": ["create_draft", "not-offered"]}),
        json!({"app_commands": ["create_draft", "send"], "mailbox": ["unrelated"]}),
    ] {
        assert_eq!(
            call(&f.planes, GRANT, grant_params(&offer, rejected)).await,
            invalid("picks", "not_offered")
        );
    }
    let picks = json!({"app_commands": [section["options"][0]["id"], section["options"][1]["id"]]});
    let valid = grant_params(&offer, picks);
    let mut stale = valid.clone();
    stale["reach_digest"] = json!("sha256:stale");
    assert_eq!(
        call(&f.planes, GRANT, stale).await,
        refusal("ability_changed")
    );
    assert_no_effect(&f, MAIL_DRAFTS);

    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 8, valid).await;
    let check = confirmation(
        &mut outgoing,
        "Turn on Writing in Apple Mail for this Fonso",
    )
    .await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 8).await,
        json!({"result":{"state":"granted"}})
    );
    let granted = f.store().snapshot(AGENT, MAIL_DRAFTS).unwrap().row.unwrap();
    assert!(
        granted.picks.apps.is_empty()
            && granted.picks.sites.is_empty()
            && granted.picks.stores.is_empty()
    );
    assert_eq!(granted.reach.app_commands.len(), 2);
    assert_eq!(f.store().snapshot(AGENT, READER).unwrap().row, Some(reader));

    assert_eq!(
        invoke(&f, MAIL_DRAFTS, "create_draft", draft(), None).await["result"]["status"],
        "created"
    );
    assert_eq!(
        invoke(
            &f,
            MAIL_DRAFTS,
            "send",
            draft(),
            Some("app-command-grants:2")
        )
        .await["result"]["status"],
        "sent"
    );
    assert_eq!(
        invoke(&f, MAIL_DRAFTS, "mailboxes.list", json!({}), None).await["outcome"],
        "ability_unknown_action"
    );
    f.store().revoke(AGENT, READER).unwrap();
    assert_eq!(
        invoke(&f, READER, "mailboxes.list", json!({}), None).await["outcome"],
        "ability_grant_required"
    );
    assert_eq!(
        *observed.lock().unwrap(),
        [AppCommand::MailCreateDraft, AppCommand::MailSend]
    );
    assert_eq!(f.source_calls.load(Ordering::Relaxed), 0);
}

/// An `items` grant of the first calendar offered and both Mail commands.
#[cfg(app_commands_reviewed)]
async fn calendar_and_mail(f: &Fixture) -> Value {
    let calendar = choices(f, ABILITY).await;
    let mail = choices(f, MAIL_DRAFTS).await;
    let item = |offer: &Value, picks: Value| json!({"ability": offer["ability"], "reach_digest": offer["reach_digest"], "picks": picks});
    json!({"agent_id": AGENT, "items": [
        item(&calendar, first_pick(&calendar)),
        item(&mail, json!({"app_commands": ["create_draft", "send"]})),
    ]})
}

#[cfg(app_commands_reviewed)]
fn saved_format(f: &Fixture) -> Value {
    let bytes = std::fs::read(f.journal().join(STORE_FILE)).unwrap();
    serde_json::from_slice::<Value>(&bytes).unwrap()["format"].clone()
}

#[cfg(app_commands_reviewed)]
const BOTH: &str = "Turn on Calendar and Writing in Apple Mail for this Fonso";

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn one_confirmation_saves_mail_commands_with_another_ability() {
    let f = fixture(Platform::MacOs);
    let (writer, mut outgoing) = mpsc::channel(8);
    let params = calendar_and_mail(&f).await;
    start(&f, &writer, 8, params).await;
    let check = confirmation(&mut outgoing, BOTH).await;
    allow(&f, check);
    let granted = |ability: &str| json!({"ability": ability, "state": "granted"});
    assert_eq!(
        reply(&mut outgoing, 8).await,
        json!({"result": {"items": [granted(ABILITY), granted(MAIL_DRAFTS)]}})
    );
    assert_eq!(f.store().save_count(), 1);
    assert_eq!(saved_format(&f), json!(2));
    assert_eq!(notices(&f).len(), 2);
}

/// Access is withdrawn while the operator is asked about a batch that would
/// grant it again, and Mail still holds an email from before the withdrawal.
#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn a_mail_withdrawal_during_a_batch_refuses_it_and_stays_unconfirmed() {
    let f = fixture(Platform::MacOs);
    stored_version(&f, builtin_mail_drafts_manifest());
    let outstanding = f.planes.management.abilities.email_rules.handoffs.register(
        AGENT,
        crate::mail_handoffs::Signal::default(),
        None,
    );
    let (writer, mut outgoing) = mpsc::channel(8);
    let params = calendar_and_mail(&f).await;
    start(&f, &writer, 8, params).await;
    let check = confirmation(&mut outgoing, BOTH).await;

    let withdraw = || {
        let params = json!({"agent_id": AGENT, "ability": MAIL_DRAFTS});
        call(&f.planes, REVOKE, params)
    };
    assert_eq!(
        withdraw().await,
        crate::mail_handoffs::unconfirmed_withdrawal()
    );
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 8).await,
        json!({"outcome": "ability_changed", "detail": {"ability": MAIL_DRAFTS}})
    );
    for ability in [ABILITY, MAIL_DRAFTS] {
        assert!(f.store().snapshot(AGENT, ability).unwrap().row.is_none());
    }
    assert_eq!(saved_format(&f), json!(1));
    assert!(notices(&f).is_empty(), "announced before Mail let go");

    drop(outstanding);
    assert_eq!(withdraw().await, json!({"result": {"state": "none"}}));
    assert_eq!(
        notices(&f),
        [json!({"agent_id": AGENT, "ability": MAIL_DRAFTS, "state": "none"})]
    );
}

/// A build that hides the Mail commands must not take them for an uninstalled
/// ability, whose saved permission a lookup deletes.
#[tokio::test]
async fn a_grant_naming_hidden_mail_commands_keeps_their_saved_permission() {
    let f = fixture(Platform::Linux);
    let saved = stored_version(&f, builtin_mail_drafts_manifest());
    let item = |ability: &str| json!({"ability": ability, "reach_digest": "sha256:x", "picks": {}});
    let mut single = item(MAIL_DRAFTS);
    single["agent_id"] = json!(AGENT);
    assert_eq!(
        call(&f.planes, GRANT, single).await,
        refusal("ability_unknown")
    );
    assert_eq!(
        call(
            &f.planes,
            GRANT,
            json!({"agent_id": AGENT, "items": [item(MAIL_DRAFTS), item(ABILITY)]})
        )
        .await,
        json!({"outcome": "ability_unknown", "detail": {"ability": MAIL_DRAFTS}})
    );
    assert_eq!(
        f.store().snapshot(AGENT, MAIL_DRAFTS).unwrap().row,
        Some(saved)
    );
    assert!(notices(&f).is_empty());
}
