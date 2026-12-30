//! Saves and removals of one contact record.
//!
//! Each call executes one `CNSaveRequest`, once. The caller decides beforehand
//! whether the change may be made, and interprets the error afterwards.
//!
//! Contacts has no compare-and-save: another program can still change the
//! record between the fetch that produced the handle and the save here, and
//! the last save wins. What iCloud, Google or Exchange accounts then do to a
//! saved record can't be seen from this process either.

use objc2_contacts::{
    CNGroup, CNLabeledValue, CNMutableContact, CNMutablePostalAddress, CNPhoneNumber,
    CNPostalAddress, CNSaveRequest,
};
use objc2_foundation::{NSCopying, NSMutableCopying};

use super::*;
use crate::ability_store::SaveError;

/// New values for a contact. `None` leaves a field alone, an empty string or
/// list clears it, and a list replaces every value of its kind.
#[derive(Default)]
pub struct ContactWrite {
    pub given_name: Option<String>,
    pub family_name: Option<String>,
    pub organization_name: Option<String>,
    pub phones: Option<Vec<LabeledValue>>,
    pub emails: Option<Vec<LabeledValue>>,
    pub addresses: Option<Vec<PostalAddressReading>>,
}

/// A retained group, used as the destination of a new contact.
pub struct ContactGroup(pub(super) Retained<CNGroup>);

impl ContactsStore {
    /// Fetch one group by its identifier.
    pub fn group_item(&self, id: &str) -> Result<Option<ContactGroup>, FrameworkError> {
        autoreleasepool(|_| {
            // SAFETY: nil is documented to match all groups, and each group
            // returned is retained by its handle.
            unsafe {
                Ok(self
                    .0
                    .groupsMatchingPredicate_error(None)
                    .map_err(|error| FrameworkError::read(&error))?
                    .iter()
                    .find(|group| group.identifier().to_string() == id)
                    .map(ContactGroup))
            }
        })
    }

    /// Add a new contact to an account and, in the same save, to a group of
    /// that account. Returns the identifier of the new record.
    pub fn add_contact(
        &self,
        account: &str,
        group: Option<&ContactGroup>,
        write: &ContactWrite,
        author: &str,
    ) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            // SAFETY: the request and the contact are used only here, and the
            // group handle keeps its group alive.
            unsafe {
                let contact = CNMutableContact::new();
                write_contact(&contact, write)?;
                let request = CNSaveRequest::new();
                request.addContact_toContainerWithIdentifier(
                    &contact,
                    Some(&NSString::from_str(account)),
                );
                if let Some(group) = group {
                    request.addMember_toGroup(&contact, &group.0);
                }
                self.execute(&request, author)?;
                Ok(contact.identifier().to_string())
            }
        })
    }

    /// Set the given fields on the fetched record and save it. Returns its
    /// identifier.
    pub fn update_contact(
        &self,
        item: ContactItem,
        write: &ContactWrite,
        author: &str,
    ) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            // SAFETY: Contacts requires a mutable copy of the fetched record
            // for an update. The request and the copy are used only here.
            unsafe {
                let contact = item.0.mutableCopy();
                write_contact(&contact, write)?;
                let request = CNSaveRequest::new();
                request.updateContact(&contact);
                self.execute(&request, author)?;
                Ok(contact.identifier().to_string())
            }
        })
    }

    /// Delete the fetched record from its account and all its groups. Returns
    /// the identifier it had.
    pub fn delete_contact(&self, item: ContactItem, author: &str) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            // SAFETY: as in `update_contact`; the identifier is copied first.
            unsafe {
                let id = item.0.identifier().to_string();
                let request = CNSaveRequest::new();
                request.deleteContact(&item.0.mutableCopy());
                self.execute(&request, author)?;
                Ok(id)
            }
        })
    }

    pub(super) fn execute(&self, request: &CNSaveRequest, author: &str) -> Result<(), SaveError> {
        // SAFETY: the request was built for this call, and nothing else reads
        // or changes its contacts while Contacts executes it.
        unsafe {
            request.setTransactionAuthor(Some(&NSString::from_str(author)));
            self.0
                .executeSaveRequest_error(request)
                .map_err(|error| SaveError::Reported(FrameworkError::read(&error)))
        }
    }

    /// The identifiers among `ids` that the store still holds, read without
    /// anyone's contact fields.
    pub fn stored_ids(&self, ids: &[&str]) -> Result<Vec<String>, Option<FrameworkError>> {
        autoreleasepool(|_| {
            // SAFETY: the fetch asks for the documented identifier key before
            // the callback reads it.
            unsafe {
                let request =
                    individual_request(&[CNContactIdentifierKey], &details::id_predicate(ids));
                self.fetch_contacts(&request, |contact| contact.identifier().to_string())
            }
        })
    }
}

