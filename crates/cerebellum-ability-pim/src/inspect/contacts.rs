use std::collections::{BTreeMap, BTreeSet};

use cerebellum_ability::helper_server::pim_changes::{
    postal_addresses_fit_request, Address, ContactValues, LabeledValue,
};
use cerebellum_macos::ability_store::{ContactDetails, MembershipPlace, PostalAddressReading};
use serde_json::{json, Value};

use super::{
    super::{contact_containers, revisions, ContactContainer, ContactSource},
    *,
};

pub(super) fn inspect(
    store: &ContactsStore,
    change: &Change,
    scope: &BoundScope,
) -> InspectResult<Inspection> {
    inspect_source(store, change, scope, |id| store.unified_identifier(id).ok())
}

pub(super) fn inspect_source(
    source: &impl ContactSource,
    change: &Change,
    scope: &BoundScope,
    unified_identifier: impl FnOnce(&str) -> Option<String>,
) -> InspectResult<Inspection> {
    if !scope.contains(change.place()) {
        return Err(ChangeRefusal::PlaceUnavailable);
    }
    let all: Vec<_> = contact_containers(source)
        .map_err(|_| ChangeRefusal::HelperUnavailable)?
        .map(|container| {
            let id = container.id();
            let (kind, owner, account) = match &container {
                ContactContainer::Group(group) => {
                    let owner =
                        source
                            .group_accounts(&group.identifier)
                            .ok()
                            .and_then(|mut owners| {
                                if owners.len() == 1 {
                                    owners.pop()
                                } else {
                                    None
                                }
                            });
                    (
                        ResolvedPlaceKind::ContactGroup,
                        owner.as_ref().map(|o| format!("a:{}", o.identifier)),
                        owner.map(|o| o.name),
                    )
                }
                ContactContainer::Account(_) => (
                    ResolvedPlaceKind::ContactAccount,
                    Some(id.clone()),
                    Some(String::new()),
                ),
            };
            Place {
                id,
                kind,
                name: container.name(),
                account,
                source: owner,
                // Contacts defers write access checks to the save and has no
                // public property that establishes sharing for groups or accounts.
                access: Access::Unknown,
                sharing: Sharing::Unknown,
            }
        })
        .collect();
    let place = requested_place(&all, change)?;
    let display = place.display(&all);

    let (affected, subject) = if let Some(selection) = change.existing() {
        let not_found = ChangeRefusal::ItemNotFound;
        let id = selection.id.as_str();
        // Prove membership from identifiers before fetching any personal fields.
        if !is_member(source, place, id)? {
            return Err(not_found);
        }
        let mut affected = BTreeSet::from([place.id.clone()]);
        for other in all.iter().filter(|row| row.id != place.id) {
            if is_member(source, other, id)? && !affected.insert(other.id.clone()) {
                return Err(ChangeRefusal::ContactOutOfScope);
            }
        }
        let location = contact_location(&affected, &all).ok_or(ChangeRefusal::ContactOutOfScope)?;
        let mut readings = source
            .details(&[id])
            .map_err(|_| ChangeRefusal::ItemUnverifiable)?
            .into_iter();
        // Contacts cannot combine the individual-id and membership predicates.
        // Recheck the requested membership before returning the selected detail.
        if !is_member(source, place, id)? {
            return Err(not_found);
        }
        let details = readings.next().ok_or(ChangeRefusal::ItemUnverifiable)?;
        if readings.next().is_some() || details.reading.identifier != id {
            return Err(ChangeRefusal::ItemUnverifiable);
        }
        let linked = match unified_identifier(id) {
            Some(unified) if unified == id => LinkedContacts::AllInScope,
            // The revision covers only the selected Contacts record. If the
            // unified lookup identifies a different record, the other records
            // must not be fetched or changed under that revision.
            _ => LinkedContacts::Unknown,
        };
        let subject = contact_subject(place, id, &affected, location, linked, details);
        (affected, subject)
    } else {
        let owner = place
            .source
            .as_ref()
            .ok_or(ChangeRefusal::PlaceUnavailable)?;
        let affected = BTreeSet::from([place.id.clone(), owner.clone()]);
        let projected = contact_location(&affected, &all).ok_or(ChangeRefusal::PlaceUnavailable)?;
        let destination = Destination::Contacts {
            owning_account: Some(owner.clone()),
            projected: Some(projected),
        };
        (affected, InspectedSubject::Create { destination })
    };

    let facts = affected
        .iter()
        .map(|id| {
            // Only identifiers and resolution facts leave this path for affected
            // places; the display above belongs only to the picked destination.
            all.iter()
                .find(|row| row.id == *id)
                .map(Place::fact)
                .ok_or(ChangeRefusal::ContactOutOfScope)
        })
        .collect::<InspectResult<Vec<_>>>()?;
    Ok(Inspection {
        store: TargetStore::Readable(facts),
        subject,
        place: display,
    })
}

fn is_member(source: &impl ContactSource, place: &Place, id: &str) -> InspectResult<bool> {
    let raw = place.id.get(2..).ok_or(ChangeRefusal::ContactOutOfScope)?;
    let bucket = match place.kind {
        ResolvedPlaceKind::ContactAccount => MembershipPlace::Account(raw),
        ResolvedPlaceKind::ContactGroup => MembershipPlace::Group(raw),
        _ => return Err(ChangeRefusal::ContactOutOfScope),
    };
    let ids = source
        .member_ids(bucket)
        .map_err(|_| ChangeRefusal::ContactOutOfScope)?;
    Ok(ids.iter().any(|candidate| candidate == id))
}

