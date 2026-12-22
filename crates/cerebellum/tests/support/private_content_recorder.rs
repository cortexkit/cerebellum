use super::*;
use scope_watch::ScopeKey;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const OTHER: &str = "other-agent";
const OUTSIDER: &str = "unrelated-agent";

fn open_store(seed: Option<&str>) -> (Scratch, Planes) {
    let scratch = Scratch::new();
    if let Some(raw) = seed {
        std::fs::write(scratch.path(), raw).unwrap();
    }
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    planes.private_content = Arc::new(durable_store(scratch.path()));
    match seed {
        Some(raw) => assert_eq!(std::fs::read(scratch.path()).unwrap(), raw.as_bytes()),
        None => assert!(!scratch.path().exists()),
    }
    (scratch, planes)
}

fn row<'a>(document: &'a Value, stamp: &ScopeStamp, retention: &str) -> Option<&'a Value> {
    let Principal::Reserved { module_id } = &stamp.owner else {
        panic!("expected a reserved owner")
    };
    document["sessions"].as_array().unwrap().iter().find(|row| {
        row["owner"] == module_id.as_str()
            && row["ref"] == stamp.scope_ref
            && row["scope_epoch"] == stamp.scope_epoch
            && row["retention"] == retention
    })
}

async fn desktop(planes: &Planes, facts: &AcceptedBindFacts) {
    reply(
        planes,
        facts,
        ReplyPlane::DesktopApp,
        json!({"state_text":"not stored"}),
    )
    .await;
}

fn child_facts(head: &ScopeStamp) -> AcceptedBindFacts {
    let child = program_stamp("child", FIXTURE_AGENT, head);
    assert_link(&child, head);
    bind_tool_scope(&child)
}

fn assert_link(child: &ScopeStamp, head: &ScopeStamp) {
    assert_ne!(child.kind, ScopeKind::Head);
    assert!(child.attributes.flow_id.is_none());
    assert_eq!(child.parent_state, Some(ParentState::Linked));
    assert_eq!(child.parent.as_ref(), Some(&exact_scope(head)));
    assert!(matches!(&head.owner, Principal::Reserved { module_id } if !module_id.is_empty()));
    assert_eq!(child.owner, head.owner);
    assert!(!head.scope_ref.is_empty());
    assert_ne!(child.scope_ref, head.scope_ref);
}

fn captured_run_after_routes_close(planes: &Planes) -> (ScopeStamp, AcceptedBindFacts) {
    let child = run(planes, "child", 2);
    let captured = capture_and_close_run(planes);
    assert_eq!(captured, child);
    let retained = captured.codemode_head.as_ref().unwrap();
    assert!(codemode::admitted_head_scope(retained).is_some());
    let head = retained.scope.clone().unwrap();
    assert_link(captured.scope.as_ref().unwrap(), &head);
    (head, captured)
}

fn capture_and_close_run(planes: &Planes) -> AcceptedBindFacts {
    let captured = planes.routes.get(2, 1).unwrap();
    assert!(planes.routes.remove(2, 1).is_some());
    assert!(planes.routes.remove(1, 1).is_some());
    captured
}

fn bind_live(planes: &Planes, channel: u16, facts: AcceptedBindFacts) {
    planes
        .scopes
        .note_capture_epoch(facts.scope.as_ref().unwrap());
    planes.routes.insert(channel, 1, facts);
}

#[derive(Clone, Copy)]
enum HeadRecord<'a> {
    Empty,
    Desktop,
    Veto(Option<&'a str>),
    ExistingSignedInSite(&'a Value),
}

async fn inspect_delivery(
    scratch: &Scratch,
    planes: &Planes,
    child: &ScopeStamp,
    head: &ScopeStamp,
    expected: HeadRecord<'_>,
) {
    let expected_sources = match expected {
        HeadRecord::Empty => json!([]),
        HeadRecord::Desktop => json!(["desktop_app"]),
        HeadRecord::Veto(_) => json!(ALL_SOURCES),
        HeadRecord::ExistingSignedInSite(_) => json!(["signed_in_site"]),
    };
    // A forged self-link still records the child. Probing that identical key
    // can see the run row until it expires, but no head row may be added.
    let while_run_is_live = if exact_scope(child) == exact_scope(head) {
        json!(["desktop_app"])
    } else {
        expected_sources.clone()
    };
    // Admission evidence belongs to delivery, not to the subsequent read.
    // Use a route-free verifier so a contradictory route cannot mask an
    // unexpected head record.
    let mut reader = isolated_test_planes(&Arc::new(HealthState::new()));
    reader.private_content = Arc::clone(&planes.private_content);
    assert_eq!(
        query_scopes(&reader, head, None).await["sources"],
        while_run_is_live
    );
    let document = scratch.document();
    assert_eq!(document["version"], 4);
    assert_eq!(
        cerebellum_core::format_floor::read_floors(
            &scratch.path().with_file_name("format-floor.json")
        )
        .unwrap()["private-content-marks"],
        4
    );
    let child_row = row(&document, child, "run")
        .expect("delivery records the child regardless of the parent decision");
    let child_mark = &child_row["marks"]["desktop_app"];
    let delivered_at = child_mark
        .as_u64()
        .or_else(|| child_mark["at_ms"].as_u64())
        .unwrap();
    assert_eq!(
        child_mark["agent_id"],
        json!(child
            .attributes
            .agent_id
            .as_deref()
            .filter(|id| !id.is_empty()))
    );
    assert_eq!(child_row["vetoes"], json!([]));
    let saved_head = row(&document, head, "head");
    match (expected, saved_head) {
        (HeadRecord::Empty, None) => {}
        (HeadRecord::ExistingSignedInSite(original), Some(row)) => assert_eq!(row, original),
        (HeadRecord::Desktop, Some(row)) => {
            assert_eq!(
                row["marks"],
                json!({"desktop_app":{"at_ms":delivered_at,"agent_id":head.attributes.agent_id}})
            );
            assert_eq!(row["vetoes"], json!([]));
        }
        (HeadRecord::Veto(agent), Some(row)) => {
            assert_eq!(row["marks"], json!({}));
            assert_eq!(
                row["vetoes"],
                match agent {
                    Some(id) => json!([{"at_ms":delivered_at,"agent_id":id}]),
                    None => json!([delivered_at]),
                }
            );
        }
        _ => panic!("unexpected parent record: {document}"),
    }
    assert_eq!(document["heads"], json!({}));
    assert_eq!(document["runs"], json!({}));
    if let HeadRecord::Veto(agent) = expected {
        assert_veto_exports(&reader.private_content, agent, delivered_at, true);
        if agent.is_some() {
            let mut other_agent = head.clone();
            other_agent.attributes.agent_id = Some(OUTSIDER.into());
            assert_eq!(
                query_scopes(&reader, &other_agent, None).await,
                json!({"private_content":true,"sources":ALL_SOURCES})
            );
        }
    }
    let at = delivered_at + 1;
    for now in [at, at + DAY] {
        reader.private_content.shut_down_cleanly_at(now);
        reader.private_content = Arc::new(PrivateContent::open_at(scratch.path(), now));
        assert_eq!(
            &reader.private_content.answer_exact_at(head, now)["sources"],
            if now == at {
                &while_run_is_live
            } else {
                &expected_sources
            }
        );
        assert_eq!(row(&scratch.document(), head, "head"), saved_head);
        if let HeadRecord::Veto(agent) = expected {
            assert_veto_exports(&reader.private_content, agent, now, now == at);
        }
    }
    // A later save must also retain the parent when it prunes the child run.
    reader.private_content.set_write_deadline(HANG_GUARD);
    reader
        .private_content
        .mark_exact_at(
            &head_stamp("unrelated", OUTSIDER),
            Retention::Head,
            Source::PersonBrowser,
            at + DAY,
        )
        .await;
    let pruned = scratch.document();
    assert!(row(&pruned, child, "run").is_none());
    assert_eq!(row(&pruned, head, "head"), saved_head);
}

fn assert_veto_exports(store: &PrivateContent, agent: Option<&str>, now: u64, run_live: bool) {
    for id in [FIXTURE_AGENT, OTHER, OUTSIDER] {
        let mut flags = BTreeSet::new();
        if agent.is_none_or(|owner| owner == id) {
            flags.insert(Source::Unattributed);
        }
        if run_live && agent == Some(id) {
            flags.insert(Source::DesktopApp);
        }
        assert_eq!(store.export_agent_at(id, now), flags, "{id} at {now}");
    }
}

#[tokio::test]
async fn ended_or_advanced_parent_is_not_mutated() {
    for (seed, (ended, preexisting)) in
        store_cases([(false, false), (false, true), (true, false), (true, true)])
    {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        let valid = bind_tool_scope(&head);
        assert!(codemode::admitted_head_scope(&valid).is_some());
        bind_live(&planes, 1, valid);
        if preexisting {
            planes
                .private_content
                .mark_exact_at(
                    &head,
                    Retention::Head,
                    Source::SignedInSite,
                    wall_clock_ms(),
                )
                .await;
        }
        let before = preexisting.then(|| scratch.document());
        let original_row = before
            .as_ref()
            .and_then(|document| row(document, &head, "head"));
        assert_eq!(original_row.is_some(), preexisting);
        let child = child_facts(&head);
        let child_stamp = child.scope.clone().unwrap();
        let store = Arc::downgrade(&planes.private_content);
        let scopes = Arc::clone(&planes.scopes);
        let routes = planes.routes.clone();
        let original = head.clone();
        *planes.private_content.before_parent_fence.lock().unwrap() = Some(Arc::new(move || {
            assert_eq!(
                store
                    .upgrade()
                    .unwrap()
                    .answer_exact_at(&child_stamp, wall_clock_ms())["sources"],
                json!(["desktop_app"]),
                "the child mark must be visible before entering the parent fence"
            );
            if ended {
                scopes.record_capture_end(&ScopeKey::from_stamp(&original));
            } else {
                let mut newer = original.clone();
                newer.scope_epoch += 1;
                scopes.note_capture_epoch(&newer);
                routes.insert(2, 1, bind_tool_scope(&newer));
            }
        }));
        desktop(&planes, &child).await;
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            original_row.map_or(HeadRecord::Empty, HeadRecord::ExistingSignedInSite),
        )
        .await;
    }
}

