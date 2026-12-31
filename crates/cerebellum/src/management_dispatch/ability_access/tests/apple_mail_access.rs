use super::*;

const MAIL: &str = "@cortexkit/ability-mail";
const OTHER: &str = "other-fonso";

async fn bind_desktop(f: &Fixture) {
    let stamps =
        RouteBindPeer::new().with_operator_app(Some(OperatorApp::new("alfonso-desktop", 42)));
    let (ty, reply) = bind(&f.planes, Principal::Direct, target(), stamps).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    let route = f.planes.routes.get(19, 1).unwrap();
    assert_eq!(route.operator_app.as_ref().unwrap().app, "alfonso-desktop");
}

fn row(manifest: &[u8]) -> GrantRow {
    let version = AbilityVersion::from_package(&parse_builtin(manifest).unwrap());
    GrantRow {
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
    }
}

fn reader() -> GrantRow {
    let mut row = row(builtin_manifest(Token::Mail));
    row.picks.stores.insert(
        Token::Mail.as_str().into(),
        vec!["account:unlisted-synthetic".into()],
    );
    row
}

fn seed(f: &Fixture, rows: &[GrantRow]) {
    f.set_bytes(&serde_json::to_vec(&json!({"format": 3, "rows": rows})).unwrap());
}

fn without_machine_identity(f: &mut Fixture) {
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::new(AbilityGrants::at_data_home_on(
        f.home.path(),
        None,
        Platform::MacOs,
    )));
}

async fn raw_list(f: &Fixture, agent: &str) -> String {
    let reads = f.store().load_count();
    let saves = f.store().save_count();
    let source_calls = f.source_calls.load(Ordering::SeqCst);
    let (writer, mut outgoing) = mpsc::channel(8);
    let frame = request(json!({"method": LIST, "params": {"agent_id": agent}}));
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    let response = grant::recv(&mut outgoing).await;
    assert_eq!(
        (
            response.header.ty,
            response.header.channel,
            response.header.epoch,
            response.header.corr
        ),
        (FrameType::Response, 19, 1, 7)
    );
    assert!(outgoing.try_recv().is_err());
    assert_eq!(f.store().load_count(), reads + 1);
    assert_eq!(f.store().save_count(), saves);
    assert_eq!(f.source_calls.load(Ordering::SeqCst), source_calls);
    String::from_utf8(response.body).unwrap()
}

async fn expect(f: &Fixture, agent: &str, expected: &str) -> Value {
    let raw = raw_list(f, agent).await;
    let reply: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(reply["result"]["apple_mail_access"], expected, "{reply}");
    assert!(!raw.contains("unlisted-synthetic"), "{raw}");
    reply
}

#[tokio::test]
async fn mail_source_vectors_access() {
    let mut samples = crate::test_support::mail_source_vectors::Samples::default();
    let mut f = Fixture::on(Platform::MacOs, vec![]);
    bind_desktop(&f).await;
    let request = json!({"method": LIST, "params": {"agent_id": AGENT}});
    for case in ["none", "granted", "unknown"] {
        match case {
            "granted" => seed(&f, &[reader()]),
            "unknown" => without_machine_identity(&mut f),
            _ => (),
        }
        let mut reply = expect(&f, AGENT, case).await;
        let rows = reply["result"]["abilities"].as_array_mut().unwrap();
        rows.retain(|row| row["ability"] == MAIL);
        assert_eq!(rows.len(), 1);
        samples.push(case, "desktop", request.clone(), reply);
    }
    samples.check("access.json");
}

