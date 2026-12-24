//! Lasting website permissions that count on all of a person's computers.
//!
//! "Always allow on example.com" can be given once for every computer that the
//! person has paired. The permission then travels as a record that the person's
//! device signed. This module takes such records in, keeps them, and tells
//! `AgentGrants` which rows they put in force here. It makes none itself.
//!
//! `cortexkit-fleet-guard` decides about the records: signatures, addresses,
//! replacements, removals and the pause after a restore. It keeps nothing and
//! asks nobody. The parts around it are:
//!
//! - [`rules`]: whether this version knows what a record allows, and which rows
//!   that gives.
//! - [`levels`]: what "Browse", "Edit" and "Full site access" mean in a record.
//! - [`store`]: the file, and the mark that stays out of backups.
//! - [`carrier`]: the calls to Connected Devices, which carries the records.
//! - [`operations`]: the calls that Connected Devices makes here.
//! - [`outbox`]: sends the answers and the removals until they are taken over.
//!
//! **Every change has one order:** a step of the library, save the file, publish
//! the rows, and only then reply or report. A save that fails changes nothing.

mod carrier;
mod levels;
pub(crate) mod operations;
mod outbox;
mod removal;
mod rules;
mod store;
#[cfg(test)]
mod tests;

pub(crate) use carrier::ConnectedDevices;
#[cfg(not(test))]
pub(crate) use outbox::start;
pub(crate) use removal::{EverywhereRequest, RemovalRecord};
pub(crate) use store::{Unusable, FILE, FORMAT};

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use cortexkit_fleet_guard::{Answer, Env, Guard, InEffect, Mark, Refusal, State, Step};

use crate::agent_grants::{AgentGrantStoreError, AgentGrants};
use crate::deleted_fonso::Counts;
use carrier::{Book, Carrier, Group};
use rules::Website;
use store::{Computer, Place, RequestedRemoval, Saved};

/// The signed records of this computer. The default keeps them in memory only,
/// for tests and probes that must not touch the person's data.
#[derive(Default)]
pub(crate) struct Fleet {
    /// Held for a whole step, the save included, so that there is one at a time.
    /// Taken before every lock of `AgentGrants`.
    records: Mutex<Records>,
    carrier: OnceLock<Arc<dyn Carrier>>,
    /// Wakes the task that talks to Connected Devices.
    work: tokio::sync::Notify,
    /// The running number of the reports since this start.
    reports: AtomicU64,
    /// One of the `HEALTH_` values. Health must not wait for a step.
    health: AtomicU8,
}

const HEALTH_FINE: u8 = 0;
const HEALTH_UNREADABLE: u8 = 1;
const HEALTH_NEWER: u8 = 2;
const HEALTH_NEARLY_FULL: u8 = 3;

#[derive(Default)]
struct Records {
    place: Option<Place>,
    /// `None` until something had to be saved. A computer that shares nothing
    /// never gets the file.
    saved: Option<Saved>,
    unusable: Option<Unusable>,
    /// Whether the library has looked at the records in this start. Until then
    /// none of them counts.
    opened: bool,
    /// What the mark file says.
    mark: Option<Mark>,
    /// Answers that Connected Devices hasn't taken over, by record.
    answers: BTreeMap<String, Answer>,
    /// Records were looked at while the keys couldn't be read, and some of them
    /// wait for those.
    keys_missing: bool,
    /// When Connected Devices was last asked to deliver everything again.
    asked_for_all: Option<tokio::time::Instant>,
}

/// What is known about the keys when a step begins.
#[derive(Clone, Copy)]
enum Keys<'a> {
    Read(&'a Book),
    /// Nobody answered, or this step doesn't need them.
    Without,
}

/// Why a step did nothing.
#[derive(Debug)]
pub(crate) enum Problem {
    Unusable(Unusable),
    /// It was never learned which computer this is.
    ConnectedDevicesSilent,
    NotSaved,
    Refused(Refusal),
}

