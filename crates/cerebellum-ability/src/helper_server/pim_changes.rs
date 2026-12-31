//! Organizer change frames. They are separate from the shared reader protocol
//! used by the PIM and Full Disk Access helpers.
//! An organizer reply is the `value` in `helper_server::Reply::Result`; the
//! framing limit applies to the whole envelope. Transport and dispatcher errors
//! still use `helper_server::Reply::Error`, except that an `apply` which already
//! reached the store worker and wasn't answered in time is `ApplyReply::Unknown`.

mod expected;
mod values;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::{
    changes::{self, target, Change, Refuse},
    package::parse_json_with_unique_members,
    scope::{validate_scope, BoundScope},
    Token,
};

pub use expected::{expected_result, matching_values, move_due_alert};
pub use values::*;

/// Maximum encoded size of an Inspect or Apply request. A change must fit in
/// full. Read requests can be larger to hold their escaped scope IDs.
pub const CHANGE_REQUEST_MAX: usize = 256 * 1024;

/// Apply the same restrictions to projected postal parts as to a replacement
/// supplied by the caller, including length, labels and allowed line endings.
#[cfg(any(organizer_changes_reviewed, test))]
pub fn postal_addresses_fit_request(value: Value) -> bool {
    changes::postal_addresses_fit_request(value)
}

/// Keeps the scope chosen by the person separate from the change arguments.
#[derive(Deserialize, Serialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
pub enum PimChangeRequest {
    Inspect {
        token: Token,
        op: String,
        args: Value,
        scope: Value,
    },
    Apply {
        token: Token,
        op: String,
        args: Box<ApplyArgs>,
        scope: Value,
    },
}

impl PimChangeRequest {
    /// Check duplicates before the JSON input becomes a map, and re-run the
    /// change decoder rather than deserializing a validated `Change` directly.
    pub fn from_frame(frame: &[u8]) -> Result<Self, ChangeRefusal> {
        if frame.len() > CHANGE_REQUEST_MAX {
            return Err(ChangeRefusal::InvalidRequest);
        }
        let value =
            parse_json_with_unique_members(frame).map_err(|_| ChangeRefusal::InvalidRequest)?;
        serde_json::from_value(value).map_err(|_| ChangeRefusal::InvalidRequest)
    }

