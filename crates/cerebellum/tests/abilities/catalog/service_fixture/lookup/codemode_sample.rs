//! The ability-access-vectors-7 sample: what Automations and prefrontal read
//! for one Fonso, recorded on Linux so the built-in rows are stable.
//!
//! The Fonso has the built-in Calendar and an installed planner turned on.
//! The planner declares the namespace `calendar`, which clashes with the
//! built-in, and a second installed package declares `browser_use`, which
//! equals a tool name. Cerebellum lists both as declared; codemode settles
//! the clashes when a program starts.

use serde_json::{json, Value};
use subc_protocol::{
    call_mode::CallMode,
    scope::{ParentState, ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::{sync::mpsc, time::Duration};

use super::{
    calendar_fixture, linux_list_planes, publish_fixture, run, seed, settings, vectors_dir, view,
    Home, Reconciler, Route, AGENT,
};
use cerebellum::{AcceptedBindFacts, Planes};
use cerebellum_ability::package::{builtin_manifest, parse_builtin, Package};
use cerebellum_permissions::ability_grants::{turn_on::AbilityVersion, GrantRow, Picks};

const PLANNER: &str = "@acme/ability-planner";
const BROWSER_NOTES: &str = "@acme/ability-browser-notes";
const CALENDAR: &str = "@cortexkit/ability-calendar";
const WRITE_VECTORS: &str = "CEREBELLUM_WRITE_ABILITY_ACCESS_VECTORS";
const CHANNEL: u16 = 21;

fn grant(agent: &str, package: &Package) -> GrantRow {
    let version = AbilityVersion::from_package(package);
    GrantRow {
        agent_id: agent.into(),
        ability: version.ability.clone(),
        reach: version.reach.clone(),
        reach_digest: version.reach_digest.clone(),
        acts_allowed: version.acts,
        picks: Picks {
            sites: version.reach.sites.clone(),
            apps: Default::default(),
            stores: version
                .reach
                .stores
                .iter()
                .map(|store| (store.clone(), vec!["picked".into()]))
                .collect(),
        },
        granted_at_ms: 10,
        machine_uuid: None,
    }
}

/// An Automations run's management route, stamped by the daemon for `agent`.
fn automation_facts(agent: &str) -> AcceptedBindFacts {
    let basal = Principal::Reserved {
        module_id: "basal".into(),
    };
    let prefrontal = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let stamp = ScopeStamp::new(prefrontal, "catalog-test", 1, ScopeKind::Head)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(agent.into()))
                .with_flow_id(Some("test-flow".into())),
        )
        .with_owner_authorized(true);
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "catalog"),
        Some(basal),
        Some(&json!({"agentProjectId": agent, "sessionKind": "primary"})),
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(stamp));
    facts.identity.agent_project_id = agent.into();
    facts.agent_project_id_attested = true;
    facts.flow_id = Some("test-flow".into());
    facts.acts_as_agent = true;
    assert_eq!(
        cerebellum_ability_service::ability_use::agent(&facts),
        Some(agent)
    );
    facts
}

fn codemode_facts(head_module: &str) -> AcceptedBindFacts {
    let owner = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let head = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "catalog"),
        Some(Principal::Reserved {
            module_id: head_module.into(),
        }),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        ScopeStamp::new(owner.clone(), "catalog-head", 1, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(ScopeAttributes::new().with_agent_id(Some(AGENT.into()))),
    ));
    let mut run = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "catalog"),
        Some(Principal::Reserved {
            module_id: "basal".into(),
        }),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        ScopeStamp::new(owner.clone(), "catalog-run", 1, ScopeKind::Ephemeral)
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_agent_id(Some(AGENT.into()))
                    .with_run_id(Some("catalog-run".into())),
            )
            .with_parent(Some(ScopeParent::new(owner, "catalog-head", 1)))
            .with_parent_state(Some(ParentState::Linked)),
    ))
    .with_codemode_head(&head);
    run.call_mode = CallMode::Codemode;
    run
}

