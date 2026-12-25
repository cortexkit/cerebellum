//! Archiving an agent to a file and restoring it from that file.
//!
//! The archive is sealed under `ARCHIVE_CUT`. A restore runs under its own
//! `RESTORE_CUT`: the fake door publishes the archived items under that cut,
//! and the driver names the archived cut as `sourceCutId` on import, activate
//! and abort.

use super::*;

pub(super) const ARCHIVE_CUT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
pub(super) const RESTORE_CUT: &str = "cccccccccccccccccccccccccccccccc";
const ARCHIVE_ID: &str = "0123456789abcdef0123456789abcdef";

pub(super) fn cut(id: &str) -> Value {
    json!({"refs":[{"ref_kind":"agent","ref":AGENT}],"cutId":id})
}

pub(super) fn archive_release() -> Value {
    let mut release = cut(ARCHIVE_CUT);
    release["archive"] = json!(ARCHIVE_ID);
    release
}

pub(super) fn restore_step() -> Value {
    let mut step = cut(RESTORE_CUT);
    step["sourceCutId"] = json!(ARCHIVE_CUT);
    step
}

async fn refused(planes: &Planes, method: &str, params: Value) -> Value {
    let (ty, e) = wire(
        planes,
        facts("entorhinal"),
        json!({"method":method,"params":params}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{method}: {e}");
    e
}

/// Flag the agent, then archive it: prepare, export and release to the
/// archive file. The door publishes the archived items under the restore cut.
async fn archive(writer: &Planes, door: &FakeDoor, flags: &[Source]) -> Value {
    writer
        .private_content
        .import_agent(AGENT, &flags.iter().copied().collect())
        .await;
    let prepared = call(writer, "agent_data.prepare", cut(ARCHIVE_CUT)).await;
    call(writer, "agent_data.export", cut(ARCHIVE_CUT)).await;
    assert_eq!(
        call(writer, "agent_data.release", archive_release()).await,
        json!({"enforced":true})
    );
    seal(door, RESTORE_CUT, &prepared);
    prepared
}

#[tokio::test]
async fn describe_declares_archive_support_and_flags_formats() {
    let door = Arc::new(FakeDoor::default());
    let planes = planes(&door);
    let reply = call(&planes, "agent_data.describe", json!({})).await;
    assert_eq!(
        reply,
        json!({
            "ref_kinds":["agent"],
            "stores":[{"name":"cerebellum-marks/v1","sync_class":"shared_merged"}],
            "external":false,
            "archive":true,
            "formats":{"writes":{"agent":"cerebellum-flags/1"},"reads":["cerebellum-flags/1"]},
            "features":[cortexkit_role_agent_data::describe::CARRIED_IMPORT],
        })
    );
    let decoded: cortexkit_role_agent_data::describe::DescribeReply =
        serde_json::from_value(reply).unwrap();
    assert!(decoded.archive);
    assert_eq!(
        decoded.features,
        Some(vec![
            cortexkit_role_agent_data::describe::CARRIED_IMPORT.to_owned()
        ])
    );
    let formats = decoded.formats.unwrap();
    // The format written for the declared ref kind must be one this module reads.
    assert!(decoded.ref_kinds.iter().all(|kind| formats
        .writes
        .get(kind)
        .is_some_and(|written| formats.reads.contains(written))));
}

#[tokio::test]
async fn archive_release_is_recorded_like_a_holder_release_and_survives_restart() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    let door = Arc::new(FakeDoor::default());
    let mut writer = planes(&door);
    let open = |door: &Arc<FakeDoor>| {
        let participant = Arc::new(Participant {
            path: Some(path.clone()),
            ..Participant::in_memory()
        });
        participant.set_door(door.clone());
        participant
    };
    writer.agent_data = open(&door);
    archive(&writer, &door, &[Source::PersonBrowser]).await;
    // Releasing to an archive keeps this computer's flags, as a holder release does.
    assert_eq!(
        writer.private_content.export_agent(AGENT),
        BTreeSet::from([Source::PersonBrowser])
    );
    let saved = std::fs::read(&path).unwrap();
    let checkpoint: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(checkpoint["format_version"], 2);
    // The flags this cut carried away, for a later restore's diverged.
    assert_eq!(checkpoint["last"], json!({"agent-x":["person_browser"]}));
    assert_eq!(
        checkpoint["cuts"][ARCHIVE_CUT]["replies"]["agent_data.release"],
        json!({"request":archive_release(),"reply":{"enforced":true}})
    );

    writer.agent_data = open(&door);
    assert_eq!(
        call(&writer, "agent_data.status", cut(ARCHIVE_CUT)).await,
        json!({"step":"released"})
    );
    assert_eq!(
        call(&writer, "agent_data.release", archive_release()).await,
        json!({"enforced":true})
    );
    let mut other_archive = archive_release();
    other_archive["archive"] = json!("fedcba9876543210fedcba9876543210");
    let mut holder = cut(ARCHIVE_CUT);
    holder["holder"] = json!("02020202020202020202020202020202");
    for repeat in [other_archive, holder] {
        let e = refused(&writer, "agent_data.release", repeat).await;
        assert_eq!(e["code"], "id_reused");
    }
    // Abort after the archive release is refused and the flags stay.
    let e = refused(&writer, "agent_data.abort", cut(ARCHIVE_CUT)).await;
    assert_eq!(e["code"], "invalid_state");
    assert_eq!(std::fs::read(&path).unwrap(), saved);
}

#[tokio::test]
async fn restore_on_a_new_computer_imports_archived_flags_through_the_door() {
    let door = Arc::new(FakeDoor::default());
    let writer = planes(&door);
    let prepared = archive(&writer, &door, &[Source::PersonBrowser]).await;
    // Entorhinal refuses the archive if an item names another format than `describe`.
    let describe = call(&writer, "agent_data.describe", json!({})).await;
    assert_eq!(
        prepared["items"][0]["format"],
        describe["formats"]["writes"]["agent"]
    );
    let fresh = planes(&door);
    assert_eq!(
        call(&fresh, "agent_data.diverged", cut(RESTORE_CUT)).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    let imported = call(&fresh, "agent_data.import", restore_step()).await;
    // The restore finds the stream the archived cut wrote, read under the restore cut.
    assert_eq!(imported["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        imported["items"][0]["sessionRef"],
        prepared["items"][0]["sessionRef"]
    );
    assert_eq!(
        imported["items"][0]["digest"],
        prepared["items"][0]["digest"]
    );
    assert!(door.calls.lock().unwrap().iter().any(|(method, p)| {
        method == "session.read"
            && p["cutId"] == RESTORE_CUT
            && p["sessionRef"] == prepared["items"][0]["sessionRef"]
    }));
    assert!(fresh.private_content.export_agent(AGENT).is_empty());
    assert_eq!(
        call(&fresh, "agent_data.activate", restore_step()).await,
        json!({})
    );
    assert_eq!(
        fresh.private_content.export_agent(AGENT),
        BTreeSet::from([Source::PersonBrowser])
    );
    assert_eq!(
        call(&fresh, "agent_data.status", cut(RESTORE_CUT)).await,
        json!({"step":"activated"})
    );
    // sourceCutId is part of the recorded request: a repeat without it differs.
    assert_eq!(
        call(&fresh, "agent_data.import", restore_step()).await,
        imported
    );
    let e = refused(&fresh, "agent_data.import", cut(RESTORE_CUT)).await;
    assert_eq!(e["code"], "id_reused");
}

#[tokio::test]
async fn restore_on_the_writing_computer_is_at_cut_and_keeps_its_flags() {
    let door = Arc::new(FakeDoor::default());
    let writer = planes(&door);
    let flags = BTreeSet::from([Source::PersonBrowser, Source::DesktopApp]);
    archive(&writer, &door, &[Source::PersonBrowser, Source::DesktopApp]).await;
    // The flags here are still the ones the archive carried away, so the
    // restore is at the cut, decided without reading the restored cut.
    let before = door.calls.lock().unwrap().len();
    assert_eq!(
        call(&writer, "agent_data.diverged", cut(RESTORE_CUT)).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert_eq!(door.calls.lock().unwrap().len(), before);
    call(&writer, "agent_data.import", restore_step()).await;
    call(&writer, "agent_data.activate", restore_step()).await;
    assert_eq!(writer.private_content.export_agent(AGENT), flags);
    // A label recorded after activation can also be kept without a fork.
    writer
        .private_content
        .mark("after-restore", Retention::Head, Source::Unattributed)
        .await;
    assert_eq!(
        call(&writer, "agent_data.diverged", cut(RESTORE_CUT)).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
}

/// The agent moved from this computer to another, which archived it. The
/// flags kept here are the ones that earlier move carried away, so a restore
/// here is at the cut although this computer didn't write the archive.
#[tokio::test]
async fn restore_on_a_computer_the_agent_moved_away_from_is_at_cut() {
    let door = Arc::new(FakeDoor::default());
    let first = planes(&door);
    first
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    let prepared = call(&first, "agent_data.prepare", params()).await;
    call(&first, "agent_data.export", params()).await;
    seal(&door, CUT, &prepared);
    let writer = planes(&door);
    call(&writer, "agent_data.import", params()).await;
    call(&writer, "agent_data.activate", params()).await;
    let mut release = params();
    release["holder"] = json!("02020202020202020202020202020202");
    call(&first, "agent_data.release", release).await;
    archive(&writer, &door, &[Source::DesktopApp]).await;
    assert_eq!(
        call(&first, "agent_data.diverged", cut(RESTORE_CUT)).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    call(&first, "agent_data.import", restore_step()).await;
    assert_eq!(
        first.private_content.export_agent(AGENT),
        BTreeSet::from([Source::PersonBrowser])
    );
    call(&first, "agent_data.activate", restore_step()).await;
    assert_eq!(
        first.private_content.export_agent(AGENT),
        BTreeSet::from([Source::PersonBrowser, Source::DesktopApp])
    );
}

/// A flagged computer does not need a baseline or archive read to keep its labels.
#[tokio::test]
async fn restore_on_a_flagged_computer_without_a_record_is_at_cut_without_door_io() {
    let door = Arc::new(FakeDoor::default());
    let writer = planes(&door);
    archive(&writer, &door, &[Source::PersonBrowser]).await;
    let earlier_holder = planes(&door);
    earlier_holder
        .private_content
        .import_agent(AGENT, &BTreeSet::from([Source::PersonBrowser]))
        .await;
    door.calls.lock().unwrap().clear();
    assert_eq!(
        call(&earlier_holder, "agent_data.diverged", cut(RESTORE_CUT)).await,
        json!({"refs":[{"state":"at_cut"}]})
    );
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn abort_after_a_restore_import_keeps_flags_from_before_the_archive() {
    let door = Arc::new(FakeDoor::default());
    let writer = planes(&door);
    archive(&writer, &door, &[Source::PersonBrowser]).await;
    let home = Scratch::new();
    let now = crate::wall_clock_ms();
    let receiver = super::store_matrix::open(&home, &door, now);
    super::store_matrix::seed(&receiver, AGENT, Source::DesktopApp).await;
    let marks = super::store_matrix::marks_path(&home);
    let private = std::fs::read(&marks).unwrap();
    let imported = call(&receiver, "agent_data.import", restore_step()).await;
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::DesktopApp])
    );
    let before = door.calls.lock().unwrap().len();
    assert_eq!(
        call(&receiver, "agent_data.abort", restore_step()).await,
        json!({})
    );
    assert_eq!(
        door.calls.lock().unwrap().len(),
        before,
        "abort reads nothing"
    );
    // Abort discards the parked archive labels without removing local evidence.
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::DesktopApp])
    );
    assert_eq!(
        call(&receiver, "agent_data.status", cut(RESTORE_CUT)).await,
        json!({"step":"aborted"})
    );
    let path = receiver.agent_data.path.as_ref().unwrap().clone();
    let bytes = std::fs::read(&path).unwrap();
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved["activated"], json!({}));
    assert!(saved.get("last").is_none());
    assert!(saved["cuts"][RESTORE_CUT].get("stage").is_none());
    assert_eq!(saved["cuts"][RESTORE_CUT]["payloads"], json!({}));
    receiver.private_content.shut_down_cleanly_at(now);
    drop(receiver);
    let receiver = super::store_matrix::open(&home, &door, now);
    assert_eq!(
        call(&receiver, "agent_data.abort", restore_step()).await,
        json!({})
    );
    let e = refused(&receiver, "agent_data.activate", restore_step()).await;
    assert_eq!(e["code"], "invalid_state");
    assert_eq!(
        call(&receiver, "agent_data.import", restore_step()).await,
        imported
    );
    assert_eq!(
        receiver.private_content.export_agent(AGENT),
        BTreeSet::from([Source::DesktopApp])
    );
    assert_eq!(door.calls.lock().unwrap().len(), before);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert_eq!(std::fs::read(&marks).unwrap(), private);
}

