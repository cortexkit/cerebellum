use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;

use block2::RcBlock;
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{Bool, ProtocolObject};
use objc2::AnyThread;
use objc2_contacts::{
    CNContact, CNContactEmailAddressesKey, CNContactFamilyNameKey, CNContactFetchRequest,
    CNContactGivenNameKey, CNContactIdentifierKey, CNContactOrganizationNameKey,
    CNContactPhoneNumbersKey, CNContactStore, CNContainer, CNEntityType, CNKeyDescriptor,
};
use objc2_foundation::{NSArray, NSPredicate, NSString};

use super::{wait_for_access_request, AccessCompletion, AccessRequestError, FrameworkError};

#[cfg(all(feature = "organizer-readings", organizer_changes_reviewed))]
mod details;
#[cfg(all(feature = "organizer-readings", organizer_changes_reviewed))]
pub use details::{
    ContactDetails, ContactItem, ContactNameDetails, MembershipPlace, PostalAddressReading,
};

#[cfg(all(feature = "organizer-changes", organizer_changes_reviewed))]
mod changes;
#[cfg(all(feature = "organizer-changes", organizer_changes_reviewed))]
pub use changes::{ContactGroup, ContactWrite};

#[cfg(all(
    feature = "organizer-changes",
    feature = "desk-probe",
    organizer_changes_reviewed
))]
mod desk_places;

pub struct ContactsStore(Retained<CNContactStore>);

impl ContactsStore {
    pub fn open() -> Self {
        // SAFETY: CNContactStore supports ordinary `new` initialization.
        Self(autoreleasepool(|_| unsafe { CNContactStore::new() }))
    }

    /// The raw CNAuthorizationStatus for contacts. Does not open a store or prompt.
    pub fn authorization_status() -> isize {
        autoreleasepool(|_| {
            // SAFETY: Contacts is the defined CNEntityType.
            unsafe { CNContactStore::authorizationStatusForEntityType(CNEntityType::Contacts) }.0
        })
    }

    /// May prompt. Call only on the helper's store worker after the host sends
    /// `proceed` to authorize the system prompt. The helper does not put its
    /// usual per-request deadline on that consent wait.
    pub fn request_access(&self) -> Result<AccessCompletion, AccessRequestError> {
        wait_for_access_request(|block| {
            // SAFETY: Contacts is the defined CNEntityType, and the block is
            // a live heap block that Contacts can copy for its completion.
            unsafe {
                self.0
                    .requestAccessForEntityType_completionHandler(CNEntityType::Contacts, block)
            };
        })
    }

    /// Read groups on the helper's store worker, which bounds the request.
    pub fn groups(&self) -> Result<Vec<GroupReading>, FrameworkError> {
        autoreleasepool(|_| {
            // SAFETY: nil is documented to match all groups, and the array
            // owns the groups while their fields are copied.
            unsafe {
                let groups = self
                    .0
                    .groupsMatchingPredicate_error(None)
                    .map_err(|error| FrameworkError::read(&error))?;
                Ok(groups
                    .iter()
                    .map(|group| GroupReading {
                        identifier: group.identifier().to_string(),
                        name: group.name().to_string(),
                    })
                    .collect())
            }
        })
    }

    /// Read containers on the helper's store worker, which bounds the request.
    pub fn containers(&self) -> Result<Vec<ContainerReading>, FrameworkError> {
        autoreleasepool(|_| self.read_containers(None))
    }

    /// Read containers matching a group's identifier on the helper's store
    /// worker, which bounds the request.
    pub fn containers_for_group(&self, id: &str) -> Result<Vec<ContainerReading>, FrameworkError> {
        autoreleasepool(|_| {
            // SAFETY: Contacts takes a live NSString and returns its own
            // container predicate for the supplied group identifier.
            let predicate = unsafe {
                CNContainer::predicateForContainerOfGroupWithIdentifier(&NSString::from_str(id))
            };
            self.read_containers(Some(&predicate))
        })
    }

    fn read_containers(
        &self,
        predicate: Option<&NSPredicate>,
    ) -> Result<Vec<ContainerReading>, FrameworkError> {
        // SAFETY: callers supply either nil or a Contacts container predicate.
        // The array owns the containers while their fields are copied.
        unsafe {
            let containers = self
                .0
                .containersMatchingPredicate_error(predicate)
                .map_err(|error| FrameworkError::read(&error))?;
            Ok(containers
                .iter()
                .map(|container| ContainerReading {
                    identifier: container.identifier().to_string(),
                    name: container.name().to_string(),
                })
                .collect())
        }
    }

    /// Fetch individual records in one group. Run on the helper's store
    /// worker, which bounds the request. `Err(None)` means Contacts reported
    /// failure without an NSError.
    pub fn contacts_in_group(
        &self,
        id: &str,
    ) -> Result<Vec<ContactReading>, Option<FrameworkError>> {
        self.contacts(ContactSource::Group(id))
    }

    /// Fetch individual records in one container. Run on the helper's store
    /// worker, which bounds the request. `Err(None)` means Contacts reported
    /// failure without an NSError.
    pub fn contacts_in_container(
        &self,
        id: &str,
    ) -> Result<Vec<ContactReading>, Option<FrameworkError>> {
        self.contacts(ContactSource::Container(id))
    }

