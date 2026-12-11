//! Match the catalog pin and inventory, then pass the same verified buffers to `load_bytes`.

use std::collections::{BTreeMap, BTreeSet};

use cerebellum_ability::package::{load_bytes, Package};
use serde::Deserialize;
use serde_json::{json, Value};

use super::reader::{CatalogReader, ReadError, MAX_BYTES};

const MAX_FILES: usize = 1_000;
const MANIFEST: &str = "ck.json";
const ABILITY: &str = "ability.json";
const MODULE: &str = "module.wasm";

#[derive(Deserialize)]
pub(super) struct Pin {
    name: String,
    version: String,
    #[serde(rename = "kind")]
    _kind: Kind,
    manifest_sha256: String,
    archive_sha256: String,
    pub(super) root: bool,
    #[serde(default)]
    pub(super) dependency_of: Vec<String>,
}

#[derive(Deserialize)]
enum Kind {
    #[serde(rename = "ability")]
    Ability,
}

impl Pin {
    pub(super) fn valid(&self) -> bool {
        is_sha256(&self.manifest_sha256) && is_sha256(&self.archive_sha256)
    }
}

#[derive(Debug)]
pub(super) enum VerifyError {
    Invalid(String),
    Mismatch(&'static str),
    TooLarge(&'static str),
    Rpc(ReadError),
}

impl VerifyError {
    fn invalid(field: &str) -> Self {
        Self::Invalid(field.to_owned())
    }

    fn reading(error: ReadError, path: &'static str) -> Self {
        match error {
            ReadError::Mismatch => Self::Mismatch(path),
            ReadError::TooLarge => Self::TooLarge(path),
            error => Self::Rpc(error),
        }
    }

    pub(super) fn into_row(self, pin: &Pin) -> Result<Value, ReadError> {
        let (code, message) = match self {
            Self::Invalid(field) => ("package_invalid", field),
            Self::Mismatch(path) => ("package_mismatch", path.into()),
            Self::TooLarge(path) => ("package_too_large", path.into()),
            Self::Rpc(error) => return Err(error),
        };
        Ok(json!({"package": pin.name, "version": pin.version, "code": code, "message": message}))
    }
}

pub(super) async fn read_package(
    reader: &mut CatalogReader<'_>,
    pin: &Pin,
) -> Result<Package, VerifyError> {
    let ck_bytes = reader
        .read_blob(&pin.manifest_sha256)
        .await
        .map_err(|error| VerifyError::reading(error, MANIFEST))?;
    let ck: Value =
        serde_json::from_slice(&ck_bytes).map_err(|_| VerifyError::invalid(MANIFEST))?;
    if ck["schema"] != "ck-package/v1" {
        return Err(VerifyError::invalid("/schema"));
    }
    if ck["kind"] != "ability" {
        return Err(VerifyError::invalid("/kind"));
    }
    check_identity(&ck, pin)?;
    let platforms = platform_set(&ck["body"]["ability"]["platforms"])
        .ok_or_else(|| VerifyError::invalid("/body/ability/platforms"))?;
    let inventory = inventory(&ck["files"], ck_bytes.len() as u64)?;
    let ability = read_member(reader, pin, &inventory, ABILITY).await?;
    let module = read_member(reader, pin, &inventory, MODULE).await?;
    let package = load_bytes(&ability, module).map_err(|error| {
        VerifyError::Invalid(if error.field.is_empty() {
            ABILITY.into()
        } else {
            error.field
        })
    })?;
    let manifest = package.manifest();
    check_identity(manifest, pin)?;
    if platform_set(&manifest["platforms"]).as_ref() != Some(&platforms) {
        return Err(VerifyError::invalid("/platforms"));
    }
    Ok(package)
}

fn check_identity(manifest: &Value, pin: &Pin) -> Result<(), VerifyError> {
    if manifest["name"].as_str() != Some(&pin.name) {
        return Err(VerifyError::invalid("/name"));
    }
    if manifest["version"].as_str() != Some(&pin.version) {
        return Err(VerifyError::invalid("/version"));
    }
    Ok(())
}

fn platform_set(value: &Value) -> Option<BTreeSet<&str>> {
    value.as_array()?.iter().map(Value::as_str).collect()
}

#[derive(Clone, Copy)]
struct Member<'a> {
    bytes: u64,
    sha256: &'a str,
}

fn inventory(
    files: &Value,
    manifest_bytes: u64,
) -> Result<BTreeMap<&str, Member<'_>>, VerifyError> {
    let files = files
        .as_array()
        .ok_or_else(|| VerifyError::invalid("/files"))?;
    if files.len() > MAX_FILES {
        return Err(VerifyError::TooLarge("/files"));
    }
    let mut total = manifest_bytes;
    let mut inventory = BTreeMap::new();
    for file in files {
        let path = file["path"]
            .as_str()
            .ok_or_else(|| VerifyError::invalid("/files/path"))?;
        let bytes = file["bytes"]
            .as_u64()
            .ok_or_else(|| VerifyError::invalid("/files/bytes"))?;
        let sha256 = file["sha256"]
            .as_str()
            .filter(|digest| is_sha256(digest))
            .ok_or_else(|| VerifyError::invalid("/files/sha256"))?;
        total = total.saturating_add(bytes);
        if total > MAX_BYTES {
            return Err(VerifyError::TooLarge("/files/bytes"));
        }
        if inventory.insert(path, Member { bytes, sha256 }).is_some() {
            return Err(VerifyError::invalid("/files/path"));
        }
    }
    Ok(inventory)
}

async fn read_member(
    reader: &mut CatalogReader<'_>,
    pin: &Pin,
    inventory: &BTreeMap<&str, Member<'_>>,
    path: &'static str,
) -> Result<Vec<u8>, VerifyError> {
    let member = inventory
        .get(path)
        .ok_or_else(|| VerifyError::invalid(path))?;
    reader
        .read_member(&pin.archive_sha256, path, member.bytes, member.sha256)
        .await
        .map_err(|error| VerifyError::reading(error, path))
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
