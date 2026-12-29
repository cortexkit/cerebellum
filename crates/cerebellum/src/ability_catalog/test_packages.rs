//! Package bytes and a simulated catalog shared by the reader and service tests.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::reader::{CallError, CatalogOpener, CatalogReadReply, CatalogReadRoute, OpenedRoute};

pub(super) const SAMPLE: &[u8] = include_bytes!(
    "../../../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample/ability.json"
);
pub(super) const MODULE: &[u8] = include_bytes!(
    "../../../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample/module.wasm"
);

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
    pub(super) extra: Vec<(String, Vec<u8>)>,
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

    pub(super) fn with_member_paths(mut self, manifest: &str, module: &str) -> Self {
        self.ability_path = manifest.into();
        self.module_path = module.into();
        self.ck["body"]["ability"]["manifest"] = json!(manifest);
        self.ck["body"]["ability"]["module"] = json!(module);
        self
    }

    pub(super) fn publish(self) -> Published {
        self.publish_with(|_, _| {})
    }

    pub(super) fn publish_with(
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

pub(super) const ARCHIVE: &str = "<archive>";

#[derive(Clone, Copy)]
pub(super) enum Change {
    Refuse(&'static str, &'static str),
    FlipByte(&'static str),
    Chunk(&'static str, fn(&mut Value)),
}

#[derive(Clone)]
pub(super) struct Catalog {
    packages: Arc<[Published]>,
    pub(super) requests: Arc<Mutex<Vec<String>>>,
    pub(super) change: Option<Change>,
    pub(super) delay: Duration,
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
