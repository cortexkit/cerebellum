//! Read and validate `ck-ability/1` packages without executing the module.

mod builtin;
mod directory;
mod guide;
mod members;
mod redact;
mod review;
pub(crate) mod scan;
mod schema;

use std::{collections::BTreeMap, fmt, path::Path};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{canonical::canonical_json_bytes, schema::CheckedSchema};

use builtin::host::HostReach;
pub use builtin::{
    builtin_guide, builtin_mail_drafts_manifest, builtin_manifest,
    host::{HostBuiltin, HOST_BUILTINS, MAIL_DRAFTS, PHOTOSHOP_EXPORT},
    mail_address_texts,
};
#[cfg(any(organizer_changes_reviewed, test))]
pub use builtin::{builtin_organizer_changes_guide, builtin_organizer_changes_manifest};
pub use guide::{
    check_guide, codemode_operation_name, valid_namespace, GuideProblem, MAX_NAMESPACE_BYTES,
    RESERVED_NAMESPACES,
};
pub(crate) use members::contains_control;
pub use members::{is_text_control, MAX_TITLE_CHARS};
pub use review::{review_manifest, CheckedCommand, ReviewedManifest};

const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
const MAX_PACKAGE_BYTES: u64 = 10 * 1024 * 1024;
pub const NOTES_NAME: &str = "@cortexkit/ability-notes";
pub const MAIL_ADDRESS: &str = "@cortexkit/ability-mail-address";
/// Old permissions must never be able to name a newly installed package.
pub const RETIRED_BUILTIN_NAMES: &[&str] = &[MAIL_ADDRESS];

const STORE_BUILTIN_NAMES: &[&str] = &[
    "@cortexkit/ability-calendar",
    "@cortexkit/ability-reminders",
    "@cortexkit/ability-contacts",
    "@cortexkit/ability-messages",
    "@cortexkit/ability-mail",
    #[cfg(notes_reviewed)]
    NOTES_NAME,
];

fn builtin_names() -> impl Iterator<Item = &'static str> {
    STORE_BUILTIN_NAMES
        .iter()
        .copied()
        .chain(HOST_BUILTINS.iter().map(|builtin| builtin.name))
        .chain(RETIRED_BUILTIN_NAMES.iter().copied())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Grammar {
    Builtin,
    HostBuiltin(HostReach),
    #[cfg(any(organizer_changes_reviewed, test))]
    BuiltinOrganizerChanges,
    Installed,
    Review,
}

impl Grammar {
    fn is_builtin(self) -> bool {
        matches!(self, Self::Builtin | Self::HostBuiltin(_)) || self.allows_changes()
    }

    fn allows_changes(self) -> bool {
        #[cfg(any(organizer_changes_reviewed, test))]
        {
            self == Self::BuiltinOrganizerChanges
        }
        #[cfg(not(any(organizer_changes_reviewed, test)))]
        {
            false
        }
    }

    fn allows_commands(self) -> bool {
        matches!(
            self,
            Self::Review | Self::HostBuiltin(HostReach::AppCommands)
        )
    }
}

/// A manifest and the exact module bytes, if any, used for its digest.
#[derive(Debug)]
pub struct Package {
    manifest: Value,
    namespace: Option<String>,
    operation_schemas: BTreeMap<String, OperationSchemas>,
    commands: Vec<CheckedCommand>,
    module: Option<Vec<u8>>,
    package_digest: String,
    reach_digest: String,
}

impl Package {
    /// The validated manifest, including the original operation schemas.
    pub fn manifest(&self) -> &Value {
        &self.manifest
    }

    /// The short name codemode gives this ability, if it declares one.
    ///
    /// A built-in declares it in its manifest. An installed package declares it
    /// in its catalog entry, which the catalog reader attaches with
    /// [`Package::with_namespace`] after checking it.
    pub fn namespace(&self) -> Option<&str> {
        self.namespace.as_deref()
    }

    /// Attach the namespace an installed package's catalog entry declares.
    /// Returns `None` if the namespace is not a valid form.
    pub fn with_namespace(mut self, namespace: Option<String>) -> Option<Self> {
        if namespace
            .as_deref()
            .is_some_and(|name| !valid_namespace(name))
        {
            return None;
        }
        self.namespace = namespace;
        Some(self)
    }

    /// The checked input and output schemas for a named operation.
    pub fn operation_schemas(&self, name: &str) -> Option<&OperationSchemas> {
        self.operation_schemas.get(name)
    }

