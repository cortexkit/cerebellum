//! Which sites were refused only because of the address they are reached at here.
//!
//! A shared permission, and one for all public sites, counts only for a public
//! address. A Fonso that is refused for that reason asks the person for the site.
//! Its request names the site and not the address, so without this note it would
//! find the same permission, hear that access is granted, and be refused again.
//!
//! A note changes only the answer to such a request, from "granted" to a card. No
//! check of an action reads it. It's in memory only, and a lost one merely brings
//! the other answer back.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::{lock, GrantHolder};

/// Whose address stood in the way. A card says more, and offers less, once an address
/// is known to be a local one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefusedAddress {
    /// Nobody knows it to be local: a form's destination that wasn't checked yet, or
    /// an embedded page without a site of its own, as many advertisements are.
    NotKnown,
    /// The page itself has a local address.
    Page,
    /// The page embeds one of the local network.
    EmbeddedPage,
}

/// The oldest note goes first.
const MAX_NOTES: usize = 256;

#[derive(PartialEq, Eq)]
struct Note {
    holder: GrantHolder,
    conversation: String,
    origin: String,
    address: RefusedAddress,
}

/// Who asks, and in which conversation.
type Conversation<'a> = (&'a GrantHolder, &'a str);

impl Note {
    fn is(&self, (holder, conversation): Conversation<'_>, origin: &str) -> bool {
        self.origin == origin && self.conversation == conversation && self.holder == *holder
    }
}

#[derive(Default)]
pub(crate) struct AddressRefusals(Mutex<VecDeque<Note>>);

impl AddressRefusals {
    /// A row covered everything that was asked for, except at this address.
    pub(crate) fn note(
        &self,
        conversation: Conversation<'_>,
        origin: &str,
        address: RefusedAddress,
    ) {
        let mut notes = lock(&self.0);
        notes.retain(|note| !note.is(conversation, origin));
        if notes.len() == MAX_NOTES {
            notes.pop_front();
        }
        notes.push_back(Note {
            holder: conversation.0.clone(),
            conversation: conversation.1.to_owned(),
            origin: origin.to_owned(),
            address,
        });
    }

    /// The site was used, so its address no longer stands in the way.
    pub(crate) fn forget(&self, conversation: Conversation<'_>, origin: &str) {
        lock(&self.0).retain(|note| !note.is(conversation, origin));
    }

    pub(crate) fn get(
        &self,
        conversation: Conversation<'_>,
        origin: &str,
    ) -> Option<RefusedAddress> {
        lock(&self.0)
            .iter()
            .find(|note| note.is(conversation, origin))
            .map(|note| note.address)
    }
}
