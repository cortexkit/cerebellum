//! Disk state belongs to the grant owner. Only snapshots and writes touch the
//! filesystem; their results are published under the same lock as Mail permits.

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

use cerebellum_core::format_floor::{self, MAIL_RESTRICTIONS_TREE};

pub use super::disk_files::Kind;
use super::{
    disk_files::{Floor, Identity, Prepared, Snapshot, Tree},
    limits_file::{self, Decision, FileState},
    AbilityGrants, Applied, Limits,
};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fault {
    Damaged(Kind),
    Newer(Kind),
}

impl Fault {
    /// Doctor reads the same file states as enforcement, without opening the grant store.
    #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
    pub fn inspect(data_home: &Path) -> Option<Self> {
        fault(&Snapshot::read(&tree_path(data_home)))
    }
}

fn tree_path(data_home: &Path) -> PathBuf {
    format_floor::module_directory(data_home).join(MAIL_RESTRICTIONS_TREE)
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
enum Condition {
    #[default]
    Unchecked,
    Fresh,
    First,
    Good,
    Prove,
    Floor,
    Rewrite,
    Rebuild,
    Blocked(Fault),
}

impl Condition {
    fn allows(self) -> bool {
        matches!(self, Self::Fresh | Self::First | Self::Good)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Proof {
    closure: u64,
    row: u64,
}

struct InWrite {
    kind: Kind,
    identity: Identity,
}

#[derive(Default)]
pub(super) struct View {
    snapshot: Option<Snapshot>,
    seen: bool,
    first: bool,
    condition: Condition,
    closure: u64,
    foreign: u64,
    row_versions: BTreeMap<String, u64>,
    durable: BTreeMap<String, Applied>,
    installing: Option<InWrite>,
}

impl View {
    #[cfg(any(test, permission_fixtures))]
    pub(super) fn unchecked(&self) -> bool {
        self.condition == Condition::Unchecked
    }

    pub(super) fn proof(&self, owner: &str) -> Option<Proof> {
        self.condition.allows().then(|| self.row_proof(owner))
    }

    pub(super) fn row_proof(&self, owner: &str) -> Proof {
        Proof {
            closure: self.closure,
            row: self.row_versions.get(owner).copied().unwrap_or(0),
        }
    }

    pub(super) fn fault(&self) -> Option<Fault> {
        match self.condition {
            Condition::Blocked(fault) => Some(fault),
            _ => None,
        }
    }

    fn set_condition(&mut self, condition: Condition) -> bool {
        let closed = self.condition.allows() && !condition.allows();
        if closed {
            self.closure = self
                .closure
                .checked_add(1)
                .expect("Mail disk proof exhausted");
            self.durable.clear();
        }
        self.condition = condition;
        closed
    }

    pub(super) fn durable(&self, owner: &str, applied: Applied) -> bool {
        self.condition == Condition::Good && self.durable.get(owner) == Some(&applied)
    }

    fn needs_repair(&self) -> bool {
        matches!(
            self.condition,
            Condition::Prove | Condition::Floor | Condition::Rewrite | Condition::Rebuild
        )
    }
}

fn rows(snapshot: &Snapshot) -> &[Decision] {
    match &snapshot.limits_state {
        FileState::Valid(rows) => rows,
        _ => &[],
    }
}

fn applied(row: &Decision) -> Applied {
    Applied {
        revision: row.restriction_revision,
        restricted: row.restricted,
    }
}

fn fault(snapshot: &Snapshot) -> Option<Fault> {
    if snapshot.broken_tree {
        Some(Fault::Damaged(Kind::Tree))
    } else if snapshot.floor_state == Floor::Damaged {
        Some(Fault::Damaged(Kind::Floor))
    } else if snapshot.limits_state == FileState::Damaged {
        Some(Fault::Damaged(Kind::Limits))
    } else if snapshot.floor_state == Floor::Newer {
        Some(Fault::Newer(Kind::Floor))
    } else if snapshot.limits_state == FileState::Newer {
        Some(Fault::Newer(Kind::Limits))
    } else {
        None
    }
}

impl Limits {
    fn observe_disk(&mut self, snapshot: Snapshot) -> Option<Snapshot> {
        let old = self.disk.snapshot.take();
        let prior_condition = self.disk.condition;
        let floor = snapshot.identity(Kind::Floor);
        let limits = snapshot.identity(Kind::Limits);
        let same_tree = old.as_ref().is_some_and(|old| old.same_tree(&snapshot));
        let same_floor =
            same_tree && old.as_ref().and_then(|old| old.identity(Kind::Floor)) == floor;
        let same_limits =
            same_tree && old.as_ref().and_then(|old| old.identity(Kind::Limits)) == limits;
        let local = self
            .disk
            .installing
            .as_ref()
            .is_some_and(|write| match write.kind {
                Kind::Floor => same_limits && floor == Some(&write.identity),
                Kind::Limits => same_floor && limits == Some(&write.identity),
                Kind::Tree => unreachable!(),
            });
        let startup = old.is_none();
        let first = self.disk.first;
        let had_files = self.disk.seen;
        let issue = fault(&snapshot);
        let lost_limits = limits.is_none() && old.as_ref().is_some_and(|old| old.limits.is_some());
        self.disk.seen |= floor.is_some() || limits.is_some() || issue.is_some();
        let empty_tree_appeared = old
            .as_ref()
            .is_some_and(|old| !old.broken_tree && old.tree.is_none())
            && snapshot.tree.is_some()
            && floor.is_none()
            && limits.is_none()
            && issue.is_none();
        if !startup
            && !local
            && !empty_tree_appeared
            && (had_files || self.disk.seen)
            && (!same_floor || !same_limits || old.as_ref().and_then(fault) != issue)
        {
            self.disk.foreign = self
                .disk
                .foreign
                .checked_add(1)
                .expect("Mail publication exhausted");
        }
        self.disk.first = issue.is_none()
            && !lost_limits
            && (startup && !self.disk.seen
                || first && (!self.disk.seen || local || same_floor && same_limits));

        if !same_limits {
            let before = old.as_ref().map_or(&[] as &[Decision], rows);
            let after = rows(&snapshot);
            for row in before.iter().chain(after) {
                let other = |list: &[Decision]| {
                    list.binary_search_by(|other| other.agent_id.cmp(&row.agent_id))
                        .ok()
                };
                if other(before).map(|i| &before[i]) != other(after).map(|i| &after[i]) {
                    let version = self
                        .disk
                        .row_versions
                        .entry(row.agent_id.clone())
                        .or_default();
                    *version = version.checked_add(1).expect("Mail row proof exhausted");
                    self.disk.durable.remove(&row.agent_id);
                }
            }
            if !local {
                for row in after {
                    if row.restricted {
                        self.observe_limit(&row.agent_id, row.restriction_revision);
                    } else {
                        let owner = self.owners.entry(row.agent_id.clone()).or_default();
                        if owner.highest < row.restriction_revision.get() {
                            owner.highest = row.restriction_revision.get();
                            owner.restriction_changed();
                        }
                        if startup && owner.applied.is_none() {
                            owner.apply(applied(row));
                        }
                    }
                }
            }
        }

        let has_applied = self.owners.values().any(|owner| owner.applied.is_some());
        let condition = if let Some(issue) = issue {
            Condition::Blocked(issue)
        } else if limits.is_none() {
            if !self.disk.seen {
                Condition::Fresh
            } else if self.disk.first
                && snapshot.floor_state == Floor::Valid
                && (local || same_floor)
            {
                Condition::First
            } else {
                Condition::Rebuild
            }
        } else if snapshot.floor_state == Floor::Missing {
            if self.disk.condition == Condition::Rebuild && same_limits
                || !startup && !local && !same_limits && !has_applied
            {
                Condition::Rebuild
            } else {
                Condition::Floor
            }
        } else if startup {
            Condition::Prove
        } else if local || same_floor && same_limits {
            self.disk.condition
        } else if has_applied {
            Condition::Rewrite
        } else {
            Condition::Rebuild
        };
        if self.disk.set_condition(condition) {
            for owner in self.owners.values_mut() {
                owner.signal();
            }
        }
        if condition != prior_condition {
            if let Some(write) = self
                .registry_write
                .as_ref()
                .filter(|_| self.disk.needs_repair())
            {
                write.notify_one();
            }
            if let Some(work) = &self.registry_work {
                work.notify_one();
            }
        }
        self.disk.snapshot = Some(snapshot);
        old
    }
}

pub(in crate::ability_grants) struct Disk {
    path: PathBuf,
    scan: Mutex<()>,
    writer: Mutex<()>,
    health_fault: Mutex<Option<Fault>>,
    #[cfg(any(test, permission_fixtures))]
    fault: Mutex<Option<TestFault>>,
    #[cfg(any(test, permission_fixtures))]
    after_sync: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(all(any(test, permission_fixtures), mail_address_reviewed))]
    before_limits: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(any(test, permission_fixtures))]
    scans: std::sync::atomic::AtomicUsize,
}

impl Disk {
    pub(in crate::ability_grants) fn new(data_home: &Path) -> Self {
        Self {
            path: tree_path(data_home),
            scan: Mutex::default(),
            writer: Mutex::default(),
            health_fault: Mutex::default(),
            #[cfg(any(test, permission_fixtures))]
            fault: Mutex::default(),
            #[cfg(any(test, permission_fixtures))]
            after_sync: Mutex::default(),
            #[cfg(all(any(test, permission_fixtures), mail_address_reviewed))]
            before_limits: Mutex::default(),
            #[cfg(any(test, permission_fixtures))]
            scans: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn refresh(&self, store: &AbilityGrants) -> io::Result<()> {
        self.refresh_and(store, |_| ())
    }

    fn refresh_and<T>(
        &self,
        store: &AbilityGrants,
        read: impl FnOnce(&View) -> T,
    ) -> io::Result<T> {
        let _scan = lock(&self.scan)?;
        let snapshot = Snapshot::read(&self.path);
        let (old, value) = {
            let mut state = store.lock().map_err(store_unavailable)?;
            let old = self.observe(&mut state.mail, snapshot)?;
            (old, read(&state.mail.disk))
        };
        drop(old);
        Ok(value)
    }

    fn observe(&self, mail: &mut Limits, snapshot: Snapshot) -> io::Result<Option<Snapshot>> {
        #[cfg(any(test, permission_fixtures))]
        self.scans
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let old = mail.observe_disk(snapshot);
        *lock(&self.health_fault)? = mail.disk.fault();
        Ok(old)
    }

    fn sync(&self, tree: &Tree, kind: Kind) -> io::Result<()> {
        #[cfg(any(test, permission_fixtures))]
        if *lock(&self.fault)? == Some(TestFault::Sync(kind)) {
            return Err(io::Error::other("injected Mail directory sync failure"));
        }
        let _ = kind;
        tree.sync()
    }

    fn replace(
        &self,
        store: &AbilityGrants,
        tree: &Tree,
        kind: Kind,
        bytes: Vec<u8>,
        floor: Option<&Identity>,
        limits: Option<&Identity>,
    ) -> io::Result<Identity> {
        #[cfg(all(any(test, permission_fixtures), mail_address_reviewed))]
        if kind == Kind::Limits {
            let before_limits = lock(&self.before_limits)?.take();
            if let Some(before_limits) = before_limits {
                before_limits();
            }
        }
        #[cfg(any(test, permission_fixtures))]
        if kind == Kind::Limits && *lock(&self.fault)? == Some(TestFault::BeforeLimits) {
            return Err(io::Error::other("injected Mail limits write failure"));
        }
        let prepared = Prepared::new(tree, kind, bytes)?;
        let expected = prepared.identity.clone();
        let scan = lock(&self.scan)?;
        let snapshot = Snapshot::read(&self.path);
        let current = matches_publication(&snapshot, tree, floor, limits);
        let (old, handle) = {
            let mut state = store.lock().map_err(store_unavailable)?;
            let old = self.observe(&mut state.mail, snapshot)?;
            let view = &mut state.mail.disk;
            if current {
                view.installing = Some(InWrite {
                    kind,
                    identity: expected.clone(),
                });
            }
            #[cfg(windows)]
            let handle = if current {
                view.snapshot
                    .as_mut()
                    .and_then(|current| current.take_handle(kind))
            } else {
                None
            };
            #[cfg(unix)]
            let handle: Option<std::fs::File> = None;
            (old, handle)
        };
        drop(old);
        drop(handle);
        if !current {
            return Err(io::Error::other("Mail files changed before replacement"));
        }
        let previous = if kind == Kind::Floor { floor } else { limits };
        #[cfg(unix)]
        drop(scan);
        let renamed = prepared.install(previous);
        // Opening the old target after we close our handle could prevent
        // MoveFileExW from replacing it. The scan lock does not cover sync.
        #[cfg(windows)]
        drop(scan);
        let result = renamed.and_then(|()| self.sync(tree, kind));
        // Even a failed rename or sync can leave the intended bytes readable.
        // Observe them while the replacement's identity is still registered.
        self.refresh(store)?;
        store
            .lock()
            .map_err(store_unavailable)?
            .mail
            .disk
            .installing = None;
        result?;
        Ok(expected)
    }
}

fn matches_publication(
    snapshot: &Snapshot,
    tree: &Tree,
    floor: Option<&Identity>,
    limits: Option<&Identity>,
) -> bool {
    snapshot
        .tree
        .as_ref()
        .is_some_and(|present| present.same(tree))
        && fault(snapshot).is_none()
        && snapshot.identity(Kind::Floor) == floor
        && snapshot.identity(Kind::Limits) == limits
}

#[derive(Clone, Debug)]
pub(super) struct Lift {
    row: Decision,
    observations: u64,
    retirement: u64,
}

/// A checked, complete inventory. The reader creates it only after it has
/// accepted every page at one current position.
pub(super) struct Rebuild<'a> {
    pub(super) observations: u64,
    pub(super) rows: &'a [Decision],
}

impl Limits {
    pub(super) fn stage_lift(&mut self, row: Decision) -> Option<Lift> {
        let owner = self.owners.entry(row.agent_id.clone()).or_default();
        let revision = row.restriction_revision;
        if row.restricted
            || revision.get() < owner.highest
            || owner
                .applied
                .is_some_and(|applied| revision <= applied.revision)
        {
            return None;
        }
        if owner.staged != Some(revision) {
            owner.retire();
            owner.highest = revision.get();
            owner.staged = Some(revision);
        }
        Some(Lift {
            row,
            observations: self.observations,
            retirement: owner.retirement,
        })
    }

    pub(super) fn lift_ready(&self, lift: &Lift) -> bool {
        self.watch_current() && self.lift_locally_ready(lift)
    }

    fn lift_locally_ready(&self, lift: &Lift) -> bool {
        self.records == super::RecordOpen::Open
            && self.observations == lift.observations
            && self.owners.get(&lift.row.agent_id).is_some_and(|owner| {
                owner.highest == lift.row.restriction_revision.get()
                    && owner.staged == Some(lift.row.restriction_revision)
                    && owner.retirement == lift.retirement
                    && owner.generation.clear()
                    && owner.earlier.iter().all(|drain| drain.clear())
            })
    }

    fn abandon_lift(&mut self, lift: &Lift) {
        if self.lifts.get(&lift.row.agent_id).is_some_and(|staged| {
            staged.observations != lift.observations || staged.retirement != lift.retirement
        }) {
            return;
        }
        let owner = self
            .owners
            .get_mut(&lift.row.agent_id)
            .expect("staged Mail owner");
        if owner.staged == Some(lift.row.restriction_revision)
            && owner.retirement == lift.retirement
        {
            // A waiting writer may already have copied this lift. It must not
            // reuse the abandoned proof or restore the unpublished false row.
            owner.staged = None;
        }
        self.lifts.remove(&lift.row.agent_id);
    }

    fn observe_inventory_for_rebuild(&mut self, rebuild: &Rebuild<'_>) {
        for row in rebuild.rows {
            if row.restricted {
                self.observe_limit(&row.agent_id, row.restriction_revision);
                continue;
            }
            let owner = self.owners.entry(row.agent_id.clone()).or_default();
            if row.restriction_revision.get() > owner.highest {
                owner.highest = row.restriction_revision.get();
                owner.retire();
            }
        }
    }

    pub(super) fn locally_confirmable(&self, owner: &str, row: Applied) -> bool {
        self.drained(owner, row) && self.disk.durable(owner, row)
    }
}

impl AbilityGrants {
    #[cfg(any(test, permission_fixtures))]
    pub fn fail_first_mail_limits_write(&self, fail: bool) {
        *self.mail_disk.as_ref().unwrap().fault.lock().unwrap() =
            fail.then_some(TestFault::BeforeLimits);
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn after_mail_sync_for_test(&self, action: impl FnOnce() + Send + 'static) {
        *self.mail_disk.as_ref().unwrap().after_sync.lock().unwrap() = Some(Box::new(action));
    }

    #[cfg(all(any(test, permission_fixtures), mail_address_reviewed))]
    pub fn before_mail_limits_write_for_test(&self, action: impl FnOnce() + Send + 'static) {
        *self
            .mail_disk
            .as_ref()
            .unwrap()
            .before_limits
            .lock()
            .unwrap() = Some(Box::new(action));
    }

    #[cfg(all(any(test, permission_fixtures), mail_address_reviewed))]
    pub fn mail_writer_idle_for_test(&self) -> bool {
        self.mail_disk.as_ref().unwrap().writer.try_lock().is_ok()
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn mail_file_scans_for_test(&self) -> usize {
        self.mail_disk
            .as_ref()
            .unwrap()
            .scans
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn test_mail_limits_bytes(rows: Vec<(String, std::num::NonZeroU64, bool)>) -> Vec<u8> {
        limits_file::encode(
            rows.into_iter()
                .map(|(agent_id, restriction_revision, restricted)| Decision {
                    agent_id,
                    restriction_revision,
                    restricted,
                })
                .collect(),
        )
        .unwrap()
    }

    /// Make a filesystem observation without the grant lock, then publish its
    /// result under that lock. An isolated store does not inspect a data home.
    pub fn check_mail_files(&self) -> io::Result<()> {
        self.mail_disk
            .as_ref()
            .map_or(Ok(()), |disk| disk.refresh(self))
    }

    pub fn mail_file_proof(&self, owner: &str) -> io::Result<(Option<Proof>, bool)> {
        self.mail_disk.as_ref().map_or(Ok((None, false)), |disk| {
            disk.refresh_and(self, |view| (view.proof(owner), view.needs_repair()))
        })
    }

    pub fn mail_write_pending(&self) -> bool {
        self.lock().is_ok_and(|state| {
            let mail = &state.mail;
            mail.disk.needs_repair()
                || mail.disk.condition.allows()
                    && mail.owners.iter().any(|(id, owner)| {
                        owner.applied.is_some_and(|row| !mail.disk.durable(id, row))
                    })
                || mail.lifts.values().any(|lift| mail.lift_ready(lift))
        })
    }

    /// Read the last published fault without taking the grant lock or touching disk.
    pub fn mail_disk_fault(&self) -> Option<Fault> {
        *lock(&self.mail_disk.as_ref()?.health_fault).ok()?
    }

    pub(super) fn persist_mail_decisions(
        &self,
        rebuild: Option<Rebuild<'_>>,
        lifts: &[Lift],
    ) -> io::Result<()> {
        let Some(disk) = &self.mail_disk else {
            return Ok(());
        };
        if let Some(rebuild) = &rebuild {
            let mut state = self.lock().map_err(store_unavailable)?;
            if state.mail.watch.is_none() && state.mail.observations == rebuild.observations {
                state.mail.observe_inventory_for_rebuild(rebuild);
            }
        }
        let _turn = lock(&disk.writer)?;
        disk.refresh(self)?;
        let plan = {
            let state = self.lock().map_err(store_unavailable)?;
            Plan::new(&state.mail, rebuild.as_ref(), lifts)
        };
        let Some(mut plan) = plan else { return Ok(()) };
        // A failed write must not become a lift on the writer's next pass.
        // Waiters may have copied these staged rows before acquiring the turn.
        let result = plan.write(disk, self);
        if result.is_err() {
            let mut state = self.lock().map_err(store_unavailable)?;
            for lift in &plan.lifts {
                state.mail.abandon_lift(lift);
            }
        }
        result
    }
}

impl Plan {
    fn write(&mut self, disk: &Disk, store: &AbilityGrants) -> io::Result<()> {
        let tree = Tree::ensure(&disk.path)?;
        disk.refresh(store)?;
        let floor_bytes = format_floor::mail_restriction_floor_bytes(
            &disk.path.join(format_floor::FORMAT_FLOOR_FILE),
            self.floor.as_ref().map(|floor| floor.bytes.as_ref()),
        )
        .map_err(io::Error::other)?;
        if cfg!(windows)
            || self
                .floor
                .as_ref()
                .is_none_or(|floor| *floor.bytes != floor_bytes)
        {
            self.floor = Some(disk.replace(
                store,
                &tree,
                Kind::Floor,
                floor_bytes,
                self.floor.as_ref(),
                self.limits.as_ref(),
            )?);
        } else {
            disk.sync(&tree, Kind::Floor)?;
        }
        let limits_bytes = if let Some(empty) = self
            .limits
            .as_ref()
            .filter(|_| self.rows.is_empty() && self.rebuilding_at.is_none())
        {
            // Proving an existing empty rebuild does not create another one.
            empty.bytes.to_vec()
        } else {
            limits_file::encode(self.rows.values().cloned().collect())?
        };
        if cfg!(windows)
            || self
                .limits
                .as_ref()
                .is_none_or(|limits| *limits.bytes != limits_bytes)
            || matches!(
                self.condition,
                Condition::Good | Condition::First | Condition::Rewrite | Condition::Rebuild
            )
        {
            self.limits = Some(disk.replace(
                store,
                &tree,
                Kind::Limits,
                limits_bytes,
                self.floor.as_ref(),
                self.limits.as_ref(),
            )?);
        } else {
            disk.sync(&tree, Kind::Limits)?;
        }
        disk.refresh(store)?;
        #[cfg(any(test, permission_fixtures))]
        if let Some(after_sync) = lock(&disk.after_sync)?.take() {
            after_sync();
        }
        let mut state = store.lock().map_err(store_unavailable)?;
        self.publish(&mut state.mail, &tree);
        Ok(())
    }
}

struct Plan {
    condition: Condition,
    floor: Option<Identity>,
    limits: Option<Identity>,
    foreign: u64,
    rows: BTreeMap<String, Decision>,
    rebuilding_at: Option<u64>,
    lifts: Vec<Lift>,
}

impl Plan {
    fn new(mail: &Limits, rebuild: Option<&Rebuild<'_>>, lifts: &[Lift]) -> Option<Self> {
        let condition = mail.disk.condition;
        let snapshot = mail.disk.snapshot.as_ref()?;
        if matches!(condition, Condition::Blocked(_) | Condition::Unchecked) {
            return None;
        }
        let mut rows: BTreeMap<_, _> = mail
            .owners
            .iter()
            .filter_map(|(id, owner)| {
                let applied = owner.applied?;
                Some((
                    id.clone(),
                    Decision {
                        agent_id: id.clone(),
                        restriction_revision: applied.revision,
                        restricted: applied.restricted,
                    },
                ))
            })
            .collect();
        let rebuilding_at = if condition == Condition::Rebuild
            || condition == Condition::Floor && rows.is_empty() && !self::rows(snapshot).is_empty()
        {
            Some(
                rebuild
                    .filter(|input| {
                        !input.rows.is_empty()
                            && input.observations == mail.observations
                            && mail.watch_current()
                    })?
                    .observations,
            )
        } else {
            None
        };
        let lifts: Vec<_> = lifts
            .iter()
            .filter(|lift| {
                mail.lift_ready(lift)
                    && (rebuilding_at.is_none()
                        || rebuild.is_some_and(|inventory| inventory.rows.contains(&lift.row)))
            })
            .cloned()
            .collect();
        for lift in &lifts {
            rows.insert(lift.row.agent_id.clone(), lift.row.clone());
        }
        if rows.is_empty()
            && rebuilding_at.is_none()
            && !matches!(condition, Condition::Prove | Condition::Floor)
        {
            return None;
        }
        if condition == Condition::Good
            && lifts.is_empty()
            && rows.len() == mail.disk.durable.len()
            && rows
                .iter()
                .all(|(id, row)| mail.disk.durable(id, applied(row)))
        {
            return None;
        }
        Some(Self {
            condition,
            floor: snapshot.identity(Kind::Floor).cloned(),
            limits: snapshot.identity(Kind::Limits).cloned(),
            foreign: mail.disk.foreign,
            rows,
            rebuilding_at,
            lifts,
        })
    }

    fn publish(&mut self, mail: &mut Limits, tree: &Tree) {
        // Keep the observed epoch through publication; a watch update that won
        // the race before this step makes the staged write unusable.
        let watch = mail.watch.clone();
        let stamp = watch.as_ref().map(|watch| watch.borrow());
        let current = stamp
            .as_deref()
            .is_none_or(|stamp| stamp.open && *stamp == mail.seen_watch);
        if !mail.disk.snapshot.as_ref().is_some_and(|snapshot| {
            matches_publication(snapshot, tree, self.floor.as_ref(), self.limits.as_ref())
        }) || mail.disk.foreign != self.foreign
            || self
                .rebuilding_at
                .is_some_and(|epoch| !current || mail.observations != epoch)
        {
            for lift in &self.lifts {
                mail.abandon_lift(lift);
            }
            return;
        }
        mail.disk.first = false;
        mail.disk.set_condition(Condition::Good);
        mail.disk.durable = std::mem::take(&mut self.rows)
            .into_iter()
            .map(|(owner, row)| (owner, applied(&row)))
            .collect();
        for lift in std::mem::take(&mut self.lifts) {
            if current && mail.lift_locally_ready(&lift) {
                mail.owners
                    .get_mut(&lift.row.agent_id)
                    .expect("staged Mail owner")
                    .apply(applied(&lift.row));
                mail.lifts.remove(&lift.row.agent_id);
            } else {
                mail.abandon_lift(&lift);
            }
        }
        if let Some(work) = &mail.registry_work {
            work.notify_one();
        }
    }
}

fn lock<T>(lock: &Mutex<T>) -> io::Result<std::sync::MutexGuard<'_, T>> {
    lock.lock()
        .map_err(|_| io::Error::other("the Mail disk lock failed"))
}

fn store_unavailable(error: super::StoreError) -> io::Error {
    io::Error::other(error.code())
}

#[cfg(any(test, permission_fixtures))]
#[derive(Clone, Copy, PartialEq, Eq)]
enum TestFault {
    BeforeLimits,
    Sync(Kind),
}