#[tokio::test]
async fn sole_live_non_head_evidence_is_not_a_recipient() {
    for (seed, unknown_child) in store_cases([false, true]) {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        let mut non_head = head.clone();
        non_head.kind = ScopeKind::Worker;
        let evidence = bind_tool_scope(&non_head);
        assert!(codemode::admitted_head_scope(&evidence).is_none());
        bind_live(&planes, 1, evidence.clone());
        let mut child = child_facts(&head);
        if unknown_child {
            // Sole non-head evidence is decisive even if the child has no agent.
            child = child.with_codemode_head(&evidence);
            child.scope.as_mut().unwrap().attributes.agent_id = None;
        }
        desktop(&planes, &child).await;
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            HeadRecord::Empty,
        )
        .await;
    }
}

#[tokio::test]
async fn child_with_unknown_agent_gives_a_permanent_unknown_veto() {
    for (seed, ()) in store_cases([()]) {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        let valid = bind_tool_scope(&head);
        assert!(codemode::admitted_head_scope(&valid).is_some());
        bind_live(&planes, 1, valid);
        let mut child = child_facts(&head);
        child.scope.as_mut().unwrap().attributes.agent_id = None;
        desktop(&planes, &child).await;
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            HeadRecord::Veto(None),
        )
        .await;
    }
}

#[tokio::test]
async fn independently_confirmed_different_agent_is_not_a_recipient() {
    for (seed, ()) in store_cases([()]) {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", OTHER);
        let valid = bind_tool_scope(&head);
        assert!(codemode::admitted_head_scope(&valid).is_some());
        bind_live(&planes, 1, valid);
        let child = child_facts(&head);
        desktop(&planes, &child).await;
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            HeadRecord::Empty,
        )
        .await;
    }
}

#[tokio::test]
async fn independently_confirmed_same_agent_receives_real_delivery_before_any_query() {
    for (seed, route_closed) in store_cases([false, true]) {
        let (scratch, planes) = open_store(seed);
        let (head, child) = if route_closed {
            captured_run_after_routes_close(&planes)
        } else {
            let head = head_stamp("parent", FIXTURE_AGENT);
            let valid = bind_tool_scope(&head);
            assert!(codemode::admitted_head_scope(&valid).is_some());
            bind_live(&planes, 1, valid);
            let child = child_facts(&head);
            (head, child)
        };
        desktop(&planes, &child).await;
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            HeadRecord::Desktop,
        )
        .await;
    }
}

#[tokio::test]
async fn disputed_evidence_gives_only_a_delivering_agent_veto() {
    for (seed, (disagreement, retained_head)) in
        store_cases([(true, true), (false, true), (false, false)])
    {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        let retained = bind_tool_scope(&head);
        assert!(codemode::admitted_head_scope(&retained).is_some());
        let mut live_stamp = head_stamp("parent", OTHER);
        if !disagreement {
            live_stamp.kind = ScopeKind::Worker;
        }
        let live = bind_tool_scope(&live_stamp);
        assert_eq!(codemode::admitted_head_scope(&live).is_some(), disagreement);
        bind_live(&planes, 1, live);
        let mut child = child_facts(&head);
        if retained_head {
            child = child.with_codemode_head(&retained);
        } else {
            bind_live(&planes, 2, retained);
        }
        desktop(&planes, &child).await;
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            HeadRecord::Veto(Some(FIXTURE_AGENT)),
        )
        .await;
    }
}

#[tokio::test]
async fn missing_or_nonmatching_retained_evidence_gives_only_a_veto() {
    for (seed, retained) in store_cases([false, true]) {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        let mut child = child_facts(&head);
        if retained {
            let unrelated = bind_tool_scope(&head_stamp("unrelated", FIXTURE_AGENT));
            assert!(codemode::admitted_head_scope(&unrelated).is_some());
            child = child.with_codemode_head(&unrelated);
        }
        desktop(&planes, &child).await;
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            HeadRecord::Veto(Some(FIXTURE_AGENT)),
        )
        .await;
    }
}

