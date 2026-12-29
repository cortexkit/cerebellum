//! Lasting permissions that count on all of a person's computers, and what the
//! person doesn't allow on any of them.
//!
//! "Always allow on example.com and its subdomains", and in Apple Mail "Send, and always
//! allow … to email …" and "Don't allow", can be given once for every computer that the
//! person has paired.
//! The answer then travels as a record that a device of the person signed. This
//! module takes such records in, keeps them, and publishes what they put in force
//! here: website permissions to `AgentGrants`, and everything about Apple Mail to
//! the store of the email rules. It also builds the ones that a card about websites or
//! about an email offers, and nobody but the person's device can sign them.
//!
//! `cortexkit-fleet-guard` decides about the records: signatures, addresses,
//! replacements, removals and the pause after a restore. It keeps nothing and
//! asks nobody. The parts around it are:
//!
//! - [`rules`]: whether this version knows what a record allows, and which rows
//!   that gives.
//! - [`levels`]: what "Browse", "Edit" and "Full site access" mean in a record.
//! - [`mail`]: the same for "Send, and always allow … to email …".
//! - [`offer`]: the record behind a lasting choice of a card about websites, and its
//!   answer.
//! - [`stand_in`]: what counts for 30 minutes while such a record can't count yet.
//! - [`email_card`]: the same for the card about one email.
//! - [`store`]: the file, and the mark that no copy of it can stand for.
//! - [`carrier`]: the calls to Connected Devices, which carries the records.
//! - [`key_book`]: which keys count and which group this computer is in, watched for
//!   as long as the module runs.
//! - [`approvals`]: whether a mere tap may allow something on this computer.
//! - [`operations`]: the calls that Connected Devices makes here.
//! - [`outbox`]: sends the answers and the removals until they are taken over.
//! - [`health`]: what health says about all of it.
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
//! saved. Without a file nothing was ever shared, and nothing changes, unless the
//! mark or the email rules say that there was one. Then no email leaves until the key
//! book was read.
//!
//! **A removal is never answered with "not found" while the state holds a permission that
//! can count,** also when no list shows it. One that this computer can't write now,
//! because it isn't in the group of the permission, is kept as a wish in the file and
//! carried out in the first step after it's back. If the person asked for a removal on all
//! computers, the request is confirmed only then, because until then the others still have
//! the permission. While the records pause, the state may lack permissions, too, so one that
//! it doesn't hold is answered with [`Problem::CatchingUp`] and not with "not found".
//!
//! **While the records pause,** a "Don't allow" may be missing just as a removal may.
//! So no permission to send emails counts then, not even one of this computer alone:
//! each email asks. Websites have no shared "Don't allow", so there only the shared
//! permissions pause.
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
//! async up to the first lock and never waits for anything but the disk afterwards. The
//! proof that the mark's folder stays out of backups starts other programs, so it's done
//! without any of them.
//! An email that was being handed to Mail is waited for only once all of them are
//! released.

mod approvals;
mod carrier;
#[allow(dead_code, reason = "Send runs on macOS and in reviewed worker tests")]
mod email_card;
mod health;
mod key_book;
mod levels;
mod mail;
mod offer;
pub(crate) mod operations;
mod outbox;
mod removal;
mod rules;
mod stand_in;
mod store;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use approvals::RunningApprovals;
pub(crate) use carrier::ConnectedDevices;
#[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
pub(crate) use email_card::{EnclosedMail, MailChoice};
pub(crate) use health::sentence_of;
pub(crate) use offer::Enclosed;
#[cfg(not(test))]
pub(crate) use outbox::start;
pub(crate) use removal::{EverywhereRequest, RemovalRecord};
pub(crate) use rules::{WebsiteChoice, BROWSER, BROWSER_NAME};
pub(crate) use stand_in::{SignedPermission, SignedRow};
pub(crate) use store::{Unusable, FILE, FORMAT};

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicU16, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use cortexkit_fleet_guard::cortexkit_fleet_records::result::State as AnswerState;
use cortexkit_fleet_guard::{
    Answer, CarrierBook, Env, Guard, InEffect, Mark, Refusal, State, Step, Tap,
};

