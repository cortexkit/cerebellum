use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};

use cerebellum_ability::{package::Package, Platform};
use serde::{Deserialize, Serialize};
use tokio::{task::JoinHandle, time::Instant};

use crate::ability_grants::{
    turn_on::AbilityVersion, AccessState, CatalogRowEffect, CommittedChange, GrantPair, StoreError,
};

use super::{
    super::report_intent::{Intent, Kind},
    builtin,
    records::{copy_references, AppliedSnapshot, Pending},
    Failure, Reconciler, DEADLINE, UNAVAILABLE,
};

#[cfg(any(test, permission_fixtures))]
tokio::task_local! {
    pub(super) static APPLIED_WRITE_FAILURE: Option<tokio::sync::mpsc::UnboundedSender<Failure>>;
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct CommitEffects {
    id: String,
    rows: Vec<CatalogRowEffect>,
    set_withdrawn: Vec<GrantPair>,
    delete_withdrawn: Vec<GrantPair>,
    notices: Vec<CommittedChange>,
    reports: Vec<Intent>,
    retire: Vec<String>,
}

impl CommitEffects {
    /// The form to save, with the grant rows' store names as in the grant file.
    pub(super) fn saved_form(&self, platform: Platform) -> Self {
        Self {
            rows: self
                .rows
                .iter()
                .map(|row| row.saved_form(platform))
                .collect(),
            ..self.clone()
        }
    }

    /// Turn effects as saved into their in-memory form.
    pub(super) fn load(&mut self, platform: Platform) -> Result<(), &'static str> {
        self.rows.iter_mut().try_for_each(|row| row.load(platform))
    }
}

#[cfg(any(test, permission_fixtures))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReplayStop {
    Rows,
    Applied,
    Notices,
}

/// What the acting operations of a package are and take. A saved permission says
/// only whether the ability may act, so an update is compared with the version
/// that it replaces: one that adds or changes such an operation needs a new yes.
/// What an operation answers doesn't widen what it does.
fn acting_operations(package: &Package) -> Vec<(&str, serde_json::Value)> {
    package.manifest()["operations"]
        .as_array()
        .expect("validated operations")
        .iter()
        .filter(|operation| operation["acts"] == true)
        .map(|operation| {
            let mut input = operation["input"].clone();
            strip_schema_prose(&mut input);
            (operation["name"].as_str().expect("validated name"), input)
        })
        .collect()
}

fn strip_schema_prose(schema: &mut serde_json::Value) {
    let Some(node) = schema.as_object_mut() else {
        return;
    };
    for key in ["title", "description", "examples", "$comment"] {
        node.remove(key);
    }
    // Property names and literal values aren't schema keywords.
    if let Some(properties) = node
        .get_mut("properties")
        .and_then(serde_json::Value::as_object_mut)
    {
        for property in properties.values_mut() {
            strip_schema_prose(property);
        }
    }
    if let Some(items) = node.get_mut("items") {
        strip_schema_prose(items);
    }
    if let Some(branches) = node
        .get_mut("anyOf")
        .and_then(serde_json::Value::as_array_mut)
    {
        for branch in branches {
            strip_schema_prose(branch);
        }
    }
}

impl Reconciler {
    /// Once the ack is known, cancellation only stops waiting for the local commit.
    pub(super) async fn commit(
        self: &Arc<Self>,
        pending: Pending,
        deadline: Instant,
    ) -> Result<Arc<AppliedSnapshot>, Failure> {
        self.committing.store(true, super::Release);
        let id = pending.target.generation_id.clone();
        let work = self.finish_detached(pending, false);
        tokio::time::timeout_at(deadline, work)
            .await
            .map_err(|_| Failure::new(id.as_deref(), DEADLINE))?
            .map_err(|_| Failure::new(id.as_deref(), UNAVAILABLE))
    }

