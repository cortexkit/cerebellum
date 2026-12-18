use super::*;
#[cfg(app_commands_reviewed)]
use crate::ability_use::host_command::Outcome;
use crate::{ability::MAIL_DRAFTS, flat_tools};
#[cfg(app_commands_reviewed)]
use cerebellum_ability::app_command::{AppCommand, CommandArgs};

#[cfg(app_commands_reviewed)]
const READER: &str = "@cortexkit/ability-mail";

fn fixture(platform: Platform) -> Fixture {
    let mut f = Fixture::new();
    Arc::get_mut(&mut f.planes.management).unwrap().abilities =
        crate::ability::AbilityPlane::for_access_tests(
            platform,
            Arc::clone(&f.choices),
            Arc::clone(&f.source_calls),
        );
    f
}

fn stored_version(f: &Fixture, manifest: &[u8]) -> GrantRow {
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

async fn invoke(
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

fn draft() -> Value {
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

#[cfg(app_commands_reviewed)]
#[tokio::test]
async fn app_command_choices_and_confirmed_grant_reach_only_the_guarded_handler() {
    let mut f = fixture(Platform::MacOs);
    let observed = Arc::new(Mutex::new(Vec::new()));
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .ability_access_fixture
        .invoke_app_command = Some(Arc::new({
        let observed = Arc::clone(&observed);
        move |_, args| {
            let (command, outcome) = match args {
                CommandArgs::MailCreateDraft(_) => (AppCommand::MailCreateDraft, Outcome::Created),
                CommandArgs::MailSend(_) => (AppCommand::MailSend, Outcome::Sent),
            };
            observed.lock().unwrap().push(command);
            Box::pin(async move { outcome })
        }
    }));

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
            {"id":"create_draft", "label":"Create a draft email in Mail"},
            {"id":"send", "label":"Send an email in Mail"},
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
        "Turn on Apple Mail commands for this Alfonso",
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