/// Send one management request body on a route, returning the request bytes
/// as sent and the reply frame.
async fn send(planes: &Planes, facts: AcceptedBindFacts, body: Value) -> (Vec<u8>, Frame) {
    cerebellum::for_tests::abilities::routes(planes).insert(CHANNEL, 1, facts);
    let body = serde_json::to_vec(&body).unwrap();
    let frame = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        CHANNEL,
        1,
        7,
        body.clone(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(30), outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    (body, reply)
}

async fn sample_planes(home: &Home) -> (std::sync::Arc<Reconciler>, Planes) {
    let install = home.load();
    let mut planner = calendar_fixture();
    planner.ck["body"]["ability"]["namespace"] = json!("calendar");
    let (planner_bytes, planner_pin) =
        publish_fixture(planner, PLANNER, "1.0.0", "inc-planner", true);
    let mut notes = calendar_fixture();
    notes.ck["body"]["ability"]["namespace"] = json!("browser_use");
    let (notes_bytes, notes_pin) =
        publish_fixture(notes, BROWSER_NOTES, "1.0.0", "inc-notes", true);
    let pins = [planner_pin, notes_pin];
    let active = super::generation("current", "active", &pins);
    run(
        &install,
        &Route::new(
            view(1, active, vec![], &pins),
            vec![planner_bytes, notes_bytes],
        ),
        "1",
    )
    .await
    .unwrap();
    let calendar = parse_builtin(builtin_manifest(cerebellum_ability::Token::Calendar)).unwrap();
    seed(&install, grant(AGENT, &calendar));
    let applied = install.applied_snapshot();
    let planner = super::copy_store(&install)
        .load(&applied.packages[PLANNER].copy)
        .unwrap();
    seed(&install, grant(AGENT, &planner.package));
    let planes = linux_list_planes(&install);
    (install.install, planes)
}

fn frame_json(bytes: &[u8]) -> Vec<u8> {
    let mut bytes = bytes.to_vec();
    bytes.push(b'\n');
    bytes
}

fn write_or_compare(name: &str, bytes: &[u8], write: bool) {
    let path = vectors_dir().join(format!("management/{name}.json"));
    if !cfg!(ability_package_host_reviewed)
        && matches!(
            name,
            "list.automation.reply" | "list.codemode.reply" | "guides.reply"
        )
    {
        // The published examples have installed abilities enabled. Without that
        // support only the installed rows and the planner guide can differ.
        assert!(
            !write,
            "record the published samples with installed abilities enabled"
        );
        let mut expected: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        if name == "guides.reply" {
            expected["result"]["guides"]
                .as_array_mut()
                .unwrap()
                .retain(|row| row["ability"] != PLANNER);
        } else {
            for row in expected["result"]["abilities"].as_array_mut().unwrap() {
                if matches!(row["ability"].as_str(), Some(PLANNER | BROWSER_NOTES)) {
                    row["unavailable"] = json!(super::KEYLESS);
                }
            }
        }
        assert_eq!(
            serde_json::from_slice::<Value>(bytes).unwrap(),
            expected,
            "{name}"
        );
        return;
    }
    if write {
        std::fs::write(&path, bytes).unwrap();
        return;
    }
    let recorded = std::fs::read(&path).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(
        String::from_utf8_lossy(&recorded),
        String::from_utf8_lossy(bytes),
        "{name} drifted; rerun with {WRITE_VECTORS}=1 and review the wire diff"
    );
    let checksum = format!(
        "{:x}  management/{name}.json",
        <sha2::Sha256 as sha2::Digest>::digest(&recorded)
    );
    assert!(
        std::fs::read_to_string(vectors_dir().join("SHA256SUMS"))
            .unwrap()
            .lines()
            .any(|line| line == checksum),
        "{name} does not match SHA256SUMS"
    );
}

#[tokio::test]
async fn automations_and_guides_match_the_recorded_sample() {
    let write = std::env::var(WRITE_VECTORS).is_ok_and(|value| value == "1");
    let home = Home::new();
    let (_install, planes) = sample_planes(&home).await;

    // Automations lists the run's own Fonso, with namespaces and the exact
    // action strings `ability_use` takes.
    let (request, reply) = send(
        &planes,
        automation_facts(AGENT),
        json!({"method": "ability_access.list", "params": {"agent_id": AGENT}}),
    )
    .await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let listed: Value = serde_json::from_slice(&reply.body).unwrap();
    let rows = listed["result"]["abilities"].as_array().unwrap();
    let row = |name: &str| rows.iter().find(|row| row["ability"] == name).unwrap();
    assert_eq!(row(CALENDAR)["namespace"], "calendar", "{listed}");
    assert_eq!(row(PLANNER)["namespace"], "calendar", "{listed}");
    assert_eq!(row(BROWSER_NOTES)["namespace"], "browser_use", "{listed}");
    assert_eq!(
        row(CALENDAR)["operations"],
        json!(["calendars.list", "events.list", "events.get"])
    );
    assert_eq!(row(PLANNER)["operations"], json!(["sample.read"]));
    for name in [CALENDAR, PLANNER] {
        assert_eq!(row(name)["state"], "granted", "{name}");
    }
    assert_eq!(row(BROWSER_NOTES)["state"], "none");
    write_or_compare("list.automation.request", &frame_json(&request), write);
    write_or_compare("list.automation.reply", &frame_json(&reply.body), write);

    // A run asking for another Fonso is refused like any caller without
    // operator authority. Automations treats it as no abilities.
    let (request, reply) = send(
        &planes,
        automation_facts(AGENT),
        json!({"method": "ability_access.list", "params": {"agent_id": "another-agent"}}),
    )
    .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"outcome": "operator_authority_required"})
    );
    write_or_compare("list.foreign-agent.request", &frame_json(&request), write);
    write_or_compare("list.foreign-agent.reply", &frame_json(&reply.body), write);

    // Prefrontal's guide read: built-in text, and the installed guide's
    // catalog path and digest. Only turned-on abilities appear.
    let frame = settings(&planes, "ability_access.guides", json!({"agent_id": AGENT})).await;
    assert_eq!(frame.header.ty, FrameType::Response);
    let guides: Value = serde_json::from_slice(&frame.body).unwrap();
    let rows = guides["result"]["guides"].as_array().unwrap();
    let calendar = if cfg!(ability_package_host_reviewed) {
        assert_eq!(rows.len(), 2, "{guides}");
        assert_eq!(rows[0]["ability"], PLANNER);
        assert_eq!(rows[0]["guide"]["path"], "GUIDE.md");
        assert!(rows[0]["guide"]["sha256"]
            .as_str()
            .is_some_and(cerebellum_ability_service::ability_catalog::verify::is_sha256));
        &rows[1]
    } else {
        assert_eq!(rows.len(), 1, "{guides}");
        &rows[0]
    };
    assert_eq!(calendar["ability"], CALENDAR);
    assert_eq!(
        calendar["guide"]["text"],
        cerebellum_ability::package::builtin_guide(cerebellum_ability::Token::Calendar)
    );
    let request = serde_json::to_vec(
        &json!({"method": "ability_access.guides", "params": {"agent_id": AGENT}}),
    )
    .unwrap();
    write_or_compare("guides.request", &frame_json(&request), write);
    write_or_compare("guides.reply", &frame_json(&frame.body), write);
}