    pub fn decode(&self) -> Result<(Change, BoundScope), ChangeRefusal> {
        let (token, op, input, scope) = match self {
            Self::Inspect {
                token,
                op,
                args,
                scope,
            } => (*token, op, args, scope),
            Self::Apply {
                token,
                op,
                args,
                scope,
            } => (*token, op, &args.input, scope),
        };
        let name = match token {
            Token::Calendar => "@cortexkit/ability-calendar",
            Token::Reminders => "@cortexkit/ability-reminders",
            Token::Contacts => "@cortexkit/ability-contacts",
            Token::Mail | Token::Messages | Token::Notes => {
                return Err(ChangeRefusal::InvalidRequest)
            }
        };
        let input = serde_json::to_vec(input).map_err(|_| ChangeRefusal::InvalidRequest)?;
        let change =
            changes::decode(name, op, &input).map_err(|_| ChangeRefusal::InvalidRequest)?;
        let scope = validate_scope(token, scope).map_err(|_| ChangeRefusal::PlaceUnavailable)?;
        if !scope.contains(change.place()) {
            return Err(ChangeRefusal::PlaceUnavailable);
        }
        Ok((change, scope))
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyArgs {
    /// The original decoder-shaped change input, including an existing item's revision.
    pub input: Value,
    pub expected: ExpectedResult,
    pub approved: Inspection,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Inspection {
    pub store: target::TargetStore,
    pub subject: InspectedSubject,
    pub place: PlaceDisplay,
    /// The other picked groups that contain the contact, for the card that
    /// names every group the change affects. The helper names only groups in
    /// the scope of the request, so there are at most as many as a scope has
    /// ids. A group that wasn't picked is never here; it appears only as an id
    /// and facts. Always empty for events and reminders.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_groups: Vec<GroupDisplay>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GroupDisplay {
    pub id: String,
    pub name: Text,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum InspectedSubject {
    Existing {
        fresh: Box<target::FreshTarget>,
        before: Box<ItemValues>,
    },
    Create {
        destination: target::Destination,
    },
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceDisplay {
    /// Besides the groups in [`Inspection::other_groups`], only the requested,
    /// picked place and its owning account may carry labels.
    pub name: Text,
    pub account: Text,
    pub name_unique: target::KnownBool,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExpectedResult {
    Present { values: Box<ItemValues> },
    Deleted,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum InspectReply {
    Inspected { inspection: Box<Inspection> },
    Refused { code: ChangeRefusal },
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApplyReply {
    Done {
        id: String,
        /// Present for a saved item; absent only for a deletion.
        #[serde(
            default,
            deserialize_with = "saved_revision",
            skip_serializing_if = "Option::is_none"
        )]
        revision: Option<String>,
        /// A default alert appeared in the store on a create that supplied none.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        added_alerts: bool,
    },
    Refused {
        code: ChangeRefusal,
    },
    Unknown,
}

fn saved_revision<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let revision = String::deserialize(deserializer)?;
    if !valid_revision(&revision) {
        return Err(serde::de::Error::custom(
            "invalid saved item revision length",
        ));
    }
    Ok(Some(revision))
}

pub(crate) fn valid_revision(revision: &str) -> bool {
    !revision.is_empty() && revision.len() <= 128
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeRefusal {
    InvalidRequest,
    ItemChanged,
    ItemNotFound,
    ItemUnverifiable,
    PlaceUnavailable,
    ItemRecurring,
    NotOrganizer,
    KindMismatch,
    ContactOutOfScope,
    ContentWouldBeLost,
    HelperUnavailable,
    NotSaved,
}

/// Refuse facts the helper just read when they don't permit the change: a
/// recurring item, someone else's event, a read-only place, or a contact that
/// is also in an unpicked group. The host already decided this from approved
/// facts; the helper repeats it so that a save never depends on the host alone.
pub fn check_inspection(
    change: &Change,
    scope: &BoundScope,
    inspection: &Inspection,
) -> Result<(), ChangeRefusal> {
    let subject = match &inspection.subject {
        InspectedSubject::Existing { fresh, .. } => target::FreshSubject::Existing(fresh),
        InspectedSubject::Create { destination } => target::FreshSubject::Create(destination),
    };
    target::check_fresh_facts(change, scope.ids(), &inspection.store, subject)
        .map_err(ChangeRefusal::from)
}

impl From<Refuse> for ChangeRefusal {
    fn from(refuse: Refuse) -> Self {
        match refuse {
            Refuse::Place | Refuse::Projection => Self::PlaceUnavailable,
            Refuse::StaleRead | Refuse::Diverged => Self::ItemChanged,
            Refuse::IncompleteTarget | Refuse::Sharing => Self::ItemUnverifiable,
            Refuse::Recurring => Self::ItemRecurring,
            Refuse::Role => Self::NotOrganizer,
            Refuse::SpanKind | Refuse::DueKind => Self::KindMismatch,
            Refuse::Membership | Refuse::LinkedContact => Self::ContactOutOfScope,
            Refuse::Preservation | Refuse::PostalFacts => Self::ContentWouldBeLost,
            // The helper knows no grants, approvals or standing rules, and
            // serves no notes, so its checks never report these.
            Refuse::Grant
            | Refuse::Locked
            | Refuse::Ambiguous
            | Refuse::LookupChanged
            | Refuse::ModeMismatch
            | Refuse::ContextMismatch
            | Refuse::Expired
            | Refuse::NotLive
            | Refuse::Declined
            | Refuse::AlwaysNotOfferable => Self::InvalidRequest,
        }
    }
}

#[cfg(test)]
mod tests;
