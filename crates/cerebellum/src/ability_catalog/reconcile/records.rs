use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
};

use cerebellum_ability::{package::Package, Platform};
use cerebellum_core::format_floor::{module_directory, DurableFormat};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::ability_grants::turn_on::AbilityVersion;

use super::{
    super::{copy_store::Directory, verify::CopySpec},
    commit::CommitEffects,
};
use crate::ability_grants::GrantPair;

// Older builds ignore these additive files. They don't raise a shared format floor or
// change the grant journal, so rolling back to a build without installed abilities is safe.
pub(crate) const APPLIED_FORMAT: DurableFormat = DurableFormat::new("ability-install-applied", 1);
pub(crate) const PENDING_FORMAT: DurableFormat = DurableFormat::new("ability-install-pending", 1);
pub(crate) const WITHDRAWN_FORMAT: DurableFormat =
    DurableFormat::new("ability-install-withdrawn", 1);
pub(super) const APPLIED_FILE: &str = "install-applied.json";
pub(super) const PENDING_FILE: &str = "install-pending.json";
pub(super) const WITHDRAWN_FILE: &str = "install-withdrawn.json";
const MAX_RECORD_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct AppliedSnapshot {
    pub(crate) revision: u64,
    pub(crate) generation_id: Option<String>,
    pub(crate) packages: BTreeMap<String, InstalledPackage>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct InstalledPackage {
    pub(crate) incarnation: String,
    pub(crate) copy: CopySpec,
    pub(crate) title: String,
    pub(crate) reach_digest: String,
    pub(crate) acts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) operations: Option<Vec<String>>,
    /// The catalog entry's namespace. Records written before namespaces, and
    /// versions published without one, have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) namespace: Option<String>,
    pub(crate) unsupported: Option<Unsupported>,
    pub(crate) revoked: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub(crate) unlocked: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Unsupported {
    PlatformUnlisted,
    ReachUnenforceable,
}

impl InstalledPackage {
    pub(super) fn verified(incarnation: String, copy: CopySpec, package: &Package) -> Self {
        let version = AbilityVersion::from_package(package);
        let manifest = package.manifest();
        let platform = std::env::consts::OS;
        let unsupported = if !manifest["platforms"]
            .as_array()
            .is_some_and(|platforms| platforms.iter().any(|entry| entry == platform))
        {
            Some(Unsupported::PlatformUnlisted)
        } else if platform == "linux" && !version.reach.apps.is_empty() {
            Some(Unsupported::ReachUnenforceable)
        } else {
            None
        };
        Self {
            incarnation,
            copy,
            title: manifest["title"]
                .as_str()
                .unwrap_or(&version.ability)
                .into(),
            reach_digest: version.reach_digest,
            acts: version.acts,
            operations: Some(
                manifest["operations"]
                    .as_array()
                    .expect("validated operations")
                    .iter()
                    .map(|operation| {
                        operation["name"]
                            .as_str()
                            .expect("validated operation name")
                            .to_owned()
                    })
                    .collect(),
            ),
            namespace: package.namespace().map(str::to_owned),
            unsupported,
            revoked: false,
            unlocked: false,
        }
    }

    pub(crate) fn is_root(&self) -> bool {
        self.copy.pin.root
    }
}

/// A package-level plan, not a snapshot of grant rows. Grant rows can change while ack is in flight.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Effects {
    pub(super) remove: Vec<String>,
    pub(super) update: Vec<String>,
}