fn contact_location(affected: &BTreeSet<String>, all: &[Place]) -> Option<ContactLocation> {
    let mut places = affected
        .iter()
        .map(|id| {
            let mut matches = all.iter().filter(|row| row.id == *id);
            let row = matches.next()?;
            matches.next().is_none().then_some(row)
        })
        .collect::<Option<Vec<_>>>()?;
    let index = places
        .iter()
        .position(|row| row.kind == ResolvedPlaceKind::ContactAccount)?;
    let owner = places.remove(index);
    let groups = places
        .into_iter()
        .map(|row| {
            (row.kind == ResolvedPlaceKind::ContactGroup
                && row.source.as_deref() == Some(owner.id.as_str()))
            .then(|| ContactMembership {
                id: row.id.clone(),
                kind: row.kind,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(ContactLocation {
        owning_account: owner.id.clone(),
        memberships: groups,
    })
}

fn contact_subject(
    place: &Place,
    id: &str,
    affected: &BTreeSet<String>,
    location: ContactLocation,
    linked: LinkedContacts,
    details: ContactDetails,
) -> InspectedSubject {
    let revision = revisions::contact_digest(&details, affected);
    let before = contact_values(&details, &location);
    let item = &details.reading;
    let name = |field: &str| (!field.is_empty()).then(|| field.to_owned());
    let facts = ContactFacts {
        location: Some(location),
        linked,
        names: Some(ContactNames {
            given_name: name(&item.given_name),
            family_name: name(&item.family_name),
            organization: name(&item.organization_name),
        }),
        postal: PostalFacts {
            // The Contacts adapter returns details only when every required
            // address key was available.
            revision_covers_addresses: KnownBool::Yes,
            current_addresses_displayable: KnownBool::Yes,
            replacement_preserves_other_content: known(addresses_fit(&details.addresses)),
        },
    };
    existing(
        place,
        id,
        revision,
        TargetDetails::Contacts(facts),
        ItemValues::Contact(Box::new(before)),
    )
}

pub(super) fn contact_values(
    details: &ContactDetails,
    location: &ContactLocation,
) -> ContactValues {
    let names = &details.names;
    let item = &details.reading;
    let values = |values: &[cerebellum_macos::ability_store::LabeledValue]| {
        let mut values: Vec<_> = values
            .iter()
            .map(|entry| LabeledValue {
                label: Text::new(entry.label.as_deref()),
                value: Text::new(Some(&entry.value)),
            })
            .collect();
        values.sort_by_cached_key(|entry| {
            (
                entry.label.as_str().to_owned(),
                entry.value.as_str().to_owned(),
            )
        });
        values
    };
    let mut addresses: Vec<_> = details.addresses.iter().map(address).collect();
    addresses.sort_by_cached_key(|value| {
        serde_json::to_string(value).expect("an address is serializable")
    });
    ContactValues {
        name_prefix: Text::new(Some(&names.prefix)),
        given_name: Text::new(Some(&item.given_name)),
        middle_name: Text::new(Some(&names.middle)),
        family_name: Text::new(Some(&item.family_name)),
        previous_family_name: Text::new(Some(&names.previous_family)),
        name_suffix: Text::new(Some(&names.suffix)),
        nickname: Text::new(Some(&names.nickname)),
        phonetic_given_name: Text::new(Some(&names.phonetic_given)),
        phonetic_middle_name: Text::new(Some(&names.phonetic_middle)),
        phonetic_family_name: Text::new(Some(&names.phonetic_family)),
        organization: Text::new(Some(&item.organization_name)),
        phonetic_organization: Text::new(Some(&names.phonetic_organization)),
        phones: values(&item.phones),
        emails: values(&item.emails),
        addresses,
        account_id: location.owning_account.clone(),
        group_ids: location
            .memberships
            .iter()
            .map(|group| group.id.clone())
            .collect(),
    }
}

fn address(row: &PostalAddressReading) -> Address {
    let text = |value| Text::new(Some(value));
    Address {
        label: Text::new(row.label.as_deref()),
        street: text(&row.street),
        city: text(&row.city),
        sub_locality: text(&row.sub_locality),
        region: text(&row.state),
        sub_administrative_area: text(&row.sub_administrative_area),
        postal_code: text(&row.postal_code),
        country: text(&row.country),
        country_code: text(&row.iso_country_code),
    }
}

pub(super) fn addresses_fit(addresses: &[PostalAddressReading]) -> bool {
    let mut codes = BTreeMap::new();
    for row in addresses {
        if !row.sub_locality.is_empty()
            || !row.sub_administrative_area.is_empty()
            || (row.country.trim().is_empty() && !row.iso_country_code.is_empty())
        {
            return false;
        }
        if codes
            .insert(&row.country, &row.iso_country_code)
            .is_some_and(|code| code != &row.iso_country_code)
        {
            return false;
        }
    }
    postal_addresses_fit_request(Value::Array(
        addresses
            .iter()
            .map(|row| {
                json!({
                    "label": row.label, "street": row.street, "city": row.city, "region": row.state,
                    "postal_code": row.postal_code, "country": row.country,
                })
            })
            .collect(),
    ))
}
