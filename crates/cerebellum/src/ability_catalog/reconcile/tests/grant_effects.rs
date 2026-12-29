use super::*;
use crate::ability_catalog::lookup::Lookup;
use crate::ability_grants::{
    card_picks::{self, PickError, Surface},
    turn_on::{CallAnswer, FreshChoices, TurnOnSettlement},
};
use crate::ability_grants::{
    turn_on::AbilityVersion, GrantPair, GrantRow, GuardRefusal, InvocationGuard, Picks,
};
use crate::cingulate_client::{
    desk::ConsentDesk,
    features::CingulateFeatures,
    live_call::{CallHold, LiveCall},
    route::BoxFuture,
    wire, Reply, ScriptedCingulate,
};
use crate::{test_support::cause_samples, AcceptedBindFacts, Planes};
use cerebellum_ability::{page::ScopeChoice, Platform, Token};
use subc_protocol::{
    peer::OperatorApp,
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::sync::mpsc;

pub(super) fn row(install: &Reconciler, agent: &str) -> (GrantRow, AbilityVersion) {
    let applied = install.applied.get();
    let copy = install.copies.load(&applied.packages[ROOT].copy).unwrap();
    let version = AbilityVersion::from_package(&copy.package);
    (
        GrantRow {
            agent_id: agent.into(),
            ability: ROOT.into(),
            reach: version.reach.clone(),
            reach_digest: version.reach_digest.clone(),
            acts_allowed: version.acts,
            picks: Picks {
                mail_address: None,
                sites: version.reach.sites.clone(),
                apps: version
                    .reach
                    .apps
                    .iter()
                    .map(|app| app.title.clone())
                    .collect(),
                stores: version
                    .reach
                    .stores
                    .iter()
                    .map(|store| (store.clone(), vec!["picked".into()]))
                    .collect(),
            },
            granted_at_ms: 10,
            machine_uuid: None,
        },
        version,
    )
}

pub(super) fn seed(install: &Reconciler, row: GrantRow) {
    let stamp = install
        .grants
        .snapshot(&row.agent_id, &row.ability)
        .unwrap()
        .stamp;
    install
        .grants
        .compare_and_write(row, stamp)
        .unwrap()
        .unwrap();
}

fn added_site() -> Fixture {
    let mut fixture = calendar_fixture();
    fixture.ability["reach"]["sites"] = json!(["https://example.com"]);
    fixture
}

#[tokio::test]
async fn covered_update_intersects_the_row_and_invalidates_the_old_invocation() {
    let home = Home::new();
    let install = home.load();
    let mut fixture = Fixture::new();
    fixture.ability["operations"][0]["acts"] = json!(true);
    fixture.ck["body"]["ability"]["actions"] = json!({"reads": 0, "acts": 1});
    let (old, pin) = publish_fixture(fixture, ROOT, "1.0.0", "inc", true);
    run(&install, &active(1, "old", &[pin], vec![old]), "1")
        .await
        .unwrap();
    let (old_row, version) = row(&install, "agent");
    seed(&install, old_row);
    let before = install.grants.snapshot("agent", ROOT).unwrap();
    let guard = InvocationGuard::bind(
        &install.grants,
        before.row.as_ref().unwrap(),
        before.stamp,
        version,
        None,
        None,
    )
    .unwrap();
    assert_eq!(guard.check(), Ok(()));

    let mut fixture = calendar_fixture();
    fixture.ability["reach"]["sites"] = json!(["https://localhost"]);
    let (new, pin) = publish_fixture(fixture, ROOT, "2.0.0", "inc", true);
    run(&install, &next(2, &[pin], vec![new]), "2")
        .await
        .unwrap();
    let after = install.grants.snapshot("agent", ROOT).unwrap();
    let narrowed = after.row.unwrap();
    assert!(!narrowed.acts_allowed);
    assert!(narrowed.reach.apps.is_empty() && narrowed.picks.apps.is_empty());
    assert_eq!(narrowed.reach.sites, ["https://localhost"]);
    assert_eq!(narrowed.picks.sites, narrowed.reach.sites);
    assert_eq!(narrowed.reach.stores, ["cap/calendar.read@1"]);
    assert_eq!(
        narrowed.picks.stores,
        [("cap/calendar.read@1".into(), vec!["picked".into()])].into()
    );
    assert_eq!(
        narrowed.reach_digest,
        install.applied.get().packages[ROOT].reach_digest
    );
    assert_ne!(before.stamp, after.stamp);
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));
    assert!(install.events.drain_queued_access_changes().is_empty());
    assert!(install.reports.queued().is_empty());
}