#[tokio::test]
async fn source_cut_id_decodes_on_import_activate_and_abort_only() {
    let door = Arc::new(FakeDoor::default());
    let source = planes(&door);
    archive(&source, &door, &[Source::PersonBrowser]).await;
    let home = Scratch::new();
    let planes = durable_planes(&home, &door);
    let path = planes.agent_data.path.as_ref().unwrap().clone();
    // An abort of a cut never seen succeeds whatever it carries.
    let mut abort = restore_step();
    abort["cutId"] = json!(ARCHIVE_CUT);
    assert_eq!(call(&planes, "agent_data.abort", abort).await, json!({}));
    call(&planes, "agent_data.import", restore_step()).await;
    let staged = std::fs::read(&path).unwrap();
    door.calls.lock().unwrap().clear();
    let mut different = restore_step();
    different["sourceCutId"] = json!(CUT);
    let changed = [different, cut(RESTORE_CUT)];
    for changed in &changed {
        let e = refused(&planes, "agent_data.activate", changed.clone()).await;
        assert_eq!(e["code"], "invalid_request");
        assert_eq!(e["message"], "sourceCutId differs from import");
        assert_eq!(
            call(&planes, "agent_data.status", cut(RESTORE_CUT)).await,
            json!({"step":"imported"})
        );
        assert_eq!(std::fs::read(&path).unwrap(), staged);
        assert_eq!(answer_for(&planes, AGENT)["private_content"], false);
    }
    call(&planes, "agent_data.activate", restore_step()).await;
    let finished = std::fs::read(&path).unwrap();
    assert_eq!(
        call(&planes, "agent_data.activate", restore_step()).await,
        json!({})
    );
    for changed in changed {
        assert_eq!(
            refused(&planes, "agent_data.activate", changed).await["code"],
            "id_reused"
        );
    }
    assert_eq!(std::fs::read(&path).unwrap(), finished);
    assert_eq!(
        answer_for(&planes, AGENT)["sources"],
        json!(["person_browser"])
    );
    assert!(door.calls.lock().unwrap().is_empty());
    for method in [
        "agent_data.status",
        "agent_data.prepare",
        "agent_data.export",
        "agent_data.diverged",
    ] {
        let e = refused(&planes, method, restore_step()).await;
        assert_eq!(e["code"], "invalid_request", "{method}");
        assert!(e["message"].as_str().unwrap().contains("sourceCutId"));
    }
    let mut malformed = restore_step();
    malformed["sourceCutId"] = json!("BBBB");
    let e = refused(&planes, "agent_data.import", malformed).await;
    assert_eq!(e["code"], "invalid_request");
    let saved: Value = serde_json::from_slice(&finished).unwrap();
    for op in ["agent_data.import", "agent_data.activate"] {
        assert_eq!(
            saved["cuts"][RESTORE_CUT]["replies"][op]["request"]["sourceCutId"],
            ARCHIVE_CUT
        );
    }
}

