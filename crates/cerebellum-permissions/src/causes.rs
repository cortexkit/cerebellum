//! What went wrong, as facts. An app makes the sentence from them in the person's language.
//!
//! Beside each sentence that a person reads from this module, the reply has a list
//! `causes`: what happened as a `code`, which kind of trouble that is as a `group`, and the
//! few values that the sentence needs. The English sentence stays, for readers that don't
//! know the list. What a Fonso reads has no causes.
//!
//! Every code stands in the list below, and nothing else in this crate makes a cause. So no
//! code can be sent that the apps' translators don't know. A code that a release has sent
//! stays in the list for good with the same meaning and group.

use cerebellum_ability::Token;
use cortexkit_causes::{
    Cause, CauseList, Causes, Group, StaticCauseDefinition, StaticCauseList, StaticValueSpec,
    Value as CauseValue, ValueType, MAX_CAUSES,
};
use serde_json::{json, Value};

use crate::consent_card::words::definitions as phrases;
use subc_protocol::ErrorBody;

/// Which of the person's stores the cause is about. The apps have a word for each.
const STORE: StaticValueSpec = StaticValueSpec::choice(
    "store",
    if cfg!(notes_reviewed) {
        // The published list gets this word together with Notes' other texts.
        &[
            "calendar",
            "contacts",
            "mail",
            "messages",
            "notes",
            "reminders",
        ]
    } else {
        &["calendar", "contacts", "mail", "messages", "reminders"]
    },
);

/// The folder that the person has to put right. It isn't there if its path is too long to show.
const FOLDER: StaticValueSpec = StaticValueSpec::new("folder", ValueType::Name).optional();

pub(crate) const MAIL_LIMITS_DAMAGED: &str = "Browser and Computer Use can't read the limits on Apple Mail access. Fonsos can't use Apple Mail abilities. Ask for help.";
pub(crate) const MAIL_LIMITS_NEWER: &str =
    "A newer version saved the limits on Apple Mail access. Update Browser and Computer Use.";

macro_rules! causes {
    ($($name:ident = $code:literal, $group:ident $(, $values:tt)?: $about:expr,)+) => {
        /// The codes that can be sent.
        #[allow(dead_code, reason = "each operating system sends only some of them")]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Code {
            $($name,)+
        }

        impl Code {
            #[cfg(test)]
            pub(crate) const ALL: &[Self] = &[$(Self::$name,)+];
        }

        const DEFINITIONS: &[StaticCauseDefinition] = &[
            $(StaticCauseDefinition::new($code, Group::$group, $about)
                $(.with_values(&$values))?,)+
        ];
    };
}