    /// Host commands bound to acting operations by a trusted built-in manifest.
    pub fn commands(&self) -> &[CheckedCommand] {
        &self.commands
    }

    /// The hashed module bytes, or `None` for a built-in.
    pub fn module_bytes(&self) -> Option<&[u8]> {
        self.module.as_deref()
    }

    pub fn package_digest(&self) -> &str {
        &self.package_digest
    }

    pub fn reach_digest(&self) -> &str {
        &self.reach_digest
    }
}

/// A package operation's recursively checked schemas.
#[derive(Debug)]
pub struct OperationSchemas {
    input: CheckedSchema,
    output: CheckedSchema,
}

impl OperationSchemas {
    pub fn input(&self) -> &CheckedSchema {
        &self.input
    }

    pub fn output(&self) -> &CheckedSchema {
        &self.output
    }
}

/// A package refusal. The field is an RFC 6901 pointer, empty at the root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageError {
    pub field: String,
    pub reason: PackageReason,
}

impl PackageError {
    pub const fn code(&self) -> &'static str {
        "package_invalid"
    }
}

impl fmt::Display for PackageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} at {:?}: {}",
            self.code(),
            self.field,
            self.reason.as_str()
        )
    }
}

impl std::error::Error for PackageError {}

macro_rules! reasons {
    ($($variant:ident => $word:literal),+ $(,)?) => {
        /// The closed set of reasons returned by the parser.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum PackageReason {
            $($variant),+
        }

        impl PackageReason {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $word),+
                }
            }
        }
    };
}

reasons! {
    EntryMissing => "entry_missing",
    EntryExtra => "entry_extra",
    EntryLink => "entry_link",
    TooLarge => "too_large",
    ManifestNotJson => "manifest_not_json",
    DuplicateMember => "duplicate_member",
    NumberNotInteger => "number_not_integer",
    NumberOutOfRange => "number_out_of_range",
    MemberUnknown => "member_unknown",
    MemberMissing => "member_missing",
    WrongType => "wrong_type",
    TextControl => "text_control",
    LengthOutOfRange => "length_out_of_range",
    CountOutOfRange => "count_out_of_range",
    PatternMismatch => "pattern_mismatch",
    NotUnique => "not_unique",
    ValueUnknown => "value_unknown",
    VersionInvalid => "version_invalid",
    NameMismatch => "name_mismatch",
    BuiltinName => "builtin_name",
    OriginInvalid => "origin_invalid",
    OriginNotCanonical => "origin_not_canonical",
    ReachEmpty => "reach_empty",
    ReachMixed => "reach_mixed",
    CommandNotActing => "command_not_acting",
    BindingDuplicate => "binding_duplicate",
    SchemaKeyword => "schema_keyword",
    SchemaType => "schema_type",
    SchemaItemsMissing => "schema_items_missing",
    SchemaNotClosed => "schema_not_closed",
    SchemaRequiredUndeclared => "schema_required_undeclared",
    SchemaEnumType => "schema_enum_type",
    SchemaDefaultInvalid => "schema_default_invalid",
    SchemaDefaultPlacement => "schema_default_placement",
    SchemaDepth => "schema_depth",
    SchemaAnyOf => "schema_anyof",
    SchemaUniqueItems => "schema_unique_items",
}

fn invalid(field: impl Into<String>, reason: PackageReason) -> PackageError {
    PackageError {
        field: field.into(),
        reason,
    }
}

fn pointer(field: &str, member: &str) -> String {
    let mut field = field.to_owned();
    push_member(&mut field, member);
    field
}

fn push_member(field: &mut String, member: &str) {
    field.push('/');
    for c in member.chars() {
        match c {
            '~' => field.push_str("~0"),
            '/' => field.push_str("~1"),
            _ => field.push(c),
        }
    }
}

/// Load a directory package named `@scope/ability-<name>`.
///
/// The caller must keep the directory and its entries stable during loading.
pub fn load_dir(path: impl AsRef<Path>) -> Result<Package, PackageError> {
    let path = path.as_ref();
    let (manifest, module) = directory::read(path)?;
    parse(&manifest, Some(module), Some(path))
}

/// Load a package from `ability.json` and module bytes without reading a directory.
///
/// The returned package owns the exact module bytes used for its digest. This
/// does not validate WebAssembly or check the manifest against a catalog entry.
pub fn load_bytes(manifest: &[u8], module: Vec<u8>) -> Result<Package, PackageError> {
    parse(manifest, Some(module), None)
}

