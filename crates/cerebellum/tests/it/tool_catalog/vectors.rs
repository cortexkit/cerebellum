use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

const WRITE_VECTORS: &str = "CEREBELLUM_WRITE_TOOL_CATALOG_VECTORS";
const V1: &str = "tool-catalog-v1";
const V2: &str = "tool-catalog-v2";
const V1_FILES: &[&str] = &[
    "README.md",
    "browser-and-computer-direct.json",
    "browser-direct.json",
    "digest-only.json",
    "empty-direct.json",
    "preset-refused.json",
];
const V2_FILES: &[&str] = &[
    "README.md",
    "browser-and-computer-direct.json",
    "browser-direct.json",
    "digest-only.json",
    "empty-direct.json",
    "preset-refused.json",
];

fn directory(contract: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors")
        .join(contract)
}

fn checksums(dir: &Path, expected_files: &[&str]) -> String {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "SHA256SUMS")
        .collect();
    names.sort();
    assert_eq!(names, expected_files);
    let mut sums = String::new();
    for name in names {
        let bytes = fs::read(dir.join(&name)).unwrap();
        writeln!(sums, "{}  {name}", cerebellum::manifest::sha256_hex(&bytes)).unwrap();
    }
    sums
}

#[tokio::test]
async fn tool_catalog_vectors_match_production_and_checksums() {
    let dir = directory(V2);
    let write = std::env::var(WRITE_VECTORS).is_ok_and(|value| value == "1");
    #[cfg(target_os = "macos")]
    capture(&dir, write).await;
    #[cfg(not(target_os = "macos"))]
    assert!(!write, "generate the catalog vectors on macOS");
    assert_eq!(
        fs::read_to_string(dir.join("SHA256SUMS")).unwrap(),
        checksums(&dir, V2_FILES)
    );
}

/// The catalog is recorded and compared on macOS only. A changed guide is noticed on
/// every system here, so that nobody learns it from a Mac at the end.
#[test]
fn the_recorded_catalog_has_the_guides_as_they_are_now() {
    use cortexkit_role_tool_provider::catalog::CatalogAnswer;
    use serde_json::Value;

    let recorded = fs::read(directory(V2).join("browser-and-computer-direct.json")).unwrap();
    let recorded: Value = serde_json::from_slice(&recorded).unwrap();
    let body = recorded["reply"]["body_utf8"].as_str().unwrap();
    let answer: CatalogAnswer = serde_json::from_str(body).unwrap();
    let guides = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources/capability_guides");
    for (tag, folder) in [
        ("browser.use/v1", "browser"),
        ("computer.use/v1", "computer"),
    ] {
        let guide = &answer.capability_guides[tag];
        let sections = guide.sections.iter().map(|section| section.text.as_str());
        let recorded: Vec<_> = std::iter::once(guide.guide.as_str())
            .chain(sections)
            .collect();
        let now = ["main.md", "codemode.md", "classify.md"]
            .map(|file| fs::read_to_string(guides.join(folder).join(file)).unwrap());
        assert!(
            recorded == now,
            "a guide of {tag} has changed; record the catalog again on macOS with {WRITE_VECTORS}=1"
        );
    }
}

