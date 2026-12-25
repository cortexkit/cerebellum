//! Lasting permissions that count on all of a person's computers, and what the
//! person doesn't allow on any of them.
//!
//! "Always allow on example.com", and in Apple Mail "Always allow emails to …" and
//! "Don't allow", can be given once for every computer that the person has paired.
//! The answer then travels as a record that a device of the person signed. This
//! module takes such records in, keeps them, and publishes what they put in force
//! here: website permissions to `AgentGrants`, and everything about Apple Mail to
//! the store of the email rules. It makes none itself.
//!
//! `cortexkit-fleet-guard` decides about the records: signatures, addresses,
//! replacements, removals and the pause after a restore. It keeps nothing and
//! asks nobody. The parts around it are:
//!
//! - [`rules`]: whether this version knows what a record allows, and which rows
//!   that gives.
//! - [`levels`]: what "Browse", "Edit" and "Full site access" mean in a record.
//! - [`mail`]: the same for "Always allow emails to …".
//! - [`store`]: the file, and the mark that stays out of backups.
//! - [`carrier`]: the calls to Connected Devices, which carries the records.
//! - [`operations`]: the calls that Connected Devices makes here.
//! - [`outbox`]: sends the answers and the removals until they are taken over.
//!
//! **Every change has one order:** a step of the library, save the file, publish
//! in both places, and only then reply or report. A save that fails changes neither
//! of them.
//!
//! **While the file is there and can't be read, no record counts,** and the Fonso
//! asks about websites as if there were none. That is the safe side for a
//! permission, but not for a "Don't allow", which may be in there too. So Apple Mail
//! sends no email and no reply meanwhile, as when the file of the email rules can't
//! be read. The same holds from a start on until the records were looked at and
//! saved. Without a file nothing was ever shared, and nothing changes.
//!
//! **Locks** are always taken in this order:
//!
//! 1. The state of `email_rules::Store`. It's an async lock, and a send holds it from
//!    its last check until Mail's call is registered. A step that has it knows every
//!    send that an earlier permission let go, and none can pass a check in between.
//! 2. [`Fleet::records`], for the whole step with its save.
//! 3. The locks of `AgentGrants`, for the moment in which the rows are replaced.
//!
//! Nobody may wait for an earlier one while holding a later one. A step is therefore
//! async up to the first lock and never waits for anything but the disk afterwards.
//! An email that was being handed to Mail is waited for only once all of them are
//! released.

mod carrier;
mod levels;
mod mail;
pub(crate) mod operations;
mod outbox;
mod removal;
mod rules;
mod store;
#[cfg(test)]
pub(crate) mod tests;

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
use crate::email_rules::shared::{Publisher, Shared, SharedRules};
use crate::email_rules::Store as EmailRules;
use crate::mail_handoffs::Settlement;
use carrier::{Book, Carrier, Group};
use rules::Known;
use store::{Computer, Place, RequestedRemoval, Saved};

/// The signed records of this computer. The default keeps them in memory only,
/// for tests and probes that must not touch the person's data.
#[derive(Default)]
pub(crate) struct Fleet {
    /// Held for a whole step, the save included, so that there is one at a time.
    /// The module's description has the order of the locks.
    records: Mutex<Records>,
    /// Where the part for Apple Mail is published. Set before the first step.
    mail: OnceLock<SharedRules>,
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
const HEALTH_DENY_NOT_APPLIED: u8 = 4;
const HEALTH_NOT_OPENED: u8 = 5;
const HEALTH_PAUSED: u8 = 6;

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
    /// Whether a step in this start had the key book. It also says which group this
    /// computer is in now.
    book_read: bool,
    /// The key book was read, there is no file, and this computer is in no group. So
    /// it holds no shared permission, whatever the mark says.
    nothing_shared: bool,
    /// A "Don't allow" is in force that this version doesn't apply.
    deny_not_applied: bool,
    /// A permission is there that doesn't count until every removal was delivered.
    some_paused: bool,
    /// When Connected Devices was last asked to deliver everything again.
    asked_for_all: Option<tokio::time::Instant>,
}