use crate::agent_grants::shared_rows::{RecordOf, SharedRow};
use crate::agent_grants::{AgentGrantStoreError, AgentGrants};
use crate::deleted_fonso::Counts;
use crate::email_rules::shared::{Publisher, Shared, SharedRules};
use crate::email_rules::Store as EmailRules;
use crate::mail_handoffs::Settlement;
use approvals::Approvals;
use carrier::Carrier;
use health::Trouble;
use rules::Known;
use store::{Computer, MarkFolder, Place, RequestedRemoval, Saved, WishedRemoval};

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
    approvals: OnceLock<Arc<dyn Approvals>>,
    /// Wakes the task that talks to Connected Devices.
    work: tokio::sync::Notify,
    /// A caller that would have to ask only because this start hasn't heard
    /// which group it belongs to waits briefly for the first answer.
    first_book: tokio::sync::Notify,
    /// The folder of the mark. `None` for records in memory.
    mark_folder: Option<Arc<MarkFolder>>,
    /// Wakes the task that proves that the folder stays out of backups, because a mark
    /// couldn't be written without that.
    mark_waits: tokio::sync::Notify,
    /// Wakes the reader of removals when it has one to confirm that was carried out later
    /// than it was asked for.
    carried_out: tokio::sync::Notify,
    /// The running number of the reports since this start.
    reports: AtomicU64,
    /// Each [`Trouble`] that there is now. Health must not wait for a step.
    health: AtomicU16,
}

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
    #[cfg(test)]
    stop_after_save: bool,
    /// What the mark file says.
    mark: Option<Mark>,
    /// Whether the mark or the email rules said at the start that something was shared.
    something_was_shared: bool,
    /// The person brought the permissions back from a backup, which may lack later
    /// removals or refusals. The file says so until the pause for it is saved.
    restore_note: Option<std::path::PathBuf>,
    /// Answers that Connected Devices hasn't taken over, by record.
    answers: BTreeMap<String, Answer>,
    /// Which keys count and which group this computer is in, as Connected Devices last
    /// said. Every step takes both from here. A step holds on to the book while it
    /// changes everything else.
    book: Arc<CarrierBook>,
    /// Which computer the book is for. `None` until a message in this start named it.
    computer_id: Option<String>,
    /// Whether the group in `book` was ever said, in this start or before. Otherwise
    /// "none" means nothing.
    group_known: bool,
    current_group: bool,
    /// A message changed the book, and no saved step has looked at the records since.
    look_again: bool,
    /// Since when there is no key book. `None` while there is one, and before the first
    /// try to get it.
    no_book_since: Option<tokio::time::Instant>,
    /// Delivered removals and "Don't allow" that couldn't be saved, as they came.
    unsaved: Vec<Vec<u8>>,
    /// The last message had a device or a computer that this version can't check.
    signer_unread: bool,
    /// What a step uses that didn't ask Approvals: [`Tap::NeedsCheck`] if that was the
    /// last answer, so that what waits for the person goes on saying so. Never
    /// [`Tap::Allowed`]: only a new answer may let something count.
    tap: Tap,
    /// The website rows that count only once the person has confirmed them.
    waiting: Vec<SharedRow>,
    /// There is no file, and Connected Devices said that this computer is in no group.
    /// So it holds no shared permission, whatever the mark says.
    nothing_shared: bool,
    /// A "Don't allow" is in force that only a later version can read.
    deny_unread: bool,
    /// A "Don't allow" is in force that is about something else than sending with
    /// Apple Mail, so nothing here applies it.
    deny_without_effect: bool,
    /// There is a "Don't allow" of a group that this computer isn't in any more. So it
    /// doesn't count here.
    deny_of_another_group: bool,
    /// A record is dated ahead and counts only when its time has come.
    dated_ahead: bool,
    /// Removals or a "Don't allow" may be missing, so the library pauses everything.
    paused: bool,
    /// When Connected Devices was last asked to deliver everything again, or when the last
    /// delivery after that came. Asking begins the delivery anew, so a slow one would
    /// never reach its end if the time counted from the question.
    asked_for_all: Option<tokio::time::Instant>,
    /// The name of the last question for everything that Connected Devices took over, in
    /// this start and since this computer came into the group. It comes back with the answer.
    asked: Option<String>,
    /// A reply in flight belongs only to the same group, hold and watch.
    group_changes: u64,
    /// An unsaved change requires asking Connected Devices for all removals again.
    group_changed: bool,
}

impl Records {
    /// Whether there are records, or were some, that the library hasn't looked at
    /// yet in this start.
    fn unopened(&self) -> bool {
        !self.opened
            && !self.nothing_shared
            && (self.saved.is_some() || self.something_was_shared || self.restore_note.is_some())
    }