#[tokio::test]
async fn unflagged_agent_archives_no_item_and_restores_nothing() {
    let door = Arc::new(FakeDoor::default());
    let writer = planes(&door);
    let prepared = archive(&writer, &door, &[]).await;
    assert_eq!(prepared["items"], json!([]));
    assert!(door.streams.lock().unwrap().is_empty());
    let fresh = planes(&door);
    assert_eq!(
        call(&fresh, "agent_data.import", restore_step()).await,
        json!({"items":[]})
    );
    call(&fresh, "agent_data.activate", restore_step()).await;
    assert!(fresh.private_content.export_agent(AGENT).is_empty());
}

/// The crate's own archive and restore samples, with their refs adapted to
/// cerebellum's agent ref kind, are answered or refused as published.
#[tokio::test]
async fn published_archive_and_restore_samples_are_answered() {
    let requests = pinned_release_vector_file(
        "requests.json",
        "a791ae30a9cf2d1957758cef2b507791a491bf3f3873c4bce15cbde4b3a54086",
    );
    let sample = |section: &str, name: &str| {
        let mut sample = requests[section]
            .as_array()
            .unwrap()
            .iter()
            .find(|sample| sample["name"] == name)
            .unwrap_or_else(|| panic!("no sample {name:?}"))
            .clone();
        sample["params"]["refs"] = params()["refs"].clone();
        sample
    };
    let door = Arc::new(FakeDoor::default());

    let archived = sample("requests", "release to an archive file");
    let writer = planes(&door);
    let archive_cut = json!({"refs":params()["refs"],"cutId":archived["params"]["cutId"]});
    call(&writer, "agent_data.prepare", archive_cut.clone()).await;
    call(&writer, "agent_data.export", archive_cut).await;
    assert_eq!(
        call(&writer, "agent_data.release", archived["params"].clone()).await,
        json!({"enforced":true})
    );
    let other = sample(
        "requests",
        "release to an archive whose id differs from the cut id",
    );
    let e = refused(&writer, "agent_data.release", other["params"].clone()).await;
    assert_eq!(e["code"], "id_reused");

    let import = sample("requests", "import from an archive file");
    door.sealed.lock().unwrap().insert(
        import["params"]["cutId"].as_str().unwrap().into(),
        json!([]),
    );
    let receiver = planes(&door);
    for name in [
        "import from an archive file",
        "activate a restore from an archive file",
    ] {
        let step = sample("requests", name);
        call(
            &receiver,
            step["method"].as_str().unwrap(),
            step["params"].clone(),
        )
        .await;
    }
    let abort = sample("requests", "abort a restore from an archive file");
    let aborted = planes(&door);
    call(&aborted, "agent_data.abort", abort["params"].clone()).await;
    let e = refused(&receiver, "agent_data.abort", abort["params"].clone()).await;
    assert_eq!(e["code"], "invalid_state");

    for name in [
        "uppercase sourceCutId",
        "sourceCutId on export",
        "release with both holder and archive",
        "release with neither holder nor archive",
        "release with holderBox beside archive",
        "release with uppercase archive id",
        "release with short archive id",
        "release with non-hex archive id",
    ] {
        let bad = sample("refused", name);
        let e = refused(
            &writer,
            bad["method"].as_str().unwrap(),
            bad["params"].clone(),
        )
        .await;
        assert_eq!(e["code"], bad["code"], "{name}");
    }
}
