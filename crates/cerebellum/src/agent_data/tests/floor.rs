//! The checkpoint's format floor and directory: which floors this build
//! trusts beside which checkpoint files, which versions it writes, and how
//! it waits for the checkpoint directory to be synced before reading it.

use super::*;
use crate::private_content::directory_faults as faults;
use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};

const OTHER_CUT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const V1: &[u8] = br#"{"format_version":1,"cuts":{}}"#;
const V2: &[u8] = br#"{"format_version":2,"cuts":{},"last":{"agent-x":["desktop_app"]}}"#;
const V3: &[u8] = br#"{"format_version":3,"cuts":{},"activated":{"agent-x":["desktop_app"]}}"#;

fn durable(door: &Arc<FakeDoor>, path: &Path) -> Planes {
    let mut planes = planes(door);
    planes.agent_data = Arc::new(Participant {
        path: Some(path.to_owned()),
        ..Participant::in_memory()
    });
    planes.agent_data.set_door(door.clone());
    planes
}

fn floor_naming(version: u64) -> Vec<u8> {
    format!(r#"{{"version":1,"floors":{{"agent-data-cuts":{version}}}}}"#).into_bytes()
}

fn floor_refused(why: &str) -> String {
    unavailable(format!("checkpoint format floor is refused: {why}")).message
}

fn other_cut() -> Value {
    let mut other = params();
    other["cutId"] = json!(OTHER_CUT);
    other
}

/// The entries of `directory`, by name.
fn entries(directory: &Path) -> BTreeSet<String> {
    std::fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

type Case = (&'static str, Option<&'static [u8]>, Option<Vec<u8>>);

/// Checkpoint and floor pairs this build refuses to read, each with the
/// reason it gives.
fn refused_pairs() -> Vec<(Case, String)> {
    let newer = floor_refused("names a newer checkpoint version");
    let unique = floor_refused("not JSON with unique members");
    let unnamed = floor_refused("does not name the version 3 checkpoint");
    vec![
        (
            (
                "floor 3 with the checkpoint missing",
                None,
                Some(floor_naming(3)),
            ),
            floor_refused("names version 3 but the checkpoint is missing"),
        ),
        (
            ("malformed floor", Some(V2), Some(b"not a floor".to_vec())),
            unique.clone(),
        ),
        (
            (
                "floor naming the checkpoint 3 then 2, beside version 3",
                Some(V3),
                Some(
                    br#"{"version":1,"floors":{"agent-data-cuts":3,"agent-data-cuts":2}}"#.to_vec(),
                ),
            ),
            unique.clone(),
        ),
        (
            (
                "floor naming the checkpoint 3 then 2, beside version 2",
                Some(V2),
                Some(
                    br#"{"version":1,"floors":{"agent-data-cuts":3,"agent-data-cuts":2}}"#.to_vec(),
                ),
            ),
            unique.clone(),
        ),
        (
            (
                "repeated floor version",
                Some(V2),
                Some(br#"{"version":1,"version":1,"floors":{}}"#.to_vec()),
            ),
            unique.clone(),
        ),
        (
            (
                "repeated floors member",
                Some(V2),
                Some(br#"{"version":1,"floors":{},"floors":{"agent-data-cuts":2}}"#.to_vec()),
            ),
            unique,
        ),
        (
            ("floor 4 beside version 2", Some(V2), Some(floor_naming(4))),
            newer.clone(),
        ),
        (
            ("floor 4 beside version 3", Some(V3), Some(floor_naming(4))),
            newer.clone(),
        ),
        (
            (
                "floor 4 with the checkpoint missing",
                None,
                Some(floor_naming(4)),
            ),
            newer,
        ),
        (
            (
                "floor file of an unknown version",
                Some(V2),
                Some(br#"{"version":2,"floors":{}}"#.to_vec()),
            ),
            floor_refused("unknown floor file version"),
        ),
        (
            (
                "floor file without floors",
                Some(V2),
                Some(br#"{"version":1}"#.to_vec()),
            ),
            floor_refused("not a floor file"),
        ),
        (
            (
                "fractional floor number",
                Some(V2),
                Some(br#"{"version":1,"floors":{"agent-data-cuts":3.0}}"#.to_vec()),
            ),
            floor_refused("not a floor file"),
        ),
        (
            (
                "negative floor number",
                Some(V2),
                Some(br#"{"version":1,"floors":{"agent-data-cuts":-1}}"#.to_vec()),
            ),
            floor_refused("not a floor file"),
        ),
        (
            ("version 3 without a floor file", Some(V3), None),
            unnamed.clone(),
        ),
        (
            (
                "version 3 whose floor lacks the checkpoint",
                Some(V3),
                Some(br#"{"version":1,"floors":{"private-content":4}}"#.to_vec()),
            ),
            unnamed.clone(),
        ),
        (
            ("version 3 beside floor 2", Some(V3), Some(floor_naming(2))),
            unnamed,
        ),
    ]
}

/// Checkpoint and floor pairs this build reads, with the version read.
fn readable_pairs() -> Vec<(Case, u64)> {
    vec![
        (("nothing written yet", None, None), 2),
        (
            (
                "floor 2 before the first write",
                None,
                Some(floor_naming(2)),
            ),
            2,
        ),
        (
            ("version 2 beside floor 2", Some(V2), Some(floor_naming(2))),
            2,
        ),
        // An interrupted first version 3 write leaves this image.
        (
            ("version 2 beside floor 3", Some(V2), Some(floor_naming(3))),
            2,
        ),
        (
            ("version 1 beside floor 3", Some(V1), Some(floor_naming(3))),
            1,
        ),
        (("version 2 without a floor file", Some(V2), None), 2),
        (
            ("version 3 beside floor 3", Some(V3), Some(floor_naming(3))),
            3,
        ),
    ]
}

/// Writes one case into a fresh scratch directory and returns the
/// checkpoint path.
fn materialize(scratch: &Scratch, (_, checkpoint, floor): &Case) -> PathBuf {
    let path = scratch.0.join("cuts.json");
    if let Some(checkpoint) = checkpoint {
        std::fs::write(&path, checkpoint).unwrap();
    }
    if let Some(floor) = floor {
        std::fs::write(scratch.0.join(FORMAT_FLOOR_FILE), floor).unwrap();
    }
    path
}

#[test]
fn load_checks_the_floor_against_the_checkpoint_and_names_each_refusal() {
    for (case, reason) in refused_pairs() {
        let scratch = Scratch::new();
        let path = materialize(&scratch, &case);
        match checkpoint::read(&path) {
            Ok(_) => panic!("{} was read", case.0),
            Err(e) => {
                assert_eq!(e.code, RefusalCode::Unavailable, "{}", case.0);
                assert_eq!(e.message, reason, "{}", case.0);
            }
        }
    }
    for (case, version) in readable_pairs() {
        let scratch = Scratch::new();
        let path = materialize(&scratch, &case);
        let document = checkpoint::read(&path).unwrap_or_else(|e| panic!("{}: {e:?}", case.0));
        let document = serde_json::to_value(document).unwrap();
        assert_eq!(document["format_version"], version, "{}", case.0);
    }
}

#[tokio::test]
async fn an_untrusted_floor_answers_unavailable_to_every_op_and_changes_nothing() {
    let door = Arc::new(FakeDoor::default());
    for (case, reason) in refused_pairs() {
        let scratch = Scratch::new();
        let path = materialize(&scratch, &case);
        let before = entries(&scratch.0);
        let planes = durable(&door, &path);
        for method in [
            "agent_data.describe",
            "agent_data.busy",
            "agent_data.status",
            "agent_data.diverged",
            "agent_data.prepare",
            "agent_data.export",
            "agent_data.import",
            "agent_data.activate",
            "agent_data.abort",
        ] {
            let params = match method {
                "agent_data.describe" => json!({}),
                "agent_data.busy" => json!({"refs":params()["refs"]}),
                _ => params(),
            };
            let (ty, e) = wire(
                &planes,
                facts("entorhinal"),
                json!({"method":method,"params":params}),
            )
            .await;
            assert_eq!(ty, FrameType::Error, "{}: {method}", case.0);
            assert_eq!(e["code"], "unavailable", "{}: {method}", case.0);
            assert_eq!(e["message"], reason, "{}: {method}", case.0);
        }
        // Nothing was written, created or removed, and no query is cleared.
        assert_eq!(entries(&scratch.0), before, "{}", case.0);
        assert_eq!(std::fs::read(&path).ok().as_deref(), case.1, "{}", case.0);
        assert_eq!(
            std::fs::read(scratch.0.join(FORMAT_FLOOR_FILE)).ok(),
            case.2,
            "{}",
            case.0
        );
        assert_eq!(answer_for(&planes, AGENT), closed_answer(), "{}", case.0);
    }
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_checkpoint_or_floor_directory_is_not_treated_as_missing() {
    let door = Arc::new(FakeDoor::default());
    for leaf in ["cuts.json", FORMAT_FLOOR_FILE] {
        let scratch = Scratch::new();
        let path = scratch.0.join("cuts.json");
        let directory = scratch.0.join(leaf);
        std::fs::create_dir(&directory).unwrap();
        if leaf == FORMAT_FLOOR_FILE {
            std::fs::write(&path, V2).unwrap();
        }
        let planes = durable(&door, &path);
        let (ty, e) = wire(
            &planes,
            facts("entorhinal"),
            json!({"method":"agent_data.describe","params":{}}),
        )
        .await;
        assert_eq!(ty, FrameType::Error, "{leaf}: {e}");
        assert_eq!(e["code"], "unavailable", "{leaf}");
        let message = e["message"].as_str().unwrap();
        // Windows refuses opening the directory as a regular file; Unix
        // opens it but refuses reading its contents as a file.
        let kind = if cfg!(windows) {
            "PermissionDenied"
        } else {
            "IsADirectory"
        };
        if leaf == FORMAT_FLOOR_FILE {
            assert_eq!(
                message,
                unavailable(format!("checkpoint format floor unreadable: {kind}")).message
            );
            assert_eq!(std::fs::read(&path).unwrap(), V2);
        } else {
            assert!(message.contains(kind), "{leaf}: {e}");
        }
        assert_eq!(answer_for(&planes, AGENT), closed_answer(), "{leaf}");
        assert!(entries(&directory).is_empty());
    }
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_oversize_checkpoint_is_refused_even_when_its_json_is_valid() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    // Pad valid JSON so that the size check, not the decoder, must refuse it.
    let mut bytes = V2.to_vec();
    bytes.resize(16 * 1024 * 1024 + 1, b' ');
    std::fs::write(&path, &bytes).unwrap();
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &path);
    let (ty, e) = wire(
        &planes,
        facts("entorhinal"),
        json!({"method":"agent_data.describe","params":{}}),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{e}");
    assert_eq!(e["code"], "unavailable");
    assert_eq!(
        e["message"],
        unavailable("checkpoint file exceeds size limit").message
    );
    assert_eq!(answer_for(&planes, AGENT), closed_answer());
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn writes_stay_version_2_and_never_raise_the_floor_past_2() {
    // The staging report lists version 3 as readable.
    let formats = crate::durable_formats::readable_formats();
    assert!(formats.contains(&DurableFormat::new("agent-data-cuts", 3)));
    assert!(!formats.contains(&DurableFormat::new("agent-data-cuts", 2)));

    // A fresh checkpoint: the first save writes version 2 and floor 2.
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &path);
    call(&planes, "agent_data.prepare", params()).await;
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["format_version"], 2);
    assert!(saved.get("activated").is_none());
    assert_eq!(saved["cuts"][CUT]["step"], "prepared");
    assert!(saved["cuts"][CUT].get("stage").is_none());
    assert_eq!(
        read_floors(&scratch.0.join(FORMAT_FLOOR_FILE)).unwrap(),
        BTreeMap::from([("agent-data-cuts".to_owned(), 2)])
    );

    // A version 1 file is written back as version 2, under floor 2.
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(&path, V1).unwrap();
    let planes = durable(&door, &path);
    call(&planes, "agent_data.abort", other_cut()).await;
    let bytes = std::fs::read(&path).unwrap();
    assert!(bytes.starts_with(br#"{"format_version":2,"cuts":{"#));
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"format_version":2,"cuts":{(OTHER_CUT):{
            "step":"aborted","refs":null,"payloads":{},
            "replies":{"agent_data.abort":{"request":other_cut(),"reply":{}}},
        }}})
    );
    assert_eq!(
        read_floors(&scratch.0.join(FORMAT_FLOOR_FILE)).unwrap(),
        BTreeMap::from([("agent-data-cuts".to_owned(), 2)])
    );

    // Beside floor 3, a version 2 file is read and written as version 2, and
    // raising the floor to 2 leaves the floor file as it was.
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(&path, V2).unwrap();
    std::fs::write(scratch.0.join(FORMAT_FLOOR_FILE), floor_naming(3)).unwrap();
    let planes = durable(&door, &path);
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"none"})
    );
    call(&planes, "agent_data.abort", other_cut()).await;
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["format_version"], 2);
    assert!(saved.get("activated").is_none());
    assert_eq!(saved["last"], json!({"agent-x":["desktop_app"]}));
    assert_eq!(saved["cuts"][OTHER_CUT]["step"], "aborted");
    assert_eq!(
        std::fs::read(scratch.0.join(FORMAT_FLOOR_FILE)).unwrap(),
        floor_naming(3)
    );
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_fresh_home_is_the_empty_state() {
    let door = Arc::new(FakeDoor::default());
    // Startup creates the checkpoint directory and writes nothing in it.
    let home = Scratch::new();
    let mut planes = planes(&door);
    planes.agent_data = Arc::new(Participant::with_data_home(Some(&home.0)));
    let directory = home.0.join("cortexkit/cerebellum/agent-data");
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"none"})
    );
    call(&planes, "agent_data.describe", json!({})).await;
    assert!(entries(&directory).is_empty());

    // A checkpoint directory that was never created holds nothing to lose.
    let scratch = Scratch::new();
    let absent = scratch.0.join("absent");
    let planes = durable(&door, &absent.join("cuts.json"));
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"none"})
    );
    assert!(!absent.exists());
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn startup_reads_nothing_until_the_checkpoint_directory_syncs() {
    let door = Arc::new(FakeDoor::default());
    // A failed sync and a real error opening the existing directory are
    // both a directory this process cannot vouch for yet.
    for kind in [
        std::io::ErrorKind::Other,
        std::io::ErrorKind::PermissionDenied,
    ] {
        let home = Scratch::new();
        let directory = home.0.join("cortexkit/cerebellum/agent-data");
        cerebellum_core::private_fs::create_dir_all(&directory).unwrap();
        let path = directory.join("cuts.json");
        let original = br#"{"format_version":2,"cuts":{"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa":{"step":"aborted","refs":null,"payloads":{},"replies":{}}}}"#;
        std::fs::write(&path, original).unwrap();
        faults::fail(&directory, kind);
        let mut planes = planes(&door);
        planes.agent_data = Arc::new(Participant::with_data_home(Some(&home.0)));
        // Startup could not read the checkpoint, so no query is cleared.
        planes
            .agent_data
            .publish_view_at_start(&planes.private_content);
        assert_eq!(answer_for(&planes, AGENT), closed_answer(), "{kind:?}");
        // The fault persists: every op, every time, is refused before the
        // checkpoint is read, and nothing is written.
        for _ in 0..2 {
            for method in [
                "agent_data.describe",
                "agent_data.status",
                "agent_data.diverged",
                "agent_data.abort",
            ] {
                let params = if method == "agent_data.describe" {
                    json!({})
                } else {
                    other_cut()
                };
                let (ty, e) = wire(
                    &planes,
                    facts("entorhinal"),
                    json!({"method":method,"params":params}),
                )
                .await;
                assert_eq!(ty, FrameType::Error, "{kind:?}: {method}");
                assert_eq!(e["code"], "unavailable", "{kind:?}: {method}");
                assert_eq!(
                    e["message"],
                    unavailable(format!("checkpoint directory not synced: {kind:?}")).message,
                    "{kind:?}: {method}"
                );
            }
        }
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(
            entries(&directory),
            BTreeSet::from(["cuts.json".to_owned()])
        );
        assert_eq!(answer_for(&planes, AGENT), closed_answer(), "{kind:?}");
        // Once the directory syncs, the next request reads the checkpoint,
        // and queries are answered from it again.
        faults::clear(&directory);
        assert_eq!(
            call(&planes, "agent_data.status", params()).await,
            json!({"step":"aborted"})
        );
        assert_eq!(answer_for(&planes, AGENT)["private_content"], false);
        // Later failures of the same kind no longer block reads: the
        // directory was synced in this process.
        faults::fail(&directory, kind);
        assert_eq!(
            call(&planes, "agent_data.status", params()).await,
            json!({"step":"aborted"})
        );
        faults::clear(&directory);
    }
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_directory_sync_after_the_rename_is_unavailable() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    std::fs::write(&path, V2).unwrap();
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &path);
    assert_eq!(
        call(&planes, "agent_data.status", params()).await,
        json!({"step":"none"})
    );
    faults::fail(&scratch.0, std::io::ErrorKind::Other);
    let (ty, e) = wire(
        &planes,
        facts("entorhinal"),
        json!({"method":"agent_data.abort","params":other_cut()}),
    )
    .await;
    faults::clear(&scratch.0);
    assert_eq!(ty, FrameType::Error);
    assert_eq!(e["code"], "unavailable");
    assert!(e["message"]
        .as_str()
        .unwrap()
        .contains("injected directory fault"));
    // The fault came after the rename: the new version 2 image is in place.
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["format_version"], 2);
    assert_eq!(saved["cuts"][OTHER_CUT]["step"], "aborted");
    assert_eq!(
        entries(&scratch.0),
        BTreeSet::from(
            ["cuts.json", ".format-floor.json.lock", FORMAT_FLOOR_FILE].map(str::to_owned)
        )
    );
}