#[tokio::test]
async fn unproven_heads_are_not_attribution_evidence_live_or_retained() {
    for rejected in [
        "authorization",
        "owner",
        "caller",
        "session attestation",
        "agent attestation",
        "missing agent",
        "empty agent",
        "mismatched agent",
    ] {
        for (seed, live) in store_cases([false, true]) {
            let (scratch, planes) = open_store(seed);
            let mut head = head_stamp("parent", FIXTURE_AGENT);
            let mut facts = bind_tool_scope(&head);
            assert!(codemode::admitted_head_scope(&facts).is_some());
            // Change the evidence only after binding a valid Prefrontal caller
            // with the independent identity and session attestations in place.
            match rejected {
                "authorization" => facts.scope.as_mut().unwrap().owner_authorized = false,
                "owner" => {
                    head.owner = principal("other-reserved-module").unwrap();
                    facts.scope.as_mut().unwrap().owner = head.owner.clone();
                }
                "caller" => facts.principal = principal("other-reserved-module"),
                "session attestation" => facts.session_kind_attested = false,
                "agent attestation" => facts.agent_project_id_attested = false,
                "missing agent" => facts.scope.as_mut().unwrap().attributes.agent_id = None,
                "empty agent" => {
                    facts.scope.as_mut().unwrap().attributes.agent_id = Some(String::new());
                    facts.identity.agent_project_id.clear();
                }
                "mismatched agent" => facts.identity.agent_project_id = OTHER.into(),
                _ => unreachable!(),
            }
            assert_eq!(
                codemode::admitted_head_scope(&facts).is_some(),
                rejected == "empty agent"
            );
            let mut child = if rejected == "owner" {
                let stamp = ScopeStamp::new(head.owner.clone(), "child", 1, ScopeKind::Ephemeral)
                    .with_owner_authorized(true)
                    .with_attributes(
                        ScopeAttributes::new()
                            .with_agent_id(Some(FIXTURE_AGENT.into()))
                            .with_run_id(Some("child".into())),
                    )
                    .with_parent(Some(exact_scope(&head)))
                    .with_parent_state(Some(ParentState::Linked));
                bind_tool_scope(&stamp)
            } else {
                child_facts(&head)
            };
            assert_link(child.scope.as_ref().unwrap(), &head);
            assert_eq!(
                exact_scope(facts.scope.as_ref().unwrap()),
                exact_scope(&head)
            );
            if live {
                bind_live(&planes, 1, facts);
            } else {
                child = child.with_codemode_head(&facts);
            }
            desktop(&planes, &child).await;
            inspect_delivery(
                &scratch,
                &planes,
                child.scope.as_ref().unwrap(),
                &head,
                HeadRecord::Veto(Some(FIXTURE_AGENT)),
            )
            .await;
        }
    }
}

#[tokio::test]
async fn a_parent_bearing_or_non_head_retained_route_alone_is_missing_evidence() {
    for (seed, reason) in store_cases(["parent", "parent state", "worker", "run", "flow"]) {
        let (scratch, planes) = open_store(seed);
        let (head, mut child) = captured_run_after_routes_close(&planes);
        let mut bound = child.codemode_head.as_deref().unwrap().clone();
        let retained = bound.scope.as_mut().unwrap();
        match reason {
            "parent" => retained.parent = Some(exact_scope(&head_stamp("ancestor", FIXTURE_AGENT))),
            "parent state" => retained.parent_state = Some(ParentState::Linked),
            "worker" => retained.kind = ScopeKind::Worker,
            "run" => retained.attributes.run_id = Some("run".into()),
            "flow" => retained.attributes.flow_id = Some("flow".into()),
            _ => unreachable!(),
        }
        // Parent-bearing heads still pass the general head admission checks.
        assert_eq!(
            codemode::admitted_head_scope(&bound).is_some(),
            matches!(reason, "parent" | "parent state"),
        );
        child = child.with_codemode_head(&bound);
        desktop(&planes, &child).await;
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            HeadRecord::Veto(Some(FIXTURE_AGENT)),
        )
        .await;
    }
}

#[tokio::test]
async fn retained_head_expiry_is_checked_at_the_fenced_decision_not_at_delivery() {
    for (seed, expires_inside_fence) in store_cases([true, false]) {
        let (scratch, mut planes) = open_store(seed);
        let delivered_at = wall_clock_ms();
        let decision_at = delivered_at + 1;
        let clock = Arc::new(AtomicU64::new(delivered_at));
        Arc::get_mut(&mut planes.private_content)
            .unwrap()
            .set_delivery_clock(Arc::clone(&clock));
        let head = head_stamp("parent", FIXTURE_AGENT);
        let expiry = if expires_inside_fence {
            decision_at
        } else {
            delivered_at + DAY
        };
        let mut retained = head.clone();
        retained.expires_at_ms = Some(expiry);
        assert!(retained.parent.is_none() && retained.parent_state.is_none());
        let bound = bind_tool_scope(&retained);
        assert!(codemode::admitted_head_scope(&bound).is_some());
        let child = child_facts(&head);
        bind_live(&planes, 1, bound.clone());
        let child = child.with_codemode_head(&bound);
        bind_live(&planes, 2, child);
        let captured = capture_and_close_run(&planes);
        assert_eq!(captured.codemode_head.as_deref(), Some(&bound));
        *planes.private_content.before_parent_fence.lock().unwrap() = Some(Arc::new(move || {
            assert_eq!(clock.swap(decision_at, Relaxed), delivered_at);
            assert!(delivered_at < expiry, "the evidence was valid at delivery");
        }));

        desktop(&planes, &captured).await;
        let stamp = captured.scope.as_ref().unwrap();
        assert_eq!(
            row(&scratch.document(), stamp, "run").unwrap()["marks"]["desktop_app"]["at_ms"],
            delivered_at,
        );
        inspect_delivery(
            &scratch,
            &planes,
            stamp,
            &head,
            if expires_inside_fence {
                HeadRecord::Veto(Some(FIXTURE_AGENT))
            } else {
                HeadRecord::Desktop
            },
        )
        .await;
    }
}

#[tokio::test]
async fn a_head_bound_just_before_fencing_is_seen_and_an_advance_after_cannot_erase_it() {
    for (seed, ended) in store_cases([false, true]) {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        let mut newer = head.clone();
        newer.scope_epoch += 1;
        let child = child_facts(&head);
        let routes = planes.routes.clone();
        let scopes = Arc::clone(&planes.scopes);
        let facts = bind_tool_scope(&head);
        assert!(codemode::admitted_head_scope(&facts).is_some());
        *planes.private_content.before_parent_fence.lock().unwrap() = Some(Arc::new(move || {
            scopes.note_capture_epoch(facts.scope.as_ref().unwrap());
            routes.insert(1, 1, facts.clone());
        }));
        let scopes = Arc::clone(&planes.scopes);
        let routes = planes.routes.clone();
        let (old_epoch, new_epoch) = (head.clone(), newer.clone());
        *planes.private_content.after_write_snapshot.lock().unwrap() = Some(Arc::new(move || {
            if ended {
                scopes.record_capture_end(&ScopeKey::from_stamp(&old_epoch));
            } else {
                scopes.note_capture_epoch(&new_epoch);
                routes.insert(3, 1, bind_tool_scope(&new_epoch));
            }
        }));
        desktop(&planes, &child).await;
        *planes.private_content.before_parent_fence.lock().unwrap() = None;
        assert_eq!(
            query_scopes(&planes, &newer, None).await["sources"],
            json!([])
        );
        inspect_delivery(
            &scratch,
            &planes,
            child.scope.as_ref().unwrap(),
            &head,
            HeadRecord::Desktop,
        )
        .await;
        assert!(row(&scratch.document(), &newer, "head").is_none());
    }
}

#[tokio::test]
async fn invalid_links_and_linked_flows_never_record_a_parent() {
    for (seed, case) in store_cases([
        "other owner",
        "empty",
        "same ref",
        "identical",
        "head child",
        "pending link",
        "flow",
    ]) {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        let facts = bind_tool_scope(&head);
        assert!(codemode::admitted_head_scope(&facts).is_some());
        bind_live(&planes, 1, facts);
        let mut child = child_facts(&head);
        let stamp = child.scope.as_mut().unwrap();
        match case {
            "other owner" => stamp.owner = principal("other-owner").unwrap(),
            "empty" => stamp.parent.as_mut().unwrap().scope_ref.clear(),
            "same ref" => {
                stamp.scope_ref.clone_from(&head.scope_ref);
                stamp.scope_epoch = head.scope_epoch + 1;
            }
            "identical" => {
                stamp.scope_ref.clone_from(&head.scope_ref);
            }
            "head child" => stamp.kind = ScopeKind::Head,
            "pending link" => stamp.parent_state = Some(ParentState::Pending),
            "flow" => {
                stamp.attributes.flow_id = Some("flow".into());
                stamp.attributes.run_id = None;
            }
            _ => unreachable!(),
        }
        desktop(&planes, &child).await;
        let stamp = child.scope.as_ref().unwrap();
        inspect_delivery(&scratch, &planes, stamp, &head, HeadRecord::Empty).await;
        let child_tuple = exact_scope(stamp);
        let head_tuple = exact_scope(&head);
        let before = scratch.document();
        let answer = Supervisor::connect(&planes)
            .run(
                &[(child_tuple.clone(), Some(stamp))],
                query_wire(&planes, &child_tuple, Some(&head_tuple)),
            )
            .await;
        assert_eq!(
            answer,
            json!({"private_content":true,"sources":ALL_SOURCES})
        );
        planes.private_content.wait_for_writer().await;
        let after = scratch.document();
        assert_eq!(row(&after, &head, "head"), row(&before, &head, "head"));
    }
}

