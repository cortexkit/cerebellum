use std::{
    collections::BTreeSet,
    sync::{Arc, OnceLock},
};

use cerebellum_ability::{
    package::{builtin_manifest, HOST_BUILTINS, RETIRED_BUILTIN_NAMES},
    tokens::Token,
    TOKENS,
};
use serde_json::{json, Value};
use subc_protocol::ErrorBody;

use crate::ability_grants::{GrantPair, StoreError};

use super::{
    super::{
        copy_store::{CopyInvalid, LoadedCopy},
        report_intent::{Intent, Kind},
    },
    records::{AppliedSnapshot, InstalledPackage, Unsupported},
    Reconciler,
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogIdentity {
    pub name: String,
    pub version: String,
    pub incarnation: String,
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

pub struct SelectedCopy {
    pub identity: CatalogIdentity,
    pub copy: Arc<LoadedCopy>,
}

#[derive(Debug)]
pub enum SelectionError {
    Changed,
    Checking,
    Ineligible(&'static str),
}

impl SelectionError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Changed => "ability_changed",
            Self::Checking => "unavailable",
            Self::Ineligible(code) => code,
        }
    }
}

pub fn builtin(name: &str) -> bool {
    // Neither retired names nor built-ins that this build cannot serve may
    // be resolved by the package installer.
    name == cerebellum_ability::package::NOTES_NAME
        || RETIRED_BUILTIN_NAMES.contains(&name)
        || HOST_BUILTINS.iter().any(|entry| entry.name == name)
        || builtin_reader(name).is_some()
}

/// The personal store that the built-in ability `name` reads, whether or not
/// this build offers it.
fn builtin_reader(name: &str) -> Option<Token> {
    static BUILTINS: OnceLock<Vec<(Token, String)>> = OnceLock::new();
    BUILTINS
        .get_or_init(|| {
            TOKENS
                .iter()
                .map(|info| {
                    let manifest: Value = serde_json::from_slice(builtin_manifest(info.token))
                        .expect("compiled-in ability manifest");
                    let name = manifest["name"].as_str().expect("built-in ability name");
                    (info.token, name.to_owned())
                })
                .collect()
        })
        .iter()
        .find(|(_, builtin)| builtin == name)
        .map(|(token, _)| *token)
}

pub fn retryable_error() -> ErrorBody {
    ErrorBody::new(
        "unavailable",
        "Installed abilities are being updated; retry the request.",
    )
    .with_detail(json!({"retryable": true}))
}

impl Reconciler {
    /// Clone the published installation set; callers pairing it with grants hold `serving`.
    pub fn applied_snapshot(&self) -> Arc<AppliedSnapshot> {
        self.applied.get()
    }

    /// No refresh has ever been applied on this computer, so having no packages
    /// doesn't say that none are installed.
    pub fn never_refreshed(&self) -> bool {
        self.applied_snapshot().never_refreshed()
    }

    pub fn installed(&self, name: &str) -> bool {
        self.applied_snapshot().packages.contains_key(name)
    }

    /// An empty catalog reply is being confirmed before it can replace the applied set.
    pub fn checking_empty(&self) -> bool {
        self.checking_empty.load(super::Acquire)
    }

