use cerebellum_ability::changes::{Ability, Operation};

use super::{PhraseValue, SentValue, ValueSpec};

/// A change for which the approval card can offer a standing approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StandingChange(Operation);

/// A change that may be named by a stored Permissions row, including old rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListedChange(Operation);

// The same operation names are used on cards and in Permissions. The two narrower
// sets keep the published choices limited to the texts each surface can actually show.
macro_rules! change_texts {
    (
        standing { $($op:ident = $code:literal: $title:literal, $question:literal, $ongoing:literal, $action:literal;)+ }
        historical { $($old:ident = $old_code:literal: $old_title:literal, $old_question:literal, $old_action:literal;)+ }
        once { $once:ident = $once_code:literal: $once_title:literal, $once_question:literal; }
    ) => {
        fn code(operation: Operation) -> &'static str {
            match operation {
                $(Operation::$op => $code,)+
                $(Operation::$old => $old_code,)+
                Operation::$once => $once_code,
            }
        }

        pub(super) fn title(operation: Operation) -> &'static str {
            match operation {
                $(Operation::$op => $title,)+
                $(Operation::$old => $old_title,)+
                Operation::$once => $once_title,
            }
        }

        pub(super) fn question(operation: Operation) -> &'static str {
            match operation {
                $(Operation::$op => $question,)+
                $(Operation::$old => $old_question,)+
                Operation::$once => $once_question,
            }
        }

        impl PhraseValue for Operation {
            fn spec(name: &'static str) -> ValueSpec {
                ValueSpec::choice(name, [$($code,)+ $($old_code,)+ $once_code])
            }
            fn sent(&self) -> Option<SentValue> {
                Some(SentValue::choice(code(*self)))
            }
        }

        impl StandingChange {
            pub fn of(operation: Operation) -> Option<Self> {
                match operation {
                    $(Operation::$op)|+ => Some(Self(operation)),
                    $(Operation::$old)|+ | Operation::$once => None,
                }
            }

            pub(super) fn ongoing(self) -> &'static str {
                match self.0 {
                    $(Operation::$op => $ongoing,)+
                    _ => unreachable!("only changes that offer standing approval are accepted"),
                }
            }
        }

        impl PhraseValue for StandingChange {
            fn spec(name: &'static str) -> ValueSpec {
                ValueSpec::choice(name, [$($code,)+])
            }
            fn sent(&self) -> Option<SentValue> {
                self.0.sent()
            }
        }

        impl ListedChange {
            pub fn of(operation: Operation) -> Option<Self> {
                match operation {
                    $(Operation::$op)|+ | $(Operation::$old)|+ => Some(Self(operation)),
                    Operation::$once => None,
                }
            }

            pub(super) fn action(self) -> &'static str {
                match self.0 {
                    $(Operation::$op => $action,)+
                    $(Operation::$old => $old_action,)+
                    Operation::$once => unreachable!("this change has no stored rule"),
                }
            }
        }

        impl PhraseValue for ListedChange {
            fn spec(name: &'static str) -> ValueSpec {
                ValueSpec::choice(name, [$($code,)+ $($old_code,)+])
            }
            fn sent(&self) -> Option<SentValue> {
                self.0.sent()
            }
        }
    };
}

change_texts! {
    standing {
        RemindersComplete = "reminders.complete": "Mark a reminder as done", "Mark this reminder as done?", "marking reminders as done", "Mark reminders as done";
        RemindersReopen = "reminders.reopen": "Mark a reminder as not done", "Mark this reminder as not done?", "marking reminders as not done", "Mark reminders as not done";
        RemindersCreate = "reminders.create": "Create a reminder", "Create this reminder?", "creating reminders", "Create reminders";
        RemindersEdit = "reminders.edit": "Edit a reminder", "Edit this reminder?", "editing reminders", "Edit reminders";
        EventsCreate = "events.create": "Create an event", "Create this event?", "creating events", "Create events";
        EventsEdit = "events.edit": "Edit an event", "Edit this event?", "editing events", "Edit events";
        ContactsCreate = "contacts.create": "Create a contact", "Create this contact?", "creating contacts", "Create contacts";
        ContactsEdit = "contacts.edit": "Edit a contact", "Edit this contact?", "editing contacts", "Edit contacts";
        NotesCreate = "notes.create": "Create a note", "Create this note?", "creating notes", "Create notes";
        NotesAppend = "notes.append": "Add to a note", "Add this text to the note?", "adding text to notes", "Add text to notes";
        NotesEdit = "notes.edit": "Replace text in a note", "Replace this text in the note?", "replacing text in notes", "Replace text in notes";
    }
    historical {
        RemindersDelete = "reminders.delete": "Delete a reminder", "Delete this reminder?", "Delete reminders";
        EventsDelete = "events.delete": "Delete an event", "Delete this event?", "Delete events";
        ContactsDelete = "contacts.delete": "Delete a contact", "Delete this contact?", "Delete contacts";
    }
    once {
        NotesDelete = "notes.delete": "Delete a note", "Delete this note?";
    }
}

impl StandingChange {
    pub(super) fn place(self) -> &'static str {
        match self.0.ability() {
            Ability::Reminders => "this list",
            Ability::Calendar => "this calendar",
            Ability::Contacts => "this place",
            Ability::Notes => "this folder",
        }
    }
}
