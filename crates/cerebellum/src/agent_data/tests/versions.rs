//! Legacy checkpoint writes stay at version 2 until a receiver must stage or activate labels.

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

fn saved(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn floor(scratch: &Scratch) -> u64 {
    cerebellum_core::format_floor::read_floors(
        &scratch
            .0
            .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE),
    )
    .unwrap()["agent-data-cuts"]
}

#[tokio::test]
async fn a_version_2_baseline_survives_staging_and_activation_records_only_permanent_labels() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let receiver = durable_planes(&scratch, &door);
    let path = receiver.agent_data.path.as_ref().unwrap().clone();
    std::fs::write(
        &path,
        br#"{"format_version":2,"cuts":{},"last":{"agent-x":["signed_in_site"]}}"#,
    )
    .unwrap();
    receiver
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    // Both these labels and later local labels are kept rather than treated as a fork.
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
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(door.calls.lock().unwrap().is_empty());

    // Import parks the new label without changing the existing baseline.
    let source = planes(&door);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    let prepared = call(&source, "agent_data.prepare", params()).await;
    seal(&door, CUT, &prepared);
    call(&receiver, "agent_data.import", params()).await;
    let staged = saved(&path);
    assert_eq!(staged["format_version"], 3);
    assert_eq!(staged["last"], json!({"agent-x":["signed_in_site"]}));
    assert_eq!(staged["activated"], json!({}));
    assert!(staged["cuts"][CUT]["stage"]["proof"].is_string());
    call(&receiver, "agent_data.activate", params()).await;
    let saved = saved(&path);
    assert_eq!(saved["format_version"], 3);
    assert_eq!(saved["activated"], json!({"agent-x":["desktop_app"]}));
    assert_eq!(
        saved["last"],
        json!({"agent-x":["person_browser","desktop_app"]})
    );
    assert_eq!(
        call(&receiver, "agent_data.diverged", params()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
}

#[tokio::test]
async fn an_export_records_the_prepared_snapshot_for_its_agent_only() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(
        &path,
        br#"{"format_version":2,"cuts":{},"last":{"agent-x":["desktop_app"],"agent-y":["desktop_app"]}}"#,
    )
    .unwrap();
    let door = Arc::new(FakeDoor::default());
    let source = durable(&door, &path);
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    call(&source, "agent_data.prepare", params()).await;
    assert_eq!(
        saved(&path)["last"],
        json!({"agent-x":["desktop_app"],"agent-y":["desktop_app"]})
    );
    // Labels written between prepare and export don't change the snapshot.
    source
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
        .await;
    call(&source, "agent_data.export", params()).await;
    assert_eq!(
        saved(&path)["last"],
        json!({"agent-x":["person_browser"],"agent-y":["desktop_app"]})
    );
    assert_eq!(
        call(&source, "agent_data.diverged", params()).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
}

#[tokio::test]
async fn a_version_1_checkpoint_is_read_and_written_back_as_version_2() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(
        &path,
        br#"{"format_version":1,"cuts":{"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa":{"step":"aborted","refs":null,"payloads":{},"replies":{}}}}"#,
    )
    .unwrap();
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &path);
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"aborted"})
    );
    let mut abort = params();
    abort["cutId"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    call(&planes, "agent_data.abort", abort).await;
    let saved = saved(&path);
    assert_eq!(saved["format_version"], 2);
    assert_eq!(saved["cuts"][CUT]["step"], "aborted");
    assert!(saved.get("last").is_none());
    assert_eq!(floor(&scratch), 2);
}

#[tokio::test]
async fn finished_version_one_snapshots_stay_inert_across_a_later_save() {
    // The first writer kept the snapshot when it recorded the final step.
    // Updating a different cut could carry it into a version 2 checkpoint.
    for (step, method) in [
        ("aborted", "agent_data.abort"),
        ("activated", "agent_data.activate"),
        ("released", "agent_data.release"),
    ] {
        let scratch = Scratch::new();
        let path = scratch.0.join("cuts.json");
        let mut request = params();
        let mut replies = json!({});
        // The source snapshot can outlive the local run that contributed a
        // label. Reopening its history must not make that label permanent.
        let mut sources = json!([]);
        let expected = if step == "activated" {
            replies["agent_data.import"] = json!({"request":params(), "reply":{"items":[]}});
            json!({})
        } else {
            sources = json!(["person_browser"]);
            let session = "283f99f2e03607d7dfd9b0100dd64601";
            replies["agent_data.prepare"] = json!({
                "request":params(), "reply":{"items":[{
                    "sessionRef":session,"endOffset":57,"stream":"reserved:cerebellum",
                    "digest":"0559714dd398612f7b91e4b27c1bb2db56f6d4e025b5ef831500eb713450fbe5",
                    "ref_kind":"agent","ref":AGENT,"format":"cerebellum-marks/v1","frozen":false
                }],"external":[]}
            });
            if step == "released" {
                request["holder"] = json!("02020202020202020202020202020202");
                replies["agent_data.export"] = json!({
                    "request":params(), "reply":{"items":[{"sessionRef":session,"endOffset":57}]}
                });
                json!({"enforced":false})
            } else {
                json!({})
            }
        };
        replies[method] = json!({"request":request, "reply":expected});
        let finished = json!({
            "step":step, "refs":params()["refs"], "replies":replies,
            "payloads":{(AGENT):{"v":1,"agent_id":AGENT,"sources":sources}}
        });
        let original = serde_json::to_vec(&json!({
            "format_version":1, "cuts":{(CUT):finished}
        }))
        .unwrap();
        std::fs::write(&path, &original).unwrap();
        let door = Arc::new(FakeDoor::default());
        for version in [1, 2] {
            let receiver = durable(&door, &path);
            let before = std::fs::read(&path).unwrap();
            assert_eq!(saved(&path)["format_version"], version);
            assert_eq!(
                call(&receiver, "agent_data.status", params()).await,
                json!({"step":step})
            );
            assert_eq!(call(&receiver, method, request.clone()).await, expected);
            assert_eq!(std::fs::read(&path).unwrap(), before);
            assert!(receiver.private_content.export_agent(AGENT).is_empty());
            assert!(door.calls.lock().unwrap().is_empty());
            if version == 1 {
                let mut other = params();
                other["cutId"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
                call(&receiver, "agent_data.abort", other).await;
                assert_eq!(saved(&path)["cuts"][CUT], finished);
            }
        }
    }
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
