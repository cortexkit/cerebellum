//! Replays saved checkpoints through the participant and model-facing privacy routes.

use super::*;
use crate::private_content_marks_tests::{bind_tool_scope, head_stamp, query_scopes};
use cerebellum_core::format_floor::{module_directory, FORMAT_FLOOR_FILE};
use std::{fs, io::ErrorKind};

const SESSION: &str = "probe";
const FLOOR_3: &str = r#"{"version":1,"floors":{"agent-data-cuts":3}}"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expectations {
    #[serde(default)]
    floor: Option<String>,
    #[serde(default)]
    checkpoint_absent: bool,
    requests: Vec<ExpectedRequest>,
    queries: Vec<ExpectedQuery>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum ExpectedRequest {
    Success {
        method: String,
        params: Value,
        result: Value,
    },
    Refusal {
        method: String,
        params: Value,
        error: String,
        #[serde(default)]
        message: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedQuery {
    fonso: String,
    session: String,
    answer: Value,
}

pub(super) fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/agent_data/tests/fixtures")
}

pub(super) fn paired_cases(directory: &Path) -> Result<BTreeSet<String>, String> {
    let entries =
        fs::read_dir(directory).map_err(|error| format!("{}: {error}", directory.display()))?;
    let mut checkpoints = BTreeSet::new();
    let mut expectations = BTreeSet::new();
    for entry in entries {
        let name = entry.map_err(|error| error.to_string())?.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(stem) = name.strip_suffix(".expect.json") {
            expectations.insert(stem.to_owned());
        } else if let Some(stem) = name.strip_suffix(".json") {
            checkpoints.insert(stem.to_owned());
        }
    }
    if let Some(stem) = checkpoints.difference(&expectations).next() {
        return Err(format!("missing {stem}.expect.json"));
    }
    if let Some(stem) = expectations.difference(&checkpoints).next() {
        return Err(format!("missing {stem}.json"));
    }
    if checkpoints.is_empty() {
        return Err(format!("no fixture pairs in {}", directory.display()));
    }
    Ok(checkpoints)
}

fn file_bytes(path: &Path) -> Option<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => panic!("{}: {error}", path.display()),
    }
}

async fn check_queries(planes: &Planes, queries: &[ExpectedQuery], stem: &str, phase: &str) {
    let stamp = head_stamp(SESSION, AGENT);
    for query in queries {
        assert_eq!(query.fonso, AGENT, "{stem}: fixture Fonso");
        assert_eq!(query.session, SESSION, "{stem}: fixture session");
        assert_eq!(
            query_scopes(planes, &stamp, None).await,
            query.answer,
            "{stem}: privacy {phase}"
        );
    }
}

async fn replay(directory: &Path, stem: &str) {
    let image = file_bytes(&directory.join(format!("{stem}.json")))
        .unwrap_or_else(|| panic!("missing {stem}.json"));
    let expect_path = directory.join(format!("{stem}.expect.json"));
    let expect: Expectations = serde_json::from_slice(
        &file_bytes(&expect_path).unwrap_or_else(|| panic!("missing {}", expect_path.display())),
    )
    .unwrap_or_else(|error| panic!("{}: {error}", expect_path.display()));
    assert!(!expect.requests.is_empty(), "{stem}: no requests");
    assert!(!expect.queries.is_empty(), "{stem}: no privacy queries");

    let home = Scratch::new();
    let data = module_directory(&home.0).join("agent-data");
    cerebellum_core::private_fs::create_dir_all(&data).unwrap();
    let cuts = data.join("cuts.json");
    let floor = data.join(FORMAT_FLOOR_FILE);
    let image = (!expect.checkpoint_absent).then_some(image);
    if let Some(bytes) = &image {
        fs::write(&cuts, bytes).unwrap();
    }
    let floor_bytes = expect.floor.as_deref().unwrap_or(FLOOR_3).as_bytes();
    fs::write(&floor, floor_bytes).unwrap();

    let mut planes = Planes::new(Arc::new(HealthState::new()));
    let participant = Participant::with_data_home(Some(&home.0));
    // Nothing is arriving in this harness. Leaving waiting unwired would
    // close every query regardless of what the checkpoint contains.
    *participant.waiting.lock().unwrap() = waiting::Source::Isolated;
    participant.publish_view_at_start(&planes.private_content);
    planes.agent_data = Arc::new(participant);
    let stamp = head_stamp(SESSION, AGENT);
    planes.routes.insert(2, 1, bind_tool_scope(&stamp));

    check_queries(&planes, &expect.queries, stem, "at startup").await;
    for (index, request) in expect.requests.into_iter().enumerate() {
        let (method, params, frame_type, member, expected, message) = match request {
            ExpectedRequest::Success {
                method,
                params,
                result,
            } => (method, params, FrameType::Response, "result", result, None),
            ExpectedRequest::Refusal {
                method,
                params,
                error,
                message,
            } => (
                method,
                params,
                FrameType::Error,
                "code",
                Value::from(error),
                message,
            ),
        };
        let (actual_type, body) = wire(
            &planes,
            facts("entorhinal"),
            json!({"method":method,"params":params}),
        )
        .await;
        assert_eq!(actual_type, frame_type, "{stem}[{index}] {method}: {body}");
        assert_eq!(
            body.get(member),
            Some(&expected),
            "{stem}[{index}] {method}: {body}"
        );
        if let Some(message) = message.as_deref() {
            assert_eq!(
                body["message"].as_str(),
                Some(message),
                "{stem}[{index}] {method}: {body}"
            );
        }
    }
    check_queries(&planes, &expect.queries, stem, "after requests").await;
    assert_eq!(file_bytes(&cuts), image, "{stem}: checkpoint changed");
    assert_eq!(
        fs::read(&floor).unwrap(),
        floor_bytes,
        "{stem}: floor changed"
    );
}

#[tokio::test]
async fn reader_fixtures() {
    let directory = fixtures().join("reader");
    for stem in paired_cases(&directory).unwrap() {
        replay(&directory, &stem).await;
    }
}

#[test]
fn missing_fixture_pair_is_an_error() {
    let home = Scratch::new();
    let image = home.0.join("orphan.json");
    fs::write(&image, b"{}").unwrap();
    assert_eq!(
        paired_cases(&home.0),
        Err("missing orphan.expect.json".into())
    );
    fs::rename(image, home.0.join("orphan.expect.json")).unwrap();
    assert_eq!(paired_cases(&home.0), Err("missing orphan.json".into()));
}

pub(super) fn required_v3_cases() -> BTreeSet<String> {
    let manifest: Vec<String> =
        serde_json::from_str(include_str!("fixtures/required-v3.json")).unwrap();
    let required = manifest.iter().cloned().collect::<BTreeSet<_>>();
    assert!(!required.is_empty(), "empty v3 fixture manifest");
    assert_eq!(required.len(), manifest.len(), "duplicate v3 fixture stems");
    required
}

#[tokio::test]
#[ignore = "manual: requires writer-generated goldens copied into the reader checkout"]
async fn replay_v3_fixtures() {
    let directory = fixtures().join("v3");
    let actual = paired_cases(&directory).unwrap();
    assert_eq!(
        actual,
        required_v3_cases(),
        "v3 fixture pairs must match the manifest"
    );
    for stem in actual {
        replay(&directory, &stem).await;
    }
}
