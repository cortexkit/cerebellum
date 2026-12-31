use super::{
    fixtures::{assert_once, creating, existing, once, Request},
    CALENDAR, CONTACTS, NOTES, REMINDERS,
};
use crate::changes::{decode, Ability, DecodeError, Operation};

// Name each case separately so a failure identifies the public pair, not a row index.
macro_rules! pairs {
    ($($name:ident: $ability:ident / $kind:ident, $action:literal, $operation:ident, $create:literal, $offerable:literal, $input:literal;)*) => {
        $(#[test]
        fn $name() {
            let request = Request($ability, $action, $input);
            let change = request.decode();
            assert_eq!(change.ability(), Ability::$kind);
            assert_eq!(change.operation(), Operation::$operation);
            assert_eq!(change.place(), "L");
            assert_eq!(change.existing().is_none(), $create);
            let facts = if $create { creating(Ability::$kind, "L") } else { existing(Ability::$kind) };
            assert_once(once(change, &request.decode(), &facts, $offerable));
        })*

        pub(super) const PAIRS: &[Request] = &[$(Request($ability, $action, $input)),*];
    };
}

pairs! {
    reminders_complete: REMINDERS / Reminders, "reminders.complete", RemindersComplete, false, true,
        br#"{"list":"L","id":"I","revision":"R"}"#;
    reminders_reopen: REMINDERS / Reminders, "reminders.reopen", RemindersReopen, false, true,
        br#"{"list":"L","id":"I","revision":"R"}"#;
    reminders_create: REMINDERS / Reminders, "reminders.create", RemindersCreate, true, true,
        br#"{"list":"L","fields":{"title":"A"}}"#;
    reminders_edit: REMINDERS / Reminders, "reminders.edit", RemindersEdit, false, true,
        br#"{"list":"L","id":"I","revision":"R","fields":{"notes":"A"}}"#;
    reminders_delete: REMINDERS / Reminders, "reminders.delete", RemindersDelete, false, false,
        br#"{"list":"L","id":"I","revision":"R"}"#;
    events_create: CALENDAR / Calendar, "events.create", EventsCreate, true, true,
        br#"{"calendar":"L","fields":{"title":"A","start_ms":0,"end_ms":1}}"#;
    events_edit: CALENDAR / Calendar, "events.edit", EventsEdit, false, true,
        br#"{"calendar":"L","id":"I","revision":"R","fields":{"location":null}}"#;
    events_delete: CALENDAR / Calendar, "events.delete", EventsDelete, false, false,
        br#"{"calendar":"L","id":"I","revision":"R"}"#;
    contacts_create: CONTACTS / Contacts, "contacts.create", ContactsCreate, true, true,
        br#"{"group":"L","fields":{"given_name":"A","addresses":[{"label":null,"street":"A","city":"","region":"","postal_code":"","country":""}]}}"#;
    contacts_edit: CONTACTS / Contacts, "contacts.edit", ContactsEdit, false, true,
        br#"{"group":"L","id":"I","revision":"R","fields":{"family_name":"A","addresses":[]}}"#;
    contacts_delete: CONTACTS / Contacts, "contacts.delete", ContactsDelete, false, false,
        br#"{"group":"L","id":"I","revision":"R"}"#;
    notes_create: NOTES / Notes, "notes.create", NotesCreate, true, true,
        br#"{"folder":"L","fields":{"title":"A","body":""}}"#;
    notes_append: NOTES / Notes, "notes.append", NotesAppend, false, true,
        br#"{"folder":"L","id":"I","revision":"R","text":"A\nB"}"#;
    notes_edit: NOTES / Notes, "notes.edit", NotesEdit, false, true,
        br#"{"folder":"L","id":"I","revision":"R","old_text":"A","new_text":""}"#;
    notes_delete: NOTES / Notes, "notes.delete", NotesDelete, false, false,
        br#"{"folder":"L","id":"I","revision":"R"}"#;
}

#[test]
fn cross_ability_other_builtin_and_package_names_are_not_aliases() {
    use DecodeError::UnknownPair;
    for &Request(ability, action, input) in PAIRS {
        for other in [
            REMINDERS,
            CALENDAR,
            CONTACTS,
            NOTES,
            "@cortexkit/ability-mail",
            "@cortexkit/ability-messages",
            "@example/organizer",
        ] {
            if other != ability {
                assert_eq!(
                    decode(other, action, input),
                    Err(UnknownPair),
                    "{other} {action}"
                );
            }
        }
        for variant in [
            format!(" {ability}"),
            format!("{ability}\n"),
            format!("\"{ability}\""),
            ability.to_uppercase(),
        ] {
            assert_eq!(
                decode(&variant, action, input),
                Err(UnknownPair),
                "ability matching must be exact"
            );
        }
        for variant in [
            format!(" {action}"),
            format!("{action}\n"),
            format!("\"{action}\""),
            action.to_uppercase(),
        ] {
            assert_eq!(
                decode(ability, &variant, input),
                Err(UnknownPair),
                "action matching must be exact"
            );
        }
    }
}

#[test]
fn read_names_are_not_change_actions() {
    for (ability, actions) in [
        (
            REMINDERS,
            &["lists.list", "reminders.list", "reminders.get"][..],
        ),
        (CALENDAR, &["calendars.list", "events.list", "events.get"]),
        (CONTACTS, &["groups.list", "contacts.list", "contacts.get"]),
        (NOTES, &["folders.list", "notes.list", "notes.get"]),
        (
            "@cortexkit/ability-mail",
            &["mailboxes.list", "messages.list", "messages.get"],
        ),
        (
            "@cortexkit/ability-messages",
            &["conversations.list", "messages.list"],
        ),
    ] {
        for action in actions {
            assert_eq!(
                decode(ability, action, br#"{}"#),
                Err(DecodeError::UnknownPair),
                "{ability} {action}"
            );
        }
    }
}

pub(super) fn all_existing() -> impl Iterator<Item = (Request, Ability)> {
    PAIRS
        .iter()
        .copied()
        .filter(|request| !request.1.ends_with(".create"))
        .map(|request| {
            let ability = match request.0 {
                REMINDERS => Ability::Reminders,
                CALENDAR => Ability::Calendar,
                CONTACTS => Ability::Contacts,
                NOTES => Ability::Notes,
                _ => panic!("expected a built-in ability"),
            };
            (request, ability)
        })
}
