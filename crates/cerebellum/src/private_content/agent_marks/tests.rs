use super::*;
use crate::{
    private_content_marks_tests::{
        bind_tool_scope, exact_scope, head_stamp, program_stamp, query_scopes, query_wire,
        Supervisor,
    },
    HealthState,
};

fn planes() -> Planes {
    Planes::new(Arc::new(HealthState::new()))
}

#[tokio::test]
async fn moved_agents_new_scope_is_marked_only_after_import() {
    let planes = planes();
    let moved = head_stamp("new-scope", "agent-x");
    let other = head_stamp("other-scope", "agent-y");
    planes.routes.insert(2, 1, bind_tool_scope(&moved));
    assert_eq!(
        query_scopes(&planes, &moved, None).await,
        json!({"private_content":false,"sources":[]})
    );
    assert!(
        planes
            .private_content
            .import_agent("agent-x", &BTreeSet::from([Source::SignedInSite]))
            .await
    );
    assert_eq!(
        query_scopes(&planes, &moved, None).await,
        json!({"private_content":true,"sources":["signed_in_site"]})
    );
    planes.routes.insert(3, 1, bind_tool_scope(&other));
    assert_eq!(
        query_scopes(&planes, &other, None).await["private_content"],
        false
    );
}

#[tokio::test]
async fn an_unknown_scope_needs_supervisor_proof_even_when_the_store_is_empty() {
    let planes = planes();
    let unknown = exact_scope(&head_stamp("unknown", "agent-x"));
    let mut supervisor = Supervisor::connect(&planes);
    for imported in [
        None,
        Some(BTreeSet::new()),
        Some(BTreeSet::from([Source::DesktopApp])),
    ] {
        if let Some(sources) = imported {
            assert!(
                planes
                    .private_content
                    .import_agent("agent-x", &sources)
                    .await
            );
        }
        let result = supervisor
            .run(
                &[(unknown.clone(), None)],
                query_wire(&planes, &unknown, None),
            )
            .await;
        assert_eq!(
            result,
            json!({"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]})
        );
    }
}

#[tokio::test]
async fn daemon_described_agent_and_named_parent_use_imported_marks() {
    let planes = planes();
    planes
        .private_content
        .import_agent("agent-x", &BTreeSet::from([Source::DesktopApp]))
        .await;
    let head = head_stamp("new-scope", "agent-x");
    let reply = query_scopes(&planes, &head, None).await;
    assert_eq!(
        reply,
        json!({"private_content":true,"sources":["desktop_app"]})
    );
    let parent = head_stamp("parent", "agent-x");
    let other = program_stamp("other-run", "agent-y", &parent);
    assert_eq!(
        query_scopes(&planes, &other, Some(&parent)).await,
        json!({"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]})
    );
    let child = program_stamp("run", "agent-x", &parent);
    let response = query_scopes(&planes, &child, Some(&parent)).await;
    assert_eq!(response["sources"], json!(["desktop_app"]));
}

#[tokio::test]
async fn unattributed_import_projects_to_the_closed_query_source_set() {
    let planes = planes();
    let scope = head_stamp("new", "agent-x");
    planes.routes.insert(2, 1, bind_tool_scope(&scope));
    planes
        .private_content
        .import_agent("agent-x", &BTreeSet::from([Source::Unattributed]))
        .await;
    let reply = query_scopes(&planes, &scope, None).await;
    assert_eq!(
        serde_json::to_string(&reply).unwrap(),
        r#"{"private_content":true,"sources":["person_browser","desktop_app","signed_in_site"]}"#
    );
    assert_eq!(
        planes.private_content.export_agent("agent-x"),
        BTreeSet::from([Source::Unattributed])
    );
}

#[tokio::test]
async fn legacy_marks_overmark_exports_but_other_agents_attributed_marks_do_not() {
    let store = Arc::new(PrivateContent::in_memory());
    store.record_agent(
        &[("other".into(), Retention::Head)],
        &[Source::SignedInSite],
        1,
        Some("other-agent"),
    );
    assert!(store.export_agent("agent-x").is_empty());
    store
        .mark("legacy", Retention::Head, Source::PersonBrowser)
        .await;
    store.record_agent(
        &[("legacy".into(), Retention::Head)],
        &[Source::PersonBrowser],
        2,
        Some("other-agent"),
    );
    assert_eq!(
        store.export_agent("agent-x"),
        BTreeSet::from([Source::Unattributed])
    );
    assert_eq!(
        store.export_agent("other-agent"),
        BTreeSet::from([Source::SignedInSite, Source::Unattributed])
    );
}

#[test]
fn conflicting_scope_attribution_never_erases_an_agents_provenance() {
    let store = PrivateContent::in_memory();
    let target = [("reused-scope".into(), Retention::Head)];
    store.record_agent(&target, &[Source::PersonBrowser], 1, Some("agent-x"));
    store.record_agent(&target, &[Source::PersonBrowser], 2, Some("agent-y"));
    assert_eq!(
        store.export_agent("agent-x"),
        BTreeSet::from([Source::Unattributed])
    );
    assert_eq!(
        store.export_agent("agent-y"),
        BTreeSet::from([Source::Unattributed])
    );
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(format!(
            "../../target/scratch/marks-move-{}-{}",
            std::process::id(),
            TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        cerebellum_core::private_fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn format_floor_stays_two_for_bare_refs_and_raises_on_the_first_exact_write() {
    let scratch = Scratch::new();
    let path = scratch.0.join(FILE_NAME);
    let v2 = br#"{"version":2,"heads":{"legacy":{"person_browser":1}},"runs":{}}"#;
    fs::write(&path, v2).unwrap();
    FormatFloor::at(scratch.0.join("format-floor.json"))
        .raise(DurableFormat::new("private-content-marks", 2))
        .unwrap();
    let store = Arc::new(PrivateContent::open_at(path.clone(), 1));
    store.set_write_deadline(crate::test_support::HANG_GUARD);
    assert_eq!(fs::read(&path).unwrap(), v2);
    let floor = || {
        cerebellum_core::format_floor::read_floors(&scratch.0.join("format-floor.json")).unwrap()
            ["private-content-marks"]
    };
    assert_eq!(floor(), 2);
    store
        .mark_at("bare-ref", Retention::Head, Source::DesktopApp, 1)
        .await;
    assert_eq!(floor(), 2);

    let mut stamp = crate::private_content_marks_tests::head_stamp("still-legacy", "agent-x");
    stamp.attributes.agent_id = None;
    store
        .mark_exact_at(&stamp, Retention::Head, Source::DesktopApp, 1)
        .await;
    assert_eq!(floor(), 4);
    let document = load(&path).unwrap().unwrap();
    assert!(!document.heads.contains_key("still-legacy"));
    assert!(matches!(
        document.sessions.heads[&SessionKey::from_stamp(&stamp).unwrap()].marks
            [&Source::DesktopApp],
        Mark::Legacy(1)
    ));
    let stamp = crate::private_content_marks_tests::head_stamp("new", "agent-x");
    let failures = store
        .record_exact(
            &SessionKey::from_stamp(&stamp).unwrap(),
            Retention::Head,
            &[Source::SignedInSite],
            2,
            Some("agent-x"),
        )
        .unwrap();
    assert!(store.write(failures, 2).await);
    assert_eq!(floor(), 4);
    let document = load(&path).unwrap().unwrap();
    assert!(!document.heads.contains_key("new"));
    let mark = &document.sessions.heads[&SessionKey::from_stamp(&stamp).unwrap()].marks
        [&Source::SignedInSite];
    assert_eq!((mark.time(), mark.agent()), (2, Some("agent-x")));
    assert_eq!(
        document.heads["legacy"][&Source::PersonBrowser].agent(),
        None
    );
    store.shut_down_cleanly_at(2);
    let reloaded = Arc::new(PrivateContent::open_at(path, 2));
    assert_eq!(
        reloaded.export_agent_at("agent-x", 2),
        BTreeSet::from([Source::SignedInSite, Source::Unattributed])
    );
}

#[tokio::test]
async fn imported_marks_persist_add_only_without_expiry_and_refuse_failed_storage() {
    let scratch = Scratch::new();
    let path = scratch.0.join(FILE_NAME);
    let store = Arc::new(PrivateContent::open_at(path.clone(), 1));
    store.set_write_deadline(crate::test_support::HANG_GUARD);
    assert!(
        store
            .import_agent("agent-x", &BTreeSet::from([Source::PersonBrowser]))
            .await
    );
    assert!(
        store
            .import_agent("agent-x", &BTreeSet::from([Source::DesktopApp]))
            .await
    );
    assert_eq!(load(&path).unwrap().unwrap().version, 3);
    assert_eq!(
        read_floors(&scratch.0.join("format-floor.json")).unwrap()[PRIVATE_CONTENT_FORMAT.name],
        3
    );
    store.shut_down_cleanly_at(1);
    let reloaded = Arc::new(PrivateContent::open_at(path.clone(), 1 + RETENTION_MS * 5));
    assert_eq!(
        reloaded.export_agent("agent-x"),
        BTreeSet::from([Source::PersonBrowser, Source::DesktopApp])
    );
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(
        !reloaded
            .import_agent("agent-x", &BTreeSet::from([Source::SignedInSite]))
            .await
    );
}