    pub(super) fn finish_detached(
        self: &Arc<Self>,
        mut pending: Pending,
        startup: bool,
    ) -> JoinHandle<Arc<AppliedSnapshot>> {
        let this = Arc::clone(self);
        // The detached task and its blocking workers do not inherit task locals.
        #[cfg(any(test, permission_fixtures))]
        let observer = APPLIED_WRITE_FAILURE.try_with(Clone::clone).ok().flatten();
        tokio::spawn(async move {
            loop {
                let worker = Arc::clone(&this);
                #[cfg(any(test, permission_fixtures))]
                let observer = observer.clone();
                let (next, result) = tokio::task::spawn_blocking(move || {
                    #[cfg(any(test, permission_fixtures))]
                    let result = APPLIED_WRITE_FAILURE
                        .sync_scope(observer, || worker.commit_attempt(&mut pending, startup));
                    #[cfg(not(any(test, permission_fixtures)))]
                    let result = worker.commit_attempt(&mut pending, startup);
                    (pending, result)
                })
                .await
                .expect("ability installation commit task panicked");
                pending = next;
                match result {
                    Ok(applied) => return applied,
                    Err(error) => {
                        error.record();
                    }
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
    }

    pub(super) fn commit_attempt(
        &self,
        pending: &mut Pending,
        startup: bool,
    ) -> Result<Arc<AppliedSnapshot>, Failure> {
        let _commit = self.lock_commit();
        let failure = || Failure::new(pending.target.generation_id.as_deref(), UNAVAILABLE);
        if pending.committing.is_none() {
            let mut planned = pending.clone();
            self.begin_commit(&mut planned).map_err(|_| failure())?;
            *pending = planned;
        }
        let applied = self
            .replay(pending)
            .map_err(|_| Failure::new(pending.target.generation_id.as_deref(), UNAVAILABLE))?;
        if startup {
            self.sweep_startup(&applied, None);
        }
        self.committing.store(false, super::Release);
        self.reports.changed();
        Ok(applied)
    }

    fn begin_commit(&self, pending: &mut Pending) -> Result<(), StoreError> {
        let previous = self.applied.get();
        self.grants.plan_catalog(|rows| {
            let removed = &pending.effects.remove;
            let mut updates: BTreeSet<_> =
                pending.effects.update.iter().map(String::as_str).collect();
            // A backup can restore permissions without restoring the installation record.
            // A saved permission on a newly seen package needs the same check as an update.
            updates.extend(rows.iter().map(|row| row.ability.as_str()).filter(|name| {
                !builtin(name)
                    && !previous.packages.contains_key(*name)
                    && pending.target.packages.contains_key(*name)
            }));
            let mut versions = BTreeMap::new();
            let mut acts_more = BTreeSet::new();
            for name in updates {
                let entry = pending.target.packages.get(name).ok_or_else(|| {
                    StoreError::Read(std::io::Error::other("staged update has no target package"))
                })?;
                let copy = self.copies.load(&entry.copy).map_err(|_| {
                    StoreError::Read(std::io::Error::other(
                        "could not verify updated ability copy",
                    ))
                })?;
                let acting = acting_operations(&copy.package);
                if !acting.is_empty() {
                    // The replaced copy is retired only after this commit. If it is
                    // missing or unreadable, nothing shows which operations the person allowed.
                    let replaced = previous
                        .packages
                        .get(name)
                        .and_then(|replaced| self.copies.load(&replaced.copy).ok());
                    let allowed = replaced
                        .as_ref()
                        .map(|replaced| acting_operations(&replaced.package))
                        .unwrap_or_default();
                    if acting.iter().any(|operation| !allowed.contains(operation)) {
                        acts_more.insert(name);
                    }
                }
                versions.insert(name, AbilityVersion::from_package(&copy.package));
            }
            let mut nonce = [0; 16];
            getrandom::getrandom(&mut nonce).map_err(|_| {
                StoreError::Write(std::io::Error::other(
                    "could not name ability installation commit",
                ))
            })?;
            let kept = copy_references(&pending.target, None);
            let mut effects = CommitEffects {
                id: format!("{:032x}", u128::from_be_bytes(nonce)),
                rows: Vec::new(),
                set_withdrawn: Vec::new(),
                delete_withdrawn: self
                    .records
                    .withdrawn()
                    .map_err(StoreError::Read)?
                    .into_iter()
                    .filter(|pair| removed.contains(&pair.ability))
                    .collect(),
                notices: Vec::new(),
                reports: Vec::new(),
                retire: copy_references(&previous, None)
                    .difference(&kept)
                    .cloned()
                    .collect(),
            };
            effects.retire.sort_unstable();
            for row in rows {
                if builtin(&row.ability) {
                    // The record can still hold a package from before this build
                    // took its name for a built-in ability. That ability isn't
                    // uninstalled with the package, even if it isn't offered here.
                    continue;
                }
                let pair = GrantPair::from(row);
                if let Some(version) = versions.get(row.ability.as_str()) {
                    let narrowed = row
                        .narrowed_for(version)
                        .filter(|_| !acts_more.contains(row.ability.as_str()));
                    if let Some(narrowed) = narrowed {
                        effects
                            .rows
                            .push(CatalogRowEffect::Narrow(Box::new(narrowed)));
                        continue;
                    }
                    effects.set_withdrawn.push(pair.clone());
                    effects.reports.push(
                        Intent::new(
                            Kind::Clear,
                            &pair.ability,
                            &pending.target.packages[&pair.ability].incarnation,
                            &pair.agent_id,
                        )
                        .map_err(StoreError::Write)?,
                    );
                } else if !removed.contains(&pair.ability) {
                    continue;
                }
                effects.notices.push(CommittedChange {
                    agent_id: pair.agent_id.clone(),
                    ability: pair.ability.clone(),
                    state: AccessState::None,
                    row_removed: true,
                });
                effects.rows.push(CatalogRowEffect::Remove(pair));
            }
            pending.committing = Some(effects);
            self.records
                .write_pending(pending)
                .map_err(StoreError::Write)
        })
    }

    fn replay(&self, pending: &Pending) -> Result<Arc<AppliedSnapshot>, StoreError> {
        let effects = pending
            .committing
            .as_ref()
            .expect("only a durable commit replays");
        self.grants.apply_catalog(&effects.id, &effects.rows)?;
        #[cfg(any(test, permission_fixtures))]
        self.stop_replay_at(ReplayStop::Rows)?;
        self.commit_markers(effects)?;
        let applied = self.publish_locked(pending.target.clone());
        #[cfg(any(test, permission_fixtures))]
        let applied = applied.inspect_err(|error| {
            let _ = APPLIED_WRITE_FAILURE.try_with(|observer| {
                if let Some(observer) = observer {
                    let _ = observer.send(error.clone());
                }
            });
        });
        let applied = applied.map_err(|_| {
            StoreError::Write(std::io::Error::other(
                "could not publish ability installation",
            ))
        })?;
        #[cfg(any(test, permission_fixtures))]
        self.stop_replay_at(ReplayStop::Applied)?;
        if !(self.publish_batch)(&effects.notices) {
            return Err(StoreError::Write(std::io::Error::other(
                "could not enqueue ability access notices",
            )));
        }
        #[cfg(any(test, permission_fixtures))]
        self.stop_replay_at(ReplayStop::Notices)?;
        for report in &effects.reports {
            self.reports.enqueue(report);
        }
        self.records.remove_pending().map_err(StoreError::Write)?;
        *self.staged_effects() = None;
        self.copies.retire(&effects.retire);
        Ok(applied)
    }

    #[cfg(any(test, permission_fixtures))]
    fn stop_replay_at(&self, point: ReplayStop) -> Result<(), StoreError> {
        if self.replay_stop.lock().unwrap().as_ref() == Some(&point) {
            Err(StoreError::Write(std::io::Error::other(
                "interrupted installation commit",
            )))
        } else {
            Ok(())
        }
    }

    fn commit_markers(&self, effects: &CommitEffects) -> Result<(), StoreError> {
        if effects.set_withdrawn.is_empty() && effects.delete_withdrawn.is_empty() {
            return Ok(());
        }
        let mut markers = self.records.withdrawn().map_err(StoreError::Read)?;
        for marker in &effects.delete_withdrawn {
            markers.remove(marker);
        }
        markers.extend(effects.set_withdrawn.iter().cloned());
        self.records
            .write_withdrawn(&markers)
            .map_err(StoreError::Write)
    }
}
