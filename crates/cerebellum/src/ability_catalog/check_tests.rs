use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subc_protocol::{
    session::ModuleControlRequest, BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::{sync::mpsc, time::Instant};

use crate::{call_context::CALL_DEADLINE, HealthState, Planes};

use super::{
    copy_store::CopyStore,
    reader::{CallError, CatalogReadReply, CatalogReadRoute},
    route::{CatalogOpener, OpenedRoute},
    tests::{MODULE, SAMPLE},
};

const CHANNEL: u16 = 7;
const EPOCH: u32 = 1;
/// The default guide text. `Fixture::publish` replaces it with a guide that
/// names the fixture's operations, so edits to the manifest stay installable.
const PLACEHOLDER_GUIDE: &[u8] = b"# Sample ability\n";

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(super) struct Fixture {
    pub(super) ability: Value,
    pub(super) module: Vec<u8>,
    pub(super) ck: Value,
    ability_path: String,
    module_path: String,
    extra: Vec<(String, Vec<u8>)>,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let ability: Value = serde_json::from_slice(SAMPLE).unwrap();
        let ck = json!({
            "schema": "ck-package/v1", "kind": "ability", "name": ability["name"],
            "version": ability["version"], "body": {"ability": {
                "manifest": "ability.json", "module": "module.wasm", "platforms": ability["platforms"],
                "actions": {"reads": 1, "acts": 0},
            }, "capability": {"guide": "GUIDE.md"}},
            "requires": {"capabilities": [], "packages": {}},
            "license": "MIT", "source": "https://example.invalid/ability-sample", "summary": "Sample ability",
        });
        Self {
            ability,
            module: MODULE.to_vec(),
            ck,
            ability_path: "ability.json".into(),
            module_path: "module.wasm".into(),
            extra: vec![("GUIDE.md".into(), PLACEHOLDER_GUIDE.to_vec())],
        }
    }

    pub(super) fn set_guide(&mut self, guide: &[u8]) {
        let member = self
            .extra
            .iter_mut()
            .find(|(path, _)| path == "GUIDE.md")
            .expect("fixture guide member");
        member.1 = guide.to_vec();
    }

    /// A guide that passes the staging check for the fixture as edited: it
    /// names the catalog namespace, if any, and every declared operation.
    fn passing_guide(&self) -> Vec<u8> {
        let mut guide = String::from_utf8(PLACEHOLDER_GUIDE.to_vec()).unwrap();
        if let Some(namespace) = self.ck["body"]["ability"]["namespace"].as_str() {
            guide.push_str(&format!("\nNamespace: {namespace}\n"));
        }
        if let Some(operations) = self.ability["operations"].as_array() {
            let names: Vec<_> = operations
                .iter()
                .filter_map(|operation| operation["name"].as_str())
                .collect();
            guide.push_str(&format!("\nOperations: {}\n", names.join(", ")));
        }
        guide.into_bytes()
    }

    fn with_member_paths(mut self, manifest: &str, module: &str) -> Self {
        self.ability_path = manifest.into();
        self.module_path = module.into();
        self.ck["body"]["ability"]["manifest"] = json!(manifest);
        self.ck["body"]["ability"]["module"] = json!(module);
        self
    }

    pub(super) fn publish(self) -> Published {
        self.publish_with(|_, _| {})
    }

    fn publish_with(
        mut self,
        edit: impl FnOnce(&mut Vec<u8>, &mut Vec<(String, Vec<u8>)>),
    ) -> Published {
        let guide = self.passing_guide();
        for (path, bytes) in &mut self.extra {
            // Tests that set their own guide bytes keep them exactly.
            if path == "GUIDE.md" && bytes.as_slice() == PLACEHOLDER_GUIDE {
                *bytes = guide.clone();
            }
        }
        let mut ability = serde_json::to_vec(&self.ability).unwrap();
        ability.push(b' ');
        let mut files = vec![
            (self.ability_path, ability),
            (self.module_path, self.module),
        ];
        files.append(&mut self.extra);
        files.sort_by(|a, b| a.0.cmp(&b.0));
        self.ck["files"] = Value::Array(
            files
                .iter()
                .map(|(path, bytes)| {
                    json!({
                        "path": path, "bytes": bytes.len(), "sha256": digest(bytes)
                    })
                })
                .collect(),
        );
        let mut manifest = serde_json::to_vec(&self.ck).unwrap();
        manifest.push(b' ');
        edit(&mut manifest, &mut files);
        let mut archive = Vec::new();
        append_ustar(&mut archive, "ck.json", &manifest);
        for (path, bytes) in files {
            append_ustar(&mut archive, &path, &bytes);
        }
        archive.extend_from_slice(&[0; 1024]);
        let pin = json!({
            "name": self.ck["name"], "version": self.ck["version"], "kind": "ability", "root": true,
            "manifest_sha256": digest(&manifest), "archive_sha256": digest(&archive),
            "publisher_fingerprint": digest(b"fixture publisher"), "unknown_pin_member": true,
        });
        Published {
            pin,
            manifest,
            archive,
        }
    }
}

