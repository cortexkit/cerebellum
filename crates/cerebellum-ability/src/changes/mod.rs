//! Typed requests for changing personal data through built-in abilities.
//!
//! Decoding validates only the request. A decoded change says nothing about
//! the caller's authority, the place, or the current state of an item.

pub mod approval;
mod input;
pub mod reply;
pub mod target;

#[cfg(test)]
mod tests;

pub use input::decode;
#[cfg(any(organizer_changes_reviewed, test))]
pub(crate) use input::organizer_actions;

#[cfg(any(organizer_changes_reviewed, test))]
pub(crate) fn postal_addresses_fit_request(value: serde_json::Value) -> bool {
    input::contacts::parse_addresses(value).is_ok()
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Ability {
    Reminders,
    Calendar,
    Contacts,
    Notes,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Operation {
    RemindersComplete,
    RemindersReopen,
    RemindersCreate,
    RemindersEdit,
    RemindersDelete,
    EventsCreate,
    EventsEdit,
    EventsDelete,
    ContactsCreate,
    ContactsEdit,
    ContactsDelete,
    NotesCreate,
    NotesAppend,
    NotesEdit,
    NotesDelete,
}

impl Operation {
    pub fn ability(self) -> Ability {
        use Operation::*;
        match self {
            RemindersComplete | RemindersReopen | RemindersCreate | RemindersEdit
            | RemindersDelete => Ability::Reminders,
            EventsCreate | EventsEdit | EventsDelete => Ability::Calendar,
            ContactsCreate | ContactsEdit | ContactsDelete => Ability::Contacts,
            NotesCreate | NotesAppend | NotesEdit | NotesDelete => Ability::Notes,
        }
    }

    pub fn place_kind(self) -> PlaceKind {
        match self.ability() {
            Ability::Reminders => PlaceKind::List,
            Ability::Calendar => PlaceKind::Calendar,
            Ability::Contacts => PlaceKind::Group,
            Ability::Notes => PlaceKind::Folder,
        }
    }

    pub fn is_create(self) -> bool {
        use Operation::*;
        matches!(
            self,
            RemindersCreate | EventsCreate | ContactsCreate | NotesCreate
        )
    }
}

/// Kind of place selector in the request, not the kind of a resolved place.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaceKind {
    List,
    Calendar,
    /// The `group` selector can name either a contacts group or an account.
    Group,
    Folder,
}

/// A decode refusal contains no submitted key, value, or parser diagnostic.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecodeError {
    /// The input is not a single valid JSON value.
    Malformed,
    /// Any JSON object repeats a decoded member name.
    DuplicateMember,
    /// The ability and action are not an exact supported pair.
    UnknownPair,
    /// Wrong type, missing or extra key, empty edit, or mixed or partial span.
    Shape,
    /// Invalid identifier, numeric kind or range, date, ordering, or text.
    FieldInvalid,
    /// A decoded string or collection exceeds its cap.
    FieldTooLong,
    /// The raw input exceeds 128 KiB.
    TooLarge,
}

/// A fixed refusal code. No request or trusted fact is included in the error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refuse {
    /// Missing, disabled, stale, or mismatched write grant or caller identity.
    Grant,
    /// The request place cannot be uniquely resolved as a picked place that permits writes.
    /// This also covers an unavailable target store.
    Place,
    /// The authorized read or fresh item does not match the request and its scope.
    StaleRead,
    /// A truncated read, incomplete fresh facts, unknown invitees or unknown names.
    IncompleteTarget,
    Recurring,
    Role,
    SpanKind,
    DueKind,
    /// Actual contact ownership or memberships are unknown, inconsistent or out of scope.
    Membership,
    LinkedContact,
    Locked,
    /// Unsafe Notes replacement or append, or a contact edit leaving no name.
    Preservation,
    PostalFacts,
    /// The destination's projected create result is unknown or differs from the required result.
    Projection,
    /// A verified sharing claim for an affected place lacks an identity or revision.
    Sharing,
    Ambiguous,
    LookupChanged,
    ModeMismatch,
    ContextMismatch,
    Diverged,
    Expired,
    NotLive,
    Declined,
    AlwaysNotOfferable,
}

/// A fully decoded request. Only [`decode`] can construct one.
#[derive(Eq, PartialEq)]
pub struct Change {
    operation: Operation,
    place: String,
    existing: Option<ExistingItem>,
    data: ChangeData,
}

impl Change {
    pub fn ability(&self) -> Ability {
        self.operation.ability()
    }

    pub fn operation(&self) -> Operation {
        self.operation
    }

    pub fn place(&self) -> &str {
        &self.place
    }

    /// Absent for creates. A revision identifies state, not authority.
    pub fn existing(&self) -> Option<&ExistingItem> {
        self.existing.as_ref()
    }

    pub fn data(&self) -> &ChangeData {
        &self.data
    }
}

impl std::fmt::Debug for Change {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Change").finish_non_exhaustive()
    }
}

#[derive(Eq, PartialEq)]
pub struct ExistingItem {
    pub id: String,
    pub revision: String,
}

#[derive(Eq, PartialEq)]
pub enum ChangeData {
    None,
    Reminders(ReminderFields),
    Events(EventFields),
    Contacts(ContactFields),
    Notes(NoteFields),
    AppendText(String),
    ReplaceText { old: String, new: String },
}

/// Keep omission distinct from an explicit null, even on create.
#[derive(Eq, PartialEq)]
pub enum NullableField<T> {
    Absent,
    Clear,
    Set(T),
}

#[derive(Eq, PartialEq)]
pub struct ReminderFields {
    pub title: Option<String>,
    pub notes: NullableField<String>,
    pub due_ms: NullableField<i64>,
}

#[derive(Eq, PartialEq)]
pub struct EventFields {
    pub title: Option<String>,
    pub location: NullableField<String>,
    pub notes: NullableField<String>,
    pub span: Option<EventSpan>,
}

#[derive(Eq, PartialEq)]
pub enum EventSpan {
    Timed {
        start_ms: i64,
        end_ms: i64,
    },
    /// Gregorian dates in YYYY-MM-DD. The end date is exclusive.
    Date {
        start_date: String,
        end_date: String,
    },
}

#[derive(Eq, PartialEq)]
pub struct ContactFields {
    pub given_name: NullableField<String>,
    pub family_name: NullableField<String>,
    pub organization: NullableField<String>,
    pub phones: Option<Vec<LabeledValueChange>>,
    pub emails: Option<Vec<LabeledValueChange>>,
    /// Omission preserves addresses; a supplied array replaces them all.
    pub addresses: Option<Vec<PostalAddressChange>>,
}

#[derive(Eq, PartialEq)]
pub struct LabeledValueChange {
    pub label: Option<String>,
    pub value: String,
}

#[derive(Eq, PartialEq)]
pub struct PostalAddressChange {
    pub label: Option<String>,
    pub street: String,
    pub city: String,
    pub region: String,
    pub postal_code: String,
    pub country: String,
}

#[derive(Eq, PartialEq)]
pub struct NoteFields {
    pub title: Option<String>,
    pub body: Option<String>,
}