impl From<Refusal> for Problem {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl Problem {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Unusable(_) => "shared_permissions_unreadable",
            Self::ConnectedDevicesSilent => "connected_devices_unavailable",
            Self::NotSaved => "shared_permissions_not_saved",
            Self::Refused(refusal) => refusal.code(),
        }
    }

    /// What happened and what to do next, for a person.
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Unusable(Unusable::Damaged) => "The permissions shared between your computers can't be read, so none of them applies here. Restart Browser and Computer Use. If that doesn't help, keep the file fleet-permissions.json as it is and ask for help.",
            Self::Unusable(Unusable::Newer) => "A newer version of Browser and Computer Use saved the permissions shared between your computers, so none of them applies here. Update Browser and Computer Use.",
            Self::ConnectedDevicesSilent => "Connected Devices didn't answer, so it isn't known which computers share permissions. Try again in a moment.",
            Self::NotSaved => "The change to the shared permissions couldn't be saved, so nothing was changed. Check that the disk has free space, then try again.",
            Self::Refused(refusal) => match refusal {
                Refusal::NoCurrentFleet => "This computer shares no permissions, because it isn't in a group with other computers. Pair it with another computer, then try again.",
                Refusal::FleetMismatch => "This permission belongs to another group of computers than the one this computer is in. Try again when this computer is in that group.",
                Refusal::RecordUnsettled => "Another permission with the same id still waits for its check. Try again later.",
                Refusal::StateFull => "There is no room for another shared permission on this computer. Remove shared permissions that you no longer need, then try again.",
                Refusal::CursorInvalid => "This list has no such position. Start again from the beginning.",
                _ => "This computer can't use this permission, and trying again won't help.",
            },
        }
    }
}

impl Fleet {
    /// The person's own file and mark.
    pub(crate) fn production() -> Self {
        let Some(data_home) = cerebellum_core::platform_dirs::data_home() else {
            return Self::default();
        };
        let exclusion = cfg!(target_os = "macos").then(|| {
            Box::<crate::login_capture::Tmutil>::default()
                as Box<dyn crate::login_capture::BackupExclusion>
        });
        Self::open(
            &cerebellum_core::format_floor::module_directory(&data_home),
            exclusion,
        )
    }

    pub(crate) fn open(
        module: &Path,
        exclusion: Option<Box<dyn crate::login_capture::BackupExclusion>>,
    ) -> Self {
        let place = Place::new(module, exclusion);
        let mut records = Records {
            mark: place.load_mark(),
            ..Records::default()
        };
        let mut health = HEALTH_FINE;
        match place.load() {
            Ok(saved) => records.saved = saved,
            Err(unusable) => {
                records.unusable = Some(unusable);
                health = match unusable {
                    Unusable::Damaged => HEALTH_UNREADABLE,
                    Unusable::Newer => HEALTH_NEWER,
                };
            }
        }
        records.place = Some(place);
        Self {
            records: Mutex::new(records),
            health: AtomicU8::new(health),
            ..Self::default()
        }
    }

    pub(crate) fn set_carrier(&self, carrier: Arc<dyn Carrier>) {
        let _ = self.carrier.set(carrier);
    }

    /// Another step can hold the lock while it saves. While an async caller waits
    /// for it, the other tasks of its runtime thread go on elsewhere.
    fn records(&self) -> MutexGuard<'_, Records> {
        crate::journal::off_worker(|| self.records.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// What `ck health` says when something is wrong. Never waits.
    pub(crate) fn health_message(&self) -> Option<&'static str> {
        match self.health.load(Ordering::Acquire) {
            HEALTH_UNREADABLE => Some(Problem::Unusable(Unusable::Damaged).message()),
            HEALTH_NEWER => Some(Problem::Unusable(Unusable::Newer).message()),
            HEALTH_NEARLY_FULL => Some("The room for permissions shared between your computers is nearly full. Remove shared permissions that you no longer need."),
            _ => None,
        }
    }

    /// Whether there are shared permissions that can't be read. None of them
    /// counts, and a list has to say that it's incomplete.
    pub(crate) fn unreadable(&self) -> bool {
        matches!(
            self.health.load(Ordering::Acquire),
            HEALTH_UNREADABLE | HEALTH_NEWER
        )
    }

    async fn read_book(&self) -> Option<Book> {
        let reply = self
            .carrier
            .get()?
            .call(carrier::KEY_BOOK, serde_json::json!({}))
            .await
            .ok()?;
        Book::decode(&reply)
    }

    /// Whether no step can name this computer without asking first.
    fn computer_unknown(&self) -> bool {
        let records = self.records();
        records.saved.is_none() && records.unusable.is_none()
    }
}

/// One step, or several that are saved together. Nothing outside sees any of it
/// before [`AgentGrants::fleet_step`] has saved it.
struct Work<'a> {
    guard: Guard<Website<'a>>,
    env: Env<'a>,
    state: State,
    in_effect: Option<InEffect>,
    answers: Vec<Answer>,
    /// Removals on all computers that were asked for before, and new ones.
    earlier_requests: Vec<RequestedRemoval>,
    requested: Vec<RequestedRemoval>,
    looked_without_keys: bool,
    random_failed: &'a Cell<bool>,
}