#[test]
fn legacy_tool_catalog_vectors_keep_their_checksums_and_decode() {
    use cortexkit_role_tool_provider::call::VersionedSchemaPin;
    use cortexkit_role_tool_provider::catalog::CatalogAnswer;
    use serde_json::Value;

    let dir = directory(V1);
    assert_eq!(
        fs::read_to_string(dir.join("SHA256SUMS")).unwrap(),
        checksums(&dir, V1_FILES)
    );
    for (name, direct) in [
        ("empty-direct", &[][..]),
        ("browser-direct", &["browser_use"][..]),
        (
            "browser-and-computer-direct",
            &["browser_use", "computer_use"][..],
        ),
        ("digest-only", &[][..]),
        ("preset-refused", &[][..]),
    ] {
        let vector: Value =
            serde_json::from_slice(&fs::read(dir.join(format!("{name}.json"))).unwrap()).unwrap();
        assert_eq!(vector["contract"], V1);
        assert_eq!(vector["case"], name);
        let reply = vector["reply"]["body_utf8"].as_str().unwrap();
        if name == "preset-refused" {
            let error: subc_protocol::ErrorBody = serde_json::from_str(reply).unwrap();
            assert_eq!(vector["reply"]["type"], "Error");
            assert_eq!(error.code, "invalid_request");
            assert_eq!(error.detail.unwrap()["field"], "preset");
        } else {
            assert_eq!(vector["reply"]["type"], "Response");
            let answer: CatalogAnswer = serde_json::from_str(reply).unwrap();
            assert_eq!(answer.generation, answer.catalog_digest);
            let mut names: Vec<_> = answer.tools.iter().map(|tool| tool.name.as_str()).collect();
            names.sort_unstable();
            assert_eq!(names, direct);
            for tool in &answer.tools {
                assert!(matches!(tool.schema_pin(), VersionedSchemaPin::Tp1(_)));
                assert_eq!(tool.semantics, 1);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn frame_value(frame: &subc_protocol::Frame) -> serde_json::Value {
    use serde_json::json;

    let mut wire_hex = String::new();
    for byte in frame.header.encode().iter().chain(&frame.body) {
        write!(wire_hex, "{byte:02x}").unwrap();
    }
    json!({
        "type": format!("{:?}", frame.header.ty),
        "channel": frame.header.channel,
        "epoch": frame.header.epoch,
        "corr": frame.header.corr,
        "body_length": frame.body.len(),
        "body_utf8": std::str::from_utf8(&frame.body).unwrap(),
        "wire_hex": wire_hex,
    })
}

#[cfg(target_os = "macos")]
async fn capture(dir: &Path, write: bool) {
    use super::{body, exchange_frame, planes, request_frame};
    use serde_json::json;
    use std::sync::Arc;
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
    use subc_protocol::session::{ModuleControlRequest, ModuleControlResponse};
    use subc_protocol::{BindIdentity, FrameType, Principal, RouteTarget};

    let mut planes = planes(true);
    // The full requested tool list must be admitted before `direct` narrows it.
    // Advertise a fixture action without binding a release review or using a desktop.
    planes.computer_admitted = Arc::new(["computer.wait".into()].into());
    let reserved = |module_id: &str| Principal::Reserved {
        module_id: module_id.into(),
    };
    let scope = ScopeStamp::new(reserved("prefrontal"), "catalog-head", 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some("catalog-agent".into()))
                .with_delegates(true),
        );
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: 9,
        epoch: 3,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new("test", "runner-catalog-session"),
        principal: Some(reserved("thalamus-harness")),
        consumer_capabilities: None,
        scope: Some(scope),
        admission_facts: None,
    };
    let frame = request_frame(0, serde_json::to_value(bind).unwrap());
    let ack = exchange_frame(&planes, frame).await;
    assert_eq!(ack.header.ty, FrameType::Response, "{}", body(&ack));
    assert!(matches!(
        serde_json::from_slice::<ModuleControlResponse>(&ack.body).unwrap(),
        ModuleControlResponse::RouteBindAck {}
    ));

    let params = |direct: &[&str]| json!({"tools":["browser_use", "computer_use", "ability_use"], "direct":direct});
    let browser_direct = params(&["browser_use"]);
    let mut replies = Vec::new();
    for (name, arguments, reply_type) in [
        (
            "empty-direct",
            json!({"params":params(&[])}),
            FrameType::Response,
        ),
        (
            "browser-direct",
            json!({"params":browser_direct}),
            FrameType::Response,
        ),
        (
            "digest-only",
            json!({"params":browser_direct,"digest_only":true}),
            FrameType::Response,
        ),
        (
            "preset-refused",
            json!({"preset":"example"}),
            FrameType::Error,
        ),
        (
            "browser-and-computer-direct",
            json!({"params":params(&["browser_use", "computer_use"])}),
            FrameType::Response,
        ),
    ] {
        let request = request_frame(9, json!({"name":"tool.catalog","arguments":arguments}));
        let reply = exchange_frame(&planes, request.clone()).await;
        assert_eq!(reply.header.ty, reply_type, "{name}: {}", body(&reply));
        replies.push((name, request, reply));
    }
    assert_eq!(body(&replies[0].2)["tools"], json!([]));
    let browser = body(&replies[1].2);
    let tools = browser["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "browser_use");
    assert_eq!(
        body(&replies[2].2),
        json!({
            "generation":browser["generation"], "catalog_digest":browser["catalog_digest"],
        })
    );
    let refusal = body(&replies[3].2);
    assert_eq!(refusal["code"], "invalid_request");
    assert_eq!(refusal["detail"]["field"], "preset");
    let both = body(&replies[4].2);
    let mut names: Vec<_> = both["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["browser_use", "computer_use"]);

    for (name, request, reply) in replies {
        let path = dir.join(format!("{name}.json"));
        let capture = json!({
            "contract": V2, "case": name, "principal": "reserved:thalamus-harness",
            "request": frame_value(&request), "reply": frame_value(&reply),
        });
        let bytes = format!("{}\n", serde_json::to_string_pretty(&capture).unwrap());
        if write {
            fs::write(&path, &bytes).unwrap();
        }
        assert!(
            fs::read(&path).unwrap() == bytes.as_bytes(),
            "{name} drifted; regenerate with {WRITE_VECTORS}=1 and review the wire diff"
        );
    }
    if write {
        fs::write(dir.join("SHA256SUMS"), checksums(dir, V2_FILES)).unwrap();
    }
}