/// The person allowed the ability's acting operations as they were. An update asks
/// again only when it adds such an operation or changes one.
#[tokio::test]
async fn an_update_asks_again_only_for_a_new_or_changed_acting_operation() {
    fn operation(name: &str, acts: bool) -> Value {
        let mut operation = calendar_fixture().ability["operations"][0].clone();
        operation["name"] = json!(name);
        operation["acts"] = json!(acts);
        operation["input"] = json!({
            "type": "object", "additionalProperties": false, "required": [],
            "properties": {"description": {"type": "array", "items": {"anyOf": [
                {"type": "string", "enum": ["first", "second"], "maxLength": 10},
                {"type": "integer"}
            ]}}}
        });
        operation
    }
    fn version(operations: &[Value], number: &str) -> (Published, Value) {
        let mut fixture = calendar_fixture();
        let acts = operations.iter().filter(|one| one["acts"] == true).count();
        fixture.ability["operations"] = json!(operations);
        fixture.ck["body"]["ability"]["actions"] =
            json!({"reads": operations.len() - acts, "acts": acts});
        publish_fixture(fixture, ROOT, number, "inc", true)
    }
    let (add, list) = (operation("event.add", true), operation("event.list", false));
    let mut prose = add.clone();
    prose["title"] = json!("Add an event");
    prose["summary"] = json!("Adds an event.");
    prose["input"]["title"] = json!("Event input");
    prose["input"]["properties"]["description"]["items"]["anyOf"][0]["description"] =
        json!("Choose a label for this event.");
    let mut changed_enum = add.clone();
    changed_enum["input"]["properties"]["description"]["items"]["anyOf"][0]["enum"] =
        json!(["first", "third"]);
    let mut changed_limit = add.clone();
    changed_limit["input"]["properties"]["description"]["items"]["anyOf"][0]["maxLength"] =
        json!(20);
    let mut changed_type = add.clone();
    changed_type["input"]["properties"]["description"]["items"]["anyOf"][1]["type"] =
        json!("boolean");
    let mut changed_member = add.clone();
    changed_member["input"]["properties"]["title"] = json!({"type": "string"});
    let mut now_acts = list.clone();
    now_acts["acts"] = json!(true);
    for (case, updated, kept) in [
        ("the same operations", vec![add.clone(), list.clone()], true),
        (
            "a new acting operation",
            vec![add.clone(), list.clone(), operation("event.delete", true)],
            false,
        ),
        ("only wording changed", vec![prose, list.clone()], true),
        ("a changed enum", vec![changed_enum, list.clone()], false),
        ("a changed limit", vec![changed_limit, list.clone()], false),
        ("a changed type", vec![changed_type, list.clone()], false),
        (
            "a new member named like an annotation",
            vec![changed_member, list.clone()],
            false,
        ),
        (
            "a reading operation now acts",
            vec![add.clone(), now_acts],
            false,
        ),
        (
            "a new reading operation",
            vec![add, list.clone(), operation("event.find", false)],
            true,
        ),
        ("a removed acting operation", vec![list.clone()], true),
    ] {
        let home = Home::new();
        let install = home.load();
        let (old, pin) = version(&[operation("event.add", true), list.clone()], "1.0.0");
        run(&install, &active(1, "old", &[pin], vec![old]), "1")
            .await
            .unwrap();
        seed(&install, row(&install, "agent").0);
        let (new, pin) = version(&updated, "2.0.0");
        run(&install, &next(2, &[pin], vec![new]), "2")
            .await
            .unwrap();
        let after = install.grants.snapshot("agent", ROOT).unwrap().row;
        assert_eq!(after.is_some(), kept, "{case}");
        assert_eq!(install.withdrawn("agent", ROOT).unwrap(), !kept, "{case}");
        assert_eq!(install.reports.queued().len(), usize::from(!kept), "{case}");
    }
}