    fn acknowledge_restore(&mut self) {
        if let Some(note) = self.restore_note.take() {
            // If deletion fails, the next start treats the note as new and pauses again.
            let _ = std::fs::remove_file(note);
        }
    }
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
    /// The records pause, and it can't be said that a permission isn't there: Connected
    /// Devices may deliver it again before the pause ends.
    CatchingUp,
    /// A shared "Don't allow" ends only when a device of the person signs that.
    LiftRequired,
    /// The removal is saved, but it couldn't name every record that allows this
    /// permission. Another removal has to follow.
    StillCounts,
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
            Self::CatchingUp => "catching_up",
            Self::LiftRequired => "lift_required",
            Self::StillCounts | Self::SendOutstanding => "save_unconfirmed",
        }
    }

    /// What happened and what to do next, for a person.
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::Unusable(Unusable::Damaged) if cfg!(target_os = "macos") => "The permissions shared between your computers can't be read, so none of them applies here, and your Fonsos can't send emails with Apple Mail. Restart Browser and Computer Use with `ck module restart cerebellum`. If that doesn't help, keep the file fleet-permissions.json as it is and ask for help.",
            Self::Unusable(Unusable::Newer) if cfg!(target_os = "macos") => "A newer version of Browser and Computer Use saved the permissions shared between your computers, so none of them applies here, and your Fonsos can't send emails with Apple Mail. Update Browser and Computer Use.",
            Self::Unusable(Unusable::Damaged) => "The permissions shared between your computers can't be read, so none of them applies here. Restart Browser and Computer Use with `ck module restart cerebellum`. If that doesn't help, keep the file fleet-permissions.json as it is and ask for help.",
            Self::Unusable(Unusable::Newer) => "A newer version of Browser and Computer Use saved the permissions shared between your computers, so none of them applies here. Update Browser and Computer Use.",
            Self::ConnectedDevicesSilent => "Connected Devices didn't answer, so it isn't known which computers share permissions. Try again in a moment.",
            Self::NotSaved => "The change to the shared permissions couldn't be saved, so nothing was changed. Check that the disk has free space, then try again.",
            Self::NotOpened if cfg!(target_os = "macos") => "The permissions shared between your computers couldn't be saved at the start, so none of them applies here, and your Fonsos can't send emails with Apple Mail. Check that the disk has free space. Saving is tried again by itself.",
            Self::NotOpened => "The permissions shared between your computers couldn't be saved at the start, so none of them applies here. Check that the disk has free space. Saving is tried again by itself.",
            Self::CatchingUp => "This permission is on hold while this computer checks for changes. Revocation isn’t confirmed yet. Try again in a minute.",
            Self::LiftRequired => "This \"Don't allow\" counts on several of your computers. Choose \"Allow again\" for it on the Permissions page and confirm that it's you.",
            Self::StillCounts => "Only a part of this permission could be revoked at once, so it still counts. The rest is revoked by itself in a moment.",
            Self::SendOutstanding => "The permission is revoked. Apple Mail may still finish an email that was already handed to it.",
            Self::Refused(refusal) => match refusal {
                Refusal::NoCurrentFleet => "This computer shares no permissions, because it isn't in a group with other computers. Pair it with another computer, then try again.",
                Refusal::FleetMismatch => "This permission belongs to another group of computers than the one this computer is in. Try again when this computer is in that group.",
                Refusal::RecordUnsettled => "Another permission with the same id still waits for its check. Try again later.",
                Refusal::StateFull => "There is no more room on this computer for changes to shared permissions. What counted before still counts. Revoking permissions frees no room, so ask for help.",
                Refusal::CursorInvalid => "This list has no such position. Start again from the beginning.",
                Refusal::HoldUnknown => "This recovery is not active on this computer. Check the current group and recovery before trying again.",
                Refusal::SnapshotChanged => "The list changed during recovery. Read it again from the beginning.",
                _ => "This computer can't use this permission, and trying again won't help.",
            },
            Self::NotRemoved(refusal) => match refusal {
                Refusal::StateFull => "There is no room to save this, so the permission still counts. Revoking other permissions frees no room. Ask for help.",
                _ => "Revoking this permission was refused, so it still counts. Trying again won't help. Ask for help.",
            },
        }
    }

    /// Why no email leaves, for the Fonso that wanted to send one.
    fn no_email_leaves(&self) -> &'static str {
        match self {
            Self::Unusable(Unusable::Newer) => "No email was sent. A newer version of Browser and Computer Use saved which emails the person doesn't allow, and this version can't read that. Tell the person to update Browser and Computer Use.",
            Self::Unusable(Unusable::Damaged) => "No email was sent, because it can't be read which emails the person doesn't allow. Tell the person to restart Browser and Computer Use with `ck module restart cerebellum`. If that doesn't help, the person should keep the file fleet-permissions.json as it is and ask for help.",
            Self::ConnectedDevicesSilent => "No email was sent, because it isn't known at the moment which emails the person doesn't allow: the file with that is missing, and Connected Devices hasn't answered yet. Try again in a minute. If it fails again, tell the person to restart Connected Devices.",
            _ => "No email was sent, because the start of Browser and Computer Use couldn't save which emails the person doesn't allow. Try again in a minute. If it fails again, tell the person that the disk may be full.",
        }
    }
}