#[tokio::test]
async fn a_supervisor_refusal_of_the_named_parent_does_not_propagate() {
    for seed in FRESH_AND_V4 {
        check_supervisor_refusal(seed).await;
    }
}

async fn check_supervisor_refusal(seed: Option<&str>) {
    let (scratch, planes) = open_store(seed);
    let head = head_stamp("parent", FIXTURE_AGENT);
    let child = program_stamp("child", FIXTURE_AGENT, &head);
    assert_link(&child, &head);
    let now = wall_clock_ms();
    planes
        .private_content
        .mark_exact_at(&child, Retention::Run, Source::DesktopApp, now)
        .await;
    let child_tuple = exact_scope(&child);
    let parent_tuple = exact_scope(&head);
    let reply = Supervisor::connect(&planes)
        .run(
            &[
                (child_tuple.clone(), Some(&child)),
                (parent_tuple.clone(), None),
            ],
            query_wire(&planes, &child_tuple, Some(&parent_tuple)),
        )
        .await;
    assert_eq!(reply, json!({"private_content":true,"sources":ALL_SOURCES}));
    planes.private_content.wait_for_writer().await;
    assert!(row(&scratch.document(), &head, "head").is_none());
    assert_eq!(
        planes.private_content.answer_exact_at(&head, now),
        json!({"private_content":false,"sources":[]})
    );
}

#[tokio::test]
async fn deliveries_distinguish_owners_epochs_and_opaque_unicode_refs() {
    for seed in FRESH_AND_V4 {
        check_deliveries_and_import(seed).await;
    }
}

