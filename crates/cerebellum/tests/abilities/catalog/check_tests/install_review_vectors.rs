use std::{collections::BTreeMap, fmt::Write as _, fs, path::Path, sync::Arc};

use serde_json::{json, Value};
use subc_protocol::FrameType;

use super::{
    append_ustar, bind, call_frame, digest, entorhinal, planes, request, Catalog, Published,
    CHANNEL,
};
use cerebellum_ability_service::ability_catalog::{CHECK, SERVICE};

const WRITE_VECTORS: &str = "CEREBELLUM_WRITE_ABILITY_INSTALL_REVIEW_VECTORS";
const NAME: &str = "@cortexkit/ability-install-check";
const ADDED_SITE: &str = "https://example.org";

fn json_file(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(value).unwrap();
    bytes.push(b'\n');
    bytes
}

fn package(widened: bool) -> Published {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../abilities/install-check");
    let mut manifest = fs::read(folder.join("ck.json")).unwrap();
    let mut ck: Value = serde_json::from_slice(&manifest).unwrap();
    assert_eq!(ck["name"], NAME);
    assert_eq!(ck["version"], "1.1.0");
    assert_eq!(ck["body"]["ability"]["namespace"], "install_check");
    let mut members = Vec::new();
    for member in ck["files"].as_array_mut().unwrap() {
        let path = member["path"].as_str().unwrap().to_owned();
        let mut bytes = fs::read(folder.join(&path)).unwrap();
        if widened && path == "ability.json" {
            let mut ability: Value = serde_json::from_slice(&bytes).unwrap();
            ability["version"] = json!("1.1.1");
            ability["reach"]["sites"]
                .as_array_mut()
                .unwrap()
                .push(json!(ADDED_SITE));
            bytes = json_file(&ability);
            member["bytes"] = json!(bytes.len());
            member["sha256"] = json!(digest(&bytes));
        }
        members.push((path, bytes));
    }
    if widened {
        ck["version"] = json!("1.1.1");
        manifest = json_file(&ck);
    }
    // Keep the actual manifest and members byte-for-byte; only the widened
    // package needs an updated inventory.
    let mut archive = Vec::new();
    append_ustar(&mut archive, "ck.json", &manifest);
    for (path, bytes) in members {
        append_ustar(&mut archive, &path, &bytes);
    }
    archive.extend_from_slice(&[0; 1024]);
    let pin = json!({
        "name": ck["name"], "version": ck["version"], "kind": "ability", "root": true,
        "manifest_sha256": digest(&manifest), "archive_sha256": digest(&archive),
    });
    Published {
        pin,
        manifest,
        archive,
    }
}

async fn capture(widened: bool) -> (Vec<u8>, Vec<u8>, String) {
    let package = package(widened);
    let frame = request(
        CHANNEL,
        json!({"method": CHECK, "params": {"plan_id": "plan:fixture", "packages": [package.pin]}}),
    );
    let planes = planes(Arc::new(Catalog::new(vec![package])));
    let (kind, body) = bind(&planes, Some(entorhinal()), SERVICE).await;
    assert_eq!(kind, FrameType::Response, "{body}");

    let mut request_bytes = frame.body.to_vec();
    let reply = call_frame(&planes, frame).await;
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply.header.ty, FrameType::Response, "{body}");
    let result = &body["result"];
    assert_eq!(result["ok"], true, "{body}");
    assert_eq!(result["card_facts"]["abilities"], 1, "{body}");
    let section = result["card_section"].as_str().unwrap();
    assert!(section.contains("https://example.com"), "{section}");
    assert_eq!(section.contains(ADDED_SITE), widened, "{section}");

    // Keep the frame body bytes as sent; only add an editor-friendly newline.
    request_bytes.push(b'\n');
    let mut reply_bytes = reply.body.to_vec();
    reply_bytes.push(b'\n');
    let review_digest = result["card_facts"]["digest"].as_str().unwrap().to_owned();
    (request_bytes, reply_bytes, review_digest)
}

fn write_or_compare(dir: &Path, name: &str, bytes: &[u8], write: bool) {
    let path = dir.join(name);
    if write {
        fs::write(path, bytes).unwrap();
    } else {
        let recorded = fs::read_to_string(path).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            recorded,
            std::str::from_utf8(bytes).unwrap(),
            "{name} drifted; regenerate with {WRITE_VECTORS}=1 and review the wire diff"
        );
    }
}

#[tokio::test]
async fn install_review_vectors_match_the_handler() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("test-vectors/ability-install-review-v1");
    let write = std::env::var(WRITE_VECTORS).is_ok_and(|value| value == "1");
    let (request, reply, review_digest) = capture(false).await;
    let (widened_request, widened_reply, widened_digest) = capture(true).await;
    assert_ne!(
        review_digest, widened_digest,
        "expected a different install review"
    );

    let files = BTreeMap::from([
        ("README.md", fs::read(dir.join("README.md")).unwrap()),
        ("check.request.json", request),
        ("check.reply.json", reply),
        ("check-widened.request.json", widened_request),
        ("check-widened.reply.json", widened_reply),
    ]);
    let mut sums = String::new();
    for (name, bytes) in &files {
        if *name != "README.md" {
            write_or_compare(&dir, name, bytes, write);
        }
        writeln!(sums, "{}  {name}", digest(bytes)).unwrap();
    }
    write_or_compare(&dir, "SHA256SUMS", sums.as_bytes(), write);

    let mut present: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "SHA256SUMS")
        .collect();
    present.sort();
    assert_eq!(present, files.into_keys().collect::<Vec<_>>());
}