/// It stands beside the permissions, so an undo of the restore takes it away with them.
pub(crate) const RESTORED: &str = "permissions-restored.json";

/// Write down that the permissions in `module` come from a backup. They pause until
/// Connected Devices has delivered what was removed since, however long that takes.
pub(crate) fn note_restore(module: &Path) -> std::io::Result<()> {
    let note = module.join("journal").join(RESTORED);
    crate::agent_grants::save_private_atomic(&note, br#"{"version":1}"#)
}

/// If that can't be said, they count as restored.
pub(crate) fn restore_noted(module: &Path) -> bool {
    let note = module.join("journal").join(RESTORED);
    note.try_exists().unwrap_or(true)
}

impl Fleet {
    /// The person's own file and mark. `machine` is the id of this computer's hardware that
    /// the other permission stores use.
    pub(crate) fn production(machine: Option<String>) -> Self {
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
            machine,
        )
    }

    pub(crate) fn open(
        module: &Path,
        exclusion: Option<Box<dyn crate::login_capture::BackupExclusion>>,
        machine: Option<String>,
    ) -> Self {
        let place = Place::new(module, exclusion, machine);
        let mark = place.load_mark();
        // If the service's own note is still there, the start couldn't take it over.
        let restore_note = (restore_noted(module) || crate::restored::waits(module))
            .then(|| module.join("journal").join(RESTORED));
        let mut records = Records {
            something_was_shared: mark.is_some(),
            mark: if restore_note.is_some() { None } else { mark },
            restore_note,
            ..Records::default()
        };
        match place.load() {
            Ok(saved) => {
                let group = saved.as_ref().map(|saved| saved.computer.fleet_id.clone());
                // A backup that predates joining a group doesn't prove there is no group now.
                records.group_known = group.is_some()
                    && (records.restore_note.is_none()
                        || group.as_ref().is_some_and(Option::is_some));
                records.book = Arc::new(CarrierBook::new(group.flatten()));
                records.saved = saved;
            }
            Err(unusable) => records.unusable = Some(unusable),
        }
        let mark_folder = Some(place.mark_folder());
        records.place = Some(place);
        Self {
            mark_folder,
            health: AtomicU16::new(Trouble::all_of(&records)),
            records: Mutex::new(records),
            ..Self::default()
        }
    }

    pub(crate) fn set_carrier(&self, carrier: Arc<dyn Carrier>) {
        let _ = self.carrier.set(carrier);
    }

    pub(crate) fn set_approvals(&self, approvals: Arc<dyn Approvals>) {
        let _ = self.approvals.set(approvals);
    }

    /// Another step can hold the lock while it saves. While an async caller waits
    /// for it, the other tasks of its runtime thread go on elsewhere.
    fn records(&self) -> MutexGuard<'_, Records> {
        crate::blocking_permits::block_in_place_if_supported(|| {
            self.records.lock().unwrap_or_else(PoisonError::into_inner)
        })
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

    /// Whether a list of the shared permissions may lack some, or may have one that
    /// was removed.
    pub(crate) fn list_is_incomplete(&self) -> bool {
        self.unknown().is_some() || self.records().paused
    }

    /// Publish the part for Apple Mail to this store. Only the first store counts,
    /// because what was published before stays in it.
    pub(crate) fn publish_mail_to(&self, rules: &EmailRules) {
        let _ = self.mail.set(rules.shared_rules());
    }

    fn mail(&self) -> &SharedRules {
        self.mail.get_or_init(SharedRules::default)
    }

    /// The Fonsos whose website permission waits for the person's confirmation.
    pub(crate) fn agents_waiting(&self) -> Vec<String> {
        let records = self.records();
        let waiting = records.waiting.iter();
        waiting.map(|row| row.agent_id().to_owned()).collect()
    }

    /// Whether nothing was ever shared here, as far as the file says.
    fn nothing_saved(&self) -> bool {
        let records = self.records();
        records.saved.is_none() && records.unusable.is_none()
    }
}

