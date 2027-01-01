//! Everything a person reads about changes to Calendar, Reminders and Contacts:
//! the settings confirmations and replies, the rows in Permissions and the card
//! that asks about one change ([`card`], with its complete text in
//! [`preview`]). What a Fonso reads is in `ability_use::organizer::replies`.
//!
//! The product owner approved this wording. A change to it needs a new
//! approval, and the translations have to follow.

#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
use cerebellum_ability::label::clean_label;

#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
use cerebellum_ability::changes::Operation as StoredOperation;
#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
use cerebellum_permissions::consent_card::{
    words::{ChangePlace, ListedChange},
    Name, Phrase, Said,
};

#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
pub mod card;
#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
pub mod preview;

/// How a settings confirmation names an ability whose items can also be
/// changed. It says what the Fonso can do after the save.
pub fn title_with_access(ability_title: &str, changes: bool) -> String {
    let access = if changes {
        "read and change"
    } else {
        "read only"
    };
    format!("{ability_title} ({access})")
}

/// Added to a settings confirmation when the saved permissions to make changes
/// can't be read and the save therefore withdraws all of them.
pub const ALL_CHANGES_OFF: &str =
    ". It first turns off changes and standing approvals for every Fonso on this computer.";

/// The apps show these after a removal in Permissions that turned off all
/// changes, because the one standing approval couldn't be removed alone. Permissions takes at most 200 characters.
#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
pub const ALL_CHANGES_NOW_OFF: &str =
    "The saved approvals couldn't be read, so no Fonso on this computer can change Calendar, Contacts or Reminders now. You can turn it on again for each.";
/// The same while a change is still running or ended with an unknown result.
#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
pub const ALL_CHANGES_NOW_OFF_BUT_ONE: &str = "The saved approvals couldn't be read, so no Fonso on this computer can change Calendar, Contacts or Reminders now. One change already handed over may still be saved.";

/// The settings reply when the computer can't tell whether a permission to
/// make changes was withdrawn or saved.
#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
pub const SAVE_UNCONFIRMED: &str =
    "This computer couldn't confirm the change. Check the Fonso's access before trying again.";

/// The settings reply for a withdrawal that is saved while a change it covers is
/// still running or ended with an unknown result.
#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
pub(crate) const WITHDRAWAL_UNCONFIRMED: &str =
    "The permission is updated, but one change already handed over to Calendar, Contacts or Reminders may still be saved.";

#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
pub fn unconfirmed_withdrawal() -> serde_json::Value {
    serde_json::json!({"outcome": "save_unconfirmed", "message": WITHDRAWAL_UNCONFIRMED})
}

/// How Permissions names a standing approval for changes: the action, and the
/// place with its account. The apps show the second right below the first, so it
/// doesn't repeat the action.
#[cfg(any(any(test, ability_fixtures), organizer_changes_reviewed))]
pub fn standing_rule_labels(
    operation: StoredOperation,
    place: &str,
    account: &str,
) -> (Said, Said) {
    use cerebellum_ability::changes::Ability;

    let change = ListedChange::of(operation).expect("deleting a note always asks");
    let kind = match operation.ability() {
        Ability::Reminders => ChangePlace::List,
        Ability::Calendar => ChangePlace::Calendar,
        // A contacts place can be a group or a whole account.
        Ability::Contacts => ChangePlace::Contacts,
        Ability::Notes => ChangePlace::Folder,
    };
    (
        Phrase::ChangePermission { change }.into(),
        Phrase::ChangePermissionPlace {
            kind,
            place: clean_label(place).map(Name::new),
            account: clean_label(account).map(Name::new),
        }
        .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_standing_approval_is_named_by_its_action_and_then_only_its_place_and_account() {
        for (operation, action, scope) in [
            (
                StoredOperation::RemindersComplete,
                "Mark reminders as done",
                "The list “Home” (iCloud)",
            ),
            (
                StoredOperation::EventsCreate,
                "Create events",
                "The calendar “Home” (iCloud)",
            ),
            (
                StoredOperation::ContactsEdit,
                "Edit contacts",
                "The contacts in “Home” (iCloud)",
            ),
        ] {
            let labels = standing_rule_labels(operation, "Home", "iCloud");
            assert_eq!((labels.0.english(), labels.1.english()), (action, scope));
        }
        // Names from the person's data can't break the line, and may be missing.
        let labels = standing_rule_labels(StoredOperation::EventsEdit, " Two\nlines ", "\n");
        assert_eq!(labels.1.english(), "The calendar “Two lines”");
        let labels = standing_rule_labels(StoredOperation::EventsEdit, "", "iCloud");
        assert_eq!(labels.1.english(), "The calendar “Untitled” (iCloud)");
    }
}