/// Fills `bytes`. The library can't be told that this failed, so the step is
/// thrown away afterwards.
fn random<'a>(failed: &'a Cell<bool>) -> impl FnMut(&mut [u8]) + 'a {
    move |bytes| {
        if getrandom::getrandom(bytes).is_err() {
            failed.set(true);
        }
    }
}

impl Work<'_> {
    fn take<T>(&mut self, step: Step<T>) -> T {
        if let Some(state) = step.state {
            self.state = state;
        }
        if let Some(in_effect) = step.in_effect {
            self.in_effect = Some(in_effect);
        }
        for answer in step.answers {
            self.answers
                .retain(|earlier| earlier.record_id != answer.record_id);
            self.answers.push(answer);
        }
        step.reply
    }

    fn opened(&mut self, mark: Option<&Mark>) {
        let step = self.guard.opened(
            &self.state,
            mark,
            &self.env,
            &mut random(self.random_failed),
        );
        self.looked_without_keys |= self.env.keys.is_none();
        self.take(step);
    }

    fn recheck(&mut self) {
        let step = self.guard.recheck(&self.state, &self.env);
        self.looked_without_keys |= self.env.keys.is_none();
        self.take(step);
    }

    /// These calls mean nothing on a computer that is in no group.
    fn in_a_group(&self) -> Result<(), Refusal> {
        match self.env.fleet_id {
            Some(_) => Ok(()),
            None => Err(Refusal::NoCurrentFleet),
        }
    }
}

impl AgentGrants {
    /// Use these records, and put the rows of those that count in force.
    pub(crate) fn with_fleet(mut self, fleet: Fleet) -> Self {
        self.fleet = fleet;
        if self.fleet.records().saved.is_some() {
            // Works without asking anybody: what was proven once stays proven. If
            // the result can't be saved, nothing counts, and the outbox tries again.
            let _ = self.fleet_step(Keys::Without, |_| Ok(()));
        }
        self
    }

