//! Checkpoint versions: this build writes version 1 and reads version 2, whose
//! `last` member records each agent's flags at its last export or import.

use super::*;

fn durable(door: &Arc<FakeDoor>, path: &Path) -> Planes {
    let mut planes = planes(door);
    planes.agent_data = Arc::new(Participant {
        path: Some(path.to_owned()),
        ..Participant::in_memory()
    });
    planes.agent_data.set_door(door.clone());
    planes
}

#[tokio::test]
async fn a_version_2_checkpoint_answers_diverged_from_its_recorded_flags_and_is_kept() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(
        &path,
        br#"{"format_version":2,"cuts":{},"last":{"agent-x":["desktop_app","person_browser"]}}"#,
    )
    .unwrap();
    let door = Arc::new(FakeDoor::default());
    let receiver = durable(&door, &path);
    receiver
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    // Flags within the recorded set are at the cut, read from this computer alone.
    assert_eq!(
        call(&receiver, "agent_data.diverged", params()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(door.calls.lock().unwrap().is_empty());
    receiver
        .private_content
        .mark("written-after", Retention::Head, Source::Unattributed)
        .await;
    assert_eq!(
        call(&receiver, "agent_data.diverged", params()).await,
        json!({"refs":[{"state":"advanced"}]})
    );
    assert!(door.calls.lock().unwrap().is_empty());

    // Another agent's import rewrites the file in version 2 and keeps the record.
    let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let mut abort = params();
    abort["cutId"] = json!(other);
    call(&receiver, "agent_data.abort", abort).await;
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["format_version"], 2);
    assert_eq!(
        saved["last"],
        json!({"agent-x":["person_browser","desktop_app"]})
    );
    let floors = cerebellum_core::format_floor::read_floors(
        &scratch
            .0
            .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE),
    )
    .unwrap();
    assert_eq!(floors["agent-data-cuts"], 2);

    // An import here makes the record stale, since this build doesn't
    // update it, so the agent's entry goes and diverged reads the cut again.
    let source = planes(&door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    seal(&door, CUT, &prepared);
    call(&receiver, "agent_data.import", params()).await;
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["format_version"], 2);
    assert!(saved.get("last").is_none(), "{saved}");
}

#[tokio::test]
async fn an_export_forgets_the_agents_recorded_flags() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(
        &path,
        br#"{"format_version":2,"cuts":{},"last":{"agent-x":["person_browser"],"agent-y":["desktop_app"]}}"#,
    )
    .unwrap();
    let door = Arc::new(FakeDoor::default());
    let source = durable(&door, &path);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    call(&source, "agent_data.prepare", params()).await;
    call(&source, "agent_data.export", params()).await;
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["last"], json!({"agent-y":["desktop_app"]}));
}

#[tokio::test]
async fn checkpoint_versions_this_build_cannot_read_are_unavailable() {
    for bytes in [
        &br#"{"format_version":3,"cuts":{}}"#[..],
        br#"{"format_version":0,"cuts":{}}"#,
        // Version 1 never carries the recorded flags.
        br#"{"format_version":1,"cuts":{},"last":{"agent-x":["person_browser"]}}"#,
    ] {
        let scratch = Scratch::new();
        let path = scratch.0.join("cuts.json");
        std::fs::write(&path, bytes).unwrap();
        let door = Arc::new(FakeDoor::default());
        let planes = durable(&door, &path);
        let (ty, e) = wire(
            &planes,
            facts("entorhinal"),
            json!({"method":"agent_data.status","params":params()}),
        )
        .await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(
            e["code"],
            "unavailable",
            "{}",
            String::from_utf8_lossy(bytes)
        );
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
}
