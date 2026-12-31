use serde::{Deserialize, Deserializer, Serialize};

/// Normalized display text: absent and empty are both the empty string, and
/// CRLF and CR use LF. Whitespace other than line endings is preserved.
#[derive(Clone, Eq, PartialEq, Serialize)]
#[serde(transparent)]
pub struct Text(String);

impl Text {
    pub fn new(value: Option<&str>) -> Self {
        Self(
            value
                .unwrap_or_default()
                .replace("\r\n", "\n")
                .replace('\r', "\n"),
        )
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(|value| Self::new(Some(&value)))
    }
}

/// The reader's milliseconds unit, rounded down to a whole second. A wire
/// value with subsecond precision is rejected, not silently changed.
#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct WholeSecondMs(i64);

impl WholeSecondMs {
    pub fn new(ms: i64) -> Option<Self> {
        ms.div_euclid(1000).checked_mul(1000).map(Self)
    }

    pub fn get(self) -> i64 {
        self.0
    }
}

impl<'de> Deserialize<'de> for WholeSecondMs {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let ms = i64::deserialize(deserializer)?;
        if ms % 1000 != 0 {
            return Err(serde::de::Error::custom(
                "expected whole seconds in milliseconds",
            ));
        }
        Ok(Self(ms))
    }
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(
    tag = "store",
    content = "values",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum ItemValues {
    Reminder(ReminderValues),
    Event(EventValues),
    Contact(Box<ContactValues>),
    #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
    Note(NoteValues),
}

/// Only what the person needs to see, not the note's expected full text or runs.
#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NoteValues {
    pub title: Text,
    pub change: NotePreview,
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NotePreview {
    Create {
        body: Text,
    },
    Append {
        added: Text,
        as_item: Option<NoteListItem>,
    },
    Edit {
        before: Text,
        after: Text,
    },
    Delete {
        changed_ms: Option<i64>,
        text: Text,
        omitted: usize,
    },
}

#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteListItem {
    ListItem,
    UntickedItem,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReminderValues {
    pub title: Text,
    pub notes: Text,
    pub due: ReminderDue,
    pub alerts: Vec<Alert>,
    /// Number of absolute alerts exactly at the native due instant. Rounding
    /// the display values could otherwise move an unrelated alert.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub alerts_at_due: usize,
    pub done: bool,
    pub completion: CompletionDate,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReminderDue {
    None,
    Instant {
        due_ms: WholeSecondMs,
    },
    Date {
        date: String,
    },
    /// Local date and clock components with no offset or time zone.
    Floating {
        date: String,
        hour: u8,
        minute: u8,
        second: u8,
    },
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CompletionDate {
    None,
    At {
        completed_ms: WholeSecondMs,
    },
    /// Completing a reminder must assign a date; this is not a date observed
    /// before the save.
    AssignedBySave,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventValues {
    pub title: Text,
    pub notes: Text,
    pub location: Text,
    pub span: EventTiming,
    /// An event not yet saved may not have an original start assigned.
    #[serde(deserialize_with = "Option::deserialize")]
    pub original_start_ms: Option<WholeSecondMs>,
    pub invitees: Vec<Invitee>,
    pub alerts: Vec<Alert>,
    pub map_place: bool,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EventTiming {
    Timed {
        start_ms: WholeSecondMs,
        end_ms: WholeSecondMs,
    },
    /// Gregorian dates in YYYY-MM-DD. The end is exclusive.
    AllDay {
        start_date: String,
        end_date: String,
    },
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Invitee {
    pub name: Text,
    pub address: Text,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Alert {
    Absolute {
        at_ms: WholeSecondMs,
    },
    Relative {
        offset_ms: WholeSecondMs,
    },
    Location {
        place: Text,
        proximity: AlertProximity,
    },
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertProximity {
    Enter,
    Leave,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContactValues {
    pub name_prefix: Text,
    pub given_name: Text,
    pub middle_name: Text,
    pub family_name: Text,
    pub previous_family_name: Text,
    pub name_suffix: Text,
    pub nickname: Text,
    pub phonetic_given_name: Text,
    pub phonetic_middle_name: Text,
    pub phonetic_family_name: Text,
    pub organization: Text,
    pub phonetic_organization: Text,
    pub phones: Vec<LabeledValue>,
    pub emails: Vec<LabeledValue>,
    pub addresses: Vec<Address>,
    pub account_id: String,
    pub group_ids: Vec<String>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LabeledValue {
    pub label: Text,
    pub value: Text,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Address {
    pub label: Text,
    pub street: Text,
    pub city: Text,
    pub sub_locality: Text,
    pub region: Text,
    pub sub_administrative_area: Text,
    pub postal_code: Text,
    pub country: Text,
    pub country_code: Text,
}
