//! What a person reads when something is wrong here: the `summary` of the health report.
//!
//! `ck health` and the Alfonso app show only this one sentence. The `detail` beside it is
//! for operators and names every reason. The service drops a sentence of more than 200
//! characters, with a line break, `{` or `[`, or with a backtick anywhere but around one
//! `ck …` command at the end.
//!
//! A sentence says what it means for the person and what to do, and it's the same on every
//! system.

use subc_protocol::session::ModuleControlResponse;

macro_rules! sentences {
    ($($(#[$about:meta])* $name:ident => $text:expr,)+) => {
        /// A sentence for the person. **The order decides:** if several things are wrong at
        /// once, the first one in this list is shown.
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub(crate) enum Sentence {
            $($(#[$about])* $name,)+
        }

        impl Sentence {
            const ALL: &[Self] = &[$(Self::$name,)+];

            pub(crate) const fn text(self) -> &'static str {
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
    RemovalRefused => "A permission that you removed still counts on this computer, because the removal couldn't be saved, and trying again won't help. Ask for help.",
    ChangeNotSaved => "A change to the permissions shared between your computers couldn't be saved, so this computer still goes by the older ones. Check that the disk isn't full.",
    RemovalUnfinished => "A permission that you removed may still count on this computer, and what you allowed on cards waits for that. If this lasts longer than a few minutes, restart Connected Devices.",
    DenyUnread => "A \"Don't allow\" for several computers isn't applied on this one, because this version of Browser and Computer Use can't read it. Update Browser and Computer Use.",
    DenyOfAnotherGroup => "A \"Don't allow\" that you gave for several computers no longer counts on this one, because it isn't in that group of computers any more.",
    DenyWithoutEffect => "A \"Don't allow\" for several computers has no effect here, or only in part. For several computers you can only refuse emails with Apple Mail, and only from all accounts at once.",

    // What may still happen.
    PermissionsWereOpen => "Other accounts on this computer could change your saved permissions. That is closed now. Look through your permissions in Alfonso, because another account may have changed them.",
    SignerUnread => "What you allow, don't allow or remove with one of your phones or computers may not count here yet, because this version can't check it. Update Browser and Computer Use.",
    KeyBookGone => "Connected Devices hasn't answered for a while, so this computer doesn't hear what you allow, don't allow or remove on your others. If this lasts, restart Connected Devices.",
    DatedAhead => "A permission, a removal or a \"Don't allow\" doesn't count here yet, because its date lies ahead. Check that the clocks of your computers and phones are right.",
    /// Removals come from Approvals over the message service.
    BusUnreachable => "Browser and Computer Use can't reach CortexKit's message service, so a permission that you remove may still count for a while. If this lasts, restart the computer.",

    // What the person allowed and what doesn't count.
    PermissionsUnsafe => "Your saved permissions don't count at the moment, because other accounts on this computer could change their files. To see what to do: `ck doctor`",
    PermissionsUnreadable => "Your saved permissions can't be read, so your Fonsos ask again for what you had allowed. To see what's wrong: `ck doctor`",
    RemovalNewer => "What you allowed on cards doesn't count here, because this version can't read something that you removed. Update Browser and Computer Use.",
    RemovalNotSaved => "What you allowed on cards doesn't count yet, because something that you removed couldn't be saved. Check that the disk isn't full.",
    RemovalsUnreachable => "What you allowed on cards doesn't count yet, because Browser and Computer Use can't find out what you removed. If this lasts, restart the computer.",
    RemovalsStillChecked => "What you allowed on cards doesn't count yet, because Browser and Computer Use is still checking what you removed. If this lasts, restart the computer.",
    PermissionChangeInterrupted => "A change to your permissions was interrupted, so what you allow for websites and apps has to wait. Restart Browser and Computer Use: `ck module restart cerebellum`",
    SharedUnreadable => "Permissions shared between your computers can't be read, so none counts here, and on a Mac no email goes out. Restart Browser and Computer Use: `ck module restart cerebellum`",
    SharedNewer => "A newer version saved the permissions shared between your computers, so none of them counts here, and on a Mac no Fonso can send emails. Update Browser and Computer Use.",
    SharedNotOpened => "The permissions shared between your computers couldn't be saved, so none of them counts here, and on a Mac no Fonso can send emails. Check that the disk isn't full.",
    SharedFileMissing => "The permissions shared between your computers are missing here, so none of them counts. If this lasts longer than a few minutes, restart Connected Devices.",
    SharedPaused => "Permissions shared between your computers don't count here until every removal has arrived, so your Fonsos ask again. If this lasts, check that this computer is online.",
    EmailStillHandedOver => "What you allowed on cards doesn't count yet, because Apple Mail is still busy with an email. If this lasts longer than a few minutes, quit Mail and open it again.",

    // 2. What was left behind.
    BrowserLeft => crate::deleted_fonso::BROWSER_LEFT_MESSAGE,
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
    ChromeNotListened => "Your Fonsos can't reach your Chrome, because the connection for the Alfonso extension couldn't be opened. If this lasts, restart the computer.",
    PrivateRecordUnreadable => "The record of private content that your Fonsos have read can't be read, so everything counts as private for now. To see what's wrong: `ck doctor`",
    PermissionsCantBeSaved => "Nothing that you allow can be saved, because the ID of this computer can't be read, so your Fonsos ask every time. Restart the computer. If that doesn't help, ask for help.",
    SharedNearlyFull => "The room for changes to the permissions shared between your computers is nearly full. Removing permissions frees no room, so ask for help before it's full.",

    // 4. What is slow.
    ActionDoesntEnd => cerebellum_core::health::ACTION_DOESNT_END,
    ActionTakesLong => cerebellum_core::health::ACTION_TAKES_LONG,
    AnswersSlowly => cerebellum_core::health::ANSWERS_SLOWLY,
    SavesSlowly => "Browser and Computer Use can save only very slowly, so some actions of your Fonsos are turned down. If this lasts, check that the disk isn't full, and restart the computer.",
    ActivityLogUnavailable => cerebellum_core::activity::TROUBLE_SENTENCE,
}

/// Show this sentence, unless the report has one that matters more. A sentence that isn't in
/// the list matters less than any that is.
pub(crate) fn show(report: &mut ModuleControlResponse, sentence: Sentence) {
    let ModuleControlResponse::HealthCheck { summary, .. } = report else {
        return;
    };
    let place = |text: &str| Sentence::ALL.iter().position(|other| other.text() == text);
    let shown = summary.as_deref().and_then(place);
    if shown.is_none_or(|shown| (sentence as usize) < shown) {
        *summary = Some(sentence.text().to_owned());
    }
}

#[cfg(test)]
mod tests;
