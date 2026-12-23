//! The parts of an approval card that Approvals stores and shows in
//! notifications. They are fixed, so nothing about the person's items or
//! places is in them. That is only in the text of [`super::preview`].

use cerebellum_ability::changes::Operation;

pub(crate) const ALLOW_ONCE: &str = "Allow once";
pub(crate) const DECLINE: &str = "Don't allow";
pub(crate) const PREVIEW: &str = "Change";

pub(crate) struct Words {
    pub(crate) app: &'static str,
    pub(crate) title: &'static str,
    /// The label of the choice that also saves a standing approval.
    pub(crate) always: String,
    /// Added to the question when that choice is offered.
    pub(crate) about_always: String,
}

impl Words {
    pub(crate) fn question(&self) -> String {
        format!("Allow this change in {}?", self.app)
    }
}

/// `None` for the operations of Notes, which no build offers.
pub(crate) fn words(operation: Operation) -> Option<Words> {
    use Operation::*;
    let (title, always) = match operation {
        RemindersComplete => ("Mark a reminder as done", "marking reminders as done"),
        RemindersReopen => (
            "Mark a reminder as not done",
            "marking reminders as not done",
        ),
        RemindersCreate => ("Create a reminder", "creating reminders"),
        RemindersEdit => ("Edit a reminder", "editing reminders"),
        RemindersDelete => ("Delete a reminder", "deleting reminders"),
        EventsCreate => ("Create an event", "creating events"),
        EventsEdit => ("Edit an event", "editing events"),
        EventsDelete => ("Delete an event", "deleting events"),
        ContactsCreate => ("Create a contact", "creating contacts"),
        ContactsEdit => ("Edit a contact", "editing contacts"),
        ContactsDelete => ("Delete a contact", "deleting contacts"),
        NotesCreate | NotesAppend | NotesEdit | NotesDelete => return None,
    };
    let (app, place) = match operation {
        RemindersComplete | RemindersReopen | RemindersCreate | RemindersEdit | RemindersDelete => {
            ("Reminders", "this list")
        }
        EventsCreate | EventsEdit | EventsDelete => ("Calendar", "this calendar"),
        // It can be a group or a whole account.
        _ => ("Contacts", "this place"),
    };
    Some(Words {
        app,
        title,
        always: format!("Allow this and always allow {always} in {place}"),
        about_always: format!(
            "“Always allow” approves this change and also saves a standing approval for {always} in {place}. This Fonso then does that without asking, until you remove the approval in Permissions."
        ),
    })
}
