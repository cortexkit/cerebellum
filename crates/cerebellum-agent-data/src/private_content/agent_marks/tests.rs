use super::*;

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

use crate::private_content::format_tests::Scratch;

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

    let mut stamp = crate::for_tests::head_stamp("still-legacy", "agent-x");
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
    let stamp = crate::for_tests::head_stamp("new", "agent-x");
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