fn acting_fixture(adds_operation: bool) -> Fixture {
    let mut fixture = calendar_fixture();
    fixture.ability["operations"][0]["acts"] = json!(true);
    let acts = if adds_operation {
        let mut operation = fixture.ability["operations"][0].clone();
        operation["name"] = json!("sample.delete");
        fixture.ability["operations"]
            .as_array_mut()
            .unwrap()
            .push(operation);
        2
    } else {
        1
    };
    fixture.ck["body"]["ability"]["actions"] = json!({"reads": 0, "acts": acts});
    fixture
}

#[tokio::test]
async fn an_install_without_its_old_record_asks_again_before_it_can_act() {
    for missing_directory in [true, false] {
        let home = Home::new();
        let before = home.load();
        let (old, pin) = publish_fixture(acting_fixture(false), ROOT, "1.0.0", "inc", true);
        run(&before, &active(1, "old", &[pin], vec![old]), "1")
            .await
            .unwrap();
        for agent in ["agent", "other"] {
            seed(&before, row(&before, agent).0);
        }
        let mut builtin = row(&before, "agent").0;
        let builtin_name = "@cortexkit/ability-calendar";
        builtin.ability = builtin_name.into();
        seed(&before, builtin);
        let builtin_saved = before.grants.snapshot("agent", builtin_name).unwrap().row;
        drop(before);

        if missing_directory {
            fs::remove_dir_all(home.file("")).unwrap();
        } else {
            fs::write(home.file(APPLIED_FILE), b"broken").unwrap();
            assert!(home.try_load().is_err());
            fs::remove_file(home.file(APPLIED_FILE)).unwrap();
        }
        let install = home.load();
        assert!(install.never_refreshed());
        let (new, pin) = publish_fixture(acting_fixture(true), ROOT, "2.0.0", "inc", true);
        run(&install, &next(2, &[pin], vec![new]), "2")
            .await
            .unwrap();
        for agent in ["agent", "other"] {
            assert!(install.grants.snapshot(agent, ROOT).unwrap().row.is_none());
            assert!(install.withdrawn(agent, ROOT).unwrap());
        }
        assert_eq!(
            install.events.drain_queued_access_changes(),
            ["agent", "other"].map(|agent| json!({"agent_id":agent,"ability":ROOT,"state":"none"}))
        );
        assert_eq!(install.reports.queued().len(), 2);
        assert_eq!(
            install.grants.snapshot("agent", builtin_name).unwrap().row,
            builtin_saved
        );
        install.set_host_reviewed(true);
        let planes = lookup::planes(&home, &install);
        let answer =
            reply(&invoke_with_args(&planes, ROOT, "sample.delete", json!({}), true).await);
        assert_eq!(answer["outcome"], "ability_off");
        assert_eq!(answer["message"], "This ability is off for this Fonso.");
        assert_eq!(
            answer["remedy"],
            "Turn on this ability in this Fonso's settings."
        );
    }
}

