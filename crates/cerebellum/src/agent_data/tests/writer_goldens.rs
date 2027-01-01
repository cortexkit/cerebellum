//! Produce the rollback reader's v3 fixtures through the writer's wire routes.

use super::{fixture_replay, *};
use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};
use std::fs;

const LEGACY_CUT: &str = "ffffffffffffffffffffffffffffffff";
const SOURCE_CUT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
type Goldens = BTreeMap<String, Golden>;

struct Golden {
    checkpoint: Vec<u8>,
    reader_expect: Vec<u8>,
}

fn on(cut: &str) -> Value {
    json!({"cutId":cut,"refs":params()["refs"]})
}

fn success(op: Op, cut: &str, result: Value) -> Value {
    json!({"method":op.method(),"params":on(cut),"result":result})
}

fn reader_refusal(op: Op, cut: &str, error: &str) -> Value {
    json!({"method":op.method(),"params":on(cut),"error":error})
}

fn empty_items() -> Value {
    json!({"items":[]})
}

fn marked_import_reply() -> Value {
    json!({"items":[{
        "sessionRef":"283f99f2e03607d7dfd9b0100dd64601",
        "digest":"ea35f8de222d7eba8a2a443009694dfbb4abc3bd54b0ba60a67e26ef16af8f38",
        "endOffset":54,
    }]})
}

fn checkpoint_path(planes: &Planes) -> &Path {
    planes
        .agent_data
        .checkpoint_path_for_test()
        .as_deref()
        .unwrap()
}

fn checkpoint_bytes(planes: &Planes) -> Vec<u8> {
    fs::read(checkpoint_path(planes)).unwrap()
}

fn add_case(
    cases: &mut Goldens,
    stem: impl Into<String>,
    planes: &Planes,
    requests: &[Value],
    marked: bool,
) {
    assert_eq!(
        read_floors(&checkpoint_path(planes).with_file_name(FORMAT_FLOOR_FILE)).unwrap()
            ["agent-data-cuts"],
        3
    );
    let checkpoint = checkpoint_bytes(planes);
    let document: Value = serde_json::from_slice(&checkpoint).unwrap();
    assert_eq!(document["format_version"], 3);
    let sources = if marked {
        json!(["desktop_app"])
    } else {
        json!([])
    };
    let answer = json!({"private_content":marked,"sources":sources});
    assert_eq!(answer_for(planes, AGENT), answer);
    let mut reader_expect = serde_json::to_vec_pretty(&json!({
        "requests":requests,
        "queries":[{"fonso":AGENT,"session":"probe","answer":answer}],
    }))
    .unwrap();
    reader_expect.push(b'\n');
    assert!(cases
        .insert(
            stem.into(),
            Golden {
                checkpoint,
                reader_expect
            }
        )
        .is_none());
}

async fn publish_cut(door: &Arc<FakeDoor>, marked: bool) {
    let source = planes(door);
    if marked {
        assert!(
            source
                .private_content
                .import_agent(AGENT, &BTreeSet::from([Source::DesktopApp]))
                .await
        );
    }
    let prepared = call(&source, Op::Prepare.method(), params()).await;
    assert_eq!(
        prepared["items"].as_array().unwrap().len(),
        usize::from(marked)
    );
    seal(door, CUT, &prepared);
}

async fn replay_pair(
    home: &Scratch,
    cases: &mut Goldens,
    stem: &str,
    requests: &[Value],
    replays: &[(Op, &str, Value)],
    marked: bool,
) {
    // The writer is reopened with no published streams, so replays can only
    // succeed from saved replies. They must not touch the new door at all.
    let door = Arc::new(FakeDoor::default());
    let reopened = durable_planes(home, &door);
    for (op, cut, expected) in replays {
        assert_eq!(call(&reopened, op.method(), on(cut)).await, *expected);
    }
    assert!(door.calls.lock().unwrap().is_empty());
    assert_eq!(checkpoint_bytes(&reopened), cases[stem].checkpoint);
    add_case(cases, format!("replay-{stem}"), &reopened, requests, marked);
}

