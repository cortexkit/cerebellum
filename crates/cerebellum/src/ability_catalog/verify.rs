//! Match the catalog pin and inventory, then pass the same verified buffers to `load_bytes`.

use std::collections::{BTreeMap, BTreeSet};

use cerebellum_ability::package::{
    load_bytes, parse_json_with_unique_members, Package, PackageReason,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::reader::{CatalogReader, ReadError, MAX_BYTES};

mod archive;

const MAX_FILES: usize = 1_000;
pub(super) const MAX_MANIFEST_BYTES: u64 = 65_536;
pub(super) const MANIFEST: &str = "ck.json";
const ABILITY_BASENAME: &str = "ability.json";

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Pin {
    pub(crate) name: String,
    pub(crate) version: String,
    #[serde(rename = "kind")]
    _kind: Kind,
    pub(super) manifest_sha256: String,
    pub(crate) archive_sha256: String,
    pub(super) root: bool,
    #[serde(default)]
    pub(super) dependency_of: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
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
    ArchiveInvalid(String),
    Mismatch(String),
    TooLarge(String),
    Rpc(ReadError),
}

impl VerifyError {
    fn invalid(field: &str) -> Self {
        Self::Invalid(field.to_owned())
    }

    fn reading(error: ReadError, path: &str) -> Self {
        match error {
            ReadError::Mismatch => Self::Mismatch(path.into()),
            ReadError::TooLarge => Self::TooLarge(path.into()),
            error => Self::Rpc(error),
        }
    }

    pub(super) fn into_row(self, pin: &Pin) -> Result<Value, ReadError> {
        let (code, message) = self.refusal()?;
        Ok(json!({"package": pin.name, "version": pin.version, "code": code, "message": message}))
    }

    pub(super) fn into_prefetch_row(self, pin: &Pin) -> Result<Value, ReadError> {
        let (code, _) = self.refusal()?;
        Ok(json!({"package": pin.name, "reason": code}))
    }

    pub(super) fn refusal(self) -> Result<(&'static str, String), ReadError> {
        let (code, message) = match self {
            Self::Invalid(field) => ("package_invalid", field),
            Self::ArchiveInvalid(rule) => ("archive_invalid", rule),
            Self::Mismatch(path) => ("package_mismatch", path),
            Self::TooLarge(path) => ("package_too_large", path),
            Self::Rpc(error) => return Err(error),
        };
        Ok((code, message))
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct MemberDigest {
    pub(crate) bytes: u64,
    pub(crate) sha256: String,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct CopySpec {
    pub(crate) pin: Pin,
    pub(crate) manifest: MemberDigest,
    pub(crate) ability: MemberDigest,
    pub(crate) module: MemberDigest,
}

pub(super) struct VerifiedPackage {
    pub(super) package: Package,
    pub(super) manifest: Vec<u8>,
    pub(super) ability: Vec<u8>,
    pub(super) spec: CopySpec,
}

pub(super) struct Inventory {
    pub(super) spec: CopySpec,
    ability_path: String,
    module_path: String,
    platforms: BTreeSet<String>,
    files: BTreeMap<String, MemberDigest>,
}

async fn read_manifest(reader: &mut CatalogReader<'_>, pin: &Pin) -> Result<Vec<u8>, VerifyError> {
    reader
        .read_blob_with_limit(&pin.manifest_sha256, MAX_MANIFEST_BYTES)
        .await
        .map_err(|error| VerifyError::reading(error, MANIFEST))
}

pub(super) async fn read_archived_package(
    reader: &mut CatalogReader<'_>,
    pin: &Pin,
) -> Result<VerifiedPackage, VerifyError> {
    let bytes = reader
        .read_blob(&pin.archive_sha256)
        .await
        .map_err(|error| VerifyError::reading(error, "archive"))?;
    let ck_bytes = read_manifest(reader, pin).await?;
    // Entorhinal checks the archive against the catalog record. Repeat every
    // archive check before storing, as ck-catalog-v1 §5 requires of consumers.
    let mut members =
        archive::read(&bytes).map_err(|error| VerifyError::ArchiveInvalid(error.to_string()))?;
    if members.remove(MANIFEST) != Some(ck_bytes.as_slice()) {
        return Err(VerifyError::Mismatch("archive/ck.json".into()));
    }
    let inventory = parse_inventory(&ck_bytes, pin)?;
    for (path, member) in &inventory.files {
        if !members.get(path).is_some_and(|bytes| {
            bytes.len() as u64 == member.bytes
                && format!("{:x}", Sha256::digest(bytes)) == member.sha256
        }) {
            return Err(VerifyError::Mismatch(path.clone()));
        }
    }
    if let Some(path) = members
        .keys()
        .find(|path| !inventory.files.contains_key(*path))
    {
        return Err(VerifyError::Mismatch(path.clone()));
    }
    let ability = members[&inventory.ability_path].to_vec();
    let module = members[&inventory.module_path].to_vec();
    inventory.verified_package(ck_bytes, ability, module)
}

pub(super) async fn read_package(
    reader: &mut CatalogReader<'_>,
    pin: &Pin,
) -> Result<VerifiedPackage, VerifyError> {
    let ck_bytes = read_manifest(reader, pin).await?;
    let inventory = parse_inventory(&ck_bytes, pin)?;
    let ability = read_member(
        reader,
        pin,
        &inventory.spec.ability,
        &inventory.ability_path,
    )
    .await?;
    let module = read_member(reader, pin, &inventory.spec.module, &inventory.module_path).await?;
    inventory.verified_package(ck_bytes, ability, module)
}

pub(super) fn parse_inventory(ck_bytes: &[u8], pin: &Pin) -> Result<Inventory, VerifyError> {
    if ck_bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(VerifyError::TooLarge(MANIFEST.into()));
    }
    let ck = parse_json_with_unique_members(ck_bytes).map_err(|err| {
        VerifyError::invalid(if err.reason == PackageReason::DuplicateMember {
            "json"
        } else {
            MANIFEST
        })
    })?;
    if ck["schema"] != "ck-package/v1" {
        return Err(VerifyError::invalid("/schema"));
    }
    if ck["kind"] != "ability" {
        return Err(VerifyError::invalid("/kind"));
    }
    check_identity(&ck, pin)?;
    let body = &ck["body"]["ability"];
    let platforms = platform_set(&body["platforms"])
        .ok_or_else(|| VerifyError::invalid("/body/ability/platforms"))?;
    // ck-catalog-v1 §20.2 allows any archive directory, but fixes the manifest's
    // basename and the module's extension.
    let ability_field = "/body/ability/manifest";
    let module_field = "/body/ability/module";
    let ability_path = body["manifest"]
        .as_str()
        .filter(|path| {
            valid_archive_path(path) && path.rsplit('/').next() == Some(ABILITY_BASENAME)
        })
        .ok_or_else(|| VerifyError::invalid(ability_field))?;
    let module_path = body["module"]
        .as_str()
        .filter(|path| valid_archive_path(path) && path.ends_with(".wasm"))
        .ok_or_else(|| VerifyError::invalid(module_field))?;
    let inventory = inventory(&ck["files"], ck_bytes.len() as u64)?;
    let member = |path, field| -> Result<MemberDigest, VerifyError> {
        inventory
            .get(path)
            .cloned()
            .ok_or_else(|| VerifyError::invalid(field))
    };
    let spec = CopySpec {
        pin: pin.clone(),
        manifest: MemberDigest {
            bytes: ck_bytes.len() as u64,
            sha256: pin.manifest_sha256.clone(),
        },
        ability: member(ability_path, ability_field)?,
        module: member(module_path, module_field)?,
    };
    Ok(Inventory {
        spec,
        ability_path: ability_path.into(),
        module_path: module_path.into(),
        platforms: platforms.into_iter().map(str::to_owned).collect(),
        files: inventory,
    })
}

impl Inventory {
    fn verified_package(
        self,
        manifest: Vec<u8>,
        ability: Vec<u8>,
        module: Vec<u8>,
    ) -> Result<VerifiedPackage, VerifyError> {
        let package = self.load_package(&ability, module)?;
        Ok(VerifiedPackage {
            package,
            manifest,
            ability,
            spec: self.spec,
        })
    }

    pub(super) fn load_package(
        &self,
        ability: &[u8],
        module: Vec<u8>,
    ) -> Result<Package, VerifyError> {
        let package = load_bytes(ability, module).map_err(|error| {
            VerifyError::Invalid(if error.field.is_empty() {
                self.ability_path.clone()
            } else {
                error.field
            })
        })?;
        let manifest = package.manifest();
        check_identity(manifest, &self.spec.pin)?;
        if !platform_set(&manifest["platforms"]).is_some_and(|set| {
            set.into_iter()
                .eq(self.platforms.iter().map(String::as_str))
        }) {
            return Err(VerifyError::invalid("/platforms"));
        }
        Ok(package)
    }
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

// ck-catalog-v1 §5 requires portable ASCII archive paths that fit a ustar header.
fn valid_archive_path(path: &str) -> bool {
    archive::path_split(path).is_ok()
}

fn inventory(
    files: &Value,
    manifest_bytes: u64,
) -> Result<BTreeMap<String, MemberDigest>, VerifyError> {
    let files = files
        .as_array()
        .ok_or_else(|| VerifyError::invalid("/files"))?;
    if files.len() >= MAX_FILES {
        return Err(VerifyError::TooLarge("/files".into()));
    }
    let mut total = manifest_bytes;
    let mut inventory = BTreeMap::new();
    let mut folded_paths = BTreeSet::from([MANIFEST.to_owned()]);
    for file in files {
        let path = file["path"]
            .as_str()
            .filter(|path| valid_archive_path(path))
            .ok_or_else(|| VerifyError::invalid("/files/path"))?;
        if !folded_paths.insert(path.to_ascii_lowercase()) {
            return Err(VerifyError::invalid("/files/path"));
        }
        let bytes = file["bytes"]
            .as_u64()
            .ok_or_else(|| VerifyError::invalid("/files/bytes"))?;
        let sha256 = file["sha256"]
            .as_str()
            .filter(|digest| is_sha256(digest))
            .ok_or_else(|| VerifyError::invalid("/files/sha256"))?;
        total = total.saturating_add(bytes);
        if total > MAX_BYTES {
            return Err(VerifyError::TooLarge("/files/bytes".into()));
        }
        inventory.insert(
            path.into(),
            MemberDigest {
                bytes,
                sha256: sha256.into(),
            },
        );
    }
    Ok(inventory)
}

async fn read_member(
    reader: &mut CatalogReader<'_>,
    pin: &Pin,
    member: &MemberDigest,
    path: &str,
) -> Result<Vec<u8>, VerifyError> {
    // Review checks read only the selected members; prefetch verifies the whole archive.
    reader
        .read_member(&pin.archive_sha256, path, member.bytes, &member.sha256)
        .await
        .map_err(|error| VerifyError::reading(error, path))
}

pub(super) fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