#[tokio::test]
async fn an_install_without_its_old_record_narrows_a_read_only_permission() {
    let home = Home::new();
    let before = home.load();
    let (old, pin) = publish_fixture(added_site(), ROOT, "1.0.0", "inc", true);
    run(&before, &active(1, "old", &[pin], vec![old]), "1")
        .await
        .unwrap();
    let old_row = row(&before, "agent").0;
    assert!(!old_row.acts_allowed);
    assert_eq!(old_row.picks.sites, ["https://example.com"]);
    seed(&before, old_row.clone());
    drop(before);
    fs::remove_dir_all(home.file("")).unwrap();

    let install = home.load();
    let (new, pin) = publish_fixture(calendar_fixture(), ROOT, "2.0.0", "inc", true);
    run(&install, &next(2, &[pin], vec![new]), "2")
        .await
        .unwrap();
    let kept = install.grants.snapshot("agent", ROOT).unwrap().row.unwrap();
    assert!(kept.reach.sites.is_empty() && kept.picks.sites.is_empty());
    assert_eq!(kept.picks.stores, old_row.picks.stores);
    assert!(!kept.acts_allowed);
    assert!(!install.withdrawn("agent", ROOT).unwrap());
    assert!(install.events.drain_queued_access_changes().is_empty());
}

#[tokio::test]
async fn the_first_refresh_with_an_intact_installation_record_keeps_acting_permission() {
    let home = Home::new();
    let before = home.load();
    let (old, pin) = publish_fixture(acting_fixture(false), ROOT, "1.0.0", "inc", true);
    let pins = std::slice::from_ref(&pin);
    run(&before, &active(1, "old", pins, vec![old]), "1")
        .await
        .unwrap();
    seed(&before, row(&before, "agent").0);
    let saved = before.grants.snapshot("agent", ROOT).unwrap().row;
    drop(before);

    let install = home.load();
    assert!(install.installed(ROOT));
    let stamp = install.grants.snapshot("agent", ROOT).unwrap().stamp;
    run(&install, &active(2, "new-generation", pins, vec![]), "2")
        .await
        .unwrap();
    assert_eq!(install.applied_snapshot().revision, 2);
    let after = install.grants.snapshot("agent", ROOT).unwrap();
    assert_eq!(after.row, saved);
    assert_eq!(after.stamp, stamp);
    assert!(!install.withdrawn("agent", ROOT).unwrap());
    assert!(install.events.drain_queued_access_changes().is_empty());
}

#[tokio::test]
async fn commit_uses_rows_held_after_ack_including_a_new_checked_grant() {
    let home = Home::new();
    let install = home.load();
    apply_card_version(&install, 1, "1.0.0", "inc", false).await;
    seed(&install, row(&install, "turned-off").0);
    let new_row = row(&install, "turned-on").0;
    let (bytes, entry) = publish_fixture(added_site(), ROOT, "2.0.0", "inc", true);
    let mut route = next(2, &[entry], vec![bytes]);
    let store = install.grants.clone();
    route.before_ack = Some(Arc::new(move || {
        store.revoke("turned-off", ROOT).unwrap();
        let stamp = store.snapshot("turned-on", ROOT).unwrap().stamp;
        let committed = store
            .commit_settings_grant(new_row.clone(), stamp, || true)
            .unwrap();
        assert!(matches!(
            committed,
            crate::ability_grants::GrantCommit::Saved(_)
        ));
    }));
    run(&install, &route, "2").await.unwrap();
    assert!(install
        .grants
        .snapshot("turned-off", ROOT)
        .unwrap()
        .row
        .is_none());
    assert!(install
        .grants
        .snapshot("turned-on", ROOT)
        .unwrap()
        .row
        .is_none());
    assert!(!install.withdrawn("turned-off", ROOT).unwrap());
    assert!(install.withdrawn("turned-on", ROOT).unwrap());
    assert_eq!(
        install.events.drain_queued_access_changes(),
        [json!({"agent_id":"turned-on","ability":ROOT,"state":"none"})]
    );
    let reports = install.reports.queued();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].kind,
        crate::ability_catalog::report_intent::Kind::Clear
    );
    assert_eq!(reports[0].incarnation, "inc");
}