async fn check_deliveries_and_import(seed: Option<&str>) {
    let (scratch, planes) = open_store(seed);
    let mut first = head_stamp("same/✦:ref", FIXTURE_AGENT);
    first.scope_epoch = 0;
    let mut second = first.clone();
    second.owner = principal("basal").unwrap();
    second.scope_epoch = 7;
    second.attributes.agent_id = Some(OTHER.into());
    desktop(&planes, &bind_tool_scope(&first)).await;
    reply(
        &planes,
        &bind_tool_scope(&second),
        ReplyPlane::PersonBrowser,
        json!({"state_text":"not stored"}),
    )
    .await;
    let mut another_epoch = first.clone();
    another_epoch.scope_epoch = 1;
    let mut another_ref = first.clone();
    another_ref.scope_ref = "same:✦/ref".into();
    for (stamp, source) in [
        (&first, json!(["desktop_app"])),
        (&second, json!(["person_browser"])),
        (&another_epoch, json!([])),
        (&another_ref, json!([])),
    ] {
        assert_eq!(query_scopes(&planes, stamp, None).await["sources"], source);
    }
    let document = scratch.document();
    assert_eq!(document["version"], 4);
    assert_eq!(document["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(
        row(&document, &first, "head").unwrap()["marks"]["desktop_app"]["agent_id"],
        FIXTURE_AGENT
    );
    assert_eq!(
        row(&document, &second, "head").unwrap()["marks"]["person_browser"]["agent_id"],
        OTHER
    );
    assert_eq!(document["heads"], json!({}));
    let replacement = head_stamp("after-move", FIXTURE_AGENT);
    let imported = planes.private_content.export_agent(FIXTURE_AGENT);
    assert_eq!(imported, BTreeSet::from([Source::DesktopApp]));
    let (destination, moved) = open_store(seed);
    assert!(
        moved
            .private_content
            .import_agent(FIXTURE_AGENT, &imported)
            .await
    );
    assert_eq!(
        destination.document()["version"],
        if seed.is_none() { 3 } else { 4 }
    );
    assert_eq!(
        query_scopes(&moved, &replacement, None).await["sources"],
        json!(["desktop_app"])
    );
    assert_eq!(
        query_scopes(&moved, &second, None).await["sources"],
        json!([])
    );
}

#[tokio::test]
async fn rename_veto_is_lookup_only_even_when_a_link_has_a_genuine_category() {
    for seed in FRESH_AND_V4 {
        check_lookup_only_rename_veto(seed).await;
    }
}

async fn check_lookup_only_rename_veto(seed: Option<&str>) {
    for concrete in [false, true] {
        let (scratch, planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        let child = program_stamp("child", FIXTURE_AGENT, &head);
        let mut alias = child.clone();
        alias.owner = principal("prefrontal-core").unwrap();
        // A run-only mark, not a delivery with independently established parent evidence.
        let now = wall_clock_ms();
        planes
            .private_content
            .mark_exact_at(&alias, Retention::Run, Source::SignedInSite, now)
            .await;
        if concrete {
            planes
                .private_content
                .mark_exact_at(&child, Retention::Run, Source::DesktopApp, now)
                .await;
        }
        let export = planes.private_content.export_agent(FIXTURE_AGENT);
        assert_eq!(
            query_scopes(&planes, &child, Some(&head)).await["sources"],
            json!(ALL_SOURCES)
        );
        planes.private_content.wait_for_writer().await;
        let document = scratch.document();
        assert_eq!(document["heads"], json!({}));
        if concrete {
            let parent = row(&document, &head, "head").unwrap();
            assert_eq!(parent["marks"].as_object().unwrap().len(), 1);
            assert_eq!(parent["marks"]["desktop_app"]["agent_id"], FIXTURE_AGENT);
            assert_eq!(parent["vetoes"], json!([]));
        } else {
            assert!(row(&document, &head, "head").is_none());
        }
        assert_eq!(planes.private_content.export_agent(FIXTURE_AGENT), export);
        assert!(planes.private_content.export_agent(OTHER).is_empty());
    }
    let (_scratch, planes) = open_store(seed);
    let current = head_stamp("head", FIXTURE_AGENT);
    let mut alias = current.clone();
    alias.owner = principal("prefrontal-core").unwrap();
    desktop(&planes, &bind_tool_scope(&current)).await;
    assert_eq!(
        query_scopes(&planes, &current, None).await["sources"],
        json!(["desktop_app"])
    );
    assert_eq!(
        query_scopes(&planes, &alias, None).await["sources"],
        json!(ALL_SOURCES)
    );
}

#[tokio::test]
async fn query_carries_legacy_and_conflicting_exact_vetoes_without_inventing_categories() {
    for (seed_v4, legacy, own_category) in [
        (true, true, false),
        (true, true, true),
        (true, false, false),
        (false, false, false),
    ] {
        let at = wall_clock_ms();
        let head = head_stamp("parent", OTHER);
        let child = program_stamp("child", OTHER, &head);
        let child_as_delivered = program_stamp("child", FIXTURE_AGENT, &head);
        let foreign = json!({"desktop_app":{"at_ms":at,"agent_id":FIXTURE_AGENT}});
        let runs = if legacy {
            json!({"child":foreign})
        } else {
            json!({})
        };
        let sessions = if legacy {
            json!([])
        } else {
            json!([{
                "owner":"prefrontal","ref":"child","scope_epoch":1,"retention":"run","marks":foreign,"vetoes":[]
            }])
        };
        let fixture = json!({"version":4,"heads":{},"runs":runs,"sessions":sessions}).to_string();
        let (scratch, planes) = open_store(seed_v4.then_some(fixture.as_str()));
        if !seed_v4 {
            planes
                .private_content
                .mark_exact_at(&child_as_delivered, Retention::Run, Source::DesktopApp, at)
                .await;
        }
        if own_category {
            planes
                .private_content
                .mark_exact_at(&child, Retention::Run, Source::SignedInSite, at)
                .await;
        }
        assert_eq!(
            query_scopes(&planes, &child, Some(&head)).await,
            json!({"private_content":true,"sources":ALL_SOURCES})
        );
        planes.private_content.wait_for_writer().await;
        let document = scratch.document();
        assert_eq!(document["version"], 4);
        assert_eq!(document["heads"], json!({}));
        assert_eq!(document["runs"], runs);
        let parent = row(&document, &head, "head").unwrap();
        assert_eq!(parent["vetoes"].as_array().unwrap().len(), 1);
        assert_eq!(parent["vetoes"][0]["agent_id"], OTHER);
        assert_eq!(
            parent["marks"].as_object().unwrap().len(),
            usize::from(own_category)
        );
        if own_category {
            assert_eq!(parent["marks"]["signed_in_site"]["agent_id"], OTHER);
        }
        let expected = if own_category {
            BTreeSet::from([Source::Unattributed, Source::SignedInSite])
        } else {
            BTreeSet::from([Source::Unattributed])
        };
        assert_eq!(planes.private_content.export_agent(OTHER), expected);
        if !legacy {
            assert_eq!(
                planes
                    .private_content
                    .answer_exact_at(&child_as_delivered, at)["sources"],
                json!(["desktop_app"])
            );
        }
        assert_eq!(
            planes.private_content.export_agent(FIXTURE_AGENT),
            BTreeSet::from([Source::DesktopApp])
        );
        assert!(planes.private_content.export_agent(OUTSIDER).is_empty());
    }
}

#[tokio::test]
async fn typed_repeats_coalesce_before_and_after_reload_but_new_epochs_do_not() {
    for pre_v3 in [false, true] {
        let scratch = Scratch::new();
        if pre_v3 {
            std::fs::write(scratch.path(), br#"{"version":3,"heads":{},"runs":{}}"#).unwrap();
        }
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        planes.private_content = Arc::new(durable_store(scratch.path()));
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&writes);
        use std::sync::atomic::Ordering::SeqCst;
        *planes.private_content.write_hook.lock().unwrap() = Some(Arc::new(move || {
            counter.fetch_add(1, SeqCst);
        }));
        let mut stamp = head_stamp("same", FIXTURE_AGENT);
        for (epoch, count) in [(1, 1), (1, 1), (2, 2)] {
            stamp.scope_epoch = epoch;
            desktop(&planes, &bind_tool_scope(&stamp)).await;
            assert_eq!(writes.load(SeqCst), count);
            assert_eq!(
                query_scopes(&planes, &stamp, None).await["sources"],
                json!(["desktop_app"])
            );
        }
        let disk = scratch.document();
        assert_eq!(disk["version"], 4);
        assert_eq!(disk["heads"], json!({}));
        assert_eq!(disk["sessions"].as_array().unwrap().len(), 2);
        for epoch in [1, 2] {
            let mut probe = stamp.clone();
            probe.scope_epoch = epoch;
            assert_eq!(
                row(&disk, &probe, "head").unwrap()["marks"]["desktop_app"]["agent_id"],
                FIXTURE_AGENT
            );
        }
        planes.private_content.shut_down_cleanly();
        planes.private_content = Arc::new(durable_store(scratch.path()));
        assert_eq!(
            query_scopes(&planes, &stamp, None).await["sources"],
            json!(["desktop_app"])
        );
        let counter = Arc::clone(&writes);
        *planes.private_content.write_hook.lock().unwrap() = Some(Arc::new(move || {
            counter.fetch_add(1, SeqCst);
        }));
        desktop(&planes, &bind_tool_scope(&stamp)).await;
        assert_eq!(
            writes.load(SeqCst),
            2,
            "the exact row is still a persisted key after reload"
        );
    }
}

#[tokio::test]
async fn two_agents_vetoes_export_individually_even_after_reload() {
    for (seed, existing_category) in store_cases([false, true]) {
        let (scratch, mut planes) = open_store(seed);
        let head = head_stamp("parent", FIXTURE_AGENT);
        if existing_category {
            reply(
                &planes,
                &bind_tool_scope(&head),
                ReplyPlane::PersonBrowser,
                json!({"state_text":"not stored"}),
            )
            .await;
        }
        // Both children have a valid link, but no independently confirmed head.
        for (name, agent, plane) in [
            ("child-a", FIXTURE_AGENT, ReplyPlane::DesktopApp),
            ("child-b", OTHER, ReplyPlane::OwnBrowserReplay),
        ] {
            let child = program_stamp(name, agent, &head);
            assert_link(&child, &head);
            reply(
                &planes,
                &bind_tool_scope(&child),
                plane,
                json!({"state_text":"not stored"}),
            )
            .await;
        }
        let expected = |expired: bool| {
            let mut agent_a = BTreeSet::from([Source::Unattributed]);
            let mut agent_b = agent_a.clone();
            if existing_category {
                agent_a.insert(Source::PersonBrowser);
            }
            if !expired {
                agent_a.insert(Source::DesktopApp);
                agent_b.insert(Source::SignedInSite);
            }
            [
                (FIXTURE_AGENT, agent_a),
                (OTHER, agent_b),
                (OUTSIDER, BTreeSet::new()),
            ]
        };
        let now = wall_clock_ms();
        for (agent, flags) in expected(false) {
            assert_eq!(planes.private_content.export_agent_at(agent, now), flags);
        }
        let document = scratch.document();
        assert_eq!(document["version"], 4);
        assert_eq!(document["heads"], json!({}));
        let parent = row(&document, &head, "head").unwrap();
        assert_eq!(
            parent["marks"].as_object().unwrap().len(),
            usize::from(existing_category)
        );
        if existing_category {
            assert_eq!(parent["marks"]["person_browser"]["agent_id"], FIXTURE_AGENT);
        }
        assert_eq!(parent["vetoes"].as_array().unwrap().len(), 2);
        assert_eq!(parent["vetoes"][0]["agent_id"], FIXTURE_AGENT);
        assert_eq!(parent["vetoes"][1]["agent_id"], OTHER);
        let later = now + DAY;
        for (agent, flags) in expected(true) {
            assert_eq!(planes.private_content.export_agent_at(agent, later), flags);
        }
        for (at, expired) in [(now, false), (later, true)] {
            planes.private_content.shut_down_cleanly_at(at);
            planes.private_content = Arc::new(PrivateContent::open_at(scratch.path(), at));
            for (agent, flags) in expected(expired) {
                assert_eq!(planes.private_content.export_agent_at(agent, at), flags);
            }
            assert_eq!(
                planes.private_content.answer_exact_at(&head, at)["sources"],
                json!(ALL_SOURCES)
            );
        }
        assert_eq!(scratch.document(), document);
    }
}

#[tokio::test]
async fn empty_refs_use_only_nonempty_legacy_keys_and_keyless_delivery_survives_repair() {
    for seed in FRESH_AND_V4 {
        check_keyless_delivery(seed).await;
    }
}

async fn check_keyless_delivery(seed: Option<&str>) {
    let (scratch, mut planes) = open_store(seed);
    let existing = head_stamp("existing", FIXTURE_AGENT);
    desktop(&planes, &bind_tool_scope(&existing)).await;
    let mut invalid = bind_tool_scope(&existing);
    invalid.scope.as_mut().unwrap().scope_ref.clear();
    invalid.identity.conversation_key = "fallback".into();
    desktop(&planes, &invalid).await;
    let disk = scratch.document();
    assert_eq!(
        disk["heads"]["fallback"]["desktop_app"]["agent_id"],
        FIXTURE_AGENT
    );
    assert!(disk["heads"].get("").is_none());
    assert_eq!(disk["sessions"].as_array().unwrap().len(), 1);
    planes.private_content.shut_down_cleanly();
    planes.private_content = Arc::new(durable_store(scratch.path()));
    assert_eq!(
        query_scopes(&planes, &existing, None).await["sources"],
        json!(["desktop_app"])
    );

    let bytes = std::fs::read(scratch.path()).unwrap();
    invalid.identity.conversation_key.clear();
    desktop(&planes, &invalid).await;
    assert_eq!(std::fs::read(scratch.path()).unwrap(), bytes);
    assert!(
        planes
            .private_content
            .import_agent(OTHER, &BTreeSet::from([Source::SignedInSite]))
            .await
    );
    assert_eq!(
        query(&planes, "unrelated").await["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        planes.private_content.export_agent(OUTSIDER),
        BTreeSet::from([Source::Unattributed])
    );
    planes.private_content.shut_down_cleanly();
    assert!(marker(&scratch).exists());
    let start = wall_clock_ms() + 2 * DAY;
    let reopened = PrivateContent::open_at(scratch.path(), start);
    let unrelated = head_stamp("unrelated", OUTSIDER);
    assert_eq!(
        reopened.answer_exact_at(&unrelated, start + DAY - 1)["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        reopened.answer_exact_at(&unrelated, start + DAY)["sources"],
        json!([])
    );
}

#[tokio::test]
async fn veto_only_runs_prune_each_attribution_and_keep_the_row_until_all_marks_expire() {
    for seed_v4 in [false, true] {
        check_veto_run_expiry(seed_v4).await;
    }
}

async fn check_veto_run_expiry(seed_v4: bool) {
    let scratch = Scratch::new();
    let now = wall_clock_ms();
    let oldest = now - DAY;
    if seed_v4 {
        std::fs::write(scratch.path(), json!({
        "version":4,"heads":{},"runs":{},"sessions":[
            {"owner":"prefrontal","ref":"veto-only","scope_epoch":1,"retention":"run","marks":{},"vetoes":[
                {"agent_id":FIXTURE_AGENT,"at_ms":oldest},{"agent_id":OTHER,"at_ms":oldest+2}
            ]},
            {"owner":"prefrontal","ref":"mixed","scope_epoch":1,"retention":"run","marks":{
                "signed_in_site":{"agent_id":FIXTURE_AGENT,"at_ms":oldest}
            },"vetoes":[{"agent_id":OTHER,"at_ms":oldest+2}]}
        ]
        }).to_string()).unwrap();
    } else {
        let store = Arc::new(PrivateContent::open_at(scratch.path(), oldest));
        store.set_write_deadline(HANG_GUARD);
        for (reference, agent, source, at) in [
            ("veto-only", FIXTURE_AGENT, Source::Unattributed, oldest),
            ("mixed", FIXTURE_AGENT, Source::SignedInSite, oldest),
            ("veto-only", OTHER, Source::Unattributed, oldest + 2),
            ("mixed", OTHER, Source::Unattributed, oldest + 2),
        ] {
            store
                .mark_exact_at(&head_stamp(reference, agent), Retention::Run, source, at)
                .await;
        }
        let document = scratch.document();
        assert_eq!(document["version"], 4);
        assert_eq!(document["runs"], json!({}));
        assert_eq!(document["sessions"].as_array().unwrap().len(), 2);
        store.shut_down_cleanly_at(oldest + 2);
    }
    let before = PrivateContent::open_at(scratch.path(), now - 1);
    assert_eq!(
        before.export_agent_at(FIXTURE_AGENT, now - 1),
        BTreeSet::from([Source::Unattributed, Source::SignedInSite])
    );
    assert_eq!(
        before.export_agent_at(OTHER, now - 1),
        BTreeSet::from([Source::Unattributed])
    );
    before.shut_down_cleanly_at(now - 1);
    // Use fixed times so wall-clock scheduling cannot age the surviving mark.
    let store = Arc::new(PrivateContent::open_at(scratch.path(), now));
    store.set_write_deadline(HANG_GUARD);
    assert!(store.export_agent_at(FIXTURE_AGENT, now).is_empty());
    assert_eq!(
        store.export_agent_at(OTHER, now),
        BTreeSet::from([Source::Unattributed])
    );
    assert_eq!(
        store.answer_exact_at(&head_stamp("veto-only", OUTSIDER), now)["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        store.answer_exact_at(&head_stamp("mixed", OUTSIDER), now)["sources"],
        json!(ALL_SOURCES)
    );
    store
        .mark_exact_at(
            &head_stamp("unrelated", OUTSIDER),
            Retention::Head,
            Source::DesktopApp,
            now,
        )
        .await;
    let disk = scratch.document();
    assert_eq!(disk["version"], 4);
    for name in ["veto-only", "mixed"] {
        let run = row(&disk, &head_stamp(name, OUTSIDER), "run").unwrap();
        assert_eq!(run["marks"], json!({}));
        assert_eq!(run["vetoes"], json!([{"agent_id":OTHER,"at_ms":oldest+2}]));
    }
    store.shut_down_cleanly_at(now);
    let store = Arc::new(PrivateContent::open_at(scratch.path(), now + 2));
    store.set_write_deadline(HANG_GUARD);
    store
        .mark_exact_at(
            &head_stamp("another", OUTSIDER),
            Retention::Head,
            Source::DesktopApp,
            now + 2,
        )
        .await;
    let disk = scratch.document();
    assert_eq!(disk["version"], 4);
    for name in ["veto-only", "mixed"] {
        assert!(row(&disk, &head_stamp(name, OUTSIDER), "run").is_none());
        assert_eq!(
            store.answer_exact_at(&head_stamp(name, OUTSIDER), now + 2)["sources"],
            json!([])
        );
    }
    assert!(store.export_agent(OTHER).is_empty());
}

#[tokio::test]
async fn missing_on_retry_persists_pending_exact_marks_without_lowering_the_floor() {
    for starting_floor in [3, 4] {
        let scratch = Scratch::new();
        std::fs::write(scratch.path(), b"not json").unwrap();
        cerebellum_core::format_floor::FormatFloor::at(
            scratch.path().with_file_name("format-floor.json"),
        )
        .raise(cerebellum_core::format_floor::DurableFormat::new(
            "private-content-marks",
            starting_floor,
        ))
        .unwrap();
        let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
        planes.private_content = Arc::new(durable_store(scratch.path()));
        let facts = bind_tool_scope(&head_stamp("pending", FIXTURE_AGENT));
        assert_eq!(planes.private_content.health(), "unreadable");
        desktop(&planes, &facts).await;
        assert_eq!(std::fs::read(scratch.path()).unwrap(), b"not json");
        std::fs::remove_file(scratch.path()).unwrap();
        assert!(
            planes
                .private_content
                .import_agent(OUTSIDER, &BTreeSet::from([Source::SignedInSite]))
                .await
        );
        assert_eq!(planes.private_content.health(), "loaded");
        let document = scratch.document();
        assert_eq!(document["version"], 4);
        assert_eq!(
            cerebellum_core::format_floor::read_floors(
                &scratch.path().with_file_name("format-floor.json")
            )
            .unwrap()["private-content-marks"],
            4
        );
        let stamp = facts.scope.as_ref().unwrap();
        assert_eq!(document["heads"], json!({}));
        assert_eq!(
            row(&document, stamp, "head").unwrap()["marks"]["desktop_app"]["agent_id"],
            FIXTURE_AGENT
        );
        assert_eq!(
            query(&planes, "pending").await["sources"],
            json!(["desktop_app"])
        );
        planes.private_content.shut_down_cleanly();
        let started = wall_clock_ms() + DAY;
        let reopened = PrivateContent::open_at(scratch.path(), started);
        let later = started + DAY;
        assert_eq!(
            reopened.answer_exact_at(&head_stamp("unrelated", FIXTURE_AGENT), later)["sources"],
            json!([])
        );
        assert_eq!(
            reopened.answer_exact_at(stamp, later)["sources"],
            json!(["desktop_app"])
        );
    }
}

#[tokio::test]
async fn a_propagation_paused_after_snapshot_keeps_the_running_marker() {
    for seed in FRESH_AND_V4 {
        propagation_waiting_at_shutdown(seed, 1).await;
    }
}

#[tokio::test]
async fn a_pending_propagation_is_not_cleared_by_an_older_write_snapshot() {
    for seed in FRESH_AND_V4 {
        propagation_waiting_at_shutdown(seed, 2).await;
    }
}

async fn propagation_waiting_at_shutdown(seed: Option<&str>, count: usize) {
    let (scratch, planes) = open_store(seed);
    let now = wall_clock_ms();
    let running = std::fs::read(marker(&scratch)).unwrap();
    let unrelated = head_stamp("unrelated", OUTSIDER);
    let parents = [
        head_stamp("one", FIXTURE_AGENT),
        head_stamp("two", FIXTURE_AGENT),
    ];
    let children = [
        program_stamp("r1", FIXTURE_AGENT, &parents[0]),
        program_stamp("r2", FIXTURE_AGENT, &parents[1]),
    ];
    for child in &children[..count] {
        planes
            .private_content
            .mark_exact_at(child, Retention::Run, Source::DesktopApp, now)
            .await;
    }
    let before = scratch.document();
    assert_eq!(before["version"], 4);
    assert_eq!(before["runs"], json!({}));
    assert_eq!(before["sessions"].as_array().unwrap().len(), count);
    let gates: Vec<_> = (0..count).map(|_| Arc::new(WriteGate::default())).collect();
    let mut releases: Vec<_> = gates.iter().cloned().map(ReleaseWrite).map(Some).collect();
    *planes.private_content.after_write_snapshot.lock().unwrap() = Some(Arc::new({
        let gates = gates.clone();
        let next = std::sync::atomic::AtomicUsize::new(0);
        move || gates[next.fetch_add(1, std::sync::atomic::Ordering::SeqCst)].hold()
    }));

    for i in 0..count {
        assert_eq!(
            query_scopes(&planes, &children[i], Some(&parents[i])).await["sources"],
            json!(["desktop_app"])
        );
        if i == 1 {
            // The second head is already in memory, but it was not part of
            // the first snapshot. Let that older write finish on its own.
            drop(releases[0].take());
        }
        tokio::time::timeout(HANG_GUARD, gates[i].entered.notified())
            .await
            .unwrap();
        let disk = scratch.document();
        assert_eq!(row(&disk, &parents[0], "head").is_some(), i == 1);
        assert!(row(&disk, &parents[1], "head").is_none());
    }
    assert_eq!(
        query_scopes(&planes, &unrelated, None).await["sources"],
        json!([])
    );
    planes.private_content.shut_down_cleanly_at(now);
    assert_eq!(
        std::fs::read(marker(&scratch)).ok().as_deref(),
        Some(running.as_slice()),
        "shutdown must leave the running marker untouched while a propagation is unsaved"
    );
    let start = now + DAY;
    let inherited = PrivateContent::open_at(scratch.path(), start);
    assert_eq!(
        inherited.answer_exact_at(&unrelated, start)["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        inherited.answer_exact_at(&unrelated, start + DAY - 1)["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        inherited.answer_exact_at(&unrelated, start + DAY)["sources"],
        json!([])
    );
    drop(releases[count - 1].take());
    planes.private_content.wait_for_writer().await;
    let disk = scratch.document();
    assert_eq!(disk["version"], 4);
    assert_eq!(disk["heads"], json!({}));
    for parent in &parents[..count] {
        let saved = row(&disk, parent, "head").unwrap();
        assert_eq!(saved["marks"]["desktop_app"]["agent_id"], FIXTURE_AGENT);
        assert_eq!(saved["vetoes"], json!([]));
    }
    // Both the run lifetime and inherited window have now ended; only the
    // copied head remains private after a real reopen.
    let after = start + DAY;
    inherited.shut_down_cleanly_at(after);
    let reloaded = PrivateContent::open_at(scratch.path(), after);
    for (parent, child) in parents.iter().zip(&children).take(count) {
        assert_eq!(
            reloaded.answer_exact_at(parent, after)["sources"],
            json!(["desktop_app"])
        );
        assert_eq!(reloaded.answer_exact_at(child, after)["sources"], json!([]));
    }
    assert_eq!(
        reloaded.answer_exact_at(&unrelated, after)["sources"],
        json!([])
    );
}

#[tokio::test]
async fn a_delivery_paused_before_persist_keeps_the_running_marker() {
    for seed in FRESH_AND_V4 {
        check_delivery_waiting_at_shutdown(seed).await;
    }
}

async fn check_delivery_waiting_at_shutdown(seed: Option<&str>) {
    let (scratch, planes) = open_store(seed);
    let running = std::fs::read(marker(&scratch)).unwrap();
    let gate = Arc::new(WriteGate::default());
    let release = ReleaseWrite(Arc::clone(&gate));
    *planes.private_content.write_hook.lock().unwrap() = Some(Arc::new({
        let gate = Arc::clone(&gate);
        move || gate.hold()
    }));
    let stamp = head_stamp("pending", FIXTURE_AGENT);
    let delivering = tokio::spawn({
        let planes = planes.clone();
        let facts = bind_tool_scope(&stamp);
        async move {
            desktop(&planes, &facts).await;
        }
    });
    tokio::time::timeout(HANG_GUARD, gate.entered.notified())
        .await
        .unwrap();
    match seed {
        Some(raw) => assert_eq!(std::fs::read(scratch.path()).unwrap(), raw.as_bytes()),
        None => assert!(!scratch.path().exists()),
    }
    planes.private_content.shut_down_cleanly();
    assert_eq!(std::fs::read(marker(&scratch)).unwrap(), running);
    let at = wall_clock_ms() + 2 * DAY;
    let reopened = PrivateContent::open_at(scratch.path(), at);
    let unrelated = head_stamp("unrelated", OUTSIDER);
    assert_eq!(
        reopened.answer_exact_at(&unrelated, at + DAY - 1)["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        reopened.answer_exact_at(&unrelated, at + DAY)["sources"],
        json!([])
    );
    drop(release);
    delivering.await.unwrap();
    let disk = scratch.document();
    assert_eq!(disk["version"], 4);
    assert_eq!(disk["heads"], json!({}));
    let head = row(&disk, &stamp, "head").unwrap();
    assert_eq!(head["marks"]["desktop_app"]["agent_id"], FIXTURE_AGENT);
    assert_eq!(head["vetoes"], json!([]));
}

#[tokio::test]
async fn coalesced_run_can_expire_an_hour_early_only_after_a_clean_shutdown() {
    for (seed, clean) in store_cases([false, true]) {
        let (scratch, planes) = open_store(seed);
        let at = wall_clock_ms();
        let store = &planes.private_content;
        let stamp = head_stamp("run", FIXTURE_AGENT);
        store
            .mark_exact_at(&stamp, Retention::Run, Source::DesktopApp, at)
            .await;
        let before = scratch.document();
        assert_eq!(before["version"], 4);
        assert_eq!(before["runs"], json!({}));
        assert_eq!(
            row(&before, &stamp, "run").unwrap()["marks"]["desktop_app"]["agent_id"],
            FIXTURE_AGENT
        );
        store
            .mark_exact_at(&stamp, Retention::Run, Source::DesktopApp, at + 3_599_999)
            .await;
        assert_eq!(scratch.document(), before);
        assert_eq!(
            store.answer_exact_at(&stamp, at + DAY)["sources"],
            json!(["desktop_app"])
        );
        if clean {
            store.shut_down_cleanly_at(at + 3_599_999);
        }
        assert_eq!(marker(&scratch).exists(), !clean);
        let restarted = PrivateContent::open_at(scratch.path(), at + DAY);
        assert_eq!(
            restarted.answer_exact_at(&stamp, at + DAY)["sources"],
            if clean { json!([]) } else { json!(ALL_SOURCES) }
        );
        let unrelated = head_stamp("unrelated", OUTSIDER);
        for probe in [&stamp, &unrelated] {
            assert_eq!(
                restarted.answer_exact_at(probe, at + 2 * DAY - 1)["sources"],
                if clean { json!([]) } else { json!(ALL_SOURCES) }
            );
            assert_eq!(
                restarted.answer_exact_at(probe, at + 2 * DAY)["sources"],
                json!([])
            );
        }
    }
}

#[tokio::test]
async fn retry_merge_prunes_recovered_runs_before_resolving_attribution() {
    check_recovered_run_conflict(DAY).await;
}

#[tokio::test]
async fn retry_merge_keeps_live_conflicts_and_preserves_a_head_of_the_same_tuple() {
    check_recovered_run_conflict(DAY / 2).await;
}

async fn check_recovered_run_conflict(recovered_age: u64) {
    let scratch = Scratch::new();
    let now = wall_clock_ms();
    let mut planes = isolated_test_planes(&Arc::new(HealthState::new()));
    std::fs::write(scratch.path(), b"not json").unwrap();
    planes.private_content = Arc::new(durable_store(scratch.path()));
    let mut fresh = head_stamp("same", OTHER);
    fresh.kind = ScopeKind::Ephemeral;
    desktop(&planes, &bind_tool_scope(&fresh)).await;
    assert_eq!(planes.private_content.health(), "unreadable");
    std::fs::write(scratch.path(), json!({"version":4,"heads":{},"runs":{},"sessions":[
        {"owner":"prefrontal","ref":"same","scope_epoch":1,"retention":"run","marks":{"desktop_app":{"at_ms":now-recovered_age,"agent_id":FIXTURE_AGENT}},"vetoes":[]},
        {"owner":"prefrontal","ref":"same","scope_epoch":1,"retention":"head","marks":{"signed_in_site":{"at_ms":now-DAY,"agent_id":OTHER}},"vetoes":[]}
    ]}).to_string()).unwrap();
    // An unrelated import triggers recovery. The run from the failed write
    // must survive without another delivery.
    assert!(
        planes
            .private_content
            .import_agent(OUTSIDER, &BTreeSet::new())
            .await
    );
    assert_eq!(planes.private_content.health(), "loaded");
    let expired = recovered_age == DAY;
    assert_eq!(
        query_scopes(&planes, &fresh, None).await["sources"],
        if expired {
            json!(["desktop_app", "signed_in_site"])
        } else {
            json!(ALL_SOURCES)
        }
    );
    let disk = scratch.document();
    let saved = &row(&disk, &fresh, "run").unwrap()["marks"]["desktop_app"];
    if expired {
        assert_eq!(saved["agent_id"], OTHER);
    } else {
        assert!(
            saved.as_u64().unwrap() >= now,
            "a live conflict is a legacy mark: {saved}"
        );
    }
    assert_eq!(
        row(&disk, &fresh, "head").unwrap()["marks"]["signed_in_site"]["agent_id"],
        OTHER
    );
    planes.private_content.shut_down_cleanly();
    let start = wall_clock_ms();
    let reopened = PrivateContent::open_at(scratch.path(), start);
    assert_eq!(
        reopened.answer_exact_at(&fresh, start + DAY)["sources"],
        json!(["signed_in_site"])
    );
}

#[tokio::test]
async fn retry_merge_keeps_distinct_vetoes_and_the_heads_genuine_category() {
    for seed in FRESH_AND_V4 {
        check_retry_merge_of_vetoes(seed).await;
    }
}

async fn check_retry_merge_of_vetoes(seed: Option<&str>) {
    let (scratch, mut planes) = open_store(seed);
    let head = head_stamp("parent", FIXTURE_AGENT);
    reply(
        &planes,
        &bind_tool_scope(&head),
        ReplyPlane::PersonBrowser,
        json!({"state_text":"not stored"}),
    )
    .await;
    let child_a = program_stamp("child-a", FIXTURE_AGENT, &head);
    desktop(&planes, &bind_tool_scope(&child_a)).await;
    let recoverable = std::fs::read(scratch.path()).unwrap();
    planes.private_content.shut_down_cleanly();
    std::fs::write(scratch.path(), b"not json").unwrap();
    planes.private_content = Arc::new(durable_store(scratch.path()));
    let child_b = program_stamp("child-b", OTHER, &head);
    desktop(&planes, &bind_tool_scope(&child_b)).await;
    std::fs::write(scratch.path(), &recoverable).unwrap();
    // Do not deliver a second time: the retry must include B's pending veto.
    assert!(
        planes
            .private_content
            .import_agent(OTHER, &BTreeSet::new())
            .await
    );
    let before = scratch.document();
    assert_eq!(before["version"], 4);
    assert_eq!(before["heads"], json!({}));
    let parent = row(&before, &head, "head").unwrap();
    assert_eq!(parent["marks"]["person_browser"]["agent_id"], FIXTURE_AGENT);
    assert_eq!(parent["vetoes"].as_array().unwrap().len(), 2);
    assert_eq!(parent["vetoes"][0]["agent_id"], FIXTURE_AGENT);
    assert_eq!(parent["vetoes"][1]["agent_id"], OTHER);
    for (agent, sources) in [
        (
            FIXTURE_AGENT,
            BTreeSet::from([
                Source::PersonBrowser,
                Source::DesktopApp,
                Source::Unattributed,
            ]),
        ),
        (
            OTHER,
            BTreeSet::from([Source::DesktopApp, Source::Unattributed]),
        ),
        (OUTSIDER, BTreeSet::new()),
    ] {
        assert_eq!(planes.private_content.export_agent(agent), sources);
    }
    assert_eq!(
        query_scopes(&planes, &head, None).await["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        query_scopes(&planes, &child_a, Some(&head)).await["sources"],
        json!(ALL_SOURCES)
    );
    planes.private_content.wait_for_writer().await;
    let after = scratch.document();
    assert_eq!(
        row(&after, &head, "head").unwrap()["vetoes"],
        parent["vetoes"]
    );
    assert_eq!(
        row(&after, &head, "head").unwrap()["marks"]["person_browser"],
        parent["marks"]["person_browser"]
    );
    let start = wall_clock_ms() + DAY;
    let reloaded = PrivateContent::open_at(scratch.path(), start);
    let independent = start + DAY;
    assert_eq!(reloaded.health(), "unclean_shutdown");
    assert_eq!(
        reloaded.answer_exact_at(&head, independent)["sources"],
        json!(ALL_SOURCES)
    );
    assert_eq!(
        row(&scratch.document(), &head, "head"),
        row(&after, &head, "head")
    );
    assert_eq!(
        reloaded.export_agent_at(FIXTURE_AGENT, independent),
        BTreeSet::from([
            Source::PersonBrowser,
            Source::DesktopApp,
            Source::Unattributed
        ])
    );
    assert_eq!(
        reloaded.export_agent_at(OTHER, independent),
        BTreeSet::from([Source::Unattributed])
    );
    assert!(reloaded.export_agent_at(OUTSIDER, independent).is_empty());
}
