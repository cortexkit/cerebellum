//! Match the catalog pin and inventory, then pass the same verified buffers to `load_bytes`.

use std::collections::{BTreeMap, BTreeSet};

use cerebellum_ability::package::{
    check_guide, load_bytes, parse_json_with_unique_members, valid_namespace, GuideProblem,
    Package, PackageReason,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::reader::{CatalogReader, ReadError, MAX_BYTES};

mod archive;
#[cfg(test)]
mod contract_tests;

const MAX_FILES: usize = 1_000;
const MAX_GUIDE_BYTES: u64 = 16_384;
pub(super) const MAX_MANIFEST_BYTES: u64 = 65_536;
pub(super) const MANIFEST: &str = "ck.json";
const ABILITY_BASENAME: &str = "ability.json";
const GUIDE_FIELD: &str = "/body/capability/guide";
const NAMESPACE_FIELD: &str = "/body/ability/namespace";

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
    pub(super) fn review_scope(&self) -> (bool, &[String]) {
        (self.root, &self.dependency_of)
    }

    pub(super) fn valid(&self) -> bool {
        is_sha256(&self.manifest_sha256) && is_sha256(&self.archive_sha256)
    }
}

#[derive(Debug)]
pub(super) enum VerifyError {
    Invalid(String, Diagnostic),
    /// The guide leaves out the namespace or an operation, named in the string,
    /// so the install card can say which one.
    GuideIncomplete(String, Diagnostic),
    ArchiveInvalid(archive::Error),
    Mismatch(String, Diagnostic),
    TooLarge(&'static str),
    Rpc(ReadError, Option<&'static str>),
}

#[derive(Clone, Debug)]
pub(super) struct Diagnostic {
    pub(super) rule: &'static str,
    pub(super) offset: Option<usize>,
    pub(super) member: Option<String>,
    pub(super) typeflag: Option<char>,
}

impl VerifyError {
    fn invalid(field: &'static str) -> Self {
        Self::invalid_member(field.into(), field, MANIFEST.into(), None)
    }

    fn invalid_member(
        field: String,
        rule: &'static str,
        member: String,
        offset: Option<usize>,
    ) -> Self {
        Self::Invalid(
            field,
            Diagnostic {
                rule,
                offset,
                member: Some(member),
                typeflag: None,
            },
        )
    }

    fn guide(problem: GuideProblem, member: String, offset: usize) -> Self {
        let rule = problem.rule();
        match problem.missing() {
            Some(missing) => Self::GuideIncomplete(
                missing.to_owned(),
                Diagnostic {
                    rule,
                    offset: Some(offset),
                    member: Some(member),
                    typeflag: None,
                },
            ),
            None => Self::invalid_member(GUIDE_FIELD.into(), rule, member, Some(offset)),
        }
    }

    fn mismatch(
        path: String,
        rule: &'static str,
        member: Option<String>,
        offset: Option<usize>,
    ) -> Self {
        Self::Mismatch(
            path,
            Diagnostic {
                rule,
                offset,
                member,
                typeflag: None,
            },
        )
    }

    fn reading(error: ReadError, path: &'static str) -> Self {
        match error {
            ReadError::Mismatch => Self::mismatch(
                path.into(),
                "blob_mismatch",
                (path == MANIFEST).then(|| path.into()),
                None,
            ),
            ReadError::TooLarge => Self::TooLarge(path),
            error => Self::Rpc(error, Some(path)),
        }
    }

    pub(super) fn diagnostic(&self) -> (&'static str, Diagnostic) {
        let detail = |reason, path: Option<&'static str>| {
            (
                reason,
                Diagnostic {
                    rule: path.unwrap_or(reason),
                    offset: None,
                    member: path.filter(|path| *path == MANIFEST).map(String::from),
                    typeflag: None,
                },
            )
        };
        match self {
            Self::Invalid(_, d) | Self::GuideIncomplete(_, d) => ("package_invalid", d.clone()),
            Self::Mismatch(_, d) => ("package_mismatch", d.clone()),
            Self::ArchiveInvalid(error) => (
                "archive_invalid",
                Diagnostic {
                    rule: error.rule,
                    offset: error.offset,
                    member: error.member.clone(),
                    typeflag: error.typeflag,
                },
            ),
            Self::TooLarge(path) => detail("package_too_large", Some(path)),
            Self::Rpc(ReadError::Deadline, path) => detail("action_deadline_exceeded", *path),
            // Do not copy upstream error strings or data into health metrics.
            Self::Rpc(_, path) => detail("unavailable", *path),
        }
    }

    pub(super) fn into_row(self, pin: &Pin) -> Result<Value, ReadError> {
        let missing = match &self {
            Self::GuideIncomplete(missing, _) => Some(missing.clone()),
            _ => None,
        };
        let (code, message) = self.refusal()?;
        let mut row =
            json!({"package": pin.name, "version": pin.version, "code": code, "message": message});
        if let Some(missing) = missing {
            row["detail"] = json!({"missing": missing});
        }
        Ok(row)
    }

    pub(super) fn into_prefetch_row(self, pin: &Pin) -> Result<Value, ReadError> {
        let (code, _) = self.refusal()?;
        Ok(json!({"package": pin.name, "reason": code}))
    }

    pub(super) fn refusal(self) -> Result<(&'static str, String), ReadError> {
        let (code, message) = match self {
            Self::Invalid(field, _) => ("package_invalid", field),
            Self::GuideIncomplete(..) => ("package_invalid", GUIDE_FIELD.into()),
            Self::ArchiveInvalid(error) => ("archive_invalid", error.to_string()),
            Self::Mismatch(path, _) => ("package_mismatch", path),
            Self::TooLarge(path) => ("package_too_large", path.into()),
            Self::Rpc(error, _) => return Err(error),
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
    module_path: String,
    module_offset: usize,
}

impl VerifiedPackage {
    /// The install review reads the verified package. Only the copy store
    /// needs the accompanying manifest, member digests and module location.
    pub(super) fn package(&self) -> &Package {
        &self.package
    }

    pub(super) fn validate_module(&self) -> Result<(), VerifyError> {
        // Use the same load checks as invocation, but do not execute guest code.
        cerebellum_ability_host::Module::load(self.package.module_bytes().expect("verified module"))
            .map(|_| ())
            .map_err(|_| {
                VerifyError::invalid_member(
                    "/body/ability/module".into(),
                    "wasm_invalid",
                    self.module_path.clone(),
                    Some(self.module_offset),
                )
            })
    }
}

pub(super) struct Inventory {
    pub(super) spec: CopySpec,
    ability_path: String,
    module_path: String,
    guide_path: String,
    namespace: Option<String>,
    platforms: BTreeSet<String>,
    reads: Option<u64>,
    acts: Option<u64>,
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
    let ck_bytes = read_manifest(reader, pin).await?;
    let inventory = parse_inventory(&ck_bytes, pin)?;
    let bytes = reader
        .read_blob(&pin.archive_sha256)
        .await
        .map_err(|error| VerifyError::reading(error, "archive"))?;
    // Verify the exact archive bytes before rendering a review or staging a copy.
    let mut members = archive::read(&bytes).map_err(VerifyError::ArchiveInvalid)?;
    let archived_ck = members
        .remove(MANIFEST)
        .expect("archive reader requires ck.json");
    if archived_ck.bytes != ck_bytes {
        return Err(VerifyError::mismatch(
            "archive/ck.json".into(),
            "manifest_bytes",
            Some(MANIFEST.into()),
            Some(archived_ck.offset),
        ));
    }
    for (path, member) in &inventory.files {
        let mismatch =
            |rule, offset| VerifyError::mismatch(path.clone(), rule, Some(path.clone()), offset);
        let archived = members
            .get(path)
            .ok_or_else(|| mismatch("member_missing", None))?;
        if archived.bytes.len() as u64 != member.bytes {
            return Err(mismatch("member_length", Some(archived.offset)));
        }
        if format!("{:x}", Sha256::digest(archived.bytes)) != member.sha256 {
            return Err(mismatch("member_digest", Some(archived.offset)));
        }
    }
    if let Some((path, member)) = members
        .iter()
        .find(|(path, _)| !inventory.files.contains_key(*path))
    {
        return Err(VerifyError::mismatch(
            path.clone(),
            "member_unlisted",
            Some(path.clone()),
            Some(member.offset),
        ));
    }
    // The archive stores the guide as one Markdown file, not a tool-catalog
    // object with conditional sections. `CapabilityGuide::guide` is a UTF-8
    // string, and tool-provider's `MAX_GUIDE_BYTES` caps the combined text at 16 KiB.
    // Check its encoding before the manifest loads, and its content after,
    // once the operation names are known.
    let guide = &members[&inventory.guide_path];
    let (guide_bytes, guide_offset) = (guide.bytes, guide.offset);
    let guide_path = inventory.guide_path.clone();
    check_guide(guide_bytes, None, std::iter::empty())
        .map_err(|problem| VerifyError::guide(problem, guide_path.clone(), guide_offset))?;
    let ability = members[&inventory.ability_path].bytes.to_vec();
    let module = &members[&inventory.module_path];
    let verified = inventory.verified_package(ck_bytes, ability, module)?;
    let package = &verified.package;
    let operations = package.manifest()["operations"]
        .as_array()
        .expect("checked ability operations")
        .iter()
        .map(|operation| operation["name"].as_str().expect("checked operation name"));
    check_guide(guide_bytes, package.namespace(), operations)
        .map_err(|problem| VerifyError::guide(problem, guide_path, guide_offset))?;
    Ok(verified)
}

pub(super) fn parse_inventory(ck_bytes: &[u8], pin: &Pin) -> Result<Inventory, VerifyError> {
    if ck_bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(VerifyError::TooLarge(MANIFEST));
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
    // ck-catalog-v1 §28: versions published before the namespace field carry
    // none and stay installable. A present namespace must have the catalog form.
    let namespace = body
        .get("namespace")
        .map(|value| {
            value
                .as_str()
                .filter(|namespace| valid_namespace(namespace))
                .map(str::to_owned)
                .ok_or_else(|| VerifyError::invalid(NAMESPACE_FIELD))
        })
        .transpose()?;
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
    let guide_path = ck["body"]["capability"]["guide"]
        .as_str()
        .filter(|path| {
            inventory
                .get(*path)
                .is_some_and(|file| file.bytes <= MAX_GUIDE_BYTES)
        })
        .ok_or_else(|| VerifyError::invalid(GUIDE_FIELD))?;
    Ok(Inventory {
        spec,
        ability_path: ability_path.into(),
        module_path: module_path.into(),
        guide_path: guide_path.into(),
        namespace,
        platforms: platforms.into_iter().map(str::to_owned).collect(),
        reads: body["actions"]["reads"].as_u64(),
        acts: body["actions"]["acts"].as_u64(),
        files: inventory,
    })
}

impl Inventory {
    /// The guide's archive path and its size and digest from the file inventory.
    pub(super) fn guide(&self) -> (&str, &MemberDigest) {
        let digest = self
            .files
            .get(&self.guide_path)
            .expect("parse_inventory found the guide in the inventory");
        (&self.guide_path, digest)
    }

    fn verified_package(
        self,
        manifest: Vec<u8>,
        ability: Vec<u8>,
        module: &archive::Member<'_>,
    ) -> Result<VerifiedPackage, VerifyError> {
        let package = self.load_package(&ability, module.bytes.to_vec())?;
        Ok(VerifiedPackage {
            package,
            manifest,
            ability,
            spec: self.spec,
            module_path: self.module_path,
            module_offset: module.offset,
        })
    }

    pub(super) fn load_package(
        &self,
        ability: &[u8],
        module: Vec<u8>,
    ) -> Result<Package, VerifyError> {
        let package = load_bytes(ability, module).map_err(|error| {
            let field = if error.field.is_empty() {
                self.ability_path.clone()
            } else {
                error.field
            };
            VerifyError::invalid_member(
                field,
                error.reason.as_str(),
                self.ability_path.clone(),
                None,
            )
        })?;
        // The catalog entry, not the ability manifest, declares an installed
        // package's namespace. `parse_inventory` already checked its form.
        let package = package
            .with_namespace(self.namespace.clone())
            .ok_or_else(|| VerifyError::invalid(NAMESPACE_FIELD))?;
        let manifest = package.manifest();
        check_identity(manifest, &self.spec.pin)?;
        if !platform_set(&manifest["platforms"]).is_some_and(|set| {
            set.into_iter()
                .eq(self.platforms.iter().map(String::as_str))
        }) {
            return Err(VerifyError::invalid("/platforms"));
        }
        let operations = manifest["operations"]
            .as_array()
            .expect("checked ability operations");
        let acts = operations
            .iter()
            .filter(|operation| operation["acts"] == true)
            .count();
        if self.acts != Some(acts as u64) {
            return Err(VerifyError::invalid("/body/ability/actions/acts"));
        }
        if self.reads != Some((operations.len() - acts) as u64) {
            return Err(VerifyError::invalid("/body/ability/actions/reads"));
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
        return Err(VerifyError::TooLarge("/files"));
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
            return Err(VerifyError::TooLarge("/files/bytes"));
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

pub(super) fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