#[tokio::test]
async fn removal_withdraws_all_rows_retires_the_last_held_copy_and_does_not_report_clear() {
    let home = Home::new();
    let install = home.load();
    let (bytes, pin) = publish_fixture(calendar_fixture(), ROOT, "1.0.0", "inc", true);
    run(
        &install,
        &active(1, "old", std::slice::from_ref(&pin), vec![bytes]),
        "1",
    )
    .await
    .unwrap();
    let (first, version) = row(&install, "first");
    seed(&install, first);
    seed(&install, row(&install, "second").0);
    install
        .records
        .write_withdrawn(&[GrantPair::new("withdrawn", ROOT)].into())
        .unwrap();
    let before = install.grants.snapshot("first", ROOT).unwrap();
    let guard = InvocationGuard::bind(
        &install.grants,
        before.row.as_ref().unwrap(),
        before.stamp,
        version,
        None,
        None,
    )
    .unwrap();
    let copy = install
        .copies
        .load(&install.applied.get().packages[ROOT].copy)
        .unwrap();
    let second_hold = install
        .copies
        .load(&install.applied.get().packages[ROOT].copy)
        .unwrap();
    run(&install, &next(2, &[], vec![]), "2").await.unwrap();
    assert!(install
        .grants
        .snapshot("first", ROOT)
        .unwrap()
        .row
        .is_none());
    assert!(install
        .grants
        .snapshot("second", ROOT)
        .unwrap()
        .row
        .is_none());
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));
    assert!(install.records.withdrawn().unwrap().is_empty());
    assert_eq!(
        install.events.drain_queued_access_changes(),
        [
            json!({"agent_id":"first","ability":ROOT,"state":"none"}),
            json!({"agent_id":"second","ability":ROOT,"state":"none"}),
        ]
    );
    assert!(install.reports.queued().is_empty());
    drop(copy);
    assert!(home.copy(&pin).is_dir());
    drop(second_hold);
    assert!(!home.copy(&pin).exists());

    let (reinstalled, pin) =
        publish_fixture(calendar_fixture(), ROOT, "2.0.0", "reinstalled", true);
    run(
        &install,
        &active(3, "reinstalled", &[pin], vec![reinstalled]),
        "3",
    )
    .await
    .unwrap();
    assert!(install.installed(ROOT));
    for agent in ["first", "second", "withdrawn"] {
        assert!(install.grants.snapshot(agent, ROOT).unwrap().row.is_none());
        assert!(!install.withdrawn(agent, ROOT).unwrap());
    }
    assert!(install.events.drain_queued_access_changes().is_empty());
}

async fn replay_after_interruption(point: commit::ReplayStop) {
    let home = Home::new();
    let install = home.load();
    apply_card_version(&install, 1, "1.0.0", "inc", false).await;
    let expected: Vec<_> = ["a", "b", "c"]
        .into_iter()
        .map(|agent| {
            seed(&install, row(&install, agent).0);
            json!({"agent_id":agent,"ability":ROOT,"state":"none"})
        })
        .collect();
    let (bytes, entry) = publish_fixture(added_site(), ROOT, "2.0.0", "inc", true);
    let mut route = next(2, &[entry], vec![bytes]);
    let read = GenerationRead::parse(route.generation.clone()).unwrap();
    let target = read.ready().unwrap();
    let deadline = untimed_deadline();
    let (verified, holds) = install
        .verify_target(&mut route, target, 2, &DeferredRemovals::new(), deadline)
        .await
        .unwrap();
    let mut pending = Pending::new(&install.applied.get(), verified);
    let mut state = State::default();
    install.stage(&mut state, pending.clone()).unwrap();
    install
        .ack(&mut state, &mut route, &read, target, deadline)
        .await
        .unwrap();
    drop(holds);

    *install.replay_stop.lock().unwrap() = Some(point);
    install.commit_attempt(&mut pending, false).unwrap_err();
    assert!(home
        .records()
        .load()
        .unwrap()
        .1
        .unwrap()
        .committing
        .is_some());
    for agent in ["a", "b", "c"] {
        assert!(install.grants.snapshot(agent, ROOT).unwrap().row.is_none());
        assert_eq!(
            install.withdrawn(agent, ROOT).unwrap(),
            point != commit::ReplayStop::Rows
        );
    }
    assert_eq!(
        home.records().load().unwrap().0.revision,
        if point == commit::ReplayStop::Rows {
            1
        } else {
            2
        }
    );
    let published = install.events.drain_queued_access_changes();
    let delivered_before_crash: Vec<_> = published.into_iter().take(1).collect();
    if point == commit::ReplayStop::Notices {
        assert_eq!(delivered_before_crash, expected[..1]);
        // The bus delivered only the first notice; the rest of the process's
        // in-memory queue is lost. The pending commit owes the entire batch.
    } else {
        assert!(delivered_before_crash.is_empty());
    }
    drop(install);

    let reopened = home.load();
    assert_no_pending(&home);
    assert_eq!(reopened.applied.get().revision, 2);
    assert_eq!(reopened.events.drain_queued_access_changes(), expected);
    assert_eq!(reopened.reports.queued().len(), 3);
    for agent in ["a", "b", "c"] {
        assert!(reopened.withdrawn(agent, ROOT).unwrap());
        assert!(reopened.grants.snapshot(agent, ROOT).unwrap().row.is_none());
    }
}