impl Records {
    /// Whether there are records, or were some, that the library hasn't looked at
    /// yet in this start.
    fn unopened(&self) -> bool {
        !self.opened && !self.nothing_shared && (self.saved.is_some() || self.mark.is_some())
    }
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
    /// The first look at the records in this start couldn't be saved.
    NotOpened,
    Refused(Refusal),
    /// A removal was refused, so the permission still counts.
    NotRemoved(Refusal),
    /// A shared "Don't allow" ends only when a device of the person signs that.
    LiftRequired,
    /// The removal is saved, but an email that relied on the permission is still
    /// being handed to Mail.
    SendOutstanding,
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
            Self::NotSaved | Self::NotOpened => "shared_permissions_not_saved",
            Self::Refused(refusal) | Self::NotRemoved(refusal) => refusal.code(),
            Self::LiftRequired => "lift_required",
            Self::SendOutstanding => "save_unconfirmed",
        }
    }

    /// What happened and what to do next, for a person.
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Unusable(Unusable::Damaged) if cfg!(target_os = "macos") => "The permissions shared between your computers can't be read, so none of them applies here, and your Fonsos can't send emails with Apple Mail. Restart Browser and Computer Use. If that doesn't help, keep the file fleet-permissions.json as it is and ask for help.",
            Self::Unusable(Unusable::Newer) if cfg!(target_os = "macos") => "A newer version of Browser and Computer Use saved the permissions shared between your computers, so none of them applies here, and your Fonsos can't send emails with Apple Mail. Update Browser and Computer Use.",
            Self::Unusable(Unusable::Damaged) => "The permissions shared between your computers can't be read, so none of them applies here. Restart Browser and Computer Use. If that doesn't help, keep the file fleet-permissions.json as it is and ask for help.",
            Self::Unusable(Unusable::Newer) => "A newer version of Browser and Computer Use saved the permissions shared between your computers, so none of them applies here. Update Browser and Computer Use.",
            Self::ConnectedDevicesSilent => "Connected Devices didn't answer, so it isn't known which computers share permissions. Try again in a moment.",
            Self::NotSaved => "The change to the shared permissions couldn't be saved, so nothing was changed. Check that the disk has free space, then try again.",
            Self::NotOpened if cfg!(target_os = "macos") => "The permissions shared between your computers couldn't be saved at the start, so none of them applies here, and your Fonsos can't send emails with Apple Mail. Check that the disk has free space. Saving is tried again by itself.",
            Self::NotOpened => "The permissions shared between your computers couldn't be saved at the start, so none of them applies here. Check that the disk has free space. Saving is tried again by itself.",
            Self::LiftRequired => "This \"Don't allow\" counts on several of your computers. Choose \"Allow again\" for it on the Permissions page and confirm that it's you.",
            Self::SendOutstanding => "The permission is removed. Apple Mail may still finish an email that was already handed to it.",
            Self::Refused(refusal) => match refusal {
                Refusal::NoCurrentFleet => "This computer shares no permissions, because it isn't in a group with other computers. Pair it with another computer, then try again.",
                Refusal::FleetMismatch => "This permission belongs to another group of computers than the one this computer is in. Try again when this computer is in that group.",
                Refusal::RecordUnsettled => "Another permission with the same id still waits for its check. Try again later.",
                Refusal::StateFull => "There is no more room on this computer for changes to shared permissions. What counted before still counts. Removing permissions frees no room, so ask for help.",
                Refusal::CursorInvalid => "This list has no such position. Start again from the beginning.",
                _ => "This computer can't use this permission, and trying again won't help.",
            },
            Self::NotRemoved(refusal) => match refusal {
                Refusal::StateFull => "There is no room to save this removal, so the permission still counts. Removing other permissions frees no room. Ask for help.",
                _ => "This removal was refused, so the permission still counts. Trying again won't help. Ask for help.",
            },
        }
    }

    /// Why no email leaves, for the Fonso that wanted to send one.
    fn no_email_leaves(&self) -> &'static str {
        match self {
            Self::Unusable(Unusable::Newer) => "No email was sent. A newer version of Browser and Computer Use saved which emails the person doesn't allow, and this version can't read that. Tell the person to update Browser and Computer Use.",
            Self::Unusable(Unusable::Damaged) => "No email was sent, because it can't be read which emails the person doesn't allow. Tell the person to restart Browser and Computer Use. If that doesn't help, the person should keep the file fleet-permissions.json as it is and ask for help.",
            _ => "No email was sent, because the start of Browser and Computer Use couldn't save which emails the person doesn't allow. Try again in a minute. If it fails again, tell the person that the disk may be full.",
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
            Ok(saved) => {
                if saved.is_some() {
                    health = HEALTH_NOT_OPENED;
                }
                records.saved = saved;
            }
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
            HEALTH_DENY_NOT_APPLIED => Some("A \"Don't allow\" that you gave for several computers isn't applied on this computer, because this version of Browser and Computer Use can't apply it: update Browser and Computer Use."),
            HEALTH_NOT_OPENED => Some(Problem::NotOpened.message()),
            HEALTH_PAUSED => Some("Permissions shared between your computers don't count here at the moment, so your Fonsos ask again. They count again by themselves once Connected Devices has delivered every removal. If this lasts longer than a few minutes, check that this computer is online."),
            HEALTH_NEARLY_FULL => Some("The room for changes to the permissions shared between your computers is nearly full. Removing permissions frees no room, so ask for help before it's full."),
            _ => None,
        }
    }

    /// Why it can't be said which shared permissions there are. None of them counts
    /// then, a list has to say that it's incomplete, and nobody may be told that one
    /// of them isn't there: it can count again later.
    pub(crate) fn unknown(&self) -> Option<Problem> {
        let records = self.records();
        match records.unusable {
            Some(unusable) => Some(Problem::Unusable(unusable)),
            None if !records.unopened() => None,
            None if records.saved.is_some() => Some(Problem::NotOpened),
            None => Some(Problem::ConnectedDevicesSilent),
        }
    }

    /// Publish the part for Apple Mail to this store. Only the first store counts,
    /// because what was published before stays in it.
    pub(crate) fn publish_mail_to(&self, rules: &EmailRules) {
        let _ = self.mail.set(rules.shared_rules());
    }

    fn mail(&self) -> &SharedRules {
        self.mail.get_or_init(SharedRules::default)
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
    guard: Guard<Known<'a>>,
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

/// A step that was saved and is in force.
struct Stepped<T> {
    reply: T,
    /// The ids of website rows that are gone but still in use.
    stopped: Vec<String>,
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

    /// When a "Don't allow" was signed. `None` for one that has no signed form yet.
    fn signed_at_ms(&self, id: &str) -> Option<u64> {
        let record = self.guard.record(&self.state, id, &self.env)?;
        let container: serde_json::Value = serde_json::from_slice(&record.container).ok()?;
        container["record"]["issued_at_ms"].as_u64()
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
    /// Use these records, and put in force what counts: websites here, and the part
    /// for Apple Mail in `rules`.
    pub(crate) fn with_fleet(mut self, fleet: Fleet, rules: &EmailRules) -> Self {
        self.fleet = fleet;
        self.fleet.publish_mail_to(rules);
        let mut mail = self
            .fleet
            .mail()
            .lock_at_start()
            .expect("nobody uses the email rules before the module has started");
        let mut records = self.fleet.records();
        if let Some(unusable) = records.unusable {
            mail.hold_back(Problem::Unusable(unusable).no_email_leaves());
        } else if records.saved.is_some() {
            mail.hold_back(Problem::NotSaved.no_email_leaves());
            // Works without asking anybody: what was proven once stays proven. If
            // the result can't be saved, nothing counts, no email leaves, and the
            // outbox tries again.
            let _ = self.fleet_step_locked(&mut mail, &mut records, Keys::Without, |_| Ok(()));
        }
        drop(records);
        drop(mail);
        self
    }

    /// Run `run` on the current records, save, and put the result in force.
    ///
    /// A refusal keeps what the step learned before it, for example that the records
    /// have to pause, but nothing of the refused change.
    async fn fleet_step<T>(
        &self,
        keys: Keys<'_>,
        run: impl FnOnce(&mut Work<'_>) -> Result<T, Refusal>,
    ) -> Result<Stepped<T>, Problem> {
        // The email rules first, then the records. See the module's description.
        let mut mail = self.fleet.mail().lock().await;
        crate::journal::off_worker(|| {
            let mut records = self.fleet.records();
            self.fleet_step_locked(&mut mail, &mut records, keys, run)
        })
    }

    fn fleet_step_locked<T>(
        &self,
        mail: &mut Publisher<'_>,
        records: &mut Records,
        keys: Keys<'_>,
        run: impl FnOnce(&mut Work<'_>) -> Result<T, Refusal>,
    ) -> Result<Stepped<T>, Problem> {
        if let Some(unusable) = records.unusable {
            return Err(Problem::Unusable(unusable));
        }
        let known = records.saved.as_ref().map(|saved| &saved.computer);
        let computer = computer_now(known, keys).ok_or(Problem::ConnectedDevicesSilent)?;
        if records.saved.is_none() && computer.fleet_id.is_none() {
            // Nothing is shared here, so nothing is written either.
            records.nothing_shared = matches!(keys, Keys::Read(_));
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
            guard: Guard::new(Known::new(&self.ended)),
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
        let stopped = self.save_and_publish(mail, records, before, computer.clone(), work)?;
        Ok(Stepped {
            reply: reply?,
            stopped,
        })
    }

    fn save_and_publish(
        &self,
        mail: &mut Publisher<'_>,
        records: &mut Records,
        before: Saved,
        computer: Computer,
        work: Work<'_>,
    ) -> Result<Vec<String>, Problem> {
        let published = work.in_effect.as_ref().map(|in_effect| {
            let (websites, allows) = work.guard.rules().rows(in_effect, self.machine_uuid());
            let denied_at_ms = |id: &str| work.signed_at_ms(id);
            (websites, Shared::new(allows, in_effect, denied_at_ms))
        });
        let deny_not_applied = work.in_effect.as_ref().map(mail::some_deny_is_not_applied);
        let some_paused = work
            .in_effect
            .as_ref()
            .map(|in_effect| in_effect.rows.iter().any(|row| row.paused));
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
        // From here on nothing can fail, so what is allowed for websites and what is
        // allowed for Apple Mail always come from the same records.
        let stopped = published.map_or_else(Vec::new, |(websites, shared)| {
            mail.publish(shared);
            self.publish_shared(websites)
        });
        if let Some(not_applied) = deny_not_applied {
            records.deny_not_applied = not_applied;
        }
        if let Some(some_paused) = some_paused {
            records.some_paused = some_paused;
        }
        records.book_read |= work.env.keys.is_some();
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
            let nearly_full = [usage.grants, usage.removals, usage.denies, usage.unverified]
                .iter()
                .any(|part| {
                    part.records >= part.max_records / 4 * 3 || part.bytes >= part.max_bytes / 4 * 3
                });
            self.fleet.health.store(
                if records.deny_not_applied {
                    HEALTH_DENY_NOT_APPLIED
                } else if records.some_paused {
                    HEALTH_PAUSED
                } else if nearly_full {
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

    /// Wait for the emails that were handed to Mail before a removal or a "Don't
    /// allow" stopped them. `false` when Mail may still send one of them: then
    /// nobody may be told yet that it can't happen any more.
    async fn withdrawn_sends_ended(&self) -> bool {
        let sends = self.fleet.mail().lock().await.withdrawn_sends();
        sends.wait().await == Settlement::Settled
    }

    /// Look at every record again after a Fonso was deleted. Its records are then
    /// refused for good, so they can't come back into force.
    pub(crate) async fn drop_shared_of_ended(
        &self,
        agent: &str,
        counts: &mut Counts,
    ) -> Result<(), AgentGrantStoreError> {
        let count =
            || async { self.shared_count(agent) + self.fleet.mail().lock().await.count_of(agent) };
        let before = count().await;
        if self.fleet.computer_unknown() {
            return Ok(());
        }
        let step = self.fleet_step(Keys::Without, |work| {
            work.recheck();
            Ok(())
        });
        match step.await {
            Ok(_) => {
                self.fleet.work.notify_one();
                counts.add("shared_permissions", before.saturating_sub(count().await));
                Ok(())
            }
            // A file that can't be read allows nothing. If it can be read again,
            // the Fonso is still known to be deleted.
            Err(Problem::Unusable(_) | Problem::Refused(_) | Problem::ConnectedDevicesSilent) => {
                Ok(())
            }
            Err(problem) => Err(AgentGrantStoreError::WriteFailed {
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
