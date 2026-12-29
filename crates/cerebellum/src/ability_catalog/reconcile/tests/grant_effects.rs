use super::*;
use crate::ability_grants::{
    turn_on::AbilityVersion, GrantPair, GrantRow, GuardRefusal, InvocationGuard, Picks,
};

pub(crate) use super::commit::ReplayStop;

pub(crate) fn committing(install: &Reconciler) -> bool {
    install.committing.load(Acquire)
}

pub(crate) fn commit_refusals() -> u64 {
    COMMIT_REFUSED.load(Relaxed)
}

pub(crate) fn applied_file(home: &TestHome<impl NoticeQueue>) -> PathBuf {
    home.file(APPLIED_FILE)
}

pub(crate) fn row(install: &Reconciler, agent: &str) -> (GrantRow, AbilityVersion) {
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

pub(crate) fn seed(install: &Reconciler, row: GrantRow) {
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

pub(in crate::ability_catalog) fn added_site() -> Fixture {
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

/// Lose the installation record without losing grants. Keep the installation
/// alive for the service to inspect the actual notifications and call the ability.
pub(crate) async fn restore_without_record<Q: NoticeQueue>(
    home: &TestHome<Q>,
    missing_directory: bool,
) -> Installation<Q> {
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
    assert_eq!(install.reports.queued().len(), 2);
    assert_eq!(
        install.grants.snapshot("agent", builtin_name).unwrap().row,
        builtin_saved
    );
    install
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

pub(crate) async fn check_commit<Q: NoticeQueue>(drain: fn(&Q) -> Vec<Value>) {
    let home = TestHome::<Q>::new();
    let install = home.load();
    install_card_version(&install, 1, "1.0.0", "inc", false).await;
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
        drain(&install.events),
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

pub(crate) async fn check_removal<Q: NoticeQueue>(drain: fn(&Q) -> Vec<Value>) {
    let home = TestHome::<Q>::new();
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
        drain(&install.events),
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
    assert!(drain(&install.events).is_empty());
}

pub(crate) async fn replay_after_interruption<Q: NoticeQueue>(
    point: ReplayStop,
    drain: fn(&Q) -> Vec<Value>,
) {
    let home = TestHome::<Q>::new();
    let install = home.load();
    install_card_version(&install, 1, "1.0.0", "inc", false).await;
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
    let published = drain(&install.events);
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
    assert_eq!(drain(&reopened.events), expected);
    assert_eq!(reopened.reports.queued().len(), 3);
    for agent in ["a", "b", "c"] {
        assert!(reopened.withdrawn(agent, ROOT).unwrap());
        assert!(reopened.grants.snapshot(agent, ROOT).unwrap().row.is_none());
    }
}