#[tokio::test]
async fn startup_replays_after_saving_grants_before_withdrawn_markers() {
    replay_after_interruption(commit::ReplayStop::Rows).await;
}

#[tokio::test]
async fn startup_replays_all_notices_after_publishing_applied() {
    replay_after_interruption(commit::ReplayStop::Applied).await;
}

#[tokio::test]
async fn startup_replays_all_three_notices_after_the_first_was_delivered() {
    replay_after_interruption(commit::ReplayStop::Notices).await;
}

/// A crash after saving a grant can leave the marker of an earlier withdrawal
/// behind. Startup keeps the marker, and it must not turn the new grant off.
#[tokio::test]
async fn a_marker_left_beside_a_saved_grant_does_not_turn_it_off_after_a_restart() {
    let home = Home::new();
    let install = home.load();
    apply_card_version(&install, 1, "1.0.0", "inc", false).await;
    mark_withdrawn(&install, "agent");
    let saved = row(&install, "agent").0;
    seed(&install, saved.clone());
    drop(install);

    let reopened = home.load();
    reopened.set_host_reviewed(true);
    assert!(reopened.withdrawn("agent", ROOT).unwrap());
    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    planes.catalog = Some(home.consumer(&reopened));
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(reopened.grants.clone());
    // `invoke` sends an invalid input, which is refused only after the marker
    // check has passed.
    assert_eq!(
        reply(&invoke(&planes, ROOT, false).await)["outcome"],
        "ability_input_invalid"
    );
    let stored = reopened
        .grants
        .snapshot("agent", ROOT)
        .unwrap()
        .row
        .unwrap();
    assert_eq!(stored.picks, saved.picks);

    // Without the row, the same marker refuses the call.
    reopened.grants.revoke("agent", ROOT).unwrap();
    assert_eq!(
        reply(&invoke(&planes, ROOT, false).await)["outcome"],
        "ability_off"
    );
}

fn principal(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

pub(super) fn tool_facts(flow: bool) -> AcceptedBindFacts {
    tool_facts_for("agent", flow)
}

pub(super) fn tool_facts_for(agent: &str, flow: bool) -> AcceptedBindFacts {
    let stamp = ScopeStamp::new(principal("prefrontal"), "catalog-test", 1, ScopeKind::Head)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(agent.into()))
                .with_flow_id(flow.then(|| "test-flow".into())),
        )
        .with_owner_authorized(true);
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "catalog"),
        Some(principal(if flow { "basal" } else { "prefrontal" })),
        Some(&json!({"agentProjectId":agent, "sessionKind":"primary"})),
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(stamp));
    facts.identity.agent_project_id = agent.into();
    facts.agent_project_id_attested = true;
    if flow {
        facts.flow_id = Some("test-flow".into());
        facts.acts_as_agent = true;
    }
    assert_eq!(crate::ability_use::agent(&facts), Some(agent));
    facts
}