    /// Run `run` on the current records, save, and put the result in force.
    ///
    /// Returns what `run` replied and the ids of rows that are gone but still in
    /// use. A refusal keeps what the step learned before it, for example that the
    /// records have to pause, but nothing of the refused change.
    fn fleet_step<T>(
        &self,
        keys: Keys<'_>,
        run: impl FnOnce(&mut Work<'_>) -> Result<T, Refusal>,
    ) -> Result<(T, Vec<String>), Problem> {
        crate::journal::off_worker(|| {
            let mut records = self.fleet.records();
            self.fleet_step_locked(&mut records, keys, run)
        })
    }

    fn fleet_step_locked<T>(
        &self,
        records: &mut Records,
        keys: Keys<'_>,
        run: impl FnOnce(&mut Work<'_>) -> Result<T, Refusal>,
    ) -> Result<(T, Vec<String>), Problem> {
        if let Some(unusable) = records.unusable {
            return Err(Problem::Unusable(unusable));
        }
        let known = records.saved.as_ref().map(|saved| &saved.computer);
        let computer = computer_now(known, keys).ok_or(Problem::ConnectedDevicesSilent)?;
        if records.saved.is_none() && computer.fleet_id.is_none() {
            // Nothing is shared here, so nothing is written either.
            return Err(Refusal::NoCurrentFleet.into());
        }
        let moved = known.is_some_and(|known| *known != computer);
        let before = records
            .saved
            .clone()
            .unwrap_or_else(|| Saved::new(computer.clone()));
        let failed = Cell::new(false);
        let env = Env::new(
            computer.fleet_id.as_deref(),
            &computer.id,
            match keys {
                Keys::Read(book) => Some(book),
                Keys::Without => None,
            },
            self.now_ms(),
        );
        let mut work = Work {
            guard: Guard::new(Website::new(&self.ended)),
            env,
            state: before.state.clone(),
            in_effect: None,
            answers: Vec::new(),
            earlier_requests: before.requested_removals.clone(),
            requested: Vec::new(),
            looked_without_keys: false,
            random_failed: &failed,
        };
        if !records.opened {
            work.opened(records.mark.as_ref());
        } else if moved || (env.keys.is_some() && records.keys_missing) {
            work.recheck();
        }
        let before_run = (
            work.state.clone(),
            work.in_effect.clone(),
            work.answers.clone(),
        );
        let reply = run(&mut work);
        if reply.is_err() {
            (work.state, work.in_effect, work.answers) = before_run;
            work.requested.clear();
        }
        if failed.get() {
            return Err(Problem::NotSaved);
        }
        let stopped = self.save_and_publish(records, before, computer.clone(), work)?;
        Ok((reply?, stopped))
    }

    fn save_and_publish(
        &self,
        records: &mut Records,
        before: Saved,
        computer: Computer,
        work: Work<'_>,
    ) -> Result<Vec<String>, Problem> {
        let machine = self.machine_uuid().map(str::to_owned);
        let rows = work.in_effect.as_ref().map(|in_effect| {
            machine.map_or_else(Vec::new, |machine| {
                work.guard.rules().rows(in_effect, &machine)
            })
        });
        let changed = records.saved.is_none()
            || before.state != work.state
            || before.computer != computer
            || !work.requested.is_empty();
        if changed {
            let mut next = before;
            next.computer = computer;
            next.state = work.state;
            if let Some(in_effect) = &work.in_effect {
                next.in_effect = serde_json::to_value(in_effect).map_err(|_| Problem::NotSaved)?;
            }
            next.requested_removals.extend(work.requested);
            next.forget_old_requests(self.now_ms());
            if let Some(place) = &records.place {
                place.save(&next).map_err(|_| Problem::NotSaved)?;
            }
            records.saved = Some(next);
        }
        let stopped = rows.map_or_else(Vec::new, |rows| self.publish_shared(rows));
        if changed || !records.opened {
            self.save_mark(records);
        }
        records.opened = true;
        for answer in work.answers {
            records.answers.insert(answer.record_id.clone(), answer);
        }
        if let Some(saved) = &records.saved {
            let usage = saved.state.usage();
            records.keys_missing = work.env.keys.is_none()
                && usage.unverified.records > 0
                && (work.looked_without_keys || records.keys_missing);
            let nearly_full = [usage.grants, usage.removals, usage.unverified]
                .iter()
                .any(|part| {
                    part.records >= part.max_records / 4 * 3 || part.bytes >= part.max_bytes / 4 * 3
                });
            self.fleet.health.store(
                if nearly_full {
                    HEALTH_NEARLY_FULL
                } else {
                    HEALTH_FINE
                },
                Ordering::Release,
            );
        }
        Ok(stopped)
    }

    /// The mark follows the state. A failure isn't one of the step: it only makes
    /// the next start pause, and the next change tries again.
    fn save_mark(&self, records: &mut Records) {
        let mark = records.saved.as_ref().and_then(|saved| saved.state.mark());
        if let (Some(place), Some(next)) = (&records.place, &mark) {
            if records.mark.as_ref() != Some(next) {
                records.mark = place.save_mark(next).is_ok().then(|| next.clone());
            }
        }
    }

    /// Look at every record again after a Fonso was deleted. Its records are then
    /// refused for good, so they can't come back into force.
    pub(crate) fn drop_shared_of_ended(
        &self,
        agent: &str,
        counts: &mut Counts,
    ) -> Result<(), AgentGrantStoreError> {
        let before = self.shared_count(agent);
        if self.fleet.computer_unknown() {
            return Ok(());
        }
        match self.fleet_step(Keys::Without, |work| {
            work.recheck();
            Ok(())
        }) {
            Ok(_) => {
                self.fleet.work.notify_one();
                counts.add(
                    "shared_permissions",
                    before.saturating_sub(self.shared_count(agent)),
                );
                Ok(())
            }
            // A file that can't be read allows nothing. If it can be read again,
            // the Fonso is still known to be deleted.
            Err(Problem::Unusable(_) | Problem::Refused(_) | Problem::ConnectedDevicesSilent) => {
                Ok(())
            }
            Err(problem @ Problem::NotSaved) => Err(AgentGrantStoreError::WriteFailed {
                detail: problem.message().into(),
            }),
        }
    }
}

/// This computer and its group: what the key book says, and for what it doesn't
/// say, what was known before.
fn computer_now(known: Option<&Computer>, keys: Keys<'_>) -> Option<Computer> {
    let Keys::Read(book) = keys else {
        return known.cloned();
    };
    Some(Computer {
        id: book
            .computer_id
            .clone()
            .or_else(|| known.map(|known| known.id.clone()))?,
        fleet_id: match &book.group {
            Group::In(id) => Some(id.clone()),
            Group::None => None,
            Group::NotSaid => known?.fleet_id.clone(),
        },
    })
}