/// Parse compiled-in manifest bytes, with no associated module.
pub fn parse_builtin(manifest: &[u8]) -> Result<Package, PackageError> {
    parse(manifest, None, None)
}

/// Parse a JSON document only after checking for duplicate keys in every object.
/// Unlike ability manifests, numbers are accepted as in `serde_json`.
pub fn parse_json_with_unique_members(bytes: &[u8]) -> Result<Value, PackageError> {
    scan::check(bytes, scan::Mode::UniqueMembers)?;
    serde_json::from_slice(bytes).map_err(|_| invalid("", PackageReason::ManifestNotJson))
}

fn parse(
    bytes: &[u8],
    module: Option<Vec<u8>>,
    dir: Option<&Path>,
) -> Result<Package, PackageError> {
    let grammar = if module.is_some() {
        Grammar::Installed
    } else if let Some(builtin) = HOST_BUILTINS
        .iter()
        .find(|builtin| bytes == builtin.manifest)
    {
        // The reserved name alone does not identify the compiled-in manifest.
        Grammar::HostBuiltin(builtin.reach)
    } else {
        builtin_grammar(bytes)
    };
    let manifest = read_manifest(bytes, module.as_ref().map_or(0, Vec::len), grammar)?;
    let checked = check_manifest(&manifest, grammar)?;
    if let Some(dir) = dir {
        let (scope, leaf) = checked.name.split_once('/').expect("checked package name");
        if dir.file_name().and_then(|part| part.to_str()) != Some(leaf)
            || dir
                .parent()
                .and_then(Path::file_name)
                .and_then(|part| part.to_str())
                != Some(scope)
        {
            return Err(invalid("/name", PackageReason::NameMismatch));
        }
    }

    let mut hash = Sha256::new();
    hash.update(canonical_json_bytes(&manifest));
    if let Some(module) = &module {
        hash.update(module);
    }
    let package_digest = format!("sha256:{:x}", hash.finalize());
    let reach_digest = reach_digest(&manifest);
    let namespace = checked.namespace.map(str::to_owned);
    let operation_schemas = checked.operation_schemas;
    let commands = checked.commands;
    Ok(Package {
        manifest,
        namespace,
        operation_schemas,
        commands,
        module,
        package_digest,
        reach_digest,
    })
}

fn builtin_grammar(_bytes: &[u8]) -> Grammar {
    #[cfg(any(organizer_changes_reviewed, test))]
    if builtin::is_organizer_changes_manifest(_bytes) {
        return Grammar::BuiltinOrganizerChanges;
    }
    Grammar::Builtin
}

fn read_manifest(bytes: &[u8], module_len: usize, grammar: Grammar) -> Result<Value, PackageError> {
    let manifest_len = bytes.len() as u64;
    if manifest_len > MAX_MANIFEST_BYTES
        || manifest_len.saturating_add(module_len as u64) > MAX_PACKAGE_BYTES
    {
        return Err(invalid("", PackageReason::TooLarge));
    }
    if grammar == Grammar::Review {
        scan::check_with_path(bytes, scan::Mode::AbilityManifest).map_err(redact::scan_error)?;
    } else {
        scan::check(bytes, scan::Mode::AbilityManifest)?;
    }
    // Keep serde_json's 128-level limit on the whole JSON document. A document
    // beyond it is refused at the root before we can check individual schema depths.
    serde_json::from_slice(bytes).map_err(|_| invalid("", PackageReason::ManifestNotJson))
}

fn check_manifest(
    manifest: &Value,
    grammar: Grammar,
) -> Result<members::Checked<'_>, PackageError> {
    let checked = members::check(manifest, grammar)?;
    if !grammar.is_builtin()
        && (checked.name == NOTES_NAME || builtin_names().any(|name| name == checked.name))
    {
        return Err(invalid("/name", PackageReason::BuiltinName));
    }
    Ok(checked)
}

fn reach_digest(manifest: &Value) -> String {
    let mut reach = manifest["reach"].clone();
    reach["apps"]
        .as_array_mut()
        .expect("checked apps list")
        .sort_unstable_by(|a, b| a["title"].as_str().cmp(&b["title"].as_str()));
    for key in ["sites", "stores"] {
        reach[key]
            .as_array_mut()
            .expect("checked reach list")
            .sort_unstable_by(|a, b| a.as_str().cmp(&b.as_str()));
    }
    format!("sha256:{:x}", Sha256::digest(canonical_json_bytes(&reach)))
}

#[cfg(test)]
mod tests;
