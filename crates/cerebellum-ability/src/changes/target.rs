//! Host-supplied grant, read and target facts for the pure change validator.
//!
//! The caller must be a host-verified interactive Fonso. The host supplies
//! these facts independently of the decoded request, including a new grant
//! generation on every authority change. Validation alone never permits a write.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Ability, Change, ChangeData, ContactFields, EventSpan, NullableField, Refuse};

#[derive(Clone, Eq, PartialEq)]
pub struct Caller {
    pub computer: String,
    pub fonso: String,
}

/// Host-issued and never reused after an authority change, even after re-enable.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct GrantGeneration(pub u64);

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KnownBool {
    Yes,
    No,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Write,
    ReadOnly,
    Unknown,
}

pub struct WriteGrant {
    pub caller: Caller,
    pub ability: Ability,
    pub generation: GrantGeneration,
    pub enabled: KnownBool,
    pub write_opt_in: KnownBool,
    pub access: Access,
    /// Stable ids picked for this grant, or None if the picks are unknown.
    pub picked_places: Option<BTreeSet<String>>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolvedPlaceKind {
    List,
    Calendar,
    ContactAccount,
    ContactGroup,
    Folder,
    Unknown,
}

/// A host-verified sharing identity and revision. Both must be nonblank so
/// that a prior approval cannot match an unversioned sharing claim.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VerifiedSharing {
    pub identity: String,
    pub revision: String,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Sharing {
    VerifiedShared(VerifiedSharing),
    VerifiedPrivate(VerifiedSharing),
    /// Lack of sharing information does not establish that a place is private.
    Unknown,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedPlace {
    /// Verified identity of the source/account to which the stable place id
    /// resolves for this grant's lifetime. This is not a display label.
    pub source: String,
    pub kind: ResolvedPlaceKind,
    pub access: Access,
    pub sharing: Sharing,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaceResolution {
    Unique(ResolvedPlace),
    Ambiguous,
    Unknown,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceFact {
    pub id: String,
    pub resolution: PlaceResolution,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetStore {
    Unavailable,
    Readable(Vec<PlaceFact>),
}

#[derive(Clone, Eq, PartialEq)]
pub struct AuthorizedRead {
    pub caller: Caller,
    pub ability: Ability,
    pub generation: GrantGeneration,
    pub place: String,
    pub item: String,
    pub revision: String,
    /// Yes only when the read is known to have no truncated members.
    pub untruncated: KnownBool,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DueKind {
    None,
    Instant,
    Date,
    Floating,
    Unknown,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReminderFacts {
    pub recurring: KnownBool,
    pub due: DueKind,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventRole {
    /// Includes a personal event with no organizer property and no attendees.
    Organizer,
    Invitee,
    None,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpanKind {
    Timed,
    Date,
    Unknown,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventFacts {
    pub recurring: KnownBool,
    pub role: EventRole,
    pub invitees: KnownBool,
    /// Native fact; a normalized all-day read may contain both dates and instants.
    pub span_kind: SpanKind,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContactMembership {
    pub id: String,
    pub kind: ResolvedPlaceKind,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContactLocation {
    pub owning_account: String,
    /// Report the complete actual membership set, independent of the scoped
    /// read projection. The owning account is not a membership.
    pub memberships: Vec<ContactMembership>,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContactNames {
    #[serde(deserialize_with = "Option::deserialize")]
    pub given_name: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub family_name: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub organization: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkedContacts {
    /// Every linked contact is within the grant's place scope. The supplier must
    /// report the owning account and the complete affected membership set,
    /// including memberships of linked records. The complete item revision must
    /// bind the actual identities and revisions of the affected records. If
    /// ownership or any affected membership cannot be represented, report
    /// `Unknown` instead.
    AllInScope,
    SomeOutside,
    Unknown,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PostalFacts {
    pub revision_covers_addresses: KnownBool,
    pub current_addresses_displayable: KnownBool,
    pub replacement_preserves_other_content: KnownBool,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ContactFacts {
    #[serde(deserialize_with = "Option::deserialize")]
    pub location: Option<ContactLocation>,
    /// None means unknown. A known set of names can contain absent fields.
    #[serde(deserialize_with = "Option::deserialize")]
    pub names: Option<ContactNames>,
    pub linked: LinkedContacts,
    pub postal: PostalFacts,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NoteFacts {
    pub locked: KnownBool,
    pub append_preserves_other_content: KnownBool,
    pub body_plain_representable: KnownBool,
    pub title_preserves_other_content: KnownBool,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetDetails {
    Reminders(ReminderFacts),
    Events(EventFacts),
    Contacts(ContactFacts),
    Notes(NoteFacts),
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FreshTarget {
    pub place: String,
    pub item: String,
    pub revision: String,
    /// Includes the Notes completeness fact. Unknown cannot authorize a change.
    pub complete: KnownBool,
    pub details: TargetDetails,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EventProjection {
    pub recurring: KnownBool,
    pub role: EventRole,
    pub invitees: KnownBool,
}

#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Destination {
    Reminders,
    Events(Option<EventProjection>),
    Contacts {
        /// Obtained from the destination, independently of the projected contact.
        #[serde(deserialize_with = "Option::deserialize")]
        owning_account: Option<String>,
        #[serde(deserialize_with = "Option::deserialize")]
        projected: Option<ContactLocation>,
    },
    Notes,
}

#[derive(Clone, Eq, PartialEq)]
pub enum Subject {
    Existing {
        read: Option<AuthorizedRead>,
        fresh: Option<Box<FreshTarget>>,
    },
    Create(Destination),
}

impl Subject {
    fn canonicalize_memberships(&mut self) {
        let Self::Existing {
            fresh: Some(fresh), ..
        } = self
        else {
            return;
        };
        if let TargetDetails::Contacts(ContactFacts {
            location: Some(location),
            ..
        }) = &mut fresh.details
        {
            // Membership order is not a change to the actual membership set.
            location
                .memberships
                .sort_unstable_by(|a, b| a.id.cmp(&b.id));
        }
    }
}

pub struct TargetFacts {
    pub caller: Caller,
    pub current_generation: Option<GrantGeneration>,
    pub grant: Option<WriteGrant>,
    pub store: TargetStore,
    pub subject: Subject,
}

/// Exact per-place sharing binding, ordered by stable place id.
pub type SharingBinding = BTreeMap<String, Sharing>;

#[derive(Eq, PartialEq)]
struct BoundPlace {
    source: String,
    kind: ResolvedPlaceKind,
    access: Access,
}

/// Relevant validated facts for comparison with a fresh snapshot. This is not
/// authorization; the change and any approval must be checked separately.
#[derive(Eq, PartialEq)]
pub struct ValidatedTarget {
    caller: Caller,
    generation: GrantGeneration,
    place: String,
    affected_places: BTreeMap<String, BoundPlace>,
    sharing: SharingBinding,
    subject: Subject,
    standing_eligible: bool,
}

impl ValidatedTarget {
    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    pub fn generation(&self) -> GrantGeneration {
        self.generation
    }

    pub fn place(&self) -> &str {
        &self.place
    }

    pub fn sharing(&self) -> &SharingBinding {
        &self.sharing
    }

    /// Whether these facts permit considering a standing rule. The operation
    /// can still require a prompt regardless of the target (for example delete).
    pub fn target_allows_standing(&self) -> bool {
        self.standing_eligible
    }
}

/// Verify authority, the selected place, and the subject of a decoded change.
/// Only affected places are included in the resulting comparison snapshot.
pub fn validate(change: &Change, facts: &TargetFacts) -> Result<ValidatedTarget, Refuse> {
    let (generation, picks) = check_grant(change, facts)?;
    let (places, request) = check_place(change, picks, &facts.store)?;

    let (standing_eligible, contact) = if change.operation().is_create() {
        let Subject::Create(destination) = &facts.subject else {
            return Err(Refuse::Projection);
        };
        (true, check_destination(change, request.kind, destination)?)
    } else {
        check_existing(change, request.kind, facts, generation)?
    };
    let (affected_places, sharing) = bind_places(change, picks, places, request, contact)?;

    let mut subject = facts.subject.clone();
    subject.canonicalize_memberships();
    Ok(ValidatedTarget {
        caller: facts.caller.clone(),
        generation,
        place: change.place().to_owned(),
        affected_places,
        sharing,
        subject,
        standing_eligible,
    })
}

/// The facts one store supplies about the subject of a change, without the
/// host's record of what the caller read.
pub(crate) enum FreshSubject<'a> {
    Existing(&'a FreshTarget),
    Create(&'a Destination),
}

/// Apply the place and item rules of [`validate`] to facts that were just read
/// from the store. The process that calls this does not know the caller or the
/// grant, so passing says only that the target can be changed, not that anyone
/// may change it.
pub(crate) fn check_fresh_facts(
    change: &Change,
    picks: &BTreeSet<String>,
    store: &TargetStore,
    subject: FreshSubject<'_>,
) -> Result<(), Refuse> {
    let (places, request) = check_place(change, picks, store)?;
    let contact = match (subject, change.existing()) {
        (FreshSubject::Create(destination), None) => {
            check_destination(change, request.kind, destination)?
        }
        (FreshSubject::Existing(fresh), Some(_)) => {
            check_fresh(change, request.kind, fresh, KnownBool::Yes)?.1
        }
        _ => return Err(Refuse::Projection),
    };
    bind_places(change, picks, places, request, contact).map(|_| ())
}

fn check_place<'a>(
    change: &Change,
    picks: &BTreeSet<String>,
    store: &'a TargetStore,
) -> Result<(&'a [PlaceFact], &'a ResolvedPlace), Refuse> {
    let TargetStore::Readable(places) = store else {
        return Err(Refuse::Place);
    };
    let request = resolve(places, change.place(), Refuse::Place)?;
    if !matches!(
        (change.ability(), request.kind),
        (Ability::Reminders, ResolvedPlaceKind::List)
            | (Ability::Calendar, ResolvedPlaceKind::Calendar)
            | (
                Ability::Contacts,
                ResolvedPlaceKind::ContactAccount | ResolvedPlaceKind::ContactGroup
            )
            | (Ability::Notes, ResolvedPlaceKind::Folder)
    ) || !can_write(picks, change.place(), request)
    {
        return Err(Refuse::Place);
    }
    Ok((places, request))
}

fn bind_places(
    change: &Change,
    picks: &BTreeSet<String>,
    places: &[PlaceFact],
    request: &ResolvedPlace,
    contact: Option<&ContactLocation>,
) -> Result<(BTreeMap<String, BoundPlace>, SharingBinding), Refuse> {
    let mut affected_places = BTreeMap::new();
    let mut sharing = BTreeMap::new();
    let mut bind = |id: &str, place: &ResolvedPlace| {
        match &place.sharing {
            Sharing::VerifiedShared(fact) | Sharing::VerifiedPrivate(fact)
                if !present(&fact.identity) || !present(&fact.revision) =>
            {
                return Err(Refuse::Sharing);
            }
            _ => {}
        }
        affected_places.insert(
            id.to_owned(),
            BoundPlace {
                source: place.source.clone(),
                kind: place.kind,
                access: place.access,
            },
        );
        sharing.insert(id.to_owned(), place.sharing.clone());
        Ok(())
    };
    bind(change.place(), request)?;
    if let Some(location) = contact {
        let code = if change.operation().is_create() {
            Refuse::Projection
        } else {
            Refuse::Membership
        };
        let owner = resolve(places, &location.owning_account, code)?;
        // A group change also affects the owning account, even though the
        // account itself does not have to be picked.
        if owner.kind != ResolvedPlaceKind::ContactAccount || !permits_write(owner) {
            return Err(code);
        }
        bind(&location.owning_account, owner)?;
        let mut seen = BTreeSet::new();
        for member in &location.memberships {
            if member.kind != ResolvedPlaceKind::ContactGroup || !seen.insert(member.id.as_str()) {
                return Err(code);
            }
            let group = resolve(places, &member.id, code)?;
            if group.kind != member.kind || !can_write(picks, &member.id, group) {
                return Err(code);
            }
            bind(&member.id, group)?;
        }
    }
    Ok((affected_places, sharing))
}

fn present(value: &str) -> bool {
    !value.trim().is_empty()
}

fn check_grant<'a>(
    change: &Change,
    facts: &'a TargetFacts,
) -> Result<(GrantGeneration, &'a BTreeSet<String>), Refuse> {
    let grant = facts.grant.as_ref().ok_or(Refuse::Grant)?;
    let picks = grant.picked_places.as_ref().ok_or(Refuse::Grant)?;
    if !present(&facts.caller.computer)
        || !present(&facts.caller.fonso)
        || grant.caller != facts.caller
        || grant.ability != change.ability()
        || facts.current_generation != Some(grant.generation)
        || grant.enabled != KnownBool::Yes
        || grant.write_opt_in != KnownBool::Yes
        || grant.access != Access::Write
    {
        return Err(Refuse::Grant);
    }
    Ok((grant.generation, picks))
}

fn resolve<'a>(
    places: &'a [PlaceFact],
    id: &str,
    code: Refuse,
) -> Result<&'a ResolvedPlace, Refuse> {
    if !present(id) {
        return Err(code);
    }
    let mut matching = places.iter().filter(|place| place.id == id);
    let Some(PlaceFact {
        resolution: PlaceResolution::Unique(place),
        ..
    }) = matching.next()
    else {
        return Err(code);
    };
    if matching.next().is_some() || !present(&place.source) {
        return Err(code);
    }
    Ok(place)
}

fn can_write(picks: &BTreeSet<String>, id: &str, place: &ResolvedPlace) -> bool {
    picks.contains(id) && permits_write(place)
}

fn permits_write(place: &ResolvedPlace) -> bool {
    // Contacts cannot confirm writability in advance; it rejects a save to a read-only place.
    matches!(
        (place.kind, place.access),
        (_, Access::Write)
            | (
                ResolvedPlaceKind::ContactAccount | ResolvedPlaceKind::ContactGroup,
                Access::Unknown
            )
    )
}

fn check_destination<'a>(
    change: &Change,
    kind: ResolvedPlaceKind,
    destination: &'a Destination,
) -> Result<Option<&'a ContactLocation>, Refuse> {
    match (change.ability(), destination) {
        (Ability::Reminders, Destination::Reminders) | (Ability::Notes, Destination::Notes) => {
            Ok(None)
        }
        (
            Ability::Calendar,
            Destination::Events(Some(EventProjection {
                recurring: KnownBool::No,
                role: EventRole::Organizer,
                invitees: KnownBool::No,
            })),
        ) => Ok(None),
        (
            Ability::Contacts,
            Destination::Contacts {
                owning_account: Some(owner),
                projected: Some(projected),
            },
        ) if *owner == projected.owning_account => {
            let exact = match (kind, projected.memberships.as_slice()) {
                (ResolvedPlaceKind::ContactAccount, []) => owner == change.place(),
                (ResolvedPlaceKind::ContactGroup, [group]) => {
                    group.id == change.place() && group.kind == ResolvedPlaceKind::ContactGroup
                }
                _ => false,
            };
            if !exact {
                return Err(Refuse::Projection);
            }
            Ok(Some(projected))
        }
        _ => Err(Refuse::Projection),
    }
}

fn check_existing<'a>(
    change: &Change,
    kind: ResolvedPlaceKind,
    facts: &'a TargetFacts,
    generation: GrantGeneration,
) -> Result<(bool, Option<&'a ContactLocation>), Refuse> {
    let selection = change.existing().ok_or(Refuse::StaleRead)?;
    let Subject::Existing {
        read: Some(read),
        fresh,
    } = &facts.subject
    else {
        return Err(Refuse::StaleRead);
    };
    if read.caller != facts.caller
        || read.ability != change.ability()
        || read.generation != generation
        || read.place != change.place()
        || read.item != selection.id
        || read.revision != selection.revision
    {
        return Err(Refuse::StaleRead);
    }
    let fresh = fresh.as_ref().ok_or(Refuse::IncompleteTarget)?;
    check_fresh(change, kind, fresh, read.untruncated)
}

fn check_fresh<'a>(
    change: &Change,
    kind: ResolvedPlaceKind,
    fresh: &'a FreshTarget,
    read_untruncated: KnownBool,
) -> Result<(bool, Option<&'a ContactLocation>), Refuse> {
    let selection = change.existing().ok_or(Refuse::StaleRead)?;
    if fresh.place != change.place()
        || fresh.item != selection.id
        || fresh.revision != selection.revision
    {
        return Err(Refuse::StaleRead);
    }
    if fresh.complete != KnownBool::Yes || read_untruncated != KnownBool::Yes {
        return Err(Refuse::IncompleteTarget);
    }

    match (&fresh.details, change.ability()) {
        (TargetDetails::Reminders(facts), Ability::Reminders) => {
            check_reminder(change, facts)?;
            Ok((true, None))
        }
        (TargetDetails::Events(facts), Ability::Calendar) => {
            let standing = check_event(change, facts)?;
            Ok((standing, None))
        }
        (TargetDetails::Contacts(facts), Ability::Contacts) => {
            let (standing, location) = check_contact(change, kind, facts)?;
            Ok((standing, Some(location)))
        }
        (TargetDetails::Notes(facts), Ability::Notes) => {
            check_note(change, facts)?;
            Ok((true, None))
        }
        _ => Err(Refuse::IncompleteTarget),
    }
}

fn check_reminder(change: &Change, facts: &ReminderFacts) -> Result<(), Refuse> {
    if facts.recurring != KnownBool::No {
        return Err(Refuse::Recurring);
    }
    let changes_due = matches!(change.data(), ChangeData::Reminders(fields)
        if !matches!(fields.due_ms, NullableField::Absent));
    if facts.due == DueKind::Unknown
        || (changes_due && matches!(facts.due, DueKind::Date | DueKind::Floating))
    {
        return Err(Refuse::DueKind);
    }
    Ok(())
}

fn check_event(change: &Change, facts: &EventFacts) -> Result<bool, Refuse> {
    if facts.recurring != KnownBool::No {
        return Err(Refuse::Recurring);
    }
    if facts.role != EventRole::Organizer {
        return Err(Refuse::Role);
    }
    let standing = match facts.invitees {
        KnownBool::No => true,
        KnownBool::Yes => false,
        KnownBool::Unknown => return Err(Refuse::IncompleteTarget),
    };
    if let ChangeData::Events(fields) = change.data() {
        if let Some(span) = &fields.span {
            if !matches!(
                (facts.span_kind, span),
                (SpanKind::Timed, EventSpan::Timed { .. })
                    | (SpanKind::Date, EventSpan::Date { .. })
            ) {
                return Err(Refuse::SpanKind);
            }
        }
    }
    Ok(standing)
}

fn check_contact<'a>(
    change: &Change,
    kind: ResolvedPlaceKind,
    facts: &'a ContactFacts,
) -> Result<(bool, &'a ContactLocation), Refuse> {
    let location = facts.location.as_ref().ok_or(Refuse::Membership)?;
    let standing = match kind {
        ResolvedPlaceKind::ContactAccount if location.owning_account == change.place() => {
            location.memberships.is_empty()
        }
        ResolvedPlaceKind::ContactGroup
            if location
                .memberships
                .iter()
                .any(|group| group.id == change.place()) =>
        {
            location.memberships.len() == 1
        }
        _ => return Err(Refuse::Membership),
    };
    if facts.linked != LinkedContacts::AllInScope {
        return Err(Refuse::LinkedContact);
    }
    let names = facts.names.as_ref().ok_or(Refuse::IncompleteTarget)?;
    if let ChangeData::Contacts(fields) = change.data() {
        if !result_has_name(names, fields) {
            return Err(Refuse::Preservation);
        }
        if fields.addresses.is_some()
            && (facts.postal.revision_covers_addresses != KnownBool::Yes
                || facts.postal.current_addresses_displayable != KnownBool::Yes
                || facts.postal.replacement_preserves_other_content != KnownBool::Yes)
        {
            return Err(Refuse::PostalFacts);
        }
    }
    Ok((standing, location))
}

fn result_has_name(names: &ContactNames, fields: &ContactFields) -> bool {
    [
        (&fields.given_name, &names.given_name),
        (&fields.family_name, &names.family_name),
        (&fields.organization, &names.organization),
    ]
    .into_iter()
    .any(|(patch, current)| match patch {
        NullableField::Absent => current.as_deref().is_some_and(present),
        NullableField::Clear => false,
        NullableField::Set(value) => present(value),
    })
}

fn check_note(change: &Change, facts: &NoteFacts) -> Result<(), Refuse> {
    if facts.locked != KnownBool::No {
        return Err(Refuse::Locked);
    }
    let preserves = match change.data() {
        ChangeData::AppendText(_) => facts.append_preserves_other_content == KnownBool::Yes,
        ChangeData::Notes(fields) => {
            (fields.body.is_none() || facts.body_plain_representable == KnownBool::Yes)
                && (fields.title.is_none() || facts.title_preserves_other_content == KnownBool::Yes)
        }
        _ => true,
    };
    if !preserves {
        return Err(Refuse::Preservation);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::decode;
    use KnownBool::{No, Unknown, Yes};
    use ResolvedPlaceKind::{Calendar, ContactAccount, ContactGroup, Folder, List};

    fn request(kind: ResolvedPlaceKind, action: &str, members: &str) -> Change {
        let (ability, key, place) = match kind {
            List => ("reminders", "list", "P"),
            Calendar => ("calendar", "calendar", "P"),
            ContactGroup => ("contacts", "group", "P"),
            ContactAccount => ("contacts", "group", "A"),
            Folder => ("notes", "folder", "P"),
            ResolvedPlaceKind::Unknown => unreachable!(),
        };
        let selection = if action.ends_with(".create") {
            ""
        } else {
            r#", "id":"I", "revision":"R""#
        };
        let input = format!(r#"{{"{key}":"{place}"{selection}{members}}}"#);
        decode(
            &format!("@cortexkit/ability-{ability}"),
            action,
            input.as_bytes(),
        )
        .unwrap()
    }

    fn place(id: &str, kind: ResolvedPlaceKind) -> PlaceFact {
        PlaceFact {
            id: id.into(),
            resolution: PlaceResolution::Unique(ResolvedPlace {
                source: format!("source-{id}"),
                kind,
                access: Access::Write,
                sharing: Sharing::VerifiedShared(VerifiedSharing {
                    identity: format!("sharing-{id}"),
                    revision: "s0".into(),
                }),
            }),
        }
    }

    fn base(change: &Change, kind: ResolvedPlaceKind, subject: Subject) -> TargetFacts {
        let caller = Caller {
            computer: "computer".into(),
            fonso: "fonso".into(),
        };
        let generation = GrantGeneration(7);
        TargetFacts {
            grant: Some(WriteGrant {
                caller: caller.clone(),
                ability: change.ability(),
                generation,
                enabled: Yes,
                access: Access::Write,
                write_opt_in: Yes,
                picked_places: Some(BTreeSet::from([change.place().into()])),
            }),
            caller,
            current_generation: Some(generation),
            store: TargetStore::Readable(vec![place(change.place(), kind)]),
            subject,
        }
    }

    fn existing(change: &Change, kind: ResolvedPlaceKind, details: TargetDetails) -> TargetFacts {
        let mut facts = base(
            change,
            kind,
            Subject::Existing {
                read: None,
                fresh: None,
            },
        );
        facts.subject = Subject::Existing {
            read: Some(AuthorizedRead {
                caller: facts.caller.clone(),
                ability: change.ability(),
                generation: facts.current_generation.unwrap(),
                place: change.place().into(),
                item: "I".into(),
                revision: "R".into(),
                untruncated: Yes,
            }),
            fresh: Some(Box::new(FreshTarget {
                place: change.place().into(),
                item: "I".into(),
                revision: "R".into(),
                complete: Yes,
                details,
            })),
        };
        facts
    }

    fn read_and_fresh(facts: &mut TargetFacts) -> (&mut AuthorizedRead, &mut FreshTarget) {
        let Subject::Existing {
            read: Some(read),
            fresh: Some(fresh),
        } = &mut facts.subject
        else {
            unreachable!()
        };
        (read, fresh)
    }

    fn places(facts: &mut TargetFacts) -> &mut Vec<PlaceFact> {
        let TargetStore::Readable(places) = &mut facts.store else {
            unreachable!()
        };
        places
    }

    fn resolved<'a>(facts: &'a mut TargetFacts, id: &str) -> &'a mut ResolvedPlace {
        let row = places(facts).iter_mut().find(|row| row.id == id).unwrap();
        let PlaceResolution::Unique(place) = &mut row.resolution else {
            unreachable!()
        };
        place
    }

    fn refused(change: &Change, facts: &TargetFacts, code: Refuse) {
        assert_eq!(validate(change, facts).err(), Some(code));
    }

    fn reminder(recurring: KnownBool, due: DueKind) -> TargetDetails {
        TargetDetails::Reminders(ReminderFacts { recurring, due })
    }

    #[test]
    fn requires_exact_current_enabled_opted_in_write_grant() {
        let change = request(List, "reminders.complete", "");
        let good = || existing(&change, List, reminder(No, DueKind::None));
        let failures: &[fn(&mut TargetFacts)] = &[
            |f| f.grant = None,
            |f| f.current_generation = None,
            |f| f.current_generation = Some(GrantGeneration(8)),
            |f| f.caller.computer.clear(),
            |f| f.caller.fonso.clear(),
            |f| f.grant.as_mut().unwrap().caller.computer = "other".into(),
            |f| f.grant.as_mut().unwrap().caller.fonso = "other".into(),
            |f| f.grant.as_mut().unwrap().ability = Ability::Notes,
            |f| f.grant.as_mut().unwrap().enabled = No,
            |f| f.grant.as_mut().unwrap().enabled = Unknown,
            |f| f.grant.as_mut().unwrap().write_opt_in = No,
            |f| f.grant.as_mut().unwrap().write_opt_in = Unknown,
            |f| f.grant.as_mut().unwrap().access = Access::ReadOnly,
            |f| f.grant.as_mut().unwrap().access = Access::Unknown,
            |f| f.grant.as_mut().unwrap().picked_places = None,
        ];
        assert!(validate(&change, &good()).is_ok());
        for fail in failures {
            let mut facts = good();
            fail(&mut facts);
            refused(&change, &facts, Refuse::Grant);
        }
    }

    #[test]
    fn requires_a_unique_picked_writable_resolved_place() {
        let change = request(List, "reminders.complete", "");
        let good = || existing(&change, List, reminder(No, DueKind::None));
        let failures: &[fn(&mut TargetFacts)] = &[
            |f| f.store = TargetStore::Unavailable,
            |f| places(f).clear(),
            |f| places(f).push(place("P", List)),
            |f| places(f)[0].resolution = PlaceResolution::Ambiguous,
            |f| places(f)[0].resolution = PlaceResolution::Unknown,
            |f| resolved(f, "P").source.clear(),
            |f| resolved(f, "P").kind = Folder,
            |f| resolved(f, "P").kind = ResolvedPlaceKind::Unknown,
            |f| resolved(f, "P").access = Access::ReadOnly,
            |f| resolved(f, "P").access = Access::Unknown,
            |f| {
                f.grant
                    .as_mut()
                    .unwrap()
                    .picked_places
                    .as_mut()
                    .unwrap()
                    .clear()
            },
        ];
        assert!(validate(&change, &good()).is_ok());
        for fail in failures {
            let mut facts = good();
            fail(&mut facts);
            refused(&change, &facts, Refuse::Place);
        }
    }

    #[test]
    fn verified_sharing_requires_both_identity_and_revision() {
        let change = request(List, "reminders.complete", "");
        let mut facts = existing(&change, List, reminder(No, DueKind::None));
        for claim in [Sharing::VerifiedShared, Sharing::VerifiedPrivate] {
            for (identity, revision) in [("", "s0"), ("share", ""), (" \t", "s0"), ("share", " \t")]
            {
                resolved(&mut facts, "P").sharing = claim(VerifiedSharing {
                    identity: identity.into(),
                    revision: revision.into(),
                });
                refused(&change, &facts, Refuse::Sharing);
            }
        }
    }

    #[test]
    fn requires_read_scope_and_matching_read_and_fresh_item_place_revision() {
        let change = request(List, "reminders.reopen", "");
        let good = || existing(&change, List, reminder(No, DueKind::None));
        let failures: &[fn(&mut TargetFacts)] = &[
            |f| read_and_fresh(f).0.caller.computer = "other".into(),
            |f| read_and_fresh(f).0.caller.fonso = "other".into(),
            |f| read_and_fresh(f).0.ability = Ability::Notes,
            |f| read_and_fresh(f).0.generation = GrantGeneration(6),
            |f| read_and_fresh(f).0.place = "other".into(),
            |f| read_and_fresh(f).0.item = "other".into(),
            |f| read_and_fresh(f).0.revision = "other".into(),
            |f| read_and_fresh(f).1.place = "other".into(),
            |f| read_and_fresh(f).1.item = "other".into(),
            |f| read_and_fresh(f).1.revision = "other".into(),
            |f| {
                f.subject = Subject::Existing {
                    read: None,
                    fresh: None,
                }
            },
        ];
        assert!(validate(&change, &good()).is_ok());
        for fail in failures {
            let mut facts = good();
            fail(&mut facts);
            refused(&change, &facts, Refuse::StaleRead);
        }
    }

    #[test]
    fn truncated_read_or_incomplete_fresh_target_blocks_every_existing_operation() {
        for (kind, action, members, details) in [
            (List, "reminders.complete", "", reminder(No, DueKind::None)),
            (List, "reminders.reopen", "", reminder(No, DueKind::None)),
            (
                List,
                "reminders.edit",
                r#", "fields":{"title":"A"}"#,
                reminder(No, DueKind::None),
            ),
            (List, "reminders.delete", "", reminder(No, DueKind::None)),
            (
                Calendar,
                "events.edit",
                r#", "fields":{"title":"A"}"#,
                event(No, EventRole::Organizer, No, SpanKind::Timed),
            ),
            (
                Calendar,
                "events.delete",
                "",
                event(No, EventRole::Organizer, No, SpanKind::Timed),
            ),
            (
                ContactAccount,
                "contacts.edit",
                r#", "fields":{"given_name":"A"}"#,
                contact(&[]),
            ),
            (ContactAccount, "contacts.delete", "", contact(&[])),
            (
                Folder,
                "notes.append",
                r#", "text":"A""#,
                note(No, Yes, Unknown, Unknown),
            ),
            (
                Folder,
                "notes.edit",
                r#", "fields":{"title":"A"}"#,
                note(No, Unknown, Unknown, Yes),
            ),
            (
                Folder,
                "notes.delete",
                "",
                note(No, Unknown, Unknown, Unknown),
            ),
        ] {
            let change = request(kind, action, members);
            let mut facts = existing(&change, kind, details);
            assert!(validate(&change, &facts).is_ok(), "{action}");
            for coverage in [No, Unknown] {
                read_and_fresh(&mut facts).0.untruncated = coverage;
                refused(&change, &facts, Refuse::IncompleteTarget);
            }
            read_and_fresh(&mut facts).0.untruncated = Yes;
            for completeness in [No, Unknown] {
                read_and_fresh(&mut facts).1.complete = completeness;
                refused(&change, &facts, Refuse::IncompleteTarget);
            }
        }
    }

    #[test]
    fn reminders_require_nonrecurrence_and_only_change_an_instant_or_absent_due() {
        for (action, members, changes_due) in [
            ("reminders.edit", r#", "fields":{"due_ms":100}"#, true),
            ("reminders.edit", r#", "fields":{"due_ms":null}"#, true),
            ("reminders.edit", r#", "fields":{"title":"A"}"#, false),
            ("reminders.complete", "", false),
            ("reminders.reopen", "", false),
            ("reminders.delete", "", false),
        ] {
            let change = request(List, action, members);
            for recurring in [Yes, Unknown] {
                let facts = existing(&change, List, reminder(recurring, DueKind::Instant));
                refused(&change, &facts, Refuse::Recurring);
            }
            for due in [
                DueKind::None,
                DueKind::Instant,
                DueKind::Date,
                DueKind::Floating,
                DueKind::Unknown,
            ] {
                let facts = existing(&change, List, reminder(No, due));
                if due == DueKind::Unknown
                    || (changes_due && matches!(due, DueKind::Date | DueKind::Floating))
                {
                    refused(&change, &facts, Refuse::DueKind);
                } else {
                    assert!(validate(&change, &facts).is_ok(), "{action} {due:?}");
                }
            }
        }
    }

    fn event(
        recurring: KnownBool,
        role: EventRole,
        invitees: KnownBool,
        span_kind: SpanKind,
    ) -> TargetDetails {
        TargetDetails::Events(EventFacts {
            recurring,
            role,
            invitees,
            span_kind,
        })
    }

    #[test]
    fn events_require_nonrecurrence_organizer_and_known_invitees() {
        for (action, members) in [
            ("events.edit", r#", "fields":{"title":"A"}"#),
            ("events.delete", ""),
        ] {
            let change = request(Calendar, action, members);
            let snapshot = |recurring, role, invitees| {
                existing(
                    &change,
                    Calendar,
                    event(recurring, role, invitees, SpanKind::Unknown),
                )
            };
            assert!(validate(&change, &snapshot(No, EventRole::Organizer, No))
                .unwrap()
                .target_allows_standing());
            assert!(!validate(&change, &snapshot(No, EventRole::Organizer, Yes))
                .unwrap()
                .target_allows_standing());
            refused(
                &change,
                &snapshot(No, EventRole::Organizer, Unknown),
                Refuse::IncompleteTarget,
            );
            for recurring in [Yes, Unknown] {
                refused(
                    &change,
                    &snapshot(recurring, EventRole::Organizer, No),
                    Refuse::Recurring,
                );
            }
            for role in [EventRole::Invitee, EventRole::None, EventRole::Unknown] {
                refused(&change, &snapshot(No, role, No), Refuse::Role);
            }
        }
    }

    #[test]
    fn supplied_event_span_must_match_native_span_kind() {
        for (members, required) in [
            (
                r#", "fields":{"start_ms":100,"end_ms":200}"#,
                Some(SpanKind::Timed),
            ),
            (
                r#", "fields":{"start_date":"2030-01-01","end_date":"2030-01-02"}"#,
                Some(SpanKind::Date),
            ),
            (r#", "fields":{"title":"A"}"#, None),
        ] {
            let change = request(Calendar, "events.edit", members);
            for kind in [SpanKind::Timed, SpanKind::Date, SpanKind::Unknown] {
                let facts = existing(&change, Calendar, event(No, EventRole::Organizer, No, kind));
                if required.is_some_and(|required| kind != required) {
                    refused(&change, &facts, Refuse::SpanKind);
                } else {
                    assert!(validate(&change, &facts).is_ok());
                }
            }
        }
    }

    fn note(
        locked: KnownBool,
        append: KnownBool,
        body: KnownBool,
        title: KnownBool,
    ) -> TargetDetails {
        TargetDetails::Notes(NoteFacts {
            locked,
            append_preserves_other_content: append,
            body_plain_representable: body,
            title_preserves_other_content: title,
        })
    }

    #[test]
    fn notes_require_unlocked_and_the_preservation_fact_for_each_changed_field() {
        for (action, members, needs) in [
            ("notes.append", r#", "text":"A""#, [true, false, false]),
            (
                "notes.edit",
                r#", "fields":{"body":""}"#,
                [false, true, false],
            ),
            (
                "notes.edit",
                r#", "fields":{"title":"A"}"#,
                [false, false, true],
            ),
            (
                "notes.edit",
                r#", "fields":{"body":"","title":"A"}"#,
                [false, true, true],
            ),
            ("notes.delete", "", [false, false, false]),
        ] {
            let change = request(Folder, action, members);
            let baseline = needs.map(|needed| if needed { Yes } else { Unknown });
            let snapshot = |locked, [append, body, title]: [KnownBool; 3]| {
                existing(&change, Folder, note(locked, append, body, title))
            };
            assert!(validate(&change, &snapshot(No, baseline)).is_ok());
            for lock in [Yes, Unknown] {
                refused(&change, &snapshot(lock, baseline), Refuse::Locked);
            }
            for (index, needed) in needs.into_iter().enumerate() {
                if needed {
                    for missing in [No, Unknown] {
                        let mut flags = [Yes; 3];
                        flags[index] = missing;
                        refused(&change, &snapshot(No, flags), Refuse::Preservation);
                    }
                }
            }
        }
    }

    fn location(owner: &str, memberships: &[&str]) -> ContactLocation {
        ContactLocation {
            owning_account: owner.into(),
            memberships: memberships
                .iter()
                .map(|id| ContactMembership {
                    id: (*id).into(),
                    kind: ContactGroup,
                })
                .collect(),
        }
    }

    fn contact(groups: &[&str]) -> TargetDetails {
        TargetDetails::Contacts(ContactFacts {
            location: Some(location("A", groups)),
            names: Some(ContactNames {
                given_name: Some("A name".into()),
                family_name: None,
                organization: Some("\u{2003}".into()),
            }),
            linked: LinkedContacts::AllInScope,
            postal: PostalFacts {
                revision_covers_addresses: Yes,
                current_addresses_displayable: Yes,
                replacement_preserves_other_content: Yes,
            },
        })
    }

    fn contact_facts(facts: &mut TargetFacts) -> &mut ContactFacts {
        let TargetDetails::Contacts(contact) = &mut read_and_fresh(facts).1.details else {
            unreachable!()
        };
        contact
    }

    fn pick(facts: &mut TargetFacts, id: &str) {
        facts
            .grant
            .as_mut()
            .unwrap()
            .picked_places
            .as_mut()
            .unwrap()
            .insert(id.into());
    }

    fn contact_setup(change: &Change, kind: ResolvedPlaceKind, groups: &[&str]) -> TargetFacts {
        let mut facts = existing(change, kind, contact(groups));
        if kind == ContactGroup {
            places(&mut facts).push(place("A", ContactAccount));
        }
        for id in groups.iter().copied().collect::<BTreeSet<_>>() {
            if id != change.place() {
                places(&mut facts).push(place(id, ContactGroup));
            }
            pick(&mut facts, id);
        }
        facts
    }

    #[test]
    fn contact_scope_uses_owning_account_and_every_actual_membership() {
        for kind in [ContactAccount, ContactGroup] {
            let change = request(kind, "contacts.edit", r#", "fields":{"phones":[]}"#);
            for groups in [&[][..], &["P"][..], &["P", "Q"][..]] {
                let mut facts = contact_setup(&change, kind, groups);
                if groups.is_empty() && kind == ContactGroup {
                    refused(&change, &facts, Refuse::Membership);
                } else {
                    let eligible = if kind == ContactAccount {
                        groups.is_empty()
                    } else {
                        groups == ["P"]
                    };
                    assert_eq!(
                        validate(&change, &facts).unwrap().target_allows_standing(),
                        eligible
                    );
                }
                contact_facts(&mut facts).location = None;
                refused(&change, &facts, Refuse::Membership);
            }
            let mut facts = contact_setup(&change, kind, &["P", "Q"]);
            assert!(validate(&change, &facts).is_ok());
            resolved(&mut facts, "Q").access = Access::ReadOnly;
            refused(&change, &facts, Refuse::Membership);
            resolved(&mut facts, "Q").access = Access::Write;
            facts
                .grant
                .as_mut()
                .unwrap()
                .picked_places
                .as_mut()
                .unwrap()
                .remove("Q");
            refused(&change, &facts, Refuse::Membership);

            let mut facts = contact_setup(&change, kind, &["P"]);
            assert!(validate(&change, &facts).is_ok());
            contact_facts(&mut facts)
                .location
                .as_mut()
                .unwrap()
                .memberships[0]
                .kind = ContactAccount;
            refused(&change, &facts, Refuse::Membership);
            let facts = contact_setup(&change, kind, &["P", "P"]);
            refused(&change, &facts, Refuse::Membership);
        }
        let change = request(
            ContactAccount,
            "contacts.edit",
            r#", "fields":{"phones":[]}"#,
        );
        let mut facts = contact_setup(&change, ContactAccount, &["P"]);
        contact_facts(&mut facts)
            .location
            .as_mut()
            .unwrap()
            .owning_account = "other".into();
        places(&mut facts).push(place("other", ContactAccount));
        refused(&change, &facts, Refuse::Membership);
    }

    #[test]
    fn contact_binding_orders_affected_sharing_and_ignores_outside_places() {
        let change = request(ContactGroup, "contacts.edit", r#", "fields":{"phones":[]}"#);
        let mut facts = contact_setup(&change, ContactGroup, &["Q", "P"]);
        let bound = validate(&change, &facts).unwrap();
        assert_eq!(
            bound
                .sharing()
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["A", "P", "Q"]
        );
        places(&mut facts).push(PlaceFact {
            id: "outside".into(),
            resolution: PlaceResolution::Unknown,
        });
        contact_facts(&mut facts)
            .location
            .as_mut()
            .unwrap()
            .memberships
            .reverse();
        places(&mut facts).reverse();
        assert!(validate(&change, &facts).unwrap() == bound);
        for id in ["A", "P", "Q"] {
            let mut changed = contact_setup(&change, ContactGroup, &["P", "Q"]);
            let place = resolved(&mut changed, id);
            let Sharing::VerifiedShared(sharing) = &mut place.sharing else {
                panic!("expected a verified shared place");
            };
            sharing.revision = "s1".into();
            assert!(validate(&change, &changed).unwrap() != bound);
            resolved(&mut changed, id).sharing = Sharing::Unknown;
            let unknown = validate(&change, &changed).unwrap();
            assert!(matches!(unknown.sharing().get(id), Some(Sharing::Unknown)));
            assert!(unknown != bound);
        }
    }

    #[test]
    fn contacts_require_linked_scope_and_a_name_after_applying_the_patch() {
        let clear = request(
            ContactGroup,
            "contacts.edit",
            r#", "fields":{"given_name":null}"#,
        );
        let replace = request(
            ContactGroup,
            "contacts.edit",
            r#", "fields":{"given_name":null,"family_name":"A"}"#,
        );
        let mut facts = contact_setup(&clear, ContactGroup, &["P"]);
        assert!(validate(&replace, &facts).is_ok());
        refused(&clear, &facts, Refuse::Preservation);
        contact_facts(&mut facts)
            .names
            .as_mut()
            .unwrap()
            .family_name = Some("Retained name".into());
        assert!(validate(&clear, &facts).is_ok());
        for linked in [LinkedContacts::SomeOutside, LinkedContacts::Unknown] {
            contact_facts(&mut facts).linked = linked;
            refused(&clear, &facts, Refuse::LinkedContact);
        }
        contact_facts(&mut facts).linked = LinkedContacts::AllInScope;
        contact_facts(&mut facts).names = None;
        refused(&clear, &facts, Refuse::IncompleteTarget);
    }

    #[test]
    fn replacing_or_clearing_addresses_requires_each_postal_prerequisite() {
        let preserve = request(ContactGroup, "contacts.edit", r#", "fields":{"phones":[]}"#);
        for members in [
            r#", "fields":{"addresses":[]}"#,
            r#", "fields":{"addresses":[{"label":null,"street":"A","city":"","region":"","postal_code":"","country":""}]}"#,
        ] {
            let change = request(ContactGroup, "contacts.edit", members);
            let fresh = || contact_setup(&change, ContactGroup, &["P"]);
            assert!(validate(&change, &fresh()).is_ok());
            let flags: &[fn(&mut PostalFacts) -> &mut KnownBool] = &[
                |p| &mut p.revision_covers_addresses,
                |p| &mut p.current_addresses_displayable,
                |p| &mut p.replacement_preserves_other_content,
            ];
            for set_flag in flags {
                for missing in [No, Unknown] {
                    let mut facts = fresh();
                    *set_flag(&mut contact_facts(&mut facts).postal) = missing;
                    refused(&change, &facts, Refuse::PostalFacts);
                    assert!(validate(&preserve, &facts).is_ok());
                }
            }
        }
    }

    #[test]
    fn create_uses_a_destination_without_a_read_but_still_checks_authority() {
        for (kind, action, destination) in [
            (List, "reminders.create", Destination::Reminders),
            (Folder, "notes.create", Destination::Notes),
        ] {
            let change = request(kind, action, r#", "fields":{"title":"A"}"#);
            assert!(change.existing().is_none());
            let mut facts = base(&change, kind, Subject::Create(destination));
            assert!(validate(&change, &facts).is_ok());
            facts.grant.as_mut().unwrap().write_opt_in = No;
            refused(&change, &facts, Refuse::Grant);
            facts.grant.as_mut().unwrap().write_opt_in = Yes;
            resolved(&mut facts, "P").sharing = Sharing::Unknown;
            assert!(validate(&change, &facts).is_ok());
        }
    }

    #[test]
    fn event_creation_requires_exact_known_projection() {
        let change = request(
            Calendar,
            "events.create",
            r#", "fields":{"title":"A","start_ms":100,"end_ms":200}"#,
        );
        let snapshot = |recurring, role, invitees| {
            base(
                &change,
                Calendar,
                Subject::Create(Destination::Events(Some(EventProjection {
                    recurring,
                    role,
                    invitees,
                }))),
            )
        };
        assert!(validate(&change, &snapshot(No, EventRole::Organizer, No)).is_ok());
        for (recurring, role, invitees) in [
            (Yes, EventRole::Organizer, No),
            (Unknown, EventRole::Organizer, No),
            (No, EventRole::Invitee, No),
            (No, EventRole::Unknown, No),
            (No, EventRole::Organizer, Yes),
            (No, EventRole::Organizer, Unknown),
        ] {
            refused(
                &change,
                &snapshot(recurring, role, invitees),
                Refuse::Projection,
            );
        }
        let facts = base(
            &change,
            Calendar,
            Subject::Create(Destination::Events(None)),
        );
        refused(&change, &facts, Refuse::Projection);
    }

    #[test]
    fn contact_creation_checks_projection_and_binds_an_unpicked_owner() {
        for (kind, memberships) in [(ContactGroup, &["P"][..]), (ContactAccount, &[][..])] {
            let change = request(
                kind,
                "contacts.create",
                r#", "fields":{"given_name":"A","addresses":[]}"#,
            );
            let snapshot = |owner: Option<&str>, projected| {
                let mut facts = base(
                    &change,
                    kind,
                    Subject::Create(Destination::Contacts {
                        owning_account: owner.map(str::to_owned),
                        projected,
                    }),
                );
                if kind == ContactGroup {
                    places(&mut facts).push(place("A", ContactAccount));
                }
                facts
            };
            let good = || snapshot(Some("A"), Some(location("A", memberships)));
            let mut facts = good();
            let validated = validate(&change, &facts).unwrap();
            assert!(validated.target_allows_standing());
            assert_eq!(
                validated.sharing().len(),
                if kind == ContactGroup { 2 } else { 1 }
            );
            assert!(validated.sharing().contains_key("A"));
            resolved(&mut facts, "A").sharing = Sharing::Unknown;
            let unknown = validate(&change, &facts).unwrap();
            assert!(matches!(unknown.sharing().get("A"), Some(Sharing::Unknown)));
            for facts in [
                snapshot(Some("A"), None),
                snapshot(None, Some(location("A", memberships))),
                snapshot(Some("A"), Some(location("other", memberships))),
                snapshot(Some("A"), Some(location("A", &["Q"]))),
                snapshot(Some("A"), Some(location("A", &["P", "Q"]))),
            ] {
                refused(&change, &facts, Refuse::Projection);
            }
            if kind == ContactGroup {
                refused(
                    &change,
                    &snapshot(Some("A"), Some(location("A", &[]))),
                    Refuse::Projection,
                );
            }
        }
    }

    fn assert_unpicked_owner_access(change: &Change, mut facts: TargetFacts, code: Refuse) {
        let picks = facts
            .grant
            .as_ref()
            .unwrap()
            .picked_places
            .as_ref()
            .unwrap();
        assert!(!picks.contains("A"));
        assert!(validate(change, &facts).is_ok());
        resolved(&mut facts, "A").access = Access::Unknown;
        assert!(validate(change, &facts).is_ok());
        resolved(&mut facts, "A").access = Access::ReadOnly;
        refused(change, &facts, code);
    }

    #[test]
    fn group_contact_owner_cannot_be_read_only_for_create() {
        let change = request(
            ContactGroup,
            "contacts.create",
            r#", "fields":{"given_name":"A"}"#,
        );
        let mut facts = base(
            &change,
            ContactGroup,
            Subject::Create(Destination::Contacts {
                owning_account: Some("A".into()),
                projected: Some(location("A", &["P"])),
            }),
        );
        places(&mut facts).push(place("A", ContactAccount));
        assert_unpicked_owner_access(&change, facts, Refuse::Projection);
    }

    #[test]
    fn group_contact_owner_cannot_be_read_only_for_edit_and_delete() {
        for (action, members) in [
            ("contacts.edit", r#", "fields":{"given_name":"A"}"#),
            ("contacts.delete", ""),
        ] {
            let change = request(ContactGroup, action, members);
            let facts = contact_setup(&change, ContactGroup, &["P"]);
            assert_unpicked_owner_access(&change, facts, Refuse::Membership);
        }
    }
}