impl Effects {
    pub(super) fn between(previous: &AppliedSnapshot, next: &AppliedSnapshot) -> Self {
        let mut effects = Self {
            remove: Vec::new(),
            update: Vec::new(),
        };
        for (name, old) in &previous.packages {
            match next.packages.get(name) {
                Some(new) if old.incarnation == new.incarnation => {
                    if old.copy.pin.version != new.copy.pin.version {
                        effects.update.push(name.clone());
                    }
                }
                _ => effects.remove.push(name.clone()),
            }
        }
        effects
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Pending {
    pub(super) target: AppliedSnapshot,
    pub(super) effects: Effects,
    /// Presence is the committing flag. A staged record never carries row effects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) committing: Option<CommitEffects>,
}

impl Pending {
    pub(super) fn new(previous: &AppliedSnapshot, target: AppliedSnapshot) -> Self {
        let effects = Effects::between(previous, &target);
        Self {
            target,
            effects,
            committing: None,
        }
    }
}

pub(super) struct Records {
    directory: PathBuf,
    /// The system whose saved store names the pending record's grant rows use.
    platform: Platform,
}

const USE_LEDGER_FILE: &str = "use-ledger.json";
pub(crate) const USE_LEDGER_FORMAT: DurableFormat = DurableFormat::new("ability-use-ledger", 1);

impl Records {
    pub(super) fn at_data_home(home: &Path, platform: Platform) -> Self {
        Self {
            directory: module_directory(home).join("abilities"),
            platform,
        }
    }

    pub(super) fn load(&self) -> io::Result<(AppliedSnapshot, Option<Pending>)> {
        let directory = match Directory::open(&self.directory, false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
            other => other?,
        };
        let mut pending: Option<Pending> = read(&directory, PENDING_FILE, PENDING_FORMAT)?;
        if let Some(effects) = pending.as_mut().and_then(|p| p.committing.as_mut()) {
            effects.load(self.platform).map_err(io::Error::other)?;
        }
        Ok((
            read(&directory, APPLIED_FILE, APPLIED_FORMAT)?.unwrap_or_default(),
            pending,
        ))
    }

    pub(super) fn write_applied(&self, snapshot: &AppliedSnapshot) -> io::Result<()> {
        self.write(APPLIED_FILE, APPLIED_FORMAT, snapshot)
    }

    pub(super) fn write_pending(&self, pending: &Pending) -> io::Result<()> {
        let saved = Pending {
            committing: pending
                .committing
                .as_ref()
                .map(|effects| effects.saved_form(self.platform)),
            ..pending.clone()
        };
        self.write(PENDING_FILE, PENDING_FORMAT, &saved)
    }

    pub(super) fn withdrawn(&self) -> io::Result<std::collections::BTreeSet<GrantPair>> {
        let directory = match Directory::open(&self.directory, false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
            other => other?,
        };
        Ok(read(&directory, WITHDRAWN_FILE, WITHDRAWN_FORMAT)?.unwrap_or_default())
    }

    pub(super) fn write_withdrawn(
        &self,
        markers: &std::collections::BTreeSet<GrantPair>,
    ) -> io::Result<()> {
        self.write(WITHDRAWN_FILE, WITHDRAWN_FORMAT, markers)
    }

    pub(super) fn use_ledger(&self) -> io::Result<super::reporting::Ledger> {
        let directory = match Directory::open(&self.directory, false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Default::default()),
            other => other?,
        };
        Ok(read(&directory, USE_LEDGER_FILE, USE_LEDGER_FORMAT)?.unwrap_or_default())
    }

    pub(super) fn write_use_ledger(&self, ledger: &super::reporting::Ledger) -> io::Result<()> {
        self.write(USE_LEDGER_FILE, USE_LEDGER_FORMAT, ledger)
    }

    fn write(&self, name: &str, format: DurableFormat, record: &impl Serialize) -> io::Result<()> {
        let bytes = serde_json::to_vec(&Document {
            format: format.version,
            record,
        })?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(io::Error::other(
                "ability installation record exceeds its size limit",
            ));
        }
        let directory = Directory::open(&self.directory, true)?;
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce)
            .map_err(|_| io::Error::other("could not name temporary installation record"))?;
        let temporary = format!(".{name}.{:032x}.tmp", u128::from_ne_bytes(nonce));
        let result = directory
            .write(&temporary, &bytes)
            .and_then(|()| directory.replace_file(&temporary, name))
            .and_then(|()| directory.sync());
        if result.is_err() {
            let _ = directory.remove_file(&temporary);
        }
        result
    }

    pub(super) fn remove_pending(&self) -> io::Result<()> {
        let directory = match Directory::open(&self.directory, false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        match directory.remove_file(PENDING_FILE) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            other => other?,
        }
        directory.sync()
    }
}

#[derive(Deserialize, Serialize)]
struct Document<T> {
    format: u64,
    record: T,
}

fn read<T: DeserializeOwned>(
    directory: &Directory,
    name: &str,
    format: DurableFormat,
) -> io::Result<Option<T>> {
    let bytes = match directory.read(name, MAX_RECORD_BYTES) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let record: Document<T> = serde_json::from_slice(&bytes)?;
    if record.format != format.version {
        return Err(io::Error::other(
            "unsupported ability installation record format",
        ));
    }
    Ok(Some(record.record))
}

pub(super) fn copy_references(
    applied: &AppliedSnapshot,
    pending: Option<&Pending>,
) -> HashSet<String> {
    applied
        .packages
        .values()
        .chain(pending.into_iter().flat_map(|p| p.target.packages.values()))
        .map(|package| package.copy.pin.archive_sha256.clone())
        .collect()
}
