pub(super) mod contacts;
mod fields;

use serde_json::{Map, Value};

use super::{Change, ChangeData, DecodeError, ExistingItem, NullableField, Operation, PlaceKind};
use crate::package::{parse_json_with_unique_members, PackageReason};
use fields::{id, note_passage, text, Text, BODY_BYTES, OLD_TEXT_BYTES};

const MAX_INPUT_BYTES: usize = 128 * 1024;
const REMINDERS: &str = "@cortexkit/ability-reminders";
const CALENDAR: &str = "@cortexkit/ability-calendar";
const CONTACTS: &str = "@cortexkit/ability-contacts";
const NOTES: &str = "@cortexkit/ability-notes";

const PAIRS: [(&str, &str, Operation); 15] = {
    use Operation::*;
    [
        (REMINDERS, "reminders.complete", RemindersComplete),
        (REMINDERS, "reminders.reopen", RemindersReopen),
        (REMINDERS, "reminders.create", RemindersCreate),
        (REMINDERS, "reminders.edit", RemindersEdit),
        (REMINDERS, "reminders.delete", RemindersDelete),
        (CALENDAR, "events.create", EventsCreate),
        (CALENDAR, "events.edit", EventsEdit),
        (CALENDAR, "events.delete", EventsDelete),
        (CONTACTS, "contacts.create", ContactsCreate),
        (CONTACTS, "contacts.edit", ContactsEdit),
        (CONTACTS, "contacts.delete", ContactsDelete),
        (NOTES, "notes.create", NotesCreate),
        (NOTES, "notes.append", NotesAppend),
        (NOTES, "notes.edit", NotesEdit),
        (NOTES, "notes.delete", NotesDelete),
    ]
};

#[cfg(any(organizer_changes_reviewed, test))]
pub(crate) fn organizer_actions(
    token: crate::Token,
) -> impl Iterator<Item = (&'static str, Operation)> {
    let ability = match token {
        crate::Token::Calendar => Some(CALENDAR),
        crate::Token::Reminders => Some(REMINDERS),
        crate::Token::Contacts => Some(CONTACTS),
        crate::Token::Mail | crate::Token::Messages | crate::Token::Notes => None,
    };
    PAIRS
        .into_iter()
        .filter_map(move |(name, action, operation)| {
            (Some(name) == ability).then_some((action, operation))
        })
}

/// Decode one built-in change from two exact names and a JSON request object.
pub fn decode(ability: &str, action: &str, input: &[u8]) -> Result<Change, DecodeError> {
    let operation = PAIRS
        .iter()
        .find_map(|&(name, verb, op)| (ability == name && action == verb).then_some(op))
        .ok_or(DecodeError::UnknownPair)?;
    if input.len() > MAX_INPUT_BYTES {
        return Err(DecodeError::TooLarge);
    }

    let value = parse_json_with_unique_members(input).map_err(|error| match error.reason {
        PackageReason::DuplicateMember => DecodeError::DuplicateMember,
        _ => DecodeError::Malformed,
    })?;
    let mut input = Object::new(value)?;
    let place_key = match operation.place_kind() {
        PlaceKind::List => "list",
        PlaceKind::Calendar => "calendar",
        PlaceKind::Group => "group",
        PlaceKind::Folder => "folder",
    };
    let place = input.required(place_key, id)?;
    let creating = operation.is_create();
    let existing = if creating {
        None
    } else {
        Some(ExistingItem {
            id: input.required("id", id)?,
            revision: input.required("revision", id)?,
        })
    };
    use Operation::*;
    let data = match operation {
        RemindersCreate | RemindersEdit => {
            ChangeData::Reminders(fields::reminders(input.fields(creating)?, creating)?)
        }
        EventsCreate | EventsEdit => {
            ChangeData::Events(fields::events(input.fields(creating)?, creating)?)
        }
        ContactsCreate | ContactsEdit => {
            ChangeData::Contacts(contacts::parse(input.fields(creating)?, creating)?)
        }
        NotesCreate => ChangeData::Notes(fields::notes(input.fields(true)?)?),
        NotesAppend => {
            ChangeData::AppendText(input.required("text", |v| text(v, BODY_BYTES, Text::Lines))?)
        }
        NotesEdit => ChangeData::ReplaceText {
            old: input.required("old_text", |v| note_passage(v, 1, OLD_TEXT_BYTES))?,
            new: input.required("new_text", |v| note_passage(v, 0, BODY_BYTES))?,
        },
        RemindersComplete | RemindersReopen | RemindersDelete | EventsDelete | ContactsDelete
        | NotesDelete => ChangeData::None,
    };
    input.finish(Change {
        operation,
        place,
        existing,
        data,
    })
}

type Parsed<T> = Result<T, DecodeError>;

struct Object(Map<String, Value>);

impl Object {
    fn new(value: Value) -> Parsed<Self> {
        match value {
            Value::Object(members) => Ok(Self(members)),
            _ => Err(DecodeError::Shape),
        }
    }

    fn required<T>(&mut self, key: &str, parse: impl FnOnce(Value) -> Parsed<T>) -> Parsed<T> {
        parse(self.0.remove(key).ok_or(DecodeError::Shape)?)
    }

    fn optional<T>(
        &mut self,
        key: &str,
        parse: impl FnOnce(Value) -> Parsed<T>,
    ) -> Parsed<Option<T>> {
        self.0.remove(key).map(parse).transpose()
    }

    fn nullable<T>(
        &mut self,
        key: &str,
        parse: impl FnOnce(Value) -> Parsed<T>,
    ) -> Parsed<NullableField<T>> {
        match self.0.remove(key) {
            None => Ok(NullableField::Absent),
            Some(Value::Null) => Ok(NullableField::Clear),
            Some(value) => parse(value).map(NullableField::Set),
        }
    }

    fn fields(&mut self, creating: bool) -> Parsed<Self> {
        let fields = self.required("fields", Self::new)?;
        if !creating && fields.0.is_empty() {
            return Err(DecodeError::Shape);
        }
        Ok(fields)
    }

    fn finish<T>(self, parsed: T) -> Parsed<T> {
        if !self.0.is_empty() {
            return Err(DecodeError::Shape);
        }
        Ok(parsed)
    }
}

#[cfg(test)]
mod tests;