// Sorted by code. The text of each entry is for those who write and translate the
// sentences: when it happens and what the person can do.
causes! {
    AbilitiesBeingChecked = "abilities_being_checked", WAIT:
        "The list of installed abilities is being checked or changed just now, so the ability can't be shown or switched. The person can try again in a minute.",
    AbilityChanged = "ability_changed", INPUT:
        "The ability, or what can be chosen for it, changed after the person had opened its choices, so it wasn't switched on. They can look at the choices again.",
    AbilityCopyInvalid = "ability_copy_invalid", OTHER:
        "The files of an installed ability are missing on this computer or were changed. The person can remove the ability and install it again.",
    AbilityHostUnavailable = "ability_host_unavailable", UPDATE:
        "This version of Browser and Computer Use can't run installed abilities. The person can use a built-in one, or update Browser and Computer Use.",
    AbilityNotInstalled = "ability_not_installed", NOT_FOUND:
        "The person had allowed this ability before, but it isn't installed any more. They can install it again.",
    AbilityPermissionsNewer = "ability_permissions_newer", UPDATE:
        "A newer version saved which abilities are switched on, and this one can't read that. Updating Browser and Computer Use helps.",
    AbilityPermissionsNotSaved = "ability_permissions_not_saved", DISK:
        "Switching an ability on or off couldn't be saved. The person can check that the disk isn't full and look whether the change was made.",
    AbilityPermissionsUnreadable = "ability_permissions_unreadable", DISK:
        "It can't be read which abilities are switched on, so none can be used or switched. `ck doctor` says what is wrong.",
    AbilityUnknown = "ability_unknown", NOT_FOUND:
        "There's no ability with this name on this computer, for example because it was never installed here. The person can look at the list of abilities again.",
    AbilityVersionRevoked = "ability_version_revoked", OTHER:
        "The publisher withdrew the installed version of this ability. The person can remove it, or install a fixed version.",
    ActionDoesntEnd = "action_doesnt_end", OTHER:
        "An action in an app or a browser was given up but doesn't end, so the next ones may have to wait. If it lasts, restarting Browser and Computer Use helps.",
    ActionTakesLong = "action_takes_long", WAIT:
        "An action in an app or a browser takes unusually long, so others may have to wait. It mostly ends by itself; if not, restarting Browser and Computer Use helps.",
    ActivityNotSaved = "activity_not_saved", DISK:
        "The log of what Fonsos do in browsers and apps can't be written. They can go on working. The person can check that the disk isn't full.",
    AddressInvalid = "address_invalid", INPUT:
        "What the person typed for Mail Address isn't one complete email address. They can correct it.",
    AddressTaken = "address_taken", INPUT:
        "Another Fonso already has the email address that the person typed, and an address can belong to one Fonso only. They can type another one, or switch the ability off for the other Fonso.",
    AnswersSlowly = "answers_slowly", WAIT:
        "Browser and Computer Use answers slowly at the moment, so Fonsos may have to wait. If it lasts, restarting it helps.",
    CalendarMissing = "calendar_missing", NOT_FOUND:
        "Linux only: there's no calendar on this computer that could be read. The person can install GNOME Calendar or Evolution and add a calendar.",
    CalendarReaderMissing = "calendar_reader_missing", NOT_FOUND:
        "The program that reads calendars, reminders and contacts is missing from this install. The person can run `ck setup cerebellum`, which puts it back.",
    CallsNotSaved = "calls_not_saved", DISK:
        "Browser and Computer Use can't save its records, so everything that Fonsos ask for is turned down. The person can free up disk space and restart it.",
    CardsNewer = "cards_newer", UPDATE:
        "A newer version saved the list of open approval cards, so Fonsos can't ask for anything new. Updating Browser and Computer Use helps.",
    CardsUnreadable = "cards_unreadable", DISK:
        "The list of open approval cards can't be read, so Fonsos can't ask for anything new. `ck doctor` says what is wrong.",
    CheckDeclined = "check_declined", PERMISSION:
        "The person was asked to verify that it's them and said no, or it failed so often that it has to wait. They can try again.",
    CheckFailed = "check_failed", DEFECT:
        "The person couldn't be asked to verify that it's them, because of a fault in Browser and Computer Use or in the app. Trying again or updating may help.",
    CheckNotCompleted = "check_not_completed", PERMISSION:
        "The person was asked to verify that it's them, but it wasn't finished: it took too long, or the question or the app was closed. They can try again.",
    CheckUnavailable = "check_unavailable", PERMISSION:
        "The person can't be asked to verify that it's them on this computer at the moment, for example because its screen is locked. They can unlock it and try again.",
    ChromeFolderNotChecked = "chrome_folder_not_checked", OTHER:
        "Windows only: it couldn't be checked whether other programs of the person can change the folder of the Chrome that Fonsos use. Nothing is known to be wrong, and there's nothing to do.",
    ChromeFolderOpen = "chrome_folder_open", OTHER:
        "Windows only: other programs of the person can change the folder of the Chrome that Fonsos use. Its program file is checked, but the other files that it loads from there aren't.",
    ChromeForEveryoneNotUsed = "chrome_for_everyone_not_used", OTHER:
        "Windows only: a Chrome is installed for everyone on this computer, which is protected against changes, but the settings name another one for Fonsos. The person can choose the protected one.",
    ChromeNotListened = "chrome_not_listened", CONNECTION:
        "The connection for the Alfonso extension couldn't be opened, so Fonsos can't reach the person's own Chrome. If it lasts, restarting the computer helps.",
    ComputerIdMissing = "computer_id_missing", OTHER:
        "The ID of this computer can't be read, so permissions can't be saved or taken back for good. Restarting the computer mostly helps; if not, the person needs help from somebody.",
    ConnectedDevicesSilent = "connected_devices_silent", CONNECTION:
        "Connected Devices doesn't answer, so this computer doesn't hear what the person allows, refuses or takes back on their other devices. If it lasts, restarting Connected Devices helps.",
    ContactsMissing = "contacts_missing", NOT_FOUND:
        "Linux only: there's no address book on this computer that could be read. The person can install GNOME Contacts or Evolution and add one.",
    DataFolderOpen = "data_folder_open", OTHER:
        "Other accounts on this computer can read the data folder of Browser and Computer Use. `ck doctor` can close it for them.",
    DataNewer = "data_newer", UPDATE:
        "A newer version of Browser and Computer Use saved its data, and this one can't open it. The person can run `ck upgrade`, which installs the newest release.",
    DataUnreadable = "data_unreadable", DISK:
        "A file with permissions or notes about private content can't be read, so actions that depend on it are turned down. What is forbidden stays forbidden. The person can bring Browser and Computer Use back from a backup.",
    DeletedFonsoBrowserLeft = "deleted_fonso_browser_left", OTHER:
        "A Fonso was deleted, but its browser couldn't be removed yet, so its sign-ins may still be on this computer. Restarting the computer tries it again.",
    DenyNeedsYourDevice = "deny_needs_your_device", PERMISSION:
        "A \"Don't allow\" for several computers can't simply be taken back. The person has to choose \"Allow again\" for it and verify that it's them.",
    DenyOfAnotherGroup = "deny_of_another_group", PERMISSION:
        "A \"Don't allow\" for several computers no longer counts on this one, because it left that group of computers. The person can give it again.",
    DenyUnread = "deny_unread", UPDATE:
        "A \"Don't allow\" for several computers isn't applied on this one, because this version can't read it. Updating Browser and Computer Use helps.",
    DenyWithoutEffect = "deny_without_effect", PERMISSION:
        "A \"Don't allow\" for several computers does nothing here, or only in part. Only emails with Apple Mail can be refused that way, and only from all accounts at once.",
    EmailPermissionsUnavailable = "email_permissions_unavailable", DISK:
        "The saved rules for sending email can't be read or changed at the moment, so none could be taken back. The person can check that the disk isn't full, and try again.",
    EmailStillHandedOver = "email_still_handed_over", WAIT:
        "What was allowed on cards doesn't count yet, because Apple Mail is still busy with an email. If it lasts, the person can quit Mail and open it again.",
    FonsoBrowserMoved = "fonso_browser_moved", OTHER:
        "The folder of the Fonso browser was moved or restored, so the browser won't open it. When a Fonso next wants to use its browser, the person gets a card where they can say that the folder is right.",
    FonsoChromeLeftOpen = "fonso_chrome_left_open", OTHER:
        "Windows only: a Chrome window that was started for a Fonso may still be open. It has none of the person's bookmarks and sign-ins. They can close it. Restarting Browser and Computer Use closes it, too.",
    FonsoChromeNotChecked = "fonso_chrome_not_checked", OTHER:
        "Windows only: it couldn't be told whether a Chrome window that was started for a Fonso is still in use. Nothing is known to be wrong. If it lasts, restarting Browser and Computer Use helps.",
    MailLimitsDamaged = "mail_limits_damaged", DISK: MAIL_LIMITS_DAMAGED,
    MailLimitsNewer = "mail_limits_newer", UPDATE: MAIL_LIMITS_NEWER,
    MailMayStillFinish = "mail_may_still_finish", WAIT:
        "What the person switched off or took back is off, but Apple Mail may still finish an email or a draft that it had already been given. It ends by itself.",
    MailMissing = "mail_missing", NOT_FOUND:
        "Mac only: there's no mail in Apple Mail on this computer, mostly because it was never opened. The person can open it, add an account and wait until the mail is there.",
    MailReaderMissing = "mail_reader_missing", NOT_FOUND:
        "The program that reads Mail and Messages is missing from this install. The person can run `ck setup cerebellum`, which puts it back.",
    MailTextLeft = "mail_text_left", OTHER:
        "An email's text may be left in Mail as the signature \"Alfonso temporary text\". The signature is removed once the person opens Mail.",
    MailTextLeftNoPermission = "mail_text_left_no_permission", PERMISSION:
        "An email's text may be left in Mail as a signature, and Alfonso isn't allowed to remove it. The person can delete the signature \"Alfonso temporary text\" themselves.",
    MailTextMayBeLeft = "mail_text_may_be_left", OTHER:
        "An email's text may be left in Mail as the signature \"Alfonso temporary text\". It's removed when the person opens Mail, if Alfonso may control Mail. They can also delete it in Mail's settings.",
    MessageServiceUnreachable = "message_service_unreachable", CONNECTION:
        "CortexKit's message service can't be reached, so a permission that the person takes back may still count for a while. If it lasts, restarting the computer helps.",
    MessagesMissing = "messages_missing", NOT_FOUND:
        "Mac only: there are no chats in Messages on this computer, mostly because it was never opened. The person can open it, sign in and wait until the chats are there.",
    MovesUnreadable = "moves_unreadable", DISK:
        "The record of Fonsos that moved to another computer can't be read, so everything that Fonsos ask for is turned down. If it lasts, the person needs help from somebody.",
    NothingToPick = "nothing_to_pick", NOT_FOUND:
        "There's nothing on this computer that could be chosen for this ability, for example no calendar. The person can add something first.",
    PermissionChangeInterrupted = "permission_change_interrupted", PERMISSION:
        "A change to the permissions was interrupted, so websites and apps can't be allowed or taken back for now. Restarting Browser and Computer Use finishes it.",
    PermissionDatedAhead = "permission_dated_ahead", PERMISSION:
        "Something that was allowed, revoked or refused doesn't count here yet, because its date lies in the future. The person can check the clocks of their computers and phones.",
    PermissionFilesUnsafe = "permission_files_unsafe", PERMISSION:
        "The saved permissions don't count, because other accounts on this computer could change their files. `ck doctor` says what to do.",
    PermissionFolderUnsafe = "permission_folder_unsafe", PERMISSION, [FOLDER]:
        "The saved permissions don't count, because other accounts on this computer could change their folder. The person can make sure that only their own account can change it. After that, restarting Browser and Computer Use makes them count again.",
    PermissionGone = "permission_gone", NOT_FOUND:
        "The permission that the person wanted to confirm isn't there any more, or it counts on one computer only. They can look at the list of permissions again.",
    PermissionNotRemoved = "permission_not_removed", DISK:
        "The permission that the person wants to revoke may still count, because that couldn't be written to the disk. With removal_not_saved it's the other way round: what was allowed on cards stops counting. They can check that the disk isn't full and try again.",
    PermissionsUnreadable = "permissions_unreadable", DISK:
        "The permissions saved on this computer can't be read, so Fonsos ask again for what was allowed, and none can be taken back. `ck doctor` says what is wrong.",
    PermissionsWereOpen = "permissions_were_open", PERMISSION:
        "Other accounts on this computer could change the saved permissions. That is closed now. The person should look through what is allowed.",
    PlatformUnlisted = "platform_unlisted", OTHER:
        "The publisher doesn't offer this ability for the system of this computer. The person can use it on a computer that it supports.",
    PrivateRecordUnreadable = "private_record_unreadable", DISK:
        "The record of the private content that Fonsos have read can't be read, so everything counts as private for now. `ck doctor` says what is wrong.",
    ReachUnenforceable = "reach_unenforceable", OTHER:
        "This ability has limits that Browser and Computer Use can't enforce on the system of this computer, so it stays off. The person can use it on another computer.",
    ReaderUnverified = "reader_unverified", DEFECT, [STORE]:
        "The program that reads this store isn't the one that belongs to this version, so it isn't started. Updating or installing Browser and Computer Use again may help.",
    RecordsNotMoved = "records_not_moved", DISK:
        "The record of recent actions on this computer can't be read or moved, so nothing is brought back from a backup, and everything stays as it is. The person can check that the disk isn't full, restart Browser and Computer Use with `ck module restart cerebellum` and try again.",
    RemindersMissing = "reminders_missing", NOT_FOUND:
        "Linux only: there's no task list on this computer that could be read. The person can install Evolution and add one.",
    RemovalNewer = "removal_newer", UPDATE:
        "What was allowed on cards doesn't count, because this version can't read something that the person took back. Updating Browser and Computer Use helps.",
    RemovalNotSaved = "removal_not_saved", DISK:
        "What was allowed on cards doesn't count yet, because something that the person took back couldn't be written. They can check that the disk isn't full.",
    RemovalRefused = "removal_refused", PERMISSION:
        "A permission that the person revoked still counts on this computer, because that was refused. Trying again doesn't help, so they need help from somebody.",
    RemovalUnfinished = "removal_unfinished", PERMISSION:
        "A permission that the person revoked may still count on this computer, because that isn't finished. It mostly ends by itself in a few minutes; if not, restarting Connected Devices helps.",
    RemovalsStillChecked = "removals_still_checked", WAIT:
        "What was allowed on cards doesn't count yet, because it's still being checked what the person took back. It ends by itself; if it lasts, restarting the computer helps.",
    RemovalsUnreachable = "removals_unreachable", CONNECTION:
        "What was allowed on cards doesn't count yet, because it can't be asked what the person took back. If it lasts, restarting the computer helps.",
    SavesSlowly = "saves_slowly", DISK:
        "Browser and Computer Use can save only very slowly, so some actions are turned down. The person can check that the disk isn't full, and restart the computer.",
    ServiceTooOld = "service_too_old", UPDATE:
        "CortexKit is older than Browser and Computer Use needs, so a part of it doesn't work. `ck upgrade` updates it.",
    SettingsMissing = "settings_missing", SETTINGS:
        "Browser and Computer Use didn't get its settings, so everything that Fonsos ask for is turned down until they arrive. `ck config status` says why.",
    SettingsRefused = "settings_refused", SETTINGS:
        "The settings of Browser and Computer Use were refused, so everything that Fonsos ask for is turned down. `ck config status` says what is wrong with them.",
    SharedChangeNotSaved = "shared_change_not_saved", DISK:
        "A change to the permissions shared between the person's computers couldn't be written, so this computer still goes by the older ones. They can check that the disk isn't full.",
    SharedPermissionUnusable = "shared_permission_unusable", OTHER:
        "This computer can't use a permission that is shared between the person's computers, for example because it isn't in their group any more. Trying again rarely helps.",
    SharedPermissionsMissing = "shared_permissions_missing", PERMISSION:
        "The permissions shared between the person's computers are missing here, so none counts, and on a Mac no Fonso can send emails. What is forbidden stays forbidden. It mostly ends by itself in a few minutes; if not, restarting Connected Devices helps.",
    SharedPermissionsNearlyFull = "shared_permissions_nearly_full", LIMIT:
        "The room for changes to the permissions shared between the person's computers is nearly full. Taking permissions back frees no room, so they need help from somebody before it's full.",
    SharedPermissionsNewer = "shared_permissions_newer", UPDATE:
        "A newer version saved the permissions shared between the person's computers, so none counts here, and on a Mac no email goes out. Updating Browser and Computer Use helps.",
    SharedPermissionsNotOpened = "shared_permissions_not_opened", PERMISSION:
        "The permissions shared between the person's computers couldn't be saved at the start, so none counts here, and on a Mac no email goes out. They can check that the disk isn't full.",
    SharedPermissionsPaused = "shared_permissions_paused", PERMISSION:
        "This computer is checking for changes to shared permissions. Until then, Fonsos ask again. If this lasts more than a few minutes, check your connection.",
    SharedPermissionsUnreadable = "shared_permissions_unreadable", DISK:
        "The permissions shared between the person's computers can't be read, so none counts here, and on a Mac no email goes out. Restarting Browser and Computer Use reads them again.",
    SignerUnread = "signer_unread", UPDATE:
        "What the person allows, refuses or takes back with one of their phones or computers may not count here yet, because this version can't check its signature. Updating Browser and Computer Use helps.",
    StillStarting = "still_starting", WAIT:
        "Browser and Computer Use takes long to start, so everything that Fonsos ask for is turned down until then. `ck config status` says whether it waits for its settings.",
    StoreFailed = "store_failed", OTHER, [STORE]:
        "The store couldn't be read, and it isn't known why. The person can try again, and look whether the app that belongs to it still works.",
    StoreFormatUnknown = "store_format_unknown", UPDATE, [STORE]:
        "The store has a form that this version doesn't know, mostly after an update of the system. A newer version of Browser and Computer Use may read it.",
    StoreSetupDeclined = "store_setup_declined", PERMISSION, [STORE]:
        "The system asked whether Browser and Computer Use may read this store, and the answer was no or none. The person can allow it in the settings of the system.",
    StoreSetupNeeded = "store_setup_needed", PERMISSION, [STORE]:
        "The system doesn't let Browser and Computer Use read this store yet. The person has to allow it on that computer itself, which can't be done from a phone.",
    StoreSlow = "store_slow", WAIT, [STORE]:
        "The store didn't answer in time. That happens with a lot of data, or while its app is busy. The person can try again.",
    StoreUnsupported = "store_unsupported", OTHER, [STORE]:
        "This store can't be read on the system of this computer. Updating the system may help, or the person can use another computer.",
}