async fn proof_case(
    cases: &mut Goldens,
    stem: &str,
    incoming_marked: bool,
    finish: Option<(Op, &str)>,
) {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    publish_cut(&door, incoming_marked).await;
    let receiver = durable_planes(&home, &door);
    let imported = if incoming_marked {
        marked_import_reply()
    } else {
        empty_items()
    };
    assert_eq!(
        call(&receiver, Op::Import.method(), params()).await,
        imported
    );
    assert_eq!(answer_for(&receiver, AGENT)["private_content"], false);

    let mut replays = vec![(Op::Import, CUT, imported.clone())];
    let (step, reader_finish) = if let Some((op, step)) = finish {
        assert_eq!(call(&receiver, op.method(), params()).await, json!({}));
        replays.push((op, CUT, json!({})));
        (step, success(op, CUT, json!({})))
    } else {
        let staged: Value = serde_json::from_slice(&checkpoint_bytes(&receiver)).unwrap();
        assert!(staged["cuts"][CUT]["stage"]["proof"].is_string());
        ("imported", reader_refusal(Op::Activate, CUT, "unavailable"))
    };
    let reader_requests = [
        success(Op::Status, CUT, json!({"step":step})),
        success(Op::Import, CUT, imported),
        reader_finish,
        success(Op::Diverged, CUT, json!({"refs":[{"state":"at_cut"}]})),
    ];
    let marked = incoming_marked && finish.is_some_and(|(op, _)| op == Op::Activate);
    add_case(cases, stem, &receiver, &reader_requests, marked);
    drop(receiver);
    replay_pair(&home, cases, stem, &reader_requests, &replays, marked).await;
}

async fn converted_legacy_case(cases: &mut Goldens) {
    const STEM: &str = "converted-legacy-pending-import";
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let receiver = durable_planes(&home, &door);
    // Seed only the pre-migration image. A different cut's import, not a
    // test-only edit, must convert the legacy row and persist the result.
    fs::write(
        checkpoint_path(&receiver),
        include_bytes!("fixtures/reader/old-v2-pending-import.json"),
    )
    .unwrap();
    publish_cut(&door, false).await;
    assert_eq!(
        call(&receiver, Op::Import.method(), params()).await,
        empty_items()
    );
    let saved: Value = serde_json::from_slice(&checkpoint_bytes(&receiver)).unwrap();
    assert_eq!(
        saved["cuts"][LEGACY_CUT]["stage"],
        json!({"legacy_applied":true})
    );
    assert!(saved["cuts"][CUT]["stage"]["proof"].is_string());
    let reader_requests = [
        success(Op::Status, LEGACY_CUT, json!({"step":"imported"})),
        success(Op::Import, LEGACY_CUT, empty_items()),
        reader_refusal(Op::Activate, LEGACY_CUT, "unavailable"),
        success(
            Op::Diverged,
            LEGACY_CUT,
            json!({"refs":[{"state":"at_cut"}]}),
        ),
        success(Op::Import, CUT, empty_items()),
    ];
    add_case(cases, STEM, &receiver, &reader_requests, false);
    drop(receiver);
    replay_pair(
        &home,
        cases,
        STEM,
        &reader_requests,
        &[
            (Op::Import, LEGACY_CUT, empty_items()),
            (Op::Import, CUT, empty_items()),
        ],
        false,
    )
    .await;
}

