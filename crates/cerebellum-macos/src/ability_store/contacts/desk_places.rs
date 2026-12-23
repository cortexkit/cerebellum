//! Creates and removes contact groups, for the desk driver only: a program
//! that a person starts by hand to try real saves. No shipped build has the
//! `desk-probe` feature that compiles this module.

use objc2_contacts::{CNContainerType, CNMutableGroup, CNSaveRequest};
use objc2_foundation::NSMutableCopying;

use super::{changes::ContactGroup, *};
use crate::ability_store::SaveError;

impl ContactsStore {
    /// The identifier and the raw `CNContainerType` of every account.
    pub fn account_types(&self) -> Result<Vec<(String, isize)>, FrameworkError> {
        autoreleasepool(|_| {
            // SAFETY: nil is documented to match all containers, and the array
            // owns them while their fields are copied.
            unsafe {
                Ok(self
                    .0
                    .containersMatchingPredicate_error(None)
                    .map_err(|error| FrameworkError::read(&error))?
                    .iter()
                    .map(|container| {
                        let CNContainerType(kind) = container.r#type();
                        (container.identifier().to_string(), kind)
                    })
                    .collect())
            }
        })
    }

    /// Save a new, empty group in one account and return its identifier.
    pub fn add_group(&self, account: &str, name: &str, author: &str) -> Result<String, SaveError> {
        autoreleasepool(|_| {
            // SAFETY: the request and the group are used only here.
            unsafe {
                let group = CNMutableGroup::new();
                group.setName(&NSString::from_str(name));
                let request = CNSaveRequest::new();
                request
                    .addGroup_toContainerWithIdentifier(&group, Some(&NSString::from_str(account)));
                self.execute(&request, author)?;
                Ok(group.identifier().to_string())
            }
        })
    }

    /// Remove this group. Its contacts stay in their account.
    pub fn remove_group(&self, group: ContactGroup, author: &str) -> Result<(), SaveError> {
        autoreleasepool(|_| {
            // SAFETY: Contacts requires a mutable copy of the fetched group to
            // delete it. The request and the copy are used only here.
            unsafe {
                let request = CNSaveRequest::new();
                request.deleteGroup(&group.0.mutableCopy());
                self.execute(&request, author)
            }
        })
    }
}