// Pack the fixture's real member bytes so both pin digests identify actual artifacts.
pub(super) fn append_ustar(archive: &mut Vec<u8>, path: &str, bytes: &[u8]) {
    let mut header = [0; 512];
    let (prefix, name) = if path.len() <= 100 {
        ("", path)
    } else {
        let (split, _) = path
            .match_indices('/')
            .find(|(split, _)| *split <= 155 && path.len() - split - 1 <= 100)
            .expect("fixture path fits ustar header");
        (&path[..split], &path[split + 1..])
    };
    header[..name.len()].copy_from_slice(name.as_bytes());
    header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
    header[100..108].copy_from_slice(b"0000644\0");
    header[108..116].copy_from_slice(b"0000000\0");
    header[116..124].copy_from_slice(b"0000000\0");
    header[124..136].copy_from_slice(format!("{:011o}\0", bytes.len()).as_bytes());
    header[136..148].copy_from_slice(b"00000000000\0");
    header[148..156].fill(b' ');
    header[156] = b'0';
    header[257..265].copy_from_slice(b"ustar\x0000");
    let checksum: u32 = header.iter().copied().map(u32::from).sum();
    header[148..156].copy_from_slice(format!("{checksum:06o}\0 ").as_bytes());
    archive.extend_from_slice(&header);
    archive.extend_from_slice(bytes);
    archive.resize(archive.len().next_multiple_of(512), 0);
}

pub(super) struct Published {
    pub(super) pin: Value,
    pub(super) manifest: Vec<u8>,
    pub(super) archive: Vec<u8>,
}

const ARCHIVE: &str = "<archive>";

#[derive(Clone, Copy)]
enum Change {
    Refuse(&'static str, &'static str),
    FlipByte(&'static str),
    Chunk(&'static str, fn(&mut Value)),
}

#[derive(Clone)]
pub(super) struct Catalog {
    packages: Arc<[Published]>,
    requests: Arc<Mutex<Vec<String>>>,
    change: Option<Change>,
    delay: Duration,
}

impl Catalog {
    pub(super) fn new(packages: Vec<Published>) -> Self {
        Self {
            packages: packages.into(),
            requests: Default::default(),
            change: None,
            delay: Duration::ZERO,
        }
    }
}

impl CatalogOpener for Catalog {
    fn open(&self) -> OpenedRoute<'_> {
        self.requests.lock().unwrap().push("open".into());
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn CatalogReadRoute>) })
    }
}

impl CatalogReadRoute for Catalog {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        Box::pin(async move {
            let (path, package) = match method {
                "catalog.read_blob"
                    if self
                        .packages
                        .iter()
                        .any(|p| p.pin["archive_sha256"] == params["sha256"]) =>
                {
                    (
                        ARCHIVE,
                        self.packages
                            .iter()
                            .find(|p| p.pin["archive_sha256"] == params["sha256"]),
                    )
                }
                "catalog.read_blob" => (
                    "ck.json",
                    self.packages
                        .iter()
                        .find(|p| p.pin["manifest_sha256"] == params["sha256"]),
                ),
                method => panic!("unexpected catalog read: {method}"),
            };
            self.requests.lock().unwrap().push(path.into());
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            let package = package.expect("read addressed a real fixture digest");
            let mut bytes = if path == ARCHIVE {
                package.archive.clone()
            } else {
                package.manifest.clone()
            };
            match self.change {
                Some(Change::Refuse(at, code)) if at == path => {
                    return Err(CallError::Refused(code.into(), None))
                }
                Some(Change::FlipByte(at)) if at == path => bytes[0] ^= 1,
                _ => {}
            }
            let length = params["length"].as_u64().unwrap() as usize;
            assert!((1..=1_048_576).contains(&length));
            let offset = params["offset"].as_u64().unwrap() as usize;
            let end = (offset + length).min(bytes.len());
            let mut reply = json!({"bytes": STANDARD.encode(&bytes[offset..end]), "offset": offset, "total": bytes.len()});
            if let Some(Change::Chunk(at, edit)) = self.change {
                if at == path {
                    edit(&mut reply);
                }
            }
            Ok(reply)
        })
    }
}