pub(super) async fn invoke(planes: &Planes, name: &str, flow: bool) -> Frame {
    // This would fail input validation without the commit or withdrawn check.
    invoke_with_args(planes, name, "sample.read", false.into(), flow).await
}

pub(super) async fn invoke_with_args(
    planes: &Planes,
    name: &str,
    action: &str,
    input: Value,
    flow: bool,
) -> Frame {
    let facts = tool_facts(flow);
    planes.routes.insert(20, 1, facts.clone());
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        20,
        1,
        7,
        b"{}".to_vec(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    let args = json!({"ability":name,"action":action,"input":input});
    crate::call_context::CALL_DEADLINE
        .scope(
            Instant::now() + Duration::from_secs(10),
            crate::tool_dispatch::ability_calls::handle(
                &frame,
                &writer,
                &facts,
                planes,
                Some(&args),
                Default::default(),
            ),
        )
        .await
        .unwrap();
    outgoing.try_recv().unwrap()
}

pub(super) async fn settings(planes: &Planes, method: &str, params: Value) -> Frame {
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "catalog"),
        Some(Principal::Direct),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    planes.routes.insert(19, 1, facts);
    let body = serde_json::to_vec(&json!({"method":method,"params":params})).unwrap();
    let frame = Frame::build(FrameType::Request, crate::control_flags(), 19, 1, 7, body).unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    // A hang guard only: a cold Windows runner can take over 2 s to answer.
    tokio::time::timeout(Duration::from_secs(30), outgoing.recv())
        .await
        .unwrap()
        .unwrap()
}

pub(super) fn reply(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}

struct Held;
impl CallHold for Held {
    fn held(&self) -> bool {
        true
    }
}

struct MustNotReadPicks;
impl FreshChoices for MustNotReadPicks {
    fn list(&self, _: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
        panic!("a settling install must refuse before reading fresh picks")
    }
}