/// When the record in this container was signed.
fn issued_at_ms(container: &[u8]) -> Option<u64> {
    let container: serde_json::Value = serde_json::from_slice(container).ok()?;
    container["record"]["issued_at_ms"].as_u64()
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
    /// Removals that wait until this computer is back in the group of the permission.
    wishes: Vec<WishedRemoval>,
    /// Rows for 30 minutes that the person takes back in this step.
    taken_back: Vec<String>,
    /// The keys of the rows that the person removes in this step, whether or not they count
    /// now. No answer from before may bring them back.
    removed_rows: BTreeSet<String>,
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
        self.take(step);
    }

    /// What is in force in each group that this computer isn't in now, for every group of
    /// which it holds a "Don't allow". That ends here with the group, and counts again once
    /// the computer is back.
    fn in_other_groups(&self) -> Vec<InEffect> {
        if self.state.usage().denies.records == 0 {
            return Vec::new();
        }
        let mut groups = store::groups_of_denies(&self.state);
        groups.retain(|group| Some(group.as_str()) != self.env.fleet_id);
        let there = groups.iter().filter_map(|group| {
            let env = Env::new(Some(group), self.env.machine_id, None, self.env.now_ms);
            self.guard.recheck(&self.state, &env).in_effect
        });
        there.collect()
    }

    /// Whether this is a "Don't allow" of a group that this computer isn't in now. Only a
    /// signature ends it.
    fn is_no_of_another_group(&self, id: &str) -> bool {
        let there = self.in_other_groups();
        there.iter().any(|in_effect| {
            in_effect.denies.iter().any(|deny| deny.id == id)
                || in_effect.unread_denies.iter().any(|unread| unread == id)
        })
    }

    /// When a permission or a "Don't allow" of the current group was signed.
    fn signed_at_ms(&self, id: &str) -> Option<u64> {
        issued_at_ms(&self.guard.record(&self.state, id, &self.env)?.container)
    }

    /// Whether the person has removed this row of a permission of the current group, and the
    /// removal can't be written.
    fn is_wished_away(&self, grant_id: &str, row_key: &str) -> bool {
        let given_at_ms = || self.signed_at_ms(grant_id);
        self.env.fleet_id.is_some_and(|group| {
            let mut wishes = self.wishes.iter();
            wishes.any(|wish| wish.takes(group, grant_id, row_key, given_at_ms))
        })
    }

    fn recheck(&mut self) {
        let step = self.guard.recheck(&self.state, &self.env);
        self.take(step);
    }

    /// This computer was away from its group, and the step that should have noted it
    /// couldn't be saved. The library has to know, or it wouldn't pause.
    fn leave_every_group(&mut self) {
        let env = Env::new(None, self.env.machine_id, None, self.env.now_ms);
        if let Some(state) = self.guard.recheck(&self.state, &env).state {
            self.state = state;
        }
    }

    /// The website rows that a tap allowed and that this computer lets count only once
    /// the person has confirmed them. Nothing else that waits can be confirmed. The
    /// library says so only for a record whose signature was good.
    fn waiting_for_the_person(&self, machine_uuid: Option<&str>) -> Vec<SharedRow> {
        if self.env.tap != Tap::NeedsCheck {
            return Vec::new();
        }
        let waiting = self.guard.waiting(&self.state, &self.env).into_iter();
        let ids: BTreeSet<_> = waiting
            .filter(|grant| grant.proven && grant.reason == "needs_check")
            .map(|grant| grant.id)
            .collect();
        if ids.is_empty() {
            return Vec::new();
        }
        // The library names whole records, also one of which a removal has taken some
        // rows. What would be in force if a tap were enough has only the rows that are
        // left. This look is thrown away.
        let mut env = self.env;
        env.tap = Tap::Allowed;
        let confirmed = self.guard.recheck(&self.state, &env).in_effect;
        let mut confirmed = confirmed.unwrap_or_default();
        for row in &mut confirmed.rows {
            row.grants.retain(|grant| ids.contains(&grant.id));
        }
        self.guard.rules().rows(&confirmed, machine_uuid).0
    }

    /// The records that allow this row, or still could, and that are dated now or
    /// later. A removal made now reaches them only by their ids.
    fn given_from_now_on(&self, row_key: &str) -> Vec<String> {
        let in_effect = self.guard.recheck(&self.state, &self.env).in_effect;
        let rows = in_effect.iter().flat_map(|in_effect| &in_effect.rows);
        let counting = rows
            .filter(|row| row.row_key == row_key)
            .flat_map(|row| row.grants.iter().map(|grant| grant.id.clone()));
        let waiting = self.guard.waiting(&self.state, &self.env);
        let waiting = waiting
            .into_iter()
            .filter(|grant| {
                grant
                    .payload
                    .rows()
                    .iter()
                    .any(|row| row.row_key() == row_key)
            })
            .map(|grant| grant.id);
        let mut ids: Vec<_> = counting.chain(waiting).collect();
        ids.retain(|id| {
            let signed_at_ms = self.signed_at_ms(id);
            signed_at_ms.is_none_or(|at_ms| at_ms >= self.env.now_ms)
        });
        ids
    }

    /// Whether this permission counts, or can count later without being signed again.
    fn can_count(&self, id: &str) -> bool {
        let mut rows = self.in_effect.iter().flat_map(|in_effect| &in_effect.rows);
        rows.any(|row| row.grants.iter().any(|grant| grant.id == id))
            || self
                .guard
                .waiting(&self.state, &self.env)
                .iter()
                .any(|grant| grant.id == id)
    }

    /// Whether this permission was here and can't count any more, for example because the
    /// person removed it.
    fn was_taken_away(&self, id: &str) -> bool {
        let named = |wish: &WishedRemoval| wish.grant_ids.iter().any(|gone| gone == id);
        let mut rows = self.in_effect.iter().flat_map(|in_effect| &in_effect.rows);
        let wished = rows.any(|row| {
            row.grants.iter().any(|grant| grant.id == id) && self.is_wished_away(id, &row.row_key)
        });
        let known = self.guard.record(&self.state, id, &self.env).is_some();
        wished || self.wishes.iter().any(named) || (known && !self.can_count(id))
    }

    /// Whether this step has answered that a removal took this permission away.
    fn is_removed(&self, id: &str) -> bool {
        let mut answers = self.answers.iter();
        answers.any(|answer| answer.record_id == id && answer.state == AnswerState::Removed)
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
        // The mark isn't always there: it needs a folder that no backup holds.
        records.something_was_shared |= mail.a_shared_deny_was_there();
        self.fleet.show_health(&records);
        if let Some(unusable) = records.unusable {
            mail.hold_back(Problem::Unusable(unusable).no_email_leaves());
        } else if records.restore_note.is_some() {
            // Ask about each send even when the group isn't known or the pause can't be saved.
            mail.pause_allows();
            records.paused = true;
            if records.computer().is_some() {
                let stepped = self.fleet_step_locked(&mut mail, &mut records, None, |_| Ok(()));
                records.look_again |= stepped.is_err();
            }
            self.fleet.show_health(&records);
        } else if records.saved.is_some() {
            mail.hold_back(Problem::NotSaved.no_email_leaves());
            // Shared permissions wait for the first book, but a known refusal
            // must count even before Connected Devices answers.
            let _ = self.fleet_step_locked(&mut mail, &mut records, None, |_| Ok(()));
        } else if records.unopened() {
            // Something was shared, and a "Don't allow" may have been among it.
            mail.hold_back(Problem::ConnectedDevicesSilent.no_email_leaves());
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
        run: impl FnOnce(&mut Work<'_>) -> Result<T, Refusal>,
    ) -> Result<Stepped<T>, Problem> {
        // The email rules first, then the records. See the module's description.
        let mut mail = self.fleet.mail().lock().await;
        crate::blocking_permits::block_in_place_if_supported(|| {
            let mut records = self.fleet.records();
            self.fleet_step_locked(&mut mail, &mut records, None, run)
        })
    }

    /// `asked` is what Approvals has just said about a tap, if this step needs that.
    fn fleet_step_locked<T>(
        &self,
        mail: &mut Publisher<'_>,
        records: &mut Records,
        asked: Option<Tap>,
        run: impl FnOnce(&mut Work<'_>) -> Result<T, Refusal>,
    ) -> Result<Stepped<T>, Problem> {
        if let Some(unusable) = records.unusable {
            return Err(Problem::Unusable(unusable));
        }
        let computer = records.computer().ok_or(Problem::ConnectedDevicesSilent)?;
        records.nothing_shared = records.saved.is_none() && computer.fleet_id.is_none();
        if records.nothing_shared {
            // So nothing is written either. The start may have held the emails back until
            // this was known.
            records.look_again = false;
            records.paused = false;
            records.acknowledge_restore();
            mail.publish(Shared::default());
            self.fleet.show_health(records);
            return Err(Refusal::NoCurrentFleet.into());
        }
        let known = records.saved.as_ref().map(|saved| &saved.computer);
        let moved = known.is_some_and(|known| *known != computer);
        let before = records
            .saved
            .clone()
            .unwrap_or_else(|| Saved::new(computer.clone()));
        let failed = Cell::new(false);
        let book = Arc::clone(&records.book);
        let mut env = book.env(&computer.id, self.now_ms());
        env.tap = asked.unwrap_or(records.tap);
        let mut work = Work {
            guard: Guard::new(Known::new(&self.ended)),
            env,
            state: before.state.clone(),
            in_effect: None,
            answers: Vec::new(),
            earlier_requests: before.requested_removals.clone(),
            requested: Vec::new(),
            wishes: before.wished_removals.clone(),
            taken_back: Vec::new(),
            removed_rows: BTreeSet::new(),
            random_failed: &failed,
        };
        if records.group_changed && !moved {
            work.leave_every_group();
        }
        if !records.opened {
            work.opened(records.mark.as_ref());
        } else if moved || records.look_again {
            work.recheck();
        }
        work.carry_out_wishes();
        let before_run = (
            work.state.clone(),
            work.in_effect.clone(),
            work.answers.clone(),
            work.requested.clone(),
            work.wishes.clone(),
        );
        let reply = run(&mut work);
        if reply.is_err() {
            (
                work.state,
                work.in_effect,
                work.answers,
                work.requested,
                work.wishes,
            ) = before_run;
            work.taken_back.clear();
            work.removed_rows.clear();
        }
        if failed.get() {
            return Err(Problem::NotSaved);
        }
        let stopped = self.save_and_publish(mail, records, before, computer.clone(), work)?;
        self.fleet.show_health(records);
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
        mut work: Work<'_>,
    ) -> Result<Vec<String>, Problem> {
        let paused = work.guard.paused(&work.state, &work.env);
        let ends_here = work.in_effect.as_ref().map(|_| {
            let mut elsewhere = work.in_other_groups().into_iter();
            elsewhere.any(|in_effect| mail::some_deny_is_applied(&in_effect))
        });
        // What the person was told is removed never counts, also while the removal can't be
        // written.
        let withheld = |record: &RecordOf| work.is_wished_away(&record.grant_id, &record.row_key);
        let ended = work.ended_stand_ins(self.stand_ins());
        let published = work.in_effect.as_ref().map(|in_effect| {
            let (mut websites, mut allows) =
                work.guard.rules().rows(in_effect, self.machine_uuid());
            websites.retain(|row| !withheld(row.record()));
            allows.retain(|allow| !withheld(&allow.record));
            let said_at = |id: &str| work.signed_at_ms(id);
            (websites, Shared::new(allows, in_effect, said_at, paused))
        });
        // With the value of a tap that this result came from.
        let waiting = work.in_effect.as_ref().map(|_| {
            let tap = match work.env.tap {
                Tap::NeedsCheck => Tap::NeedsCheck,
                _ => Tap::Unknown,
            };
            let mut waiting = work.waiting_for_the_person(self.machine_uuid());
            waiting.retain(|row| !withheld(row.record()));
            (tap, waiting)
        });
        let mut taken_away = Vec::new();
        if work.in_effect.is_some() {
            taken_away = mail.tied_records();
            taken_away.retain(|id| work.was_taken_away(id));
        }
        // Before anything goes. If the computer stops in between, the Fonso asks once more, and
        // nothing that was removed comes back.
        let mut removed = std::mem::take(&mut work.removed_rows);
        removed.extend(work.removed_uncounted(&before.state));
        let websites = published.as_ref().map(|(rows, _)| rows.as_slice());
        let mut notes = self.shared_taken_away(websites, &ended);
        notes.extend(
            removed
                .iter()
                .filter_map(|key| rules::website_of_key(key))
                .map(removal::in_own_browser),
        );
        self.note_removed(notes).map_err(|_| Problem::NotSaved)?;
        let not_applied = work.in_effect.as_ref().map(|in_effect| {
            let unread = !in_effect.unread_denies.is_empty();
            (unread, mail::some_deny_has_no_effect(in_effect))
        });
        let some_deny = |in_effect: &InEffect| {
            !in_effect.denies.is_empty() || !in_effect.unread_denies.is_empty()
        };
        if work.in_effect.as_ref().is_some_and(some_deny) {
            // Before the "Don't allow" is saved. A version that doesn't know it would
            // otherwise send what a rule of this computer allows. If the save below
            // fails, such a version is only kept out too early.
            mail.keep_older_versions_out()
                .map_err(|_| Problem::NotSaved)?;
        }
        let mut requested = work.requested.iter();
        let some_unconfirmed = requested.any(|request| request.unconfirmed.is_some());
        let changed = records.saved.is_none()
            || before.state != work.state
            || before.computer != computer
            || before.wished_removals != work.wishes
            || !work.requested.is_empty();
        if changed {
            let mut next = before;
            next.computer = computer;
            next.state = work.state;
            if let Some(in_effect) = &work.in_effect {
                next.in_effect = serde_json::to_value(in_effect).map_err(|_| Problem::NotSaved)?;
            }
            next.requested_removals.extend(work.requested);
            next.wished_removals = work.wishes;
            next.forget_old_requests(self.now_ms());
            if let Some(place) = &records.place {
                place.save(&next).map_err(|_| Problem::NotSaved)?;
                #[cfg(test)]
                if records.stop_after_save {
                    panic!("stopped after saving fleet records");
                }
                records.acknowledge_restore();
            }
            records.saved = Some(next);
        }
        if some_unconfirmed {
            self.fleet.carried_out.notify_one();
        }
        for (agent, sender) in removed.iter().filter_map(|key| rules::sender_of_key(key)) {
            mail.withdraw_reviews_of(&agent, &sender);
        }
        // From here on nothing can fail, so what is allowed for websites and what is
        // allowed for Apple Mail always come from the same records.
        let websites = published.map(|(websites, shared)| {
            mail.publish(shared);
            mail.end_tied(&taken_away);
            websites
        });
        let stopped = self.publish_shared(websites, &ended);
        if let Some(not_applied) = not_applied {
            (records.deny_unread, records.deny_without_effect) = not_applied;
        }
        if let Some(ends_here) = ends_here {
            records.deny_of_another_group = ends_here;
        }
        if let Some(waiting) = waiting {
            (records.tap, records.waiting) = waiting;
        }
        records.paused = paused;
        // Whoever comes here with that mark set has looked at every record.
        records.look_again = false;
        records.group_changed = false;
        if changed || !records.opened {
            self.save_mark(records);
        }
        records.opened = true;
        for answer in work.answers {
            records.answers.insert(answer.record_id.clone(), answer);
        }
        Ok(stopped)
    }

    /// The mark follows the state. A failure isn't one of the step: it only makes
    /// the next start pause. The proof that the folder needs is then done again without
    /// the locks, and writes the mark.
    fn save_mark(&self, records: &mut Records) {
        let mark = records.saved.as_ref().and_then(|saved| saved.state.mark());
        if let (Some(place), Some(next)) = (&records.place, &mark) {
            if records.mark.as_ref() != Some(next) {
                records.mark = place.save_mark(next).is_ok().then(|| next.clone());
                // A full disk isn't a reason: then the proof would be good and the mark
                // would fail again at once.
                if records.mark.is_none() && place.mark_folder().needs_proof() {
                    self.fleet.mark_waits.notify_one();
                }
            }
        }
    }

    /// Prove once in each start that the folder of the mark stays out of backups, and again
    /// whenever a mark couldn't be written without it.
    async fn run_mark_folder_proof(&self) {
        loop {
            self.prove_mark_folder().await;
            self.fleet.mark_waits.notified().await;
        }
    }

    async fn prove_mark_folder(&self) {
        let folder = self.fleet.mark_folder.clone();
        let Some(folder) = folder.filter(|folder| folder.needs_proof()) else {
            return;
        };
        // The email rules and the records stay free while this blocks. It has a thread of
        // its own because the module's end waits for the runtime's threads, and must not
        // wait half a minute for this.
        let (done, proof) = tokio::sync::oneshot::channel();
        let thread = std::thread::Builder::new().name("mark-folder-proof".into());
        let started = thread.spawn(crate::thread_entry::protect(move || {
            let _ = done.send(folder.prove().is_ok());
        }));
        if started.is_ok() && proof.await.unwrap_or(false) {
            self.mark_folder_is_proven();
        }
    }

    /// Write the mark that waited for the proof.
    fn mark_folder_is_proven(&self) {
        crate::blocking_permits::block_in_place_if_supported(|| {
            let mut records = self.fleet.records();
            // Before the first look at the records, the missing mark is what says that a
            // removal may be missing, too.
            if records.opened {
                self.save_mark(&mut records);
                if records.book.hold().is_some() {
                    self.fleet.work.notify_one();
                }
            }
        });
    }

    /// The website rows that wait for the person's confirmation on this computer. They
    /// allow nothing.
    pub(crate) fn waiting_rows(&self) -> Vec<SharedRow> {
        let mut rows = self.fleet.records().waiting.clone();
        rows.retain(|row| !self.has_ended(row.agent_id()));
        rows
    }

    /// Wait for the emails that were handed to Mail before a removal or a "Don't
    /// allow" stopped them. `false` when Mail may still send one of them: then
    /// nobody may be told yet that it can't happen any more.
    pub(crate) async fn withdrawn_sends_ended(&self) -> bool {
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
        if self.fleet.nothing_saved() {
            return Ok(());
        }
        let step = self.fleet_step(|work| {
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