fn write_contact(contact: &CNMutableContact, write: &ContactWrite) -> Result<(), SaveError> {
    // SAFETY: every value is a live object of the declared type, and Contacts
    // copies it. The fetch included every field that is set here.
    unsafe {
        let text = NSString::from_str;
        if let Some(name) = &write.given_name {
            contact.setGivenName(&text(name));
        }
        if let Some(name) = &write.family_name {
            contact.setFamilyName(&text(name));
        }
        if let Some(name) = &write.organization_name {
            contact.setOrganizationName(&text(name));
        }
        if let Some(phones) = &write.phones {
            let phones = phones
                .iter()
                .map(|phone| {
                    let number = CNPhoneNumber::phoneNumberWithStringValue(&text(&phone.value))
                        .ok_or(SaveError::NotStarted)?;
                    Ok(labeled(&phone.label, &*number))
                })
                .collect::<Result<Vec<_>, _>>()?;
            contact.setPhoneNumbers(&NSArray::from_retained_slice(&phones));
        }
        if let Some(emails) = &write.emails {
            let emails: Vec<_> = emails
                .iter()
                .map(|email| labeled(&email.label, &*text(&email.value)))
                .collect();
            contact.setEmailAddresses(&NSArray::from_retained_slice(&emails));
        }
        if let Some(addresses) = &write.addresses {
            let addresses: Vec<_> = addresses
                .iter()
                .map(|address| labeled(&address.label, &*postal_address(address)))
                .collect();
            contact.setPostalAddresses(&NSArray::from_retained_slice(&addresses));
        }
    }
    Ok(())
}

fn labeled<T: objc2::Message + NSCopying + objc2_foundation::NSSecureCoding>(
    label: &Option<String>,
    value: &T,
) -> Retained<CNLabeledValue<T>> {
    let label = label.as_deref().map(NSString::from_str);
    // SAFETY: the label and the value are live, and Contacts retains them.
    unsafe { CNLabeledValue::labeledValueWithLabel_value(label.as_deref(), value) }
}

fn postal_address(address: &PostalAddressReading) -> Retained<CNPostalAddress> {
    let text = NSString::from_str;
    // SAFETY: every setter takes a live string, and the copy is immutable.
    unsafe {
        let value = CNMutablePostalAddress::new();
        value.setStreet(&text(&address.street));
        value.setSubLocality(&text(&address.sub_locality));
        value.setCity(&text(&address.city));
        value.setSubAdministrativeArea(&text(&address.sub_administrative_area));
        value.setState(&text(&address.state));
        value.setPostalCode(&text(&address.postal_code));
        value.setCountry(&text(&address.country));
        value.setISOCountryCode(&text(&address.iso_country_code));
        value.copy()
    }
}

#[cfg(test)]
mod tests {
    use objc2_contacts::CNErrorDomain;

    use super::*;

    fn value(label: Option<&str>, value: &str) -> LabeledValue {
        LabeledValue {
            label: label.map(str::to_owned),
            value: value.into(),
        }
    }

    #[test]
    fn written_fields_read_back_and_omitted_fields_stay() {
        autoreleasepool(|_| {
            // SAFETY: a contact outside any store is a plain value object that
            // has every key available.
            let contact = unsafe { CNMutableContact::new() };
            write_contact(
                &contact,
                &ContactWrite {
                    given_name: Some("Synthetic".into()),
                    organization_name: Some("Example".into()),
                    phones: Some(vec![value(Some("work"), "+1 202 555 0101")]),
                    emails: Some(vec![value(None, "person@example.test")]),
                    ..Default::default()
                },
            )
            .unwrap();
            write_contact(
                &contact,
                &ContactWrite {
                    organization_name: Some(String::new()),
                    addresses: Some(vec![PostalAddressReading {
                        label: Some("home".into()),
                        street: "1 Synthetic Lane".into(),
                        sub_locality: String::new(),
                        city: "Town".into(),
                        sub_administrative_area: String::new(),
                        state: "Region".into(),
                        postal_code: "12345".into(),
                        country: "Canada".into(),
                        iso_country_code: "CA".into(),
                    }]),
                    ..Default::default()
                },
            )
            .unwrap();
            let read = details::read_details(&contact).expect("every key is available");
            assert_eq!(read.reading.given_name, "Synthetic");
            assert_eq!(read.reading.organization_name, "");
            assert_eq!(read.reading.phones[0].label.as_deref(), Some("work"));
            assert_eq!(read.reading.phones[0].value, "+1 202 555 0101");
            assert_eq!(read.reading.emails[0].label, None);
            assert_eq!(read.reading.emails[0].value, "person@example.test");
            let address = &read.addresses[0];
            assert_eq!(address.label.as_deref(), Some("home"));
            assert_eq!(address.street, "1 Synthetic Lane");
            assert_eq!(
                (address.country.as_str(), address.iso_country_code.as_str()),
                ("Canada", "CA")
            );
        });
    }

    #[test]
    fn the_error_domain_constant_has_its_documented_name() {
        // SAFETY: Contacts defines this constant.
        let domain = unsafe { CNErrorDomain }.expect("Contacts exports its error domain");
        assert_eq!(domain.to_string(), "CNErrorDomain");
    }
}