#[tokio::test]
async fn live_applied_write_failure_blocks_catalog_use_and_list_until_detached_retry() {
    let home = Home::new();
    let install = home.load();
    apply_card_version(&install, 1, "1.0.0", "inc", false).await;
    seed(&install, row(&install, "agent").0);
    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    planes.catalog = Some(home.consumer(&install));
    let management = Arc::get_mut(&mut planes.management).unwrap();
    management.abilities.ability_grants = Some(install.grants.clone());
    // Windows offers no built-in ability to ask for.
    management.abilities.abilities.pretend(Platform::Linux);

    let cingulate = ScriptedCingulate::new().accept_execution_reports();
    cingulate.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: true,
        ..Default::default()
    }));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let live =
        LiveCall::with_hold_for_test(tool_facts(false).scope.as_ref(), Arc::new(Held)).unwrap();
    let mut session = desk.session(&live).await.unwrap();
    let selected = install.select(ROOT).unwrap().unwrap();
    let version = AbilityVersion::from_package(&selected.copy.package);
    let offer = card_picks::build(
        &version.reach,
        Platform::Linux,
        Surface::Card,
        |_| None,
        |_| async {
            Ok(vec![ScopeChoice {
                id: "live".into(),
                label: "Live".into(),
                account: None,
                kind: None,
                detail: None,
            }])
        },
    )
    .await
    .unwrap();
    cingulate.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":"el_busy"})),
    );
    let filing = install
        .grants
        .file_turn_on_with_identity(
            &mut session,
            &selected.copy.package,
            offer,
            None,
            Some(&selected.identity),
        )
        .await
        .unwrap();

    let (bytes, entry) = publish_fixture(added_site(), ROOT, "2.0.0", "inc", true);
    let mut route = next(2, &[entry], vec![bytes]);
    let path = home.file(APPLIED_FILE);
    let obstacle = path.clone();
    route.before_ack = Some(Arc::new(move || {
        fs::remove_file(&obstacle).unwrap();
        fs::create_dir(&obstacle).unwrap();
    }));
    let waiter = tokio::spawn({
        let install = install.clone();
        async move { run(&install, &route, "2").await }
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        while install
            .grants
            .snapshot("agent", ROOT)
            .unwrap()
            .row
            .is_some()
            || !install.withdrawn("agent", ROOT).unwrap()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(path.is_dir());
    assert_eq!(install.applied.get().revision, 1);
    assert!(install.withdrawn("agent", ROOT).unwrap());
    // Cancel the original waiter before the inbound probes spend their refresh
    // budgets. Leave the obstacle at the applied-record path until they finish.
    waiter.abort();
    assert!(waiter.await.unwrap_err().is_cancelled());
    let refusals = COMMIT_REFUSED.load(Relaxed);
    let listed = settings(&planes, "ability_access.list", json!({"agent_id":"agent"})).await;
    let granted = settings(
        &planes,
        "ability_access.grant",
        json!({"agent_id":"agent","ability":ROOT,"reach_digest":"sha256:test","picks":{}}),
    )
    .await;
    for (name, frame) in [("list", &listed), ("grant", &granted)] {
        let name = format!("ability_access.{name}.updating");
        cause_samples::sample(&name, frame.header.ty, &reply(frame));
    }
    for frame in [
        invoke(&planes, ROOT, false).await,
        invoke(&planes, ROOT, true).await,
        listed,
        granted,
    ] {
        assert_eq!(frame.header.ty, FrameType::Error, "{}", reply(&frame));
        assert_eq!(reply(&frame)["code"], "unavailable");
        assert_eq!(reply(&frame)["detail"]["retryable"], true);
    }
    assert!(COMMIT_REFUSED.load(Relaxed) >= refusals + 4);
    let settlement = TurnOnSettlement {
        grants: &install.grants,
        resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
            Lookup::Available(version.clone())
        }),
        choices: &MustNotReadPicks,
        publish: &|_| panic!("a committing install cannot save a card grant"),
        catalog: Some(&install),
    };
    cingulate.then(
        wire::CONSENT_AWAIT,
        Reply::Result(json!({
            "elicitation_id": filing.ask_id(), "state":"answered", "answered_choice_id":"allow",
            "picks_digest":filing.offered.picks_digest, "presence":"verified",
            "selections":{"calendar":[filing.offered.card_picks.sections[0].options[0].id]},
        })),
    );
    assert!(matches!(
        settlement
            .await_filed(
                &mut session,
                &filing,
                Duration::from_secs(5),
                std::future::pending()
            )
            .await,
        CallAnswer::Store(StoreError::CatalogCommitting)
    ));
    let builtin = settings(
        &planes,
        "ability_access.get",
        json!({"agent_id":"agent","ability":"@cortexkit/ability-calendar"}),
    )
    .await;
    assert_eq!(builtin.header.ty, FrameType::Response);
    assert_eq!(reply(&builtin)["result"]["state"], "none");

    fs::remove_dir(&path).unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while install.committing.load(Acquire) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_no_pending(&home);
    assert_eq!(install.applied.get().revision, 2);
    assert_eq!(
        install.events.drain_queued_access_changes(),
        [json!({"agent_id":"agent","ability":ROOT,"state":"none"})]
    );
    assert_eq!(
        settings(&planes, "ability_access.list", json!({"agent_id":"agent"}))
            .await
            .header
            .ty,
        FrameType::Response
    );
    for flow in [false, true] {
        let frame = invoke(&planes, ROOT, flow).await;
        assert_eq!(frame.header.ty, FrameType::Response);
        assert_eq!(reply(&frame)["outcome"], "ability_off");
        assert_eq!(
            reply(&frame)["remedy"],
            "Turn on this ability in this Fonso's settings."
        );
    }
}