#[tokio::test]
async fn codemode_lists_its_own_agent_and_matches_the_recorded_sample() {
    let write = std::env::var(WRITE_VECTORS).is_ok_and(|value| value == "1");
    let home = Home::new();
    let (_install, planes) = sample_planes(&home).await;
    let facts = codemode_facts("prefrontal");
    assert!(facts.flow_id.is_none());
    assert_eq!(
        cerebellum_ability_service::ability_use::agent(&facts),
        Some(AGENT)
    );
    let (request, reply) = send(
        &planes,
        facts,
        json!({"method": "ability_access.list", "params": {"agent_id": AGENT}}),
    )
    .await;
    assert_eq!(reply.header.ty, FrameType::Response);
    let listed: Value = serde_json::from_slice(&reply.body).unwrap();
    assert!(listed["result"]["abilities"].is_array(), "{listed}");
    write_or_compare("list.codemode.request", &frame_json(&request), write);
    write_or_compare("list.codemode.reply", &frame_json(&reply.body), write);
}

#[tokio::test]
async fn codemode_refuses_foreign_agents_and_non_list_methods() {
    let home = Home::new();
    let (_install, planes) = sample_planes(&home).await;
    let facts = codemode_facts("prefrontal");
    assert_eq!(
        cerebellum_ability_service::ability_use::agent(&facts),
        Some(AGENT)
    );
    for (method, params) in [
        ("ability_access.list", json!({"agent_id": "another-agent"})),
        ("ability_access.automations", json!({})),
        ("ability_access.guides", json!({"agent_id": AGENT})),
        (
            "ability_access.get",
            json!({"agent_id": AGENT, "ability": CALENDAR}),
        ),
        (
            "ability_access.choices",
            json!({"agent_id": AGENT, "ability": CALENDAR}),
        ),
        (
            "ability_access.grant",
            json!({"agent_id": AGENT, "ability": CALENDAR, "reach_digest": "sha256:test", "picks": {"calendar": ["picked"]}}),
        ),
        (
            "ability_access.revoke",
            json!({"agent_id": AGENT, "ability": CALENDAR}),
        ),
    ] {
        let (_, reply) = send(
            &planes,
            facts.clone(),
            json!({"method": method, "params": params}),
        )
        .await;
        assert_eq!(reply.header.ty, FrameType::Response);
        assert_eq!(
            serde_json::from_slice::<Value>(&reply.body).unwrap(),
            json!({"outcome": "operator_authority_required"}),
            "{method}"
        );
    }
}