pub(super) fn entorhinal() -> Principal {
    Principal::Reserved {
        module_id: "entorhinal".into(),
    }
}

fn planes(opener: Arc<Catalog>) -> Planes {
    let mut planes = Planes::new(Arc::new(HealthState::default()));
    planes.catalog = Some(Arc::new(super::Consumer {
        opener,
        copies: None,
        installations: None,
        triggers: Arc::default(),
    }));
    planes
}

fn request(channel: u16, body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        if channel == 0 { 0 } else { EPOCH },
        5,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

pub(super) async fn bind(
    planes: &Planes,
    principal: Option<Principal>,
    service_id: &str,
) -> (FrameType, Value) {
    let bind = ModuleControlRequest::RouteBind {
        route_channel: CHANNEL,
        epoch: EPOCH,
        identity: BindIdentity::new("test", "catalog-consumer"),
        principal,
        target: RouteTarget::InternalService {
            module_id: "cerebellum".into(),
            service_id: service_id.into(),
        },
        admission_facts: None,
        consumer_capabilities: None,
        scope: None,
        role_versions: None,
        call_mode: None,
    };
    let frame = request(0, serde_json::to_value(bind).unwrap());
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    decode(outgoing.try_recv().unwrap())
}

fn decode(frame: Frame) -> (FrameType, Value) {
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

pub(super) fn consumer_request(method: &str, packages: &[Value]) -> Frame {
    request(
        CHANNEL,
        json!({"method": method, "params": {
             "plan_id": "plan:fixture", "packages": packages,
             "generation_id": "generation:fixture", "card_id": {"ignored": true},
            "unknown_request_member": {"principal": "reserved:entorhinal"},
        }}),
    )
}

mod guide;
mod install_review_vectors;
#[path = "prefetch_tests.rs"]
mod prefetch_tests;
mod present_deps;

pub(super) async fn call(planes: &Planes, method: &str, packages: &[Value]) -> (FrameType, Value) {
    decode(call_frame(planes, consumer_request(method, packages)).await)
}

async fn call_frame(planes: &Planes, frame: Frame) -> Frame {
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::handle_route_request(frame, &writer, planes)
        .await
        .unwrap();
    let reply = outgoing.try_recv().unwrap();
    assert_eq!(
        (reply.header.channel, reply.header.epoch, reply.header.corr),
        (CHANNEL, EPOCH, 5)
    );
    reply
}

struct Check {
    catalog: Arc<Catalog>,
    planes: Planes,
    pins: Vec<Value>,
}

impl Check {
    async fn new(packages: Vec<Published>, change: Option<Change>, seconds: u64) -> Self {
        let pins = packages.iter().map(|p| p.pin.clone()).collect();
        let catalog = Arc::new(Catalog {
            packages: packages.into(),
            requests: Default::default(),
            change,
            delay: Duration::from_secs(seconds),
        });
        let planes = planes(catalog.clone());
        let (ty, response) = bind(&planes, Some(entorhinal()), "catalog-consumer").await;
        assert_eq!(ty, FrameType::Response, "{response}");
        Self {
            catalog,
            planes,
            pins,
        }
    }

    async fn run(&self) -> (FrameType, Value) {
        call(&self.planes, "catalog_consumer.check", &self.pins).await
    }

    async fn assert_row(&self, code: &str, message: &str) {
        let (ty, reply) = self.run().await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        assert_eq!(
            reply,
            json!({"result": {"ok": false, "refusals": [{
                "package": self.pins[0]["name"], "version": self.pins[0]["version"],
                "code": code, "message": message,
            }]}})
        );
    }

    async fn accepted(&self) -> Value {
        let (ty, reply) = self.run().await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        assert_eq!(reply["result"]["ok"], true, "{reply}");
        reply["result"].clone()
    }
}

async fn assert_row(fixture: Fixture, change: Option<Change>, code: &str, message: &str) {
    Check::new(vec![fixture.publish()], change, 0)
        .await
        .assert_row(code, message)
        .await;
}

#[tokio::test]
async fn check_rejects_a_builtin_name() {
    let mut fixture = Fixture::new();
    fixture.ability["name"] = json!("@cortexkit/ability-mail");
    fixture.ck["name"] = fixture.ability["name"].clone();
    assert_row(fixture, None, "package_invalid", "/name").await;
}

#[tokio::test]
async fn check_rejects_a_name_different_from_the_pin() {
    let mut fixture = Fixture::new();
    fixture.ability["name"] = json!("@acme/ability-another");
    assert_row(fixture, None, "package_invalid", "/name").await;
}

#[tokio::test]
async fn check_rejects_a_version_different_from_the_pin() {
    let mut fixture = Fixture::new();
    fixture.ability["version"] = json!("1.1.0");
    assert_row(fixture, None, "package_invalid", "/version").await;
}

#[tokio::test]
async fn check_rejects_an_extra_platform_in_ability_json() {
    let mut fixture = Fixture::new();
    fixture.ability["platforms"] = json!(["linux", "windows", "macos"]);
    assert_row(fixture, None, "package_invalid", "/platforms").await;
}

#[tokio::test]
async fn check_rejects_an_extra_platform_in_ck_json() {
    let mut fixture = Fixture::new();
    fixture.ck["body"]["ability"]["platforms"] = json!(["linux", "windows", "macos"]);
    assert_row(fixture, None, "package_invalid", "/platforms").await;
}

#[tokio::test]
async fn check_names_the_bad_phase_one_field() {
    let mut fixture = Fixture::new();
    fixture.ability["operations"][0]["acts"] = json!("neither read nor act");
    assert_row(fixture, None, "package_invalid", "/operations/0/acts").await;
}

#[tokio::test]
async fn check_rejects_manifest_digest_mismatch() {
    assert_row(
        Fixture::new(),
        Some(Change::FlipByte("ck.json")),
        "package_mismatch",
        "ck.json",
    )
    .await;
}

#[tokio::test]
async fn check_rejects_duplicate_ck_json_keys_before_reading_members() {
    for (key, first) in [
        ("\"kind\":", r#""kind":"not-an-ability","#),
        ("\"module\":", r#""mod\u0075le":"other.wasm","#),
        ("\"path\":", r#""path":"unlisted.json","#),
    ] {
        let package = Fixture::new().publish_with(|ck, _| {
            let text = std::str::from_utf8(ck).unwrap();
            assert!(text.contains(key));
            *ck = text.replacen(key, &format!("{first}{key}"), 1).into_bytes();
        });

        let check = Check::new(vec![package], None, 0).await;
        check.assert_row("package_invalid", "json").await;
        assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
    }
}

#[tokio::test]
async fn check_still_accepts_numbers_in_unused_ck_json_fields() {
    let mut fixture = Fixture::new();
    fixture.ck["extension"] = json!([1.5, 9_007_199_254_740_992_u64]);
    Check::new(vec![fixture.publish()], None, 0)
        .await
        .accepted()
        .await;
}

#[tokio::test]
async fn check_rejects_ability_digest_mismatch() {
    let package = Fixture::new().publish_with(|_, files| {
        files
            .iter_mut()
            .find(|(path, _)| path == "ability.json")
            .unwrap()
            .1[0] ^= 1;
    });
    Check::new(vec![package], None, 0)
        .await
        .assert_row("package_mismatch", "ability.json")
        .await;
}

#[tokio::test]
async fn check_rejects_an_unlisted_module_without_reading_payloads() {
    let mut fixture = Fixture::new();
    fixture.ck["body"]["ability"]["module"] = json!("missing.wasm");
    let check = Check::new(vec![fixture.publish()], None, 0).await;
    check
        .assert_row("package_invalid", "/body/ability/module")
        .await;
    assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
}

#[tokio::test]
async fn check_rejects_invalid_record_member_paths_before_reading_payloads() {
    for (manifest, module, field) in [
        ("ability.json", "lib/../module.wasm", "/body/ability/module"),
        ("ability.json", "/module.wasm", "/body/ability/module"),
        ("ability.json", "lib\\module.wasm", "/body/ability/module"),
        ("ability.json", "module.bin", "/body/ability/module"),
        ("data/other.json", "module.wasm", "/body/ability/manifest"),
    ] {
        let fixture = Fixture::new().with_member_paths(manifest, module);
        let check = Check::new(vec![fixture.publish()], None, 0).await;
        check.assert_row("package_invalid", field).await;
        assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
    }
}

#[tokio::test]
async fn check_rejects_inventory_paths_that_collide_after_ascii_folding() {
    let mut fixture = Fixture::new();
    fixture.extra.push(("Ability.json".into(), vec![]));
    let check = Check::new(vec![fixture.publish()], None, 0).await;
    check.assert_row("package_invalid", "/files/path").await;
    assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
}

#[tokio::test]
async fn check_rejects_module_size_mismatch() {
    let package = Fixture::new().publish_with(|_, files| {
        files
            .iter_mut()
            .find(|(path, _)| path == "module.wasm")
            .unwrap()
            .1
            .pop();
    });
    Check::new(vec![package], None, 0)
        .await
        .assert_row("package_mismatch", "module.wasm")
        .await;
}

#[tokio::test]
async fn check_maps_a_missing_listed_member_to_mismatch() {
    let package =
        Fixture::new().publish_with(|_, files| files.retain(|(path, _)| path != "module.wasm"));
    Check::new(vec![package], None, 0)
        .await
        .assert_row("package_mismatch", "module.wasm")
        .await;
}

#[tokio::test]
async fn check_rejects_package_limits_counting_ck_json_in_the_inventory_cap() {
    let package = Fixture::new().publish_with(|ck, _| {
        // Use small entries to reach the member count check within the manifest byte limit.
        let mut value: Value = serde_json::from_slice(ck).unwrap();
        value["files"] = json!(vec![Value::Null; 1000]);
        *ck = serde_json::to_vec(&value).unwrap();
    });
    let check = Check::new(vec![package], None, 0).await;
    check.assert_row("package_too_large", "/files").await;
    assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
}

#[tokio::test]
async fn check_rejects_package_limits_above_64_kib_for_ck_json() {
    let fixture = || Fixture::new().publish_with(|ck, _| ck.resize(65_536, b' '));
    Check::new(vec![fixture()], None, 0).await.accepted().await;
    let package = Fixture::new().publish_with(|ck, _| ck.resize(65_537, b' '));
    let check = Check::new(vec![package], None, 0).await;
    check.assert_row("package_too_large", "ck.json").await;
    assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
}

#[tokio::test]
async fn check_rejects_oversized_inventory_bytes() {
    let mut fixture = Fixture::new();
    fixture.extra.push(("extra".into(), vec![0; 10_485_760]));
    assert_row(fixture, None, "package_too_large", "/files/bytes").await;
}

#[tokio::test]
async fn check_reads_only_pinned_blobs_for_its_review() {
    let mut fixture = Fixture::new();
    // Platform collection order is not part of package identity.
    fixture.ck["body"]["ability"]["platforms"] = json!(["windows", "linux"]);
    let check = Check::new(vec![fixture.publish()], None, 0).await;
    let request = consumer_request("catalog_consumer.check", &check.pins);
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::handle_frame_for_test(request, &writer, &check.planes)
        .await
        .unwrap();
    let (ty, reply) = decode(
        tokio::time::timeout(Duration::from_secs(5), outgoing.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert_eq!(ty, FrameType::Response, "{reply}");
    let reply = &reply["result"];
    let section = include_str!("goldens/one_root.txt").trim_end_matches('\n');
    let facts = &reply["card_facts"];
    let digest = facts["digest"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    assert_eq!(
        *reply,
        json!({"ok": true, "card_section": section, "card_facts": {
            "abilities": 1, "digest": digest,
        }, "package_asks": [{
            "package": "@acme/ability-sample", "version": "1.0.0", "asks": true,
        }]})
    );
    assert_eq!(
        *check.catalog.requests.lock().unwrap(),
        ["open", "ck.json", ARCHIVE]
    );
}

#[tokio::test]
async fn check_rejects_non_ability_pins_before_opening_a_route() {
    let mut check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    check.pins[0]["kind"] = json!("plugin");
    let (ty, reply) = check.run().await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "invalid_params");
    assert!(check.catalog.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn check_accepts_an_unlisted_platform() {
    let mut fixture = Fixture::new();
    let other = if cfg!(target_os = "windows") {
        "macos"
    } else {
        "windows"
    };
    fixture.ability["platforms"] = json!([other]);
    fixture.ck["body"]["ability"]["platforms"] = fixture.ability["platforms"].clone();
    Check::new(vec![fixture.publish()], None, 0)
        .await
        .accepted()
        .await;
}

#[tokio::test]
async fn check_accepts_linux_app_reach() {
    let check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    let reply = check.accepted().await;
    assert!(reply["card_section"]
        .as_str()
        .unwrap()
        .contains("Apps: Alpha, Zulu."));
}

#[tokio::test]
async fn check_refuses_verified_bytes_that_are_not_wasm() {
    let mut fixture = Fixture::new();
    fixture.module = b"not a WebAssembly module".to_vec();
    Check::new(vec![fixture.publish()], None, 0)
        .await
        .assert_row("package_invalid", "/body/ability/module")
        .await;
}

#[tokio::test]
async fn check_leaves_other_read_refusals_as_rpc_errors() {
    for (path, code) in [
        ("ck.json", "blob_unknown"),
        (ARCHIVE, "blob_not_found"),
        (ARCHIVE, "blob_io"),
    ] {
        let check = Check::new(
            vec![Fixture::new().publish()],
            Some(Change::Refuse(path, code)),
            0,
        )
        .await;
        let (ty, reply) = check.run().await;
        assert_eq!(ty, FrameType::Error, "{code}: {reply}");
        assert_eq!(reply["code"], "unavailable");
        assert!(reply.get("refusals").is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn check_shares_the_nineteen_second_deadline_across_packages() {
    static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let fixture = Fixture::new().publish();
    let mut second = Fixture::new();
    second.ability["version"] = json!("1.1.0");
    second.ck["version"] = second.ability["version"].clone();
    let check = Check::new(vec![fixture, second.publish()], None, 5).await;
    let start = Instant::now();
    let (ty, reply) = super::module_load::TEST_COMPILE_SLOT
        .scope(&SLOT, check.run())
        .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "action_deadline_exceeded");
    assert_eq!(start.elapsed(), Duration::from_secs(19));
    assert_eq!(
        *check.catalog.requests.lock().unwrap(),
        ["open", "ck.json", ARCHIVE, "ck.json", ARCHIVE]
    );
}

#[tokio::test(start_paused = true)]
async fn check_respects_an_earlier_inbound_deadline_on_a_read() {
    let check = Check::new(vec![Fixture::new().publish()], None, 4).await;
    let start = Instant::now();
    let (ty, reply) = CALL_DEADLINE
        .scope(start + Duration::from_secs(3), check.run())
        .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "action_deadline_exceeded");
    assert_eq!(start.elapsed(), Duration::from_secs(3));
}

#[tokio::test]
async fn check_and_prefetch_bind_refuse_every_caller_except_reserved_entorhinal() {
    let check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    for principal in [
        None,
        Some(Principal::Direct),
        Some(Principal::Unverified),
        Some(Principal::Reserved {
            module_id: "prefrontal".into(),
        }),
    ] {
        let planes = planes(check.catalog.clone());
        let (ty, reply) = bind(&planes, principal.clone(), "catalog-consumer").await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(reply["code"], "caller_forbidden");
        assert!(planes.routes.get(CHANNEL, EPOCH).is_none());

        // Even a retained bind cannot authorize a different caller at dispatch.
        let facts = crate::AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "catalog-consumer"),
            principal,
            None,
            None,
            &RouteTarget::InternalService {
                module_id: "cerebellum".into(),
                service_id: "catalog-consumer".into(),
            },
        );
        planes.routes.insert(CHANNEL, EPOCH, facts);
        for op in ["catalog_consumer.check", "catalog_consumer.prefetch"] {
            let (ty, reply) = call(&planes, op, &check.pins).await;
            assert_eq!(ty, FrameType::Error);
            assert_eq!(reply["code"], "caller_forbidden");
        }
    }
    assert!(check.catalog.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn check_and_prefetch_refuse_entorhinal_on_another_bound_service() {
    let check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    assert_eq!(
        bind(&check.planes, Some(entorhinal()), "agent-data")
            .await
            .0,
        FrameType::Response
    );
    for op in ["catalog_consumer.check", "catalog_consumer.prefetch"] {
        let (ty, reply) = call(&check.planes, op, &check.pins).await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(reply["code"], "caller_forbidden");
    }
    assert!(check.catalog.requests.lock().unwrap().is_empty());
}