const LIST: StaticCauseList = StaticCauseList::new("cerebellum", DEFINITIONS);

/// Every cause, and every other text of ours that an app makes from facts.
pub(crate) fn list() -> CauseList {
    LIST.to_list().with_phrases(phrases())
}

/// What `ck-cerebellum --causes` prints, with its last line break.
pub fn printed_list() -> String {
    list().to_json()
}

impl Code {
    /// The cause with this code.
    pub fn cause(self) -> Cause {
        let definition = &DEFINITIONS[self as usize];
        checked(Cause::new(definition.code, definition.group))
    }

    /// The cause with this code, about one of the person's stores.
    pub fn about(self, store: Token) -> Cause {
        let definition = &DEFINITIONS[self as usize];
        let store = match store {
            Token::Calendar => "calendar",
            Token::Contacts => "contacts",
            Token::Mail => "mail",
            Token::Messages => "messages",
            Token::Notes => "notes",
            Token::Reminders => "reminders",
        };
        let cause = Cause::new(definition.code, definition.group);
        checked(cause.with_value("store", CauseValue::choice(store)))
    }

    /// The cause with this code, about a folder on this computer.
    #[cfg_attr(
        windows,
        allow(
            dead_code,
            reason = "only the folder check on macOS and Linux names a folder"
        )
    )]
    pub fn in_folder(self, folder: &std::path::Path) -> Cause {
        let named = CauseValue::name(folder.to_string_lossy());
        let cause = self.cause().with_value("folder", named);
        // A path with a line break or of more than 400 characters is no value.
        match cause.check() {
            Ok(()) => checked(cause),
            Err(_) => self.cause(),
        }
    }
}

