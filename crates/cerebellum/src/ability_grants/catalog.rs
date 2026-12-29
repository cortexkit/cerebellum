use cerebellum_ability::Platform;
use serde::{Deserialize, Serialize};

use cerebellum_core::file_replace::ReplaceError;

use super::{scope_keys, turn_on::AbilityVersion, AbilityGrants, GrantRow, Pair, StoreError};

pub(crate) use super::Pair as GrantPair;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) enum CatalogRowEffect {
    Remove(GrantPair),
    Narrow(Box<GrantRow>),
}

impl CatalogRowEffect {
    /// The form an installation record saves: its row is named as in the grant
    /// file, so no other build reads its picks with another meaning.
    pub(crate) fn saved_form(&self, platform: Platform) -> Self {
        match self {
            Self::Remove(pair) => Self::Remove(pair.clone()),
            Self::Narrow(row) => {
                Self::Narrow(Box::new(scope_keys::saved_form(row, platform).into_owned()))
            }
        }
    }

    /// Turn an effect as saved into its in-memory form. A row an older build
    /// saved under the public name becomes inactive, as in the grant file.
    pub(crate) fn load(&mut self, platform: Platform) -> Result<(), &'static str> {
        match self {
            Self::Remove(_) => Ok(()),
            // Installed packages can't reach one mail address, and the record's
            // format has no version for a row that does.
            Self::Narrow(row) if row.mail_address()?.is_some() => {
                Err("an installation record cannot contain a mail address grant")
            }
            Self::Narrow(row) => scope_keys::load(row, platform),
        }
    }
}

impl GrantRow {
    pub(crate) fn narrowed_for(&self, version: &AbilityVersion) -> Option<Self> {
        if !self.covers(&version.reach, version.acts) {
            return None;
        }
        let mut row = self.clone();
        row.reach.clone_from(&version.reach);
        row.reach_digest.clone_from(&version.reach_digest);
        row.acts_allowed &= version.acts;
        row.picks = self.preselected_picks(&version.reach, |_, _| true);
        Some(row)
    }
}

impl AbilityGrants {
    /// The system whose saved store names this store uses.
    pub(crate) fn platform(&self) -> Platform {
        self.grants.platform()
    }

    /// Invalidate issued stamps without reading or changing the saved grants.
    pub(crate) fn invalidate_catalog(&self, matches: impl Fn(&str) -> bool) {
        let Ok(mut state) = self.lock() else {
            // A poisoned store has already signaled its invocations and refuses rechecks.
            return;
        };
        let mut publishing = self.grants.publish(&mut state);
        let affected: Vec<_> = publishing
            .tracked()
            .filter(|pair| matches(&pair.ability))
            .cloned()
            .collect();
        for pair in affected {
            publishing.bump(pair);
        }
    }

    /// Keep the rows stable until the caller has recorded the commit plan durably.
    pub(crate) fn plan_catalog<R>(
        &self,
        plan: impl FnOnce(Vec<&GrantRow>) -> Result<R, StoreError>,
    ) -> Result<R, StoreError> {
        let mut state = self.lock()?;
        let stored = self.load_locked(&mut state)?;
        let rows = if self.machine_uuid.is_some() {
            &stored
        } else {
            state.rows()
        };
        plan(
            rows.values()
                .filter(|row| row.machine_uuid == self.machine_uuid)
                .collect(),
        )
    }

    /// Replay pair edits rather than replacing the document: built-in grants may
    /// change between attempts. Pairs already in the resulting state are safe to replay.
    pub(crate) fn apply_catalog(
        &self,
        commit_id: &str,
        effects: &[CatalogRowEffect],
    ) -> Result<(), StoreError> {
        if effects.is_empty() {
            return Ok(());
        }
        let mut state = self.lock()?;
        if state.catalog_commit() == Some(commit_id) {
            return Ok(());
        }
        let mut stored = self.load_locked(&mut state)?;
        let mut publishing = self.grants.publish(&mut state);
        let rows = if self.machine_uuid.is_some() {
            &mut stored
        } else {
            publishing.rows_mut()
        };
        let mut affected = Vec::new();
        let mut changed = false;
        for effect in effects {
            let pair = match effect {
                CatalogRowEffect::Remove(pair) => pair.clone(),
                CatalogRowEffect::Narrow(row) => Pair::from(row.as_ref()),
            };
            affected.push(pair.clone());
            if rows
                .get(&pair)
                .is_none_or(|row| row.machine_uuid != self.machine_uuid)
            {
                continue;
            }
            match effect {
                CatalogRowEffect::Remove(_) => {
                    rows.remove(&pair);
                    changed = true;
                }
                CatalogRowEffect::Narrow(row) if rows.get(&pair) != Some(row.as_ref()) => {
                    rows.insert(pair, *row.clone());
                    changed = true;
                }
                CatalogRowEffect::Narrow(_) => (),
            }
        }
        if self.machine_uuid.is_some() {
            if changed {
                if let Err(error) = publishing.save(&stored) {
                    if matches!(error, ReplaceError::AfterRename(_)) {
                        for pair in affected {
                            publishing.bump(pair);
                        }
                    } else {
                        publishing.signal_invocations(|pair| affected.contains(pair));
                    }
                    return Err(error.into());
                }
            } else {
                publishing.confirm_survivor(&stored)?;
            }
        }
        for pair in affected {
            publishing.bump(pair);
        }
        publishing.record_catalog_commit(commit_id);
        Ok(())
    }
}