    fn contacts(
        &self,
        source: ContactSource<'_>,
    ) -> Result<Vec<ContactReading>, Option<FrameworkError>> {
        autoreleasepool(|_| {
            let request = contact_request(source);
            self.fetch_contacts(&request, read_contact)
        })
    }

    fn fetch_contacts<T: 'static>(
        &self,
        request: &CNContactFetchRequest,
        read: impl Fn(&CNContact) -> T + 'static,
    ) -> Result<Vec<T>, Option<FrameworkError>> {
        // Contacts calls the block only on this thread, before it returns.
        let readings = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&readings);
        let block = RcBlock::new(move |contact: NonNull<CNContact>, _: NonNull<Bool>| {
            // SAFETY: Contacts supplies a live contact for this call.
            let reading = read(unsafe { contact.as_ref() });
            sink.borrow_mut().push(reading);
        });
        let mut error = None;
        // SAFETY: the request contains a Contacts predicate and keys; the
        // block and error out-parameter are live for the synchronous call.
        if unsafe {
            self.0.enumerateContactsWithFetchRequest_error_usingBlock(
                request,
                Some(&mut error),
                &block,
            )
        } {
            Ok(readings.take())
        } else {
            Err(error.as_deref().map(FrameworkError::read))
        }
    }
}

enum ContactSource<'a> {
    Group(&'a str),
    Container(&'a str),
}

fn reading_keys() -> [&'static NSString; 6] {
    // SAFETY: Contacts defines and owns these static key descriptors.
    unsafe {
        [
            CNContactIdentifierKey,
            CNContactGivenNameKey,
            CNContactFamilyNameKey,
            CNContactOrganizationNameKey,
            CNContactEmailAddressesKey,
            CNContactPhoneNumbersKey,
        ]
    }
}

fn individual_request(
    keys: &[&NSString],
    predicate: &NSPredicate,
) -> Retained<CNContactFetchRequest> {
    let keys: Vec<_> = keys
        .iter()
        .copied()
        .map(ProtocolObject::<dyn CNKeyDescriptor>::from_ref)
        .collect();
    // SAFETY: callers supply valid Contacts keys and a valid Contacts predicate.
    unsafe {
        let request = CNContactFetchRequest::initWithKeysToFetch(
            CNContactFetchRequest::alloc(),
            &NSArray::from_slice(&keys),
        );
        // A unified record can contain values from other containers. Ask for
        // the individual record under the group or container predicate.
        request.setUnifyResults(false);
        request.setPredicate(Some(predicate));
        request
    }
}

fn contact_request(source: ContactSource<'_>) -> Retained<CNContactFetchRequest> {
    individual_request(&reading_keys(), &source.predicate())
}

impl ContactSource<'_> {
    fn predicate(self) -> Retained<NSPredicate> {
        // SAFETY: the public Contacts predicates take a live string identifier.
        unsafe {
            match self {
                Self::Group(id) => {
                    CNContact::predicateForContactsInGroupWithIdentifier(&NSString::from_str(id))
                }
                Self::Container(id) => CNContact::predicateForContactsInContainerWithIdentifier(
                    &NSString::from_str(id),
                ),
            }
        }
    }
}

pub struct GroupReading {
    pub identifier: String,
    pub name: String,
}

pub struct ContainerReading {
    pub identifier: String,
    pub name: String,
}

pub struct LabeledValue {
    pub label: Option<String>,
    pub value: String,
}

pub struct ContactReading {
    pub identifier: String,
    pub given_name: String,
    pub family_name: String,
    pub organization_name: String,
    pub emails: Vec<LabeledValue>,
    pub phones: Vec<LabeledValue>,
}

fn read_contact(contact: &CNContact) -> ContactReading {
    autoreleasepool(|_| {
        // SAFETY: the fetch explicitly requested all six keys, so every
        // accessor here is available on the live contact.
        unsafe {
            ContactReading {
                identifier: contact.identifier().to_string(),
                given_name: contact.givenName().to_string(),
                family_name: contact.familyName().to_string(),
                organization_name: contact.organizationName().to_string(),
                emails: contact
                    .emailAddresses()
                    .iter()
                    .map(|email| LabeledValue {
                        label: email.label().map(|label| label.to_string()),
                        value: email.value().to_string(),
                    })
                    .collect(),
                phones: contact
                    .phoneNumbers()
                    .iter()
                    .map(|phone| LabeledValue {
                        label: phone.label().map(|label| label.to_string()),
                        value: phone.value().stringValue().to_string(),
                    })
                    .collect(),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contact_requests_use_a_predicate_and_keep_individual_records() {
        autoreleasepool(|_| {
            // Construct requests without opening or reading a contact store.
            for source in [
                ContactSource::Group("group"),
                ContactSource::Container("container"),
            ] {
                let request = contact_request(source);
                // SAFETY: this is a live request constructed above.
                unsafe {
                    assert!(!request.unifyResults());
                    assert!(request.predicate().is_some());
                    assert_eq!(request.keysToFetch().len(), 6);
                }
            }
        });
    }
}