#[tokio::test]
async fn codemode_refuses_a_head_ineligible_for_ability_use() {
    let home = Home::new();
    let (_install, planes) = sample_planes(&home).await;
    let facts = codemode_facts("broca");
    // The runner may carry this head, but the stamp does not delegate agent authority.
    assert!(facts.head_context().is_runner_head_route());
    assert_eq!(cerebellum_ability_service::ability_use::agent(&facts), None);
    let (_, reply) = send(
        &planes,
        facts,
        json!({"method": "ability_access.list", "params": {"agent_id": AGENT}}),
    )
    .await;
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(
        serde_json::from_slice::<Value>(&reply.body).unwrap(),
        json!({"outcome": "operator_authority_required"})
    );
}

#[tokio::test]
async fn automations_may_read_only_the_list() {
    let home = Home::new();
    let (_install, planes) = sample_planes(&home).await;
    for (method, params) in [
        ("ability_access.automations", json!({})),
        ("ability_access.guides", json!({"agent_id": AGENT})),
        (
            "ability_access.get",
            json!({"agent_id": AGENT, "ability": CALENDAR}),
        ),
        (
            "ability_access.revoke",
            json!({"agent_id": AGENT, "ability": CALENDAR}),
        ),
        (
            "ability_access.choices",
            json!({"agent_id": AGENT, "ability": CALENDAR}),
        ),
    ] {
        let (_, reply) = send(
            &planes,
            automation_facts(AGENT),
            json!({"method": method, "params": params}),
        )
        .await;
        assert_eq!(
            serde_json::from_slice::<Value>(&reply.body).unwrap(),
            json!({"outcome": "operator_authority_required"}),
            "{method}"
        );
    }
    // The revoke above was refused, so both grants still stand.
    let (_, reply) = send(
        &planes,
        automation_facts(AGENT),
        json!({"method": "ability_access.list", "params": {"agent_id": AGENT}}),
    )
    .await;
    let listed: Value = serde_json::from_slice(&reply.body).unwrap();
    let granted = listed["result"]["abilities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["state"] == "granted")
        .count();
    assert_eq!(granted, 2, "{listed}");
}
