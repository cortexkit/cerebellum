use cerebellum_ability::{
    changes::{target::*, Change},
    helper_server::pim_changes::{
        ChangeRefusal, InspectReply, InspectedSubject, Inspection, ItemValues, PimChangeRequest,
        PlaceDisplay, Text,
    },
};

use super::{
    permission, BoundScope, ContactsStore, EventStore, PermissionStatus, PimFramework, Token,
};

pub(super) mod apply;
mod contacts;
mod event_kit;
pub mod readback;

pub(super) type InspectResult<T> = Result<T, ChangeRefusal>;

pub(super) fn request(framework: &impl PimFramework, request: PimChangeRequest) -> InspectReply {
    let inspect = || {
        if !matches!(request, PimChangeRequest::Inspect { .. }) {
            return Err(ChangeRefusal::InvalidRequest);
        }
        let (change, scope) = request.decode()?;
        if permission(framework, scope.token()) != PermissionStatus::Granted {
            return Err(ChangeRefusal::HelperUnavailable);
        }
        framework.inspect(&change, &scope)
    };
    match inspect() {
        Ok(inspection) => InspectReply::Inspected {
            inspection: Box::new(inspection),
        },
        Err(code) => InspectReply::Refused { code },
    }
}

pub(super) fn open_and_inspect(change: &Change, scope: &BoundScope) -> InspectResult<Inspection> {
    // Never use the cached reader stores for approval facts. These handles
    // last only for this request, and none of these methods can save or prompt.
    match scope.token() {
        Token::Calendar => {
            event_kit::event(&EventStore::open(), change).map(|resolved| resolved.inspection)
        }
        Token::Reminders => {
            event_kit::reminder(&EventStore::open(), change).map(|resolved| resolved.inspection)
        }
        Token::Contacts => contacts::resolve(&ContactsStore::open(), change, scope)
            .map(|resolved| resolved.inspection),
        _ => Err(ChangeRefusal::InvalidRequest),
    }
}

/// The facts of one change together with the native object they were read from.
struct Resolved<T> {
    inspection: Inspection,
    /// The complete reading of the existing item; absent for a create.
    before: Option<readback::NativeItem>,
    /// The object itself, or the place in which to create a new one.
    target: T,
}

fn known(value: bool) -> KnownBool {
    if value {
        KnownBool::Yes
    } else {
        KnownBool::No
    }
}

struct Place {
    id: String,
    name: String,
    // None means the account label could not be read. An account itself is
    // not qualified by its own name, so it has a known, empty qualifier.
    account: Option<String>,
    source: Option<String>,
    kind: ResolvedPlaceKind,
    access: Access,
    sharing: Sharing,
}

impl Place {
    fn fact(&self) -> PlaceFact {
        let resolution = self
            .source
            .as_ref()
            .filter(|id| !id.trim().is_empty())
            .map_or(PlaceResolution::Unknown, |source| {
                PlaceResolution::Unique(ResolvedPlace {
                    source: source.clone(),
                    kind: self.kind,
                    access: self.access,
                    sharing: self.sharing.clone(),
                })
            });
        PlaceFact {
            id: self.id.clone(),
            resolution,
        }
    }

    fn display(&self, all: &[Self]) -> PlaceDisplay {
        let name = Text::new(Some(&self.name));
        let account = Text::new(self.account.as_deref());
        let trimmed_name = name.as_str().trim();
        let trimmed_account = account.as_str().trim();
        let name_unique = if trimmed_name.is_empty() || self.account.is_none() {
            KnownBool::Unknown
        } else {
            let mut unknown = false;
            let mut duplicate = false;
            for other in all
                .iter()
                .filter(|other| other.id != self.id && other.kind == self.kind)
            {
                if Text::new(Some(&other.name)).as_str().trim() != trimmed_name {
                    continue;
                }
                match &other.account {
                    Some(label) if Text::new(Some(label)).as_str().trim() == trimmed_account => {
                        duplicate = true
                    }
                    None => unknown = true,
                    _ => {}
                }
            }
            match (duplicate, unknown) {
                (true, _) => KnownBool::No,
                (false, true) => KnownBool::Unknown,
                (false, false) => KnownBool::Yes,
            }
        };
        PlaceDisplay {
            name: Text::new(Some(trimmed_name)),
            account: Text::new(Some(trimmed_account)),
            name_unique,
        }
    }
}

fn requested_place<'a>(all: &'a [Place], change: &Change) -> InspectResult<&'a Place> {
    let mut matching = all.iter().filter(|place| place.id == change.place());
    let Some(place) = matching.next() else {
        return Err(if change.existing().is_some() {
            ChangeRefusal::ItemNotFound
        } else {
            ChangeRefusal::PlaceUnavailable
        });
    };
    if matching.next().is_some() {
        return Err(ChangeRefusal::PlaceUnavailable);
    }
    Ok(place)
}

fn existing(
    place: &Place,
    item: &str,
    revision: String,
    details: TargetDetails,
    before: ItemValues,
) -> InspectedSubject {
    InspectedSubject::Existing {
        fresh: Box::new(FreshTarget {
            place: place.id.clone(),
            item: item.to_owned(),
            revision,
            complete: KnownBool::Yes,
            details,
        }),
        before: Box::new(before),
    }
}

#[cfg(test)]
mod tests;