/// Print exact replies from an isolated store and a synthetic daemon bind naming Desktop.
#[tokio::test]
async fn synthetic_desktop_json_replies() {
    let mut f = Fixture::on(Platform::MacOs, vec![]);
    for (state, durable_row) in [("none", false), ("granted", true), ("unknown", true)] {
        if durable_row {
            seed(&f, &[reader()]);
        }
        if state == "unknown" {
            without_machine_identity(&mut f);
        }
        let (ty, reply) = bind(
            &f.planes,
            principal("prefrontal"),
            target(),
            RouteBindPeer::new(),
        )
        .await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        let legacy = raw_list(&f, AGENT).await;
        assert!(!legacy.contains("apple_mail_access"));
        bind_desktop(&f).await;
        let actual = raw_list(&f, AGENT).await;
        let expected = legacy.replacen(
            r#","grant_items":"#,
            &format!(r#","apple_mail_access":"{state}","grant_items":"#),
            1,
        );
        assert_ne!(expected, legacy, "the comparison must check the new member");
        assert_eq!(actual.as_bytes(), expected.as_bytes());
        assert!(!actual.contains("unlisted-synthetic"));
        println!("{state}: {actual}");
    }
}

#[tokio::test]
async fn only_the_local_desktop_sees_a_positive_summary() {
    let f = Fixture::on(Platform::MacOs, vec![]);
    seed(&f, &[reader()]);
    bind_desktop(&f).await;
    let desktop = expect(&f, AGENT, "granted").await;
    let abilities = &desktop["result"]["abilities"];

    let (ty, reply) = bind(
        &f.planes,
        principal("prefrontal"),
        target(),
        RouteBindPeer::new(),
    )
    .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    let prefrontal = call(&f.planes, LIST, params(LIST)).await;
    assert_eq!(prefrontal["result"]["abilities"], *abilities);
    assert!(prefrontal["result"].get("apple_mail_access").is_none());

    for (harness, stamps) in [
        (PHONE_HARNESS, paired_devices::production()),
        (PHONE_HARNESS, RouteBindPeer::new()),
        (APP_HARNESS, RouteBindPeer::new()),
    ] {
        let (ty, reply) = paired_devices::bind_device(&f, harness, stamps).await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        assert_eq!(call(&f.planes, LIST, params(LIST)).await, prefrontal);
    }

    let mut run = facts(principal("basal")).with_scope(Some(
        ScopeStamp::new(
            principal("prefrontal"),
            "mail-summary-test",
            1,
            ScopeKind::Ephemeral,
        )
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_delegates(true)
                .with_agent_id(Some(AGENT.into()))
                .with_flow_id(Some("flow".into())),
        ),
    ));
    run.identity.agent_project_id = AGENT.into();
    run.agent_project_id_attested = true;
    run.acts_as_agent = true;
    run.flow_id = Some("flow".into());
    assert_eq!(crate::ability_use::agent(&run), Some(AGENT));
    f.planes.routes.insert(19, 1, run);
    assert_eq!(call(&f.planes, LIST, params(LIST)).await, prefrontal);
    assert_eq!(
        call(&f.planes, LIST, json!({"agent_id":OTHER})).await,
        refusal("operator_authority_required")
    );

    let (ty, reply) = bind(&f.planes, Principal::Direct, target(), RouteBindPeer::new()).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(
        call(&f.planes, LIST, params(LIST)).await,
        refusal("operator_authority_required")
    );
}

#[tokio::test]
async fn reader_uses_current_reach_and_saved_picks_until_withdrawn() {
    let f = Fixture::on(Platform::MacOs, vec![]);
    bind_desktop(&f).await;
    let mut row = reader();
    row.agent_id = OTHER.into();
    seed(&f, &[row.clone()]);
    expect(&f, AGENT, "none").await;
    expect(&f, OTHER, "granted").await;

    row.agent_id = AGENT.into();
    row.machine_uuid = Some("other-machine".into());
    seed(&f, &[row]);
    expect(&f, AGENT, "none").await;

    let mut row = reader();
    row.picks.stores.clear();
    seed(&f, &[row]);
    expect(&f, AGENT, "none").await;

    let mut row = reader();
    let retired = "macos:mail.accounts/v1";
    row.reach.stores = vec![retired.into()];
    row.picks.stores = [(retired.into(), vec!["retired-synthetic".into()])].into();
    seed(&f, &[row]);
    expect(&f, AGENT, "none").await;

    let mut row = reader();
    row.reach_digest = "sha256:earlier-broader-reach".into();
    row.reach.sites.push("https://example.test/".into());
    seed(&f, &[row]);
    expect(&f, AGENT, "granted").await;
    assert_eq!(
        call(&f.planes, REVOKE, json!({"agent_id":AGENT,"ability":MAIL})).await,
        json!({"result":{"state":"none"}})
    );
    expect(&f, AGENT, "none").await;
}

#[tokio::test]
async fn missing_identity_does_not_hide_a_verified_process_grant_or_invent_a_result() {
    let mut f = Fixture::on(Platform::MacOs, vec![]);
    bind_desktop(&f).await;
    without_machine_identity(&mut f);
    let mut other = reader();
    other.agent_id = OTHER.into();
    seed(&f, &[other, row(builtin_manifest(Token::Calendar))]);
    expect(&f, AGENT, "none").await;
    seed(&f, &[reader()]);
    expect(&f, AGENT, "unknown").await;
    let row = reader();
    let stamp = f.store().snapshot(AGENT, MAIL).unwrap().stamp;
    f.store().enable_unrestricted_mail_fixture(AGENT);
    f.store().compare_and_write(row, stamp).unwrap().unwrap();
    let result = expect(&f, AGENT, "granted").await;
    assert_eq!(
        result["result"]["abilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["ability"] == MAIL)
            .unwrap()["durable"],
        false
    );

    f.set_bytes(b"not a grant store");
    assert_eq!(
        call(&f.planes, LIST, params(LIST)).await,
        refusal("ability_grants_unavailable")
    );
}

#[tokio::test]
async fn a_command_grant_counts_without_the_mailbox_reader() {
    use crate::ability::{host_builtin, host_builtin_reviewed, MAIL_DRAFTS};
    use cerebellum_ability::package::builtin_mail_drafts_manifest;

    let f = Fixture::on(Platform::MacOs, vec![]);
    bind_desktop(&f).await;
    seed(&f, &[row(builtin_mail_drafts_manifest())]);
    let expected = if host_builtin_reviewed(host_builtin(MAIL_DRAFTS).unwrap(), Platform::MacOs) {
        "granted"
    } else {
        "none"
    };
    expect(&f, AGENT, expected).await;
}

mod catalog;
