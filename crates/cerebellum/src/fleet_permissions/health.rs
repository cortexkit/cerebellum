//! What health says about the shared permissions: plain sentences without a name, an
//! address or a site. Each has a shorter form, because a person sees only one sentence.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{Fleet, Problem, Records, Unusable};
use crate::health_sentences::Sentence;

/// What the person removed or refused, and what couldn't be saved.
pub(crate) const NOT_SAVED: &str = "A change to the permissions shared between your computers couldn't be saved, so this computer still goes by the older ones. Check that the disk isn't full.";

/// Connected Devices may restart or be updated. That's no reason to say anything.
const SILENT_FOR: Duration = Duration::from_secs(5 * 60);

/// Something that a person should know. Several can hold at once, and none of them
/// hides another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    Damaged,
    Newer,
    NotOpened,
    FileMissing,
    NotSaved,
    DenyUnread,
    KeyBookGone,
    SignerUnread,
    DenyOfAnotherGroup,
    DatedAhead,
    DenyWithoutEffect,
    Paused,
    NearlyFull,
}

impl Trouble {
    /// The most serious first for operators, who read all of them: no email can leave, then
    /// something that the person refused or removed doesn't count, then the rest.
    const ALL: [Self; 13] = [
        Self::Damaged,
        Self::Newer,
        Self::NotOpened,
        Self::FileMissing,
        Self::NotSaved,
        Self::DenyUnread,
        Self::KeyBookGone,
        Self::SignerUnread,
        Self::DenyOfAnotherGroup,
        Self::DatedAhead,
        Self::DenyWithoutEffect,
        Self::Paused,
        Self::NearlyFull,
    ];

    fn bit(self) -> u16 {
        1 << self as u16
    }

    fn holds(self, records: &Records) -> bool {
        // A restore pause still lets the person approve each email on its card.
        let unopened =
            records.unusable.is_none() && records.restore_note.is_none() && records.unopened();
        match self {
            Self::Damaged => records.unusable == Some(Unusable::Damaged),
            Self::Newer => records.unusable == Some(Unusable::Newer),
            Self::NotOpened => unopened && records.saved.is_some(),
            Self::FileMissing => unopened && records.saved.is_none(),
            Self::NotSaved => {
                let couldnt_save = records.look_again || !records.unsaved.is_empty();
                records.unusable.is_none() && !unopened && couldnt_save
            }
            Self::DenyUnread => records.deny_unread,
            Self::KeyBookGone => {
                let since = records.no_book_since;
                let restore_waits = records.restore_note.is_some() && records.computer().is_none();
                since.is_some_and(|since| since.elapsed() >= SILENT_FOR)
                    && (restore_waits || something_kept(records))
            }
            Self::SignerUnread => records.signer_unread,
            Self::DenyOfAnotherGroup => records.deny_of_another_group,
            Self::DatedAhead => records.dated_ahead,
            Self::DenyWithoutEffect => records.deny_without_effect,
            Self::Paused => records.paused,
            Self::NearlyFull => nearly_full(records),
        }
    }

    pub(super) fn all_of(records: &Records) -> u16 {
        let holding = Self::ALL.iter().filter(|trouble| trouble.holds(records));
        holding.fold(0, |all, trouble| all | trouble.bit())
    }

