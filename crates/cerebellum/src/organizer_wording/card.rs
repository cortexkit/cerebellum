//! The parts of an approval card that Approvals stores and shows in
//! notifications. They are fixed, so nothing about the person's items or
//! places is in them. That is only in the text of [`super::preview`].

use cerebellum_ability::changes::{Ability, Operation};
use cerebellum_permissions::consent_card::{words::StandingChange, Phrase, Said};

pub(crate) struct Words {
    pub(crate) app: Said,
    pub(crate) title: Said,
    pub(crate) question: Said,
    pub(crate) always: Option<StandingChange>,
}

/// A build without the Notes changes review keys has no Notes change cards.
pub(crate) fn words(operation: Operation) -> Option<Words> {
    let app = match operation.ability() {
        Ability::Reminders => "Reminders",
        Ability::Calendar => "Calendar",
        Ability::Contacts => "Contacts",
        Ability::Notes if cfg!(all(notes_reviewed, organizer_changes_reviewed)) => "Notes",
        Ability::Notes => return None,
    };
    Some(Words {
        app: Said::as_written(app),
        title: Phrase::ChangeItem { change: operation }.into(),
        question: Phrase::AskToChangeItem { change: operation }.into(),
        always: StandingChange::of(operation),
    })
}