/// Every test that gets a cause also checks that it's sent as the list says.
fn checked(cause: Cause) -> Cause {
    debug_assert_eq!(LIST.to_list().allows(&cause), Ok(()));
    cause
}

#[cfg(any(test, permission_fixtures))]
pub fn check(cause: &Cause) -> Result<(), cortexkit_causes::AllowError> {
    LIST.to_list().allows(cause)
}

/// The causes of these codes, the most important first. A list has 8 at most.
pub(crate) fn of_codes(codes: impl Iterator<Item = Code>) -> Option<Causes> {
    Causes::new(codes.take(MAX_CAUSES).map(Code::cause).collect()).ok()
}

/// Say that it's certain that nothing was changed. An app offers "Try again" then.
///
/// Only for a refusal that comes before anything is written. A failed write isn't one: the
/// change can still be there.
pub fn before_any_change(cause: Cause) -> Cause {
    cause.with_started("no")
}

/// The same for an answer that already has its causes.
pub fn answered_before_any_change(mut answer: Value) -> Value {
    let causes = answer.get_mut("causes").and_then(Value::as_array_mut);
    for cause in causes.into_iter().flatten() {
        cause["started"] = json!("no");
    }
    answer
}

/// Put the cause beside the state that the answer has, such as its `outcome`.
pub fn beside(state: Value, cause: impl Into<Option<Cause>>) -> Value {
    match cause.into() {
        Some(cause) => Causes::from(cause).add_to_object(Some(state)),
        None => state,
    }
}

/// Put the cause into the `detail` of an error.
pub fn in_detail(mut error: ErrorBody, cause: Cause) -> ErrorBody {
    let detail = Causes::from(cause).add_to_detail(error.detail.take());
    error.with_detail(detail)
}

#[cfg(test)]
mod tests;
