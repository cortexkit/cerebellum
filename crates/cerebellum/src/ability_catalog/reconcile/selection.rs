use std::sync::OnceLock;

use cerebellum_ability::{package::builtin_manifest, TOKENS};
use serde_json::{json, Value};
use subc_protocol::ErrorBody;

use crate::{
    ability_grants::{GrantPair, StoreError},
    Planes,
};

use super::{
    super::{
        copy_store::{CopyInvalid, LoadedCopy},
        report_intent::{Intent, Kind},
    },
    records::{InstalledPackage, Unsupported},
    Reconciler,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CatalogIdentity {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) incarnation: String,
}

impl CatalogIdentity {
    fn new(package: &InstalledPackage) -> Self {
        Self {
            name: package.copy.pin.name.clone(),
            version: package.copy.pin.version.clone(),
            incarnation: package.incarnation.clone(),
        }
    }
}

pub(crate) struct SelectedCopy {
    pub(crate) identity: CatalogIdentity,
    pub(crate) copy: LoadedCopy,
}

#[derive(Debug)]
pub(crate) enum SelectionError {
    Changed,
    Ineligible(&'static str),
}

impl SelectionError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Changed => "ability_changed",
            Self::Ineligible(code) => code,
        }
    }
}

pub(crate) fn builtin(name: &str) -> bool {
    static BUILTINS: OnceLock<Vec<String>> = OnceLock::new();
    BUILTINS
        .get_or_init(|| {
            TOKENS
                .iter()
                .map(|info| {
                    let manifest: Value = serde_json::from_slice(builtin_manifest(info.token))
                        .expect("compiled-in ability manifest");
                    manifest["name"]
                        .as_str()
                        .expect("built-in ability name")
                        .into()
                })
                .collect()
        })
        .iter()
        .any(|builtin| builtin == name)
}

pub(crate) fn catalog<'a>(
    planes: &'a Planes,
    name: &str,
) -> Result<Option<&'a Reconciler>, StoreError> {
    if builtin(name) {
        return Ok(None);
    }
    planes
        .catalog
        .as_ref()
        .map(|consumer| {
            consumer
                .installations()
                .ok_or(StoreError::DataHomeUnavailable)
        })
        .transpose()
}

pub(crate) fn retryable_error() -> ErrorBody {
    ErrorBody::new(
        "unavailable",
        "Installed abilities are being updated; retry the request.",
    )
    .with_detail(json!({"retryable": true}))
}

impl Reconciler {
    pub(crate) fn installed(&self, name: &str) -> bool {
        self.applied.get().packages.contains_key(name)
    }

    fn eligibility(&self, entry: &InstalledPackage) -> Result<(), SelectionError> {
        let code = if !self.host_reviewed() {
            "ability_host_unavailable"
        } else if entry.revoked {
            "ability_version_revoked"
        } else {
            match entry.unsupported {
                Some(Unsupported::PlatformUnlisted) => "platform_unlisted",
                Some(Unsupported::ReachUnenforceable) => "reach_unenforceable",
                None => return Ok(()),
            }
        };
        Err(SelectionError::Ineligible(code))
    }

    fn host_reviewed(&self) -> bool {
        #[cfg(test)]
        {
            self.host_reviewed.load(super::Relaxed)
        }
        #[cfg(not(test))]
        {
            // Refuse selection in production until the package host's release key is wired.
            false
        }
    }

    // The caller holds the commit lock while pairing the selected copy with a grant snapshot.
    pub(crate) fn select(&self, name: &str) -> Result<Option<SelectedCopy>, SelectionError> {
        let applied = self.applied.get();
        let Some(entry) = applied.packages.get(name) else {
            return Ok(None);
        };
        self.eligibility(entry)?;
        let copy = self
            .copies
            .load(&entry.copy)
            .map_err(|_| SelectionError::Ineligible(CopyInvalid::CODE))?;
        Ok(Some(SelectedCopy {
            identity: CatalogIdentity::new(entry),
            copy,
        }))
    }

    /// Validate the offered identity, then eligibility and the same verified bytes used for selection.
    pub(crate) fn verify_offer(&self, offered: &CatalogIdentity) -> Result<(), SelectionError> {
        let applied = self.applied.get();
        let entry = applied
            .packages
            .get(&offered.name)
            .filter(|entry| CatalogIdentity::new(entry) == *offered)
            .ok_or(SelectionError::Changed)?;
        self.eligibility(entry)?;
        self.copies
            .load(&entry.copy)
            .map_err(|_| SelectionError::Ineligible(CopyInvalid::CODE))?;
        Ok(())
    }

    pub(crate) fn withdrawn(&self, agent: &str, name: &str) -> Result<bool, StoreError> {
        Ok(self
            .records
            .withdrawn()
            .map_err(StoreError::Read)?
            .contains(&GrantPair::new(agent, name)))
    }

    pub(crate) fn granted(
        &self,
        agent: &str,
        identity: &CatalogIdentity,
    ) -> Result<(), StoreError> {
        self.report(Kind::Set, agent, &identity.name, &identity.incarnation);
        self.clear_marker(agent, &identity.name)
    }

    pub(crate) fn revoked(&self, agent: &str, name: &str) -> Result<(), StoreError> {
        let applied = self.applied.get();
        if let Some(entry) = applied.packages.get(name) {
            self.report(Kind::Clear, agent, name, &entry.incarnation);
        }
        self.clear_marker(agent, name)
    }

    fn report(&self, kind: Kind, agent: &str, name: &str, incarnation: &str) {
        match Intent::new(kind, name, incarnation, agent) {
            Ok(intent) => self.reports.enqueue(&intent),
            Err(_) => self.reports.mark_dirty(),
        }
    }

    fn clear_marker(&self, agent: &str, name: &str) -> Result<(), StoreError> {
        let mut markers = self.records.withdrawn().map_err(StoreError::Read)?;
        if markers.remove(&GrantPair::new(agent, name)) {
            self.records
                .write_withdrawn(&markers)
                .map_err(StoreError::Write)?;
        }
        Ok(())
    }
}
