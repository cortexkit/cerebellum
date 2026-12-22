use objc2_contacts::{
    CNContactMiddleNameKey, CNContactNamePrefixKey, CNContactNameSuffixKey, CNContactNicknameKey,
    CNContactPhoneticFamilyNameKey, CNContactPhoneticGivenNameKey, CNContactPhoneticMiddleNameKey,
    CNContactPhoneticOrganizationNameKey, CNContactPostalAddressesKey,
    CNContactPreviousFamilyNameKey,
};

use objc2::Message;

use super::*;

pub enum MembershipPlace<'a> {
    Group(&'a str),
    Account(&'a str),
}

pub struct ContactDetails {
    pub reading: ContactReading,
    pub names: ContactNameDetails,
    pub addresses: Vec<PostalAddressReading>,
}

#[derive(Default)]
pub struct ContactNameDetails {
    pub prefix: String,
    pub middle: String,
    pub previous_family: String,
    pub suffix: String,
    pub nickname: String,
    pub phonetic_given: String,
    pub phonetic_middle: String,
    pub phonetic_family: String,
    pub phonetic_organization: String,
}

pub struct PostalAddressReading {
    pub label: Option<String>,
    pub street: String,
    pub sub_locality: String,
    pub city: String,
    pub sub_administrative_area: String,
    pub state: String,
    pub postal_code: String,
    pub country: String,
    pub iso_country_code: String,
}

/// One fetched individual record, retained so that a save changes the same
/// object whose fields were read.
pub struct ContactItem(pub(super) Retained<CNContact>);

impl ContactItem {
    /// `None` when the fetch didn't supply every requested field.
    pub fn details(&self) -> Option<ContactDetails> {
        read_details(&self.0)
    }
}

impl ContactsStore {
    /// Read only the identifier returned by the public unified-contact lookup.
    /// Linked records have a unified identifier distinct from their raw ids.
    pub fn unified_identifier(&self, id: &str) -> Result<String, FrameworkError> {
        autoreleasepool(|_| {
            // SAFETY: the only fetched key is the documented identifier key,
            // and the retained result stays live throughout the read.
            unsafe {
                let keys = NSArray::from_slice(&[ProtocolObject::<dyn CNKeyDescriptor>::from_ref(
                    CNContactIdentifierKey,
                )]);
                self.0
                    .unifiedContactWithIdentifier_keysToFetch_error(&NSString::from_str(id), &keys)
                    .map(|contact| contact.identifier().to_string())
                    .map_err(|error| FrameworkError::read(&error))
            }
        })
    }

    /// Fetch membership evidence without reading anyone's contact fields.
    pub fn member_ids(
        &self,
        place: MembershipPlace<'_>,
    ) -> Result<Vec<String>, Option<FrameworkError>> {
        let source = match place {
            MembershipPlace::Group(id) => ContactSource::Group(id),
            MembershipPlace::Account(id) => ContactSource::Container(id),
        };
        autoreleasepool(|_| {
            // SAFETY: this is Contacts' identifier key. The fetch requests it
            // explicitly before the callback reads it.
            unsafe {
                let request = individual_request(&[CNContactIdentifierKey], &source.predicate());
                self.fetch_contacts(&request, |contact| contact.identifier().to_string())
            }
        })
    }

    /// Fetch complete contact fields only for the already selected identifiers.
    pub fn contact_details(
        &self,
        ids: &[&str],
    ) -> Result<Vec<ContactDetails>, Option<FrameworkError>> {
        let items = self.contact_items(ids)?;
        Ok(items.iter().filter_map(ContactItem::details).collect())
    }

    /// Fetch the individual records themselves, with the same fields.
    pub fn contact_items(&self, ids: &[&str]) -> Result<Vec<ContactItem>, Option<FrameworkError>> {
        autoreleasepool(|_| {
            let mut keys = reading_keys().to_vec();
            keys.extend(extra_keys());
            let request = individual_request(&keys, &id_predicate(ids));
            self.fetch_contacts(&request, |contact| ContactItem(contact.retain()))
        })
    }
}

pub(super) fn id_predicate(ids: &[&str]) -> Retained<NSPredicate> {
    let ids: Vec<_> = ids.iter().map(|id| NSString::from_str(id)).collect();
    // SAFETY: the public Contacts predicate takes an array of live NSStrings.
    unsafe { CNContact::predicateForContactsWithIdentifiers(&NSArray::from_retained_slice(&ids)) }
}

fn extra_keys() -> [&'static NSString; 10] {
    // SAFETY: Contacts defines and owns these static key descriptors.
    unsafe {
        [
            CNContactPostalAddressesKey,
            CNContactNamePrefixKey,
            CNContactMiddleNameKey,
            CNContactPreviousFamilyNameKey,
            CNContactNameSuffixKey,
            CNContactNicknameKey,
            CNContactPhoneticGivenNameKey,
            CNContactPhoneticMiddleNameKey,
            CNContactPhoneticFamilyNameKey,
            CNContactPhoneticOrganizationNameKey,
        ]
    }
}

pub(super) fn read_details(contact: &CNContact) -> Option<ContactDetails> {
    autoreleasepool(|_| {
        // SAFETY: the fetch explicitly requested all the reading keys and
        // postal addresses. Check their availability before using the getters.
        unsafe {
            if !reading_keys()
                .into_iter()
                .chain(extra_keys())
                .all(|key| contact.isKeyAvailable(key))
            {
                return None;
            }
            let addresses = contact
                .postalAddresses()
                .iter()
                .map(|entry| {
                    let address = entry.value();
                    PostalAddressReading {
                        label: entry.label().map(|label| label.to_string()),
                        street: address.street().to_string(),
                        sub_locality: address.subLocality().to_string(),
                        city: address.city().to_string(),
                        sub_administrative_area: address.subAdministrativeArea().to_string(),
                        state: address.state().to_string(),
                        postal_code: address.postalCode().to_string(),
                        country: address.country().to_string(),
                        iso_country_code: address.ISOCountryCode().to_string(),
                    }
                })
                .collect();
            let names = ContactNameDetails {
                prefix: contact.namePrefix().to_string(),
                middle: contact.middleName().to_string(),
                previous_family: contact.previousFamilyName().to_string(),
                suffix: contact.nameSuffix().to_string(),
                nickname: contact.nickname().to_string(),
                phonetic_given: contact.phoneticGivenName().to_string(),
                phonetic_middle: contact.phoneticMiddleName().to_string(),
                phonetic_family: contact.phoneticFamilyName().to_string(),
                phonetic_organization: contact.phoneticOrganizationName().to_string(),
            };
            Some(ContactDetails {
                addresses,
                names,
                reading: read_contact(contact),
            })
        }
    })
}