async fn diverged_case(cases: &mut Goldens) {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let receiver = durable_planes(&home, &door);
    let prepared = json!({"items":[],"external":[]});
    assert_eq!(
        call(&receiver, Op::Prepare.method(), on(SOURCE_CUT)).await,
        prepared
    );
    publish_cut(&door, true).await;
    assert_eq!(
        call(&receiver, Op::Import.method(), params()).await,
        marked_import_reply()
    );
    assert_eq!(
        call(&receiver, Op::Activate.method(), params()).await,
        json!({})
    );
    assert_eq!(
        call(&receiver, Op::Export.method(), on(SOURCE_CUT)).await,
        empty_items()
    );
    let saved: Value = serde_json::from_slice(&checkpoint_bytes(&receiver)).unwrap();
    assert_eq!(saved["last"], json!({(AGENT):[]}));
    assert_eq!(saved["activated"], json!({(AGENT):["desktop_app"]}));
    let reader_requests = [
        success(Op::Status, SOURCE_CUT, json!({"step":"exported"})),
        success(Op::Prepare, SOURCE_CUT, prepared),
        success(Op::Export, SOURCE_CUT, empty_items()),
        success(
            Op::Diverged,
            SOURCE_CUT,
            json!({"refs":[{"state":"advanced"}]}),
        ),
    ];
    add_case(cases, "diverged", &receiver, &reader_requests, true);

    // The reader compares the local set with the export baseline. Isolate that
    // comparison on a new home with only the activated set removed, leaving
    // the real export's baseline and saved requests unchanged.
    let mut without_view = saved;
    without_view["activated"] = json!({});
    let control_home = Scratch::new();
    let control_dir =
        cerebellum_core::format_floor::module_directory(&control_home.0).join("agent-data");
    cerebellum_core::private_fs::create_dir_all(&control_dir).unwrap();
    fs::write(
        control_dir.join("cuts.json"),
        serde_json::to_vec(&without_view).unwrap(),
    )
    .unwrap();
    fs::copy(
        checkpoint_path(&receiver).with_file_name(FORMAT_FLOOR_FILE),
        control_dir.join(FORMAT_FLOOR_FILE),
    )
    .unwrap();
    let control = durable_planes(&control_home, &Arc::new(FakeDoor::default()));
    let baseline: BTreeSet<Source> =
        serde_json::from_value(without_view["last"][AGENT].clone()).unwrap();
    assert!(!receiver
        .private_content
        .export_agent(AGENT)
        .is_subset(&baseline));
    assert_eq!(control.private_content.export_agent(AGENT), baseline);
    assert_eq!(answer_for(&control, AGENT)["private_content"], false);
}

async fn generate() -> Goldens {
    let mut cases = BTreeMap::new();
    proof_case(&mut cases, "proof-staged-pending-import", true, None).await;
    converted_legacy_case(&mut cases).await;
    proof_case(
        &mut cases,
        "nonempty-activation",
        true,
        Some((Op::Activate, "activated")),
    )
    .await;
    proof_case(
        &mut cases,
        "empty-activation",
        false,
        Some((Op::Activate, "activated")),
    )
    .await;
    proof_case(&mut cases, "abort", true, Some((Op::Abort, "aborted"))).await;
    diverged_case(&mut cases).await;
    let stems = cases.keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!(stems, fixture_replay::required_v3_cases());
    cases
}

impl Golden {
    fn files(self, directory: &Path, stem: &str) -> [(PathBuf, Vec<u8>); 2] {
        [
            (directory.join(format!("{stem}.json")), self.checkpoint),
            (
                directory.join(format!("{stem}.expect.json")),
                self.reader_expect,
            ),
        ]
    }
}

#[tokio::test]
async fn reproduces_v3_goldens() {
    let directory = fixture_replay::fixtures().join("v3");
    assert_eq!(
        fixture_replay::paired_cases(&directory).unwrap(),
        fixture_replay::required_v3_cases()
    );
    for (stem, case) in generate().await {
        for (path, expected) in case.files(&directory, &stem) {
            assert!(
                fs::read(&path).unwrap() == expected,
                "regenerate {}",
                path.display()
            );
        }
    }
}

#[tokio::test]
#[ignore = "generator: rewrites the writer-generated v3 fixture pairs"]
async fn write_v3_goldens() {
    let directory = fixture_replay::fixtures().join("v3");
    fs::create_dir_all(&directory).unwrap();
    for (stem, case) in generate().await {
        for (path, bytes) in case.files(&directory, &stem) {
            fs::write(path, bytes).unwrap();
        }
    }
}