    pub fn unavailable(&self, entry: &InstalledPackage) -> Option<&'static str> {
        Some(if entry.unlocked {
            SelectionError::Changed.code()
        } else if !self.host_reviewed() {
            "ability_host_unavailable"
        } else if entry.revoked {
            "ability_version_revoked"
        } else {
            match entry.unsupported {
                Some(Unsupported::PlatformUnlisted) => "platform_unlisted",
                Some(Unsupported::ReachUnenforceable) => "reach_unenforceable",
                None => return None,
            }
        })
    }

    fn eligible_copy(&self, entry: &InstalledPackage) -> Result<LoadedCopy, SelectionError> {
        if self.checking_empty() {
            return Err(SelectionError::Checking);
        }
        if entry.unlocked {
            return Err(SelectionError::Changed);
        }
        if let Some(code) = self.unavailable(entry) {
            return Err(SelectionError::Ineligible(code));
        }
        let name = &entry.copy.pin.name;
        if self
            .staged_effects()
            .as_ref()
            .is_some_and(|effects| effects.remove.contains(name) || effects.update.contains(name))
        {
            return Err(SelectionError::Changed);
        }
        self.copies
            .load(&entry.copy)
            .map_err(|_| SelectionError::Ineligible(CopyInvalid::CODE))
    }

    fn host_reviewed(&self) -> bool {
        #[cfg(test)]
        if let Some(reviewed) = *self.host_review_override.lock().unwrap() {
            return reviewed;
        }
        super::ABILITY_PACKAGE_HOST_REVIEW_REVISION.is_some()
    }

    #[cfg(test)]
    pub(super) fn set_host_reviewed(&self, reviewed: bool) {
        *self.host_review_override.lock().unwrap() = Some(reviewed);
    }

    // The caller holds the commit lock while pairing the selected copy with a grant snapshot.
    pub fn select(&self, name: &str) -> Result<Option<SelectedCopy>, SelectionError> {
        let applied = self.applied_snapshot();
        let Some(entry) = applied.packages.get(name) else {
            if applied.never_refreshed() && self.checking_empty() {
                return Err(SelectionError::Checking);
            }
            return Ok(None);
        };
        let copy = self.eligible_copy(entry)?;
        Ok(Some(SelectedCopy {
            identity: CatalogIdentity::new(entry),
            copy: Arc::new(copy),
        }))
    }

    /// Validate the offered identity, then eligibility and the same verified bytes used for selection.
    pub fn verify_offer(&self, offered: &CatalogIdentity) -> Result<(), SelectionError> {
        let applied = self.applied_snapshot();
        let entry = applied
            .packages
            .get(&offered.name)
            .filter(|entry| CatalogIdentity::new(entry) == *offered)
            .ok_or(SelectionError::Changed)?;
        self.eligible_copy(entry).map(drop)
    }

    pub fn withdrawn(&self, agent: &str, name: &str) -> Result<bool, StoreError> {
        Ok(self
            .records
            .withdrawn()
            .map_err(StoreError::Read)?
            .contains(&GrantPair::new(agent, name)))
    }

    pub fn granted(&self, agent: &str, identity: &CatalogIdentity) -> Result<(), StoreError> {
        self.granted_all(agent, &[identity])
    }

    /// Report several new grants of one agent and clear their withdrawn
    /// markers in a single write.
    pub fn granted_all(
        &self,
        agent: &str,
        identities: &[&CatalogIdentity],
    ) -> Result<(), StoreError> {
        for identity in identities {
            self.report(Kind::Set, agent, &identity.name, &identity.incarnation);
        }
        self.clear_markers(agent, identities.iter().map(|identity| &*identity.name))
    }

    pub fn revoked(&self, agent: &str, name: &str) -> Result<(), StoreError> {
        let applied = self.applied_snapshot();
        if let Some(entry) = applied.packages.get(name) {
            self.report(Kind::Clear, agent, name, &entry.incarnation);
        }
        self.clear_markers(agent, [name])
    }

    /// The agents that a "withdrawn" marker names.
    pub fn agents_with_markers(&self) -> Result<BTreeSet<String>, StoreError> {
        Ok(self
            .records
            .withdrawn()
            .map_err(StoreError::Read)?
            .into_iter()
            .map(|pair| pair.agent_id)
            .collect())
    }

    /// The rows of an agent that no longer exists were removed: report it as
    /// [`Self::revoked`] does for one ability, and drop all its markers. The
    /// caller holds the commit lock.
    pub fn agent_removed<'n>(
        &self,
        agent: &str,
        names: impl IntoIterator<Item = &'n str>,
    ) -> Result<(), StoreError> {
        let applied = self.applied_snapshot();
        for name in names {
            if let Some(entry) = applied.packages.get(name) {
                self.report(Kind::Clear, agent, name, &entry.incarnation);
            }
        }
        let markers = self.records.withdrawn().map_err(StoreError::Read)?;
        self.clear_markers(
            agent,
            markers
                .iter()
                .filter(|pair| pair.agent_id == agent)
                .map(|pair| pair.ability.as_str()),
        )
    }

    fn report(&self, kind: Kind, agent: &str, name: &str, incarnation: &str) {
        match Intent::new(kind, name, incarnation, agent) {
            Ok(intent) => self.reports.enqueue(&intent),
            Err(_) => self.reports.mark_dirty(),
        }
    }

    fn clear_markers<'n>(
        &self,
        agent: &str,
        names: impl IntoIterator<Item = &'n str>,
    ) -> Result<(), StoreError> {
        let mut markers = self.records.withdrawn().map_err(StoreError::Read)?;
        let before = markers.len();
        for name in names {
            markers.remove(&GrantPair::new(agent, name));
        }
        if markers.len() != before {
            #[cfg(any(test, permission_fixtures))]
            if self
                .marker_writes_fail
                .load(std::sync::atomic::Ordering::Relaxed)
            {
                return Err(StoreError::Write(std::io::Error::other(
                    "withdrawn markers cannot be written",
                )));
            }
            self.records
                .write_withdrawn(&markers)
                .map_err(StoreError::Write)?;
        }
        Ok(())
    }
}

impl AppliedSnapshot {
    pub fn never_refreshed(&self) -> bool {
        self.revision == 0 && self.generation_id.is_none()
    }
}
