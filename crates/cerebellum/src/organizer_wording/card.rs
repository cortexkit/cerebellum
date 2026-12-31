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
    pub(crate) question: &'static str,
    /// The label of the choice that also saves a standing approval.
    pub(crate) always: String,
    /// Added to the end of the preview when that choice is offered.
    pub(crate) about_always: String,
}

/// A build without the Notes changes review keys has no Notes change cards.
pub(crate) fn words(operation: Operation) -> Option<Words> {
    use Operation::*;
    let (title, question, always) = match operation {
        RemindersComplete => (
            "Mark a reminder as done",
            "Mark this reminder as done?",
            "marking reminders as done",
        ),
        RemindersReopen => (
            "Mark a reminder as not done",
            "Mark this reminder as not done?",
            "marking reminders as not done",
        ),
        RemindersCreate => (
            "Create a reminder",
            "Create this reminder?",
            "creating reminders",
        ),
        RemindersEdit => (
            "Edit a reminder",
            "Edit this reminder?",
            "editing reminders",
        ),
        RemindersDelete => (
            "Delete a reminder",
            "Delete this reminder?",
            "deleting reminders",
        ),
        EventsCreate => ("Create an event", "Create this event?", "creating events"),
        EventsEdit => ("Edit an event", "Edit this event?", "editing events"),
        EventsDelete => ("Delete an event", "Delete this event?", "deleting events"),
        ContactsCreate => (
            "Create a contact",
            "Create this contact?",
            "creating contacts",
        ),
        ContactsEdit => ("Edit a contact", "Edit this contact?", "editing contacts"),
        ContactsDelete => (
            "Delete a contact",
            "Delete this contact?",
            "deleting contacts",
        ),
        NotesCreate if cfg!(all(notes_reviewed, organizer_changes_reviewed)) => {
            ("Create a note", "Create this note?", "creating notes")
        }
        NotesAppend if cfg!(all(notes_reviewed, organizer_changes_reviewed)) => (
            "Add to a note",
            "Add this text to the note?",
            "adding text to notes",
        ),
        NotesEdit if cfg!(all(notes_reviewed, organizer_changes_reviewed)) => (
            "Replace text in a note",
            "Replace this text in the note?",
            "replacing text in notes",
        ),
        NotesDelete if cfg!(all(notes_reviewed, organizer_changes_reviewed)) => {
            ("Delete a note", "Delete this note?", "deleting notes")
        }
        NotesCreate | NotesAppend | NotesEdit | NotesDelete => return None,
    };
    let (app, place) = match operation {
        RemindersComplete | RemindersReopen | RemindersCreate | RemindersEdit | RemindersDelete => {
            ("Reminders", "this list")
        }
        EventsCreate | EventsEdit | EventsDelete => ("Calendar", "this calendar"),
        NotesCreate | NotesAppend | NotesEdit | NotesDelete => ("Notes", "this folder"),
        // It can be a group or a whole account.
        _ => ("Contacts", "this place"),
    };
    Some(Words {
        app,
        title,
        question,
        always: format!("Always allow {always} in {place}"),
        about_always: format!(
            "“Always allow” also approves this change. This Fonso can then go on {always} in {place} without asking, until you remove that in Permissions."
        ),
    })
}
