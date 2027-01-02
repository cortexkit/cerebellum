//! What a person reads when something is wrong here: the `summary` of the health report.
//!
//! `ck health` and the Alfonso app show only this one sentence. The `detail` beside it is
//! for operators and names every reason. The service drops a sentence of more than 200
//! characters, with a line break, `{` or `[`, or with a backtick anywhere but around one
//! `ck …` command at the end.
//!
//! A sentence says what it means for the person and what to do, and it's the same on every
//! system.
//!
//! Every sentence also has a code, from which an app makes the sentence in the person's
//! language. Several things can be wrong at once: the sentence is only about the worst, and
//! the codes are about all of them.

use std::collections::BTreeSet;

use cerebellum_core::health::HealthState;
use cortexkit_causes::Causes;
use subc_protocol::session::{HealthAnswer, ModuleControlResponse};

use crate::causes::{self, Code};

macro_rules! sentences {
    ($($(#[$about:meta])* $name:ident => $text:expr,)+) => {
        /// A sentence for the person. **The order decides:** if several things are wrong at
        /// once, the first one in this list is shown.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub enum Sentence {
            $($(#[$about])* $name,)+
        }

        impl Sentence {
            const ALL: &[Self] = &[$(Self::$name,)+];

            pub const fn text(self) -> &'static str {
                match self {
                    $(Self::$name => $text,)+
                }
            }
        }
    };
}

// The order asks how bad it is if the person doesn't hear of it:
//
// 1. A permission or a removal isn't in force as they said. First what they took away or
//    refused and what still happens, then what may still happen, and then what they allowed
//    and what doesn't count.
// 2. Something private was left behind.
// 3. Something doesn't work. First what stops everything.
// 4. Something is slow. That often ends by itself.
sentences! {
    // 1. What still happens.
    RemovalRefused => "A permission that you revoked still counts on this computer, because that couldn't be saved, and trying again won't help. Ask for help.",
    ChangeNotSaved => "A change to the permissions shared between your computers couldn't be saved, so this computer still goes by the older ones. Check that the disk isn't full.",
    RemovalUnfinished => "A permission that you revoked may still count on this computer, and what you allowed on cards waits for that. If this lasts longer than a few minutes, restart Connected Devices.",
    DenyUnread => "A \"Don't allow\" for several computers isn't applied on this one, because this version of Browser and Computer Use can't read it. Update Browser and Computer Use.",
    DenyOfAnotherGroup => "A \"Don't allow\" that you gave for several computers no longer counts on this one, because it isn't in that group of computers any more.",
    DenyWithoutEffect => "A \"Don't allow\" for several computers has no effect here, or only in part. For several computers you can only refuse emails with Apple Mail, and only from all accounts at once.",

    // What may still happen.
    PermissionsWereOpen => "Other accounts on this computer could change your saved permissions. That is closed now. Look through your permissions in Alfonso, because another account may have changed them.",
    SignerUnread => "What you allow, don't allow or revoke with one of your phones or computers may not count here yet, because this version can't check it. Update Browser and Computer Use.",
    KeyBookGone => "Connected Devices hasn't answered for a while, so this computer doesn't hear what you allow, don't allow or revoke on your others. If this lasts, restart Connected Devices.",
    DatedAhead => "Something that you allowed, revoked or don't allow doesn't count here yet, because its date lies ahead. Check that the clocks of your computers and phones are right.",
    /// Removals come from Approvals over the message service.
    BusUnreachable => "Browser and Computer Use can't reach CortexKit's message service, so a permission that you revoke may still count for a while. If this lasts, restart the computer.",

    // What the person allowed and what doesn't count.
    PermissionsUnsafe => "Your saved permissions don't count at the moment, because other accounts on this computer could change their files. To see what to do: `ck doctor`",
    PermissionsUnreadable => "Your saved permissions can't be read, so your Fonsos ask again for what you had allowed. To see what's wrong: `ck doctor`",
    RemovalNewer => "What you allowed on cards doesn't count here, because this version can't read something that you revoked. Update Browser and Computer Use.",
    RemovalNotSaved => "What you allowed on cards doesn't count yet, because something that you revoked couldn't be saved. Check that the disk isn't full.",
    RemovalsUnreachable => "What you allowed on cards doesn't count yet, because Browser and Computer Use can't find out what you revoked. If this lasts, restart the computer.",
    RemovalsStillChecked => "What you allowed on cards doesn't count yet, because Browser and Computer Use is still checking what you revoked. If this lasts, restart the computer.",
    PermissionChangeInterrupted => "A change to your permissions was interrupted, so what you allow for websites and apps has to wait. Restart Browser and Computer Use: `ck module restart cerebellum`",
    SharedUnreadable => "Permissions shared between your computers can't be read, so none counts here, and on a Mac no email goes out. Restart Browser and Computer Use: `ck module restart cerebellum`",
    SharedNewer => "A newer version saved the permissions shared between your computers, so none of them counts here, and on a Mac no Fonso can send emails. Update Browser and Computer Use.",
    SharedNotOpened => "The permissions shared between your computers couldn't be saved, so none of them counts here, and on a Mac no Fonso can send emails. Check that the disk isn't full.",
    SharedFileMissing => "The permissions shared between your computers are missing here, so none of them counts, and on a Mac no Fonso can send emails. If this lasts longer than a few minutes, restart Connected Devices.",
    SharedPaused => "This computer may have missed a change from your other computers. Until it knows, shared permissions don't count here, and Fonsos ask again. If this lasts, the page Computers in Alfonso says why.",
    EmailStillHandedOver => "What you allowed on cards doesn't count yet, because Apple Mail is still busy with an email. If this lasts longer than a few minutes, quit Mail and open it again.",

    // 2. What was left behind.
    BrowserLeft => "The browser of a deleted Fonso couldn't be removed yet, so its sign-ins may still be on this computer. Restart the computer to try again.",
    MailTextLeftWithoutPermission => "An email's text may be left in Mail, and Alfonso isn't allowed to remove it. Delete \"Alfonso temporary text\" in Mail's settings under Signatures.",
    MailTextLeft => "An email's text may be left in Mail's signatures as \"Alfonso temporary text\". Open Mail, and Alfonso removes it.",

    // 3. What doesn't work.
    CortexKitTooOld => "CortexKit is older than Browser and Computer Use needs, so your Fonsos can't use all of it. Update CortexKit: `ck upgrade`",
    SettingsRefused => "The settings of Browser and Computer Use were refused, so it turns down everything that your Fonsos ask for. To see what's wrong with them: `ck config status`",
    SettingsMissing => "Browser and Computer Use didn't get its settings, so it turns down everything that your Fonsos ask for until they arrive. To see why: `ck config status`",
    StillStarting => "Browser and Computer Use is taking long to start, and turns down everything that your Fonsos ask for until then. To see whether it waits for its settings: `ck config status`",
    MovesUnreadable => "What your Fonsos ask for is turned down, because the record of Fonsos that moved to another computer can't be read. If this lasts, ask for help.",
    CallsNotSaved => "What your Fonsos ask for is turned down, because Browser and Computer Use can't save its records. If this lasts, free up disk space and restart it: `ck module restart cerebellum`",
    CardsNewer => "Your Fonsos can't ask you for anything new, because a newer version saved the list of open approval cards. Update Browser and Computer Use.",
    CardsUnreadable => "Your Fonsos can't ask you for anything new, because the list of open approval cards can't be read. To see what's wrong: `ck doctor`",
    MailLimitsDamaged => causes::MAIL_LIMITS_DAMAGED,
    MailLimitsNewer => causes::MAIL_LIMITS_NEWER,
    ChromeNotListened => "Your Fonsos can't reach your Chrome, because the connection for the Alfonso extension couldn't be opened. If this lasts, restart the computer.",
    PrivateRecordUnreadable => "The record of private content that your Fonsos have read can't be read, so everything counts as private for now. To see what's wrong: `ck doctor`",
    PermissionsCantBeSaved => "Nothing that you allow can be saved, because the ID of this computer can't be read, so your Fonsos ask every time. Restart the computer. If that doesn't help, ask for help.",
    SharedNearlyFull => "The room for changes to the permissions shared between your computers is nearly full. Revoking permissions frees no room, so ask for help before it's full.",

    // 4. What is slow.
    ActionDoesntEnd => cerebellum_core::health::ACTION_DOESNT_END,
    ActionTakesLong => cerebellum_core::health::ACTION_TAKES_LONG,
    AnswersSlowly => cerebellum_core::health::ANSWERS_SLOWLY,
    SavesSlowly => "Browser and Computer Use can save only very slowly, so some actions of your Fonsos are turned down. If this lasts, check that the disk isn't full, and restart the computer.",
    ActivityLogUnavailable => cerebellum_core::activity::TROUBLE_SENTENCE,
}

impl Sentence {
    /// The same trouble as a fact. Each sentence has a code of its own.
    pub const fn code(self) -> Code {
        match self {
            Self::RemovalRefused => Code::RemovalRefused,
            Self::ChangeNotSaved => Code::SharedChangeNotSaved,
            Self::RemovalUnfinished => Code::RemovalUnfinished,
            Self::DenyUnread => Code::DenyUnread,
            Self::DenyOfAnotherGroup => Code::DenyOfAnotherGroup,
            Self::DenyWithoutEffect => Code::DenyWithoutEffect,
            Self::PermissionsWereOpen => Code::PermissionsWereOpen,
            Self::SignerUnread => Code::SignerUnread,
            Self::KeyBookGone => Code::ConnectedDevicesSilent,
            Self::DatedAhead => Code::PermissionDatedAhead,
            Self::BusUnreachable => Code::MessageServiceUnreachable,
            Self::PermissionsUnsafe => Code::PermissionFilesUnsafe,
            Self::PermissionsUnreadable => Code::PermissionsUnreadable,
            Self::RemovalNewer => Code::RemovalNewer,
            Self::RemovalNotSaved => Code::RemovalNotSaved,
            Self::RemovalsUnreachable => Code::RemovalsUnreachable,
            Self::RemovalsStillChecked => Code::RemovalsStillChecked,
            Self::PermissionChangeInterrupted => Code::PermissionChangeInterrupted,
            Self::SharedUnreadable => Code::SharedPermissionsUnreadable,
            Self::SharedNewer => Code::SharedPermissionsNewer,
            Self::SharedNotOpened => Code::SharedPermissionsNotOpened,
            Self::SharedFileMissing => Code::SharedPermissionsMissing,
            Self::SharedPaused => Code::SharedPermissionsPaused,
            Self::EmailStillHandedOver => Code::EmailStillHandedOver,
            Self::BrowserLeft => Code::DeletedFonsoBrowserLeft,
            Self::MailTextLeftWithoutPermission => Code::MailTextLeftNoPermission,
            Self::MailTextLeft => Code::MailTextLeft,
            Self::CortexKitTooOld => Code::ServiceTooOld,
            Self::SettingsRefused => Code::SettingsRefused,
            Self::SettingsMissing => Code::SettingsMissing,
            Self::StillStarting => Code::StillStarting,
            Self::MovesUnreadable => Code::MovesUnreadable,
            Self::CallsNotSaved => Code::CallsNotSaved,
            Self::CardsNewer => Code::CardsNewer,
            Self::CardsUnreadable => Code::CardsUnreadable,
            Self::MailLimitsDamaged => Code::MailLimitsDamaged,
            Self::MailLimitsNewer => Code::MailLimitsNewer,
            Self::ChromeNotListened => Code::ChromeNotListened,
            Self::PrivateRecordUnreadable => Code::PrivateRecordUnreadable,
            Self::PermissionsCantBeSaved => Code::ComputerIdMissing,
            Self::SharedNearlyFull => Code::SharedPermissionsNearlyFull,
            Self::ActionDoesntEnd => Code::ActionDoesntEnd,
            Self::ActionTakesLong => Code::ActionTakesLong,
            Self::AnswersSlowly => Code::AnswersSlowly,
            Self::SavesSlowly => Code::SavesSlowly,
            Self::ActivityLogUnavailable => Code::ActivityNotSaved,
        }
    }
}

/// A health report while it's put together, with everything in it that is wrong for the
/// person. The report itself has only one sentence for them.
#[derive(Clone, Debug)]
pub struct Report {
    pub response: ModuleControlResponse,
    holding: BTreeSet<Sentence>,
}

impl From<ModuleControlResponse> for Report {
    fn from(response: ModuleControlResponse) -> Self {
        Self {
            response,
            holding: BTreeSet::new(),
        }
    }
}

impl Report {
    /// The report of the core crate, which has three sentences of its own.
    pub fn of(health: &HealthState) -> Self {
        let (response, sentences) = health.report_with_sentences();
        let of_text = |text: &&str| Sentence::ALL.iter().find(|other| other.text() == *text);
        let holding = sentences.iter().filter_map(of_text).copied().collect();
        Self { response, holding }
    }

    /// Show this sentence, unless the report has one that matters more. A sentence that isn't
    /// in the list matters less than any that is.
    pub fn show(&mut self, sentence: Sentence) {
        self.also(sentence);
        let ModuleControlResponse::HealthCheck { summary, .. } = &mut self.response else {
            return;
        };
        let place = |text: &str| Sentence::ALL.iter().position(|other| other.text() == text);
        let shown = summary.as_deref().and_then(place);
        if shown.is_none_or(|shown| (sentence as usize) < shown) {
            *summary = Some(sentence.text().to_owned());
        }
    }

    /// This is wrong as well, and the report already has a sentence that matters more.
    pub fn also(&mut self, sentence: Sentence) {
        self.holding.insert(sentence);
    }

    /// Everything that is wrong for the person, the worst first, or `None` if nothing is. The
    /// first one says the same as the `summary`.
    pub(crate) fn causes(&self) -> Option<Causes> {
        causes::of_codes(self.holding.iter().map(|sentence| sentence.code()))
    }

    /// The report as it's sent, with everything that is wrong as facts beside the one sentence.
    pub fn into_answer(self) -> HealthAnswer {
        let report = self
            .response
            .health_report()
            .expect("a report is made of a health report");
        HealthAnswer::new(report).with_causes(self.causes())
    }
}

/// `reason` is for operators. `sentence` is what the person reads if no other reason matters
/// more. `None` only for something that they don't notice and can do nothing about.
pub fn degrade_health(report: &mut Report, reason: &str, sentence: Option<Sentence>) {
    if let ModuleControlResponse::HealthCheck { status, detail, .. } = &mut report.response {
        use subc_protocol::session::HealthStatus;
        if *status == HealthStatus::Ok {
            *status = HealthStatus::Degraded;
        }
        *detail = Some(match detail.take() {
            Some(existing) => format!("{existing}; {reason}"),
            None => reason.to_owned(),
        });
    }
    if let Some(sentence) = sentence {
        report.show(sentence);
    }
}

#[cfg(test)]
mod tests;
