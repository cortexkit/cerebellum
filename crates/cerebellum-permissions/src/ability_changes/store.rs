use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use super::{Image, SaveError, Snapshot, Storage};

pub(crate) mod mutations;
pub(crate) mod reads;
pub(crate) mod withdrawals;

#[cfg(test)]
mod tests;

pub(crate) struct Store(Mutex<Storage>, withdrawals::Registry);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StoreState {
    Unreadable { newer: bool },
    Recovering,
    Usable,
    Fresh,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum LoadError {
    Stopped,
    Unavailable,
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum SettingsSaveError {
    Changed,
    Unavailable,
    Unconfirmed,
}

/// A loaded store held across synchronous commit checks and writes. Drop the
/// guard before a confirmation. After a withdrawal, end with `into_drain` and
/// wait for the changes it returns before confirming.
pub(crate) struct LockedStore<'a, Live> {
    storage: MutexGuard<'a, Storage>,
    snapshot: Snapshot,
    request_live: Live,
    emptied: bool,
    registry: &'a withdrawals::Registry,
    drain: withdrawals::Drain,
}

impl Store {
    pub(crate) fn open(data_home: &Path) -> Self {
        let store = Self(Mutex::new(Storage::new(data_home)), Default::default());
        // Finish interrupted work even if nobody opens Settings. Every use
        // loads again; a failure here does not permanently close the store.
        drop(store.load(|| true));
        store
    }

    pub(crate) fn load<Live: Fn() -> bool>(
        &self,
        request_live: Live,
    ) -> Result<LockedStore<'_, Live>, LoadError> {
        let store = self.lock(request_live)?;
        if matches!(store.snapshot, Snapshot::Stopped) {
            return Err(LoadError::Stopped);
        }
        Ok(store)
    }

    /// Load to remove a grant, which goes ahead even if its request has
    /// stopped. A stopped request writes nothing here, so its guard can only
    /// void the opt-in in memory.
    pub(crate) fn load_for_revoke<Live: Fn() -> bool>(
        &self,
        request_live: Live,
    ) -> Result<LockedStore<'_, Live>, LoadError> {
        let mut store = self.lock(request_live)?;
        if matches!(store.snapshot, Snapshot::Stopped) {
            store.snapshot = Snapshot::Recovering;
        }
        Ok(store)
    }

    fn lock<Live: Fn() -> bool>(
        &self,
        request_live: Live,
    ) -> Result<LockedStore<'_, Live>, LoadError> {
        let mut storage = self.0.lock().map_err(|_| LoadError::Unavailable)?;
        let snapshot = storage.load(&request_live);
        Ok(LockedStore {
            storage,
            snapshot,
            request_live,
            emptied: false,
            registry: &self.1,
            drain: Default::default(),
        })
    }

    /// Fail every write that reaches one of these points.
    #[cfg(any(test, permission_fixtures))]
    pub(crate) fn fail_at(&self, faults: &[(super::Step, super::Phase)]) {
        self.0.lock().unwrap().faults = faults.to_vec();
    }

    /// How many saves and emptyings were started, failed ones included.
    #[cfg(any(test, permission_fixtures))]
    pub(crate) fn write_count(&self) -> usize {
        self.0.lock().unwrap().writes
    }
}

impl StoreState {
    pub(crate) fn needs_emptying(self) -> bool {
        matches!(self, Self::Unreadable { .. })
    }

    /// Whether a save confirmed under this state may go on under the `current`
    /// one. Finishing an interrupted write takes nothing from what was confirmed.
    pub(crate) fn matches_confirmation(self, current: Self) -> bool {
        self == current || (self == Self::Recovering && current == Self::Usable)
    }
}

impl<Live: Fn() -> bool> LockedStore<'_, Live> {
    pub(crate) fn state(&self) -> StoreState {
        match self.snapshot {
            Snapshot::Unreadable { newer } => StoreState::Unreadable { newer },
            Snapshot::Recovering => StoreState::Recovering,
            Snapshot::Usable(_) => StoreState::Usable,
            Snapshot::Fresh => StoreState::Fresh,
            Snapshot::Stopped => unreachable!("a stopped load does not return a guard"),
        }
    }

    /// Raw rows can include opt-ins whose grants changed or whose withdrawal
    /// isn't durable yet. Use `live_opt_in` and `live_rules` for authority.
    pub(crate) fn image(&self) -> Option<&Image> {
        match &self.snapshot {
            Snapshot::Usable(image) if (self.request_live)() => Some(image),
            _ => None,
        }
    }

    /// Check the state captured before confirmation, then perform the global
    /// withdrawal if needed. Call only once the grant stamps and live
    /// generations have also been rechecked under the commit locks.
    pub(crate) fn prepare_settings_save(
        &mut self,
        captured: StoreState,
        enabling_changes: bool,
        withdraw_all: impl FnOnce(),
    ) -> Result<(), SettingsSaveError> {
        let current = self.state();
        if !captured.matches_confirmation(current) {
            return Err(SettingsSaveError::Changed);
        }
        match current {
            StoreState::Unreadable { newer: true } if enabling_changes => {
                return Err(SettingsSaveError::Unavailable);
            }
            StoreState::Recovering => return Err(SettingsSaveError::Unconfirmed),
            StoreState::Unreadable { .. } => (),
            StoreState::Usable | StoreState::Fresh => return Ok(()),
        }
        self.empty(withdraw_all)
            .map_err(|_| SettingsSaveError::Unconfirmed)?;
        if enabling_changes {
            self.storage
                .repair_floor_after_empty(&self.request_live)
                .map_err(|_| SettingsSaveError::Unconfirmed)?;
            self.refresh();
            if self.image().is_none() {
                return Err(SettingsSaveError::Unconfirmed);
            }
        }
        Ok(())
    }

    /// Withdraw every opt-in and rule, then let later uses reload the empty
    /// store. This refuses every waiting attempt and captures every handoff.
    /// The callback voids any other in-memory state. Both happen while this
    /// lock is held, even if the withdrawal cannot be confirmed.
    pub(crate) fn empty(&mut self, withdraw_all: impl FnOnce()) -> Result<(), SaveError> {
        if !(self.request_live)() {
            return Err(SaveError::Unavailable);
        }
        let (registry, drain) = (self.registry, &mut self.drain);
        let withdraw_all = || {
            let mark = drain.mark();
            registry.withdraw(withdrawals::Scope::All, drain);
            // A failed emptying is tried again by the next load.
            registry.rules_removed(drain, mark);
            withdraw_all();
        };
        let result = self.storage.empty(withdraw_all).map(|_| ());
        if result.is_ok() {
            self.emptied = true;
            self.refresh();
        } else {
            self.snapshot = Snapshot::Recovering;
        }
        result
    }

    fn refresh(&mut self) {
        // A stopped request cannot use even a snapshot obtained after its
        // own write. Do not retry recovery for it.
        self.snapshot = match self.storage.load(&self.request_live) {
            Snapshot::Stopped => Snapshot::Recovering,
            snapshot => snapshot,
        };
    }

    pub(crate) fn allocate_generation(&mut self, now_ms: u64) -> Option<u64> {
        self.storage.allocate_generation(now_ms)
    }

    pub(crate) fn save(&mut self, image: Image) -> Result<(), SaveError> {
        if !(self.request_live)() {
            return Err(SaveError::Unavailable);
        }
        self.emptied = false;
        match self.storage.save(&self.snapshot, image) {
            Ok(image) => {
                self.snapshot = Snapshot::Usable(image);
                Ok(())
            }
            Err(error) => {
                self.snapshot = Snapshot::Recovering;
                Err(error)
            }
        }
    }
}