    pub(super) fn sentence(self) -> Sentence {
        match self {
            Self::Damaged => Sentence::SharedUnreadable,
            Self::Newer => Sentence::SharedNewer,
            Self::NotOpened => Sentence::SharedNotOpened,
            Self::FileMissing => Sentence::SharedFileMissing,
            Self::NotSaved => Sentence::ChangeNotSaved,
            Self::DenyUnread => Sentence::DenyUnread,
            Self::KeyBookGone => Sentence::KeyBookGone,
            Self::SignerUnread => Sentence::SignerUnread,
            Self::DenyOfAnotherGroup => Sentence::DenyOfAnotherGroup,
            Self::DatedAhead => Sentence::DatedAhead,
            Self::DenyWithoutEffect => Sentence::DenyWithoutEffect,
            Self::Paused => Sentence::SharedPaused,
            Self::NearlyFull => Sentence::SharedNearlyFull,
        }
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Damaged => Problem::Unusable(Unusable::Damaged).message(),
            Self::Newer => Problem::Unusable(Unusable::Newer).message(),
            Self::NotOpened => Problem::NotOpened.message(),
            Self::FileMissing if cfg!(target_os = "macos") => "The file with the permissions shared between your computers is missing, so none of them applies here, and your Fonsos can't send emails with Apple Mail. This ends by itself once Connected Devices has answered. If it lasts longer than a few minutes, restart Connected Devices.",
            Self::FileMissing => "The file with the permissions shared between your computers is missing, so none of them applies here. This ends by itself once Connected Devices has answered. If it lasts longer than a few minutes, restart Connected Devices.",
            Self::NotSaved => NOT_SAVED,
            Self::DenyUnread => "A \"Don't allow\" that you gave for several computers isn't applied on this computer, because this version of Browser and Computer Use can't read it: update Browser and Computer Use.",
            Self::KeyBookGone => "Connected Devices hasn't answered for a while, so this computer doesn't hear what you allow, don't allow or remove on your other computers. If this lasts, restart Connected Devices.",
            Self::SignerUnread => "What you allow, don't allow or remove with one of your phones or computers may not count on this computer yet, because this version of Browser and Computer Use can't check what it signs: update Browser and Computer Use.",
            Self::DenyOfAnotherGroup => "A \"Don't allow\" that you gave for several computers no longer counts on this computer, because this computer isn't in that group of computers any more.",
            Self::DatedAhead => "A permission, a removal or a \"Don't allow\" that you gave for several computers doesn't count on this computer yet, because its date lies ahead. It counts by itself once that time has come. Check that the clocks of your computers and phones are right.",
            Self::DenyWithoutEffect => "A \"Don't allow\" that you gave for several computers has no effect on this computer, or only in part. For several computers, only sending emails with Apple Mail can be refused here, and only from all accounts at once.",
            Self::Paused if cfg!(target_os = "macos") => "This computer may not know everything yet that you removed or don't allow on several computers. Until it does, permissions shared between them don't count here, and your Fonsos ask before every email. This ends by itself once Connected Devices has delivered every removal. If it lasts longer than a few minutes, check that this computer is online.",
            Self::Paused => "Permissions shared between your computers don't count here at the moment, so your Fonsos ask again. They count again by themselves once Connected Devices has delivered every removal. If this lasts longer than a few minutes, check that this computer is online.",
            Self::NearlyFull => "The room for changes to the permissions shared between your computers is nearly full. Removing permissions frees no room, so ask for help before it's full.",
        }
    }
}

/// The short form of what a step couldn't do, for a removal that isn't finished because of it.
pub(crate) fn sentence_of(problem: &Problem) -> Sentence {
    match problem {
        Problem::Unusable(Unusable::Damaged) => Sentence::SharedUnreadable,
        Problem::Unusable(Unusable::Newer) => Sentence::SharedNewer,
        Problem::NotOpened => Sentence::SharedNotOpened,
        Problem::NotSaved => Sentence::ChangeNotSaved,
        Problem::NotRemoved(_) => Sentence::RemovalRefused,
        Problem::SendOutstanding => Sentence::EmailStillHandedOver,
        Problem::ConnectedDevicesSilent
        | Problem::Refused(_)
        | Problem::CatchingUp
        | Problem::LiftRequired
        | Problem::StillCounts => Sentence::RemovalUnfinished,
    }
}

/// Whether this computer is in a group and holds a permission or a "Don't allow" of one.
/// Outside a group there are no other computers to hear from.
fn something_kept(records: &Records) -> bool {
    let usage = records.saved.as_ref().map(|saved| saved.state.usage());
    records.book.fleet_id().is_some()
        && usage.is_some_and(|usage| {
            let parts = [usage.grants, usage.denies, usage.unverified];
            parts.iter().any(|part| part.records > 0)
        })
}

fn nearly_full(records: &Records) -> bool {
    let Some(saved) = &records.saved else {
        return false;
    };
    let usage = saved.state.usage();
    let parts = [usage.grants, usage.removals, usage.denies, usage.unverified];
    parts.iter().any(|part| {
        part.records >= part.max_records / 4 * 3 || part.bytes >= part.max_bytes / 4 * 3
    })
}

impl Fleet {
    pub(super) fn show_health(&self, records: &Records) {
        self.health
            .store(Trouble::all_of(records), Ordering::Release);
    }

    /// Everything that is wrong now, the most serious first. Never waits.
    pub(crate) fn health_messages(&self) -> impl Iterator<Item = (&'static str, Sentence)> {
        let holding = self.health.load(Ordering::Acquire);
        let all = Trouble::ALL.into_iter();
        all.filter(move |trouble| holding & trouble.bit() != 0)
            .map(|trouble| (trouble.message(), trouble.sentence()))
    }
}
