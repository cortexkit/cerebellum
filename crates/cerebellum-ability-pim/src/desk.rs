//! What the desk driver for changes needs from this helper. The driver is a
//! program that a person starts by hand to try real saves. A shipped helper
//! doesn't contain this module.
//!
//! In a desk build the helper changes items only in one calendar, one list and
//! one group, which this same process created in an account that syncs with
//! nothing. It takes no identifier of a place or an item to remove: it removes
//! only what it noted down itself. The notes are in memory, so after a crash a
//! new helper changes and removes nothing, and the person removes the rest by
//! hand.

use std::time::Instant;

use cerebellum_ability::{
    helper_server::{
        pim_changes::{ApplyReply, ChangeRefusal, InspectReply, PimChangeRequest},
        PermissionStatus, Setup, Store, TokenStatus,
    },
    ids::validate_id,
    page::ScopeChoice,
    Token,
};
use cerebellum_macos::ability_store::{MembershipPlace, SaveError};
use serde_json::{json, Value};

use super::{event_identity, occurrence_id, Result};
use crate::framework::{ContactsStore, EventStore};

#[cfg(all(test, feature = "test-support"))]
mod tests;

/// Answers whether there is an account that syncs with nothing.
const LOCAL_SOURCE: &str = "desk.local_source";
/// Creates the one place for the token, with the name in the arguments.
const CREATE_PLACE: &str = "desk.create_place";
/// Removes that place and what this process created in it.
const REMOVE_PLACE: &str = "desk.remove_place";

/// `EKSourceTypeLocal` and `CNContainerTypeLocal`.
const LOCAL_CALENDARS: isize = 0;
const LOCAL_CONTACTS: isize = 1;

/// Marks these saves in the Contacts change history.
const TRANSACTION_AUTHOR: &str = "ck-cerebellum-pim desk driver";

const DAY_MS: i64 = 86_400_000;
/// EventKit cuts a search for events off after four years.
const SEARCH_MS: i64 = 4 * 365 * DAY_MS;

/// A place that this process created, and the items it created there.
struct Place {
    token: Token,
    /// The id that a request names in its scope.
    id: String,
    source: String,
    /// The place was found again in its local account after it was created.
    confirmed: bool,
    items: Vec<String>,
}

/// The helper's store, confined to the places that it created itself.
pub(crate) struct Confined<S> {
    inner: S,
    places: Vec<Place>,
}

/// The reply that says why nothing was done. It isn't a helper error, because
/// after an error the host ends this process, and the notes would be lost.
fn refused(reason: &str) -> Value {
    json!({ "refused": reason })
}

/// The framework's error domain and code are no personal data.
fn save_failed(error: SaveError) -> Value {
    match error {
        SaveError::NotStarted => refused("save_not_started"),
        SaveError::Reported(error) => json!({
            "refused": "save_failed",
            "error": format!("{}/{}", error.domain, error.code),
        }),
    }
}

type Answer<T = Value> = std::result::Result<T, Value>;

impl<S: Store> Confined<S> {
    pub(crate) fn new(inner: S) -> Self {
        Self {
            inner,
            places: Vec::new(),
        }
    }

    fn check_permission(&mut self, token: Token, deadline: Instant) -> Answer<()> {
        // Without this permission, opening a store can make macOS ask for it.
        let granted = self.inner.status(&[token], deadline).is_ok_and(
            |rows| matches!(rows[..], [ref row] if row.status == PermissionStatus::Granted),
        );
        granted
            .then_some(())
            .ok_or_else(|| refused("no_permission"))
    }

    fn create_place(&mut self, token: Token, args: &Value) -> Answer {
        let name = match args.as_object() {
            Some(args) if args.len() == 1 => args.get("name").and_then(Value::as_str),
            _ => None,
        };
        let name = name
            .filter(|name| !name.trim().is_empty() && name.len() <= 100)
            .ok_or_else(|| refused("invalid_request"))?;
        if self.places.iter().any(|place| place.token == token) {
            return Err(refused("already_created"));
        }
        let source = local_source(token)?;
        let id = match token {
            Token::Calendar => EventStore::open().add_calendar(&source, name),
            Token::Reminders => EventStore::open().add_reminder_list(&source, name),
            _ => ContactsStore::open()
                .add_group(&source, name, TRANSACTION_AUTHOR)
                .map(|id| format!("g:{id}")),
        }
        .map_err(save_failed)?;
        let mut place = Place {
            token,
            id: id.clone(),
            source,
            confirmed: false,
            items: Vec::new(),
        };
        place.confirmed = validate_id("id", &id).is_ok() && place.is_listed() == Ok(true);
        let confirmed = place.confirmed;
        self.places.push(place);
        Ok(if confirmed {
            json!({ "id": id })
        } else {
            json!({ "id": id, "refused": "place_not_confirmed" })
        })
    }

    fn remove_place(&mut self, token: Token) -> Answer {
        let index = self
            .places
            .iter()
            .position(|place| place.token == token)
            .ok_or_else(|| refused("not_created_by_this_helper"))?;
        self.places[index].remove()?;
        self.places.remove(index);
        Ok(json!({ "removed": true }))
    }

    /// The place that a request may change, and the id of the item it names.
    fn permitted(
        &mut self,
        request: &PimChangeRequest,
    ) -> std::result::Result<(&mut Place, Option<String>), ChangeRefusal> {
        let (change, scope) = request.decode()?;
        let place = self
            .places
            .iter_mut()
            .find(|place| {
                place.token == scope.token()
                    && place.confirmed
                    && scope.ids() == [place.id.as_str()]
            })
            .ok_or(ChangeRefusal::PlaceUnavailable)?;
        let item = change.existing().map(|item| item.id.clone());
        if item.as_ref().is_some_and(|id| !place.items.contains(id)) {
            return Err(ChangeRefusal::ItemNotFound);
        }
        Ok((place, item))
    }
}

impl<S: Store> Store for Confined<S> {
    const SUPPORTS_CHANGES: bool = S::SUPPORTS_CHANGES;

    fn inspect(&mut self, request: PimChangeRequest, deadline: Instant) -> InspectReply {
        if let Err(code) = self.permitted(&request).map(drop) {
            return InspectReply::Refused { code };
        }
        self.inner.inspect(request, deadline)
    }

    fn apply(&mut self, request: PimChangeRequest, deadline: Instant) -> ApplyReply {
        let (token, changed) = match self.permitted(&request) {
            Ok((place, item)) => (place.token, item),
            Err(code) => return ApplyReply::Refused { code },
        };
        let reply = self.inner.apply(request, deadline);
        if let ApplyReply::Done { id, revision, .. } = &reply {
            let mut places = self.places.iter_mut();
            let place = places.find(|place| place.token == token);
            let items = &mut place.expect("checked above").items;
            // The id of an event can change with its time.
            items.retain(|item| Some(item) != changed.as_ref());
            if revision.is_some() {
                items.push(id.clone());
            }
        }
        reply
    }

    fn call(
        &mut self,
        token: Token,
        op: &str,
        args: &Value,
        scope: &Value,
        deadline: Instant,
    ) -> Result<Value> {
        if ![LOCAL_SOURCE, CREATE_PLACE, REMOVE_PLACE].contains(&op) {
            return self.inner.call(token, op, args, scope, deadline);
        }
        if !matches!(token, Token::Calendar | Token::Reminders | Token::Contacts)
            || (op != CREATE_PLACE && *args != json!({}))
        {
            return Ok(refused("invalid_request"));
        }
        let answer = self
            .check_permission(token, deadline)
            .and_then(|()| match op {
                LOCAL_SOURCE => local_source(token).map(|_| json!({ "found": true })),
                CREATE_PLACE => self.create_place(token, args),
                _ => self.remove_place(token),
            });
        Ok(answer.unwrap_or_else(|refusal| refusal))
    }

    fn status(&mut self, tokens: &[Token], deadline: Instant) -> Result<Vec<TokenStatus>> {
        self.inner.status(tokens, deadline)
    }

    fn setup(&mut self, token: Token, deadline: Instant) -> Result<Setup> {
        self.inner.setup(token, deadline)
    }

    fn choices(
        &mut self,
        token: Token,
        saved: &[String],
        deadline: Instant,
    ) -> Result<Vec<ScopeChoice>> {
        self.inner.choices(token, saved, deadline)
    }

    fn proceed(&mut self, token: Token) -> Result<PermissionStatus> {
        self.inner.proceed(token)
    }
}

/// The sources of calendars and lists, or the accounts of contacts, each with
/// its raw type.
fn sources(token: Token) -> Answer<Vec<(String, isize)>> {
    match token {
        Token::Contacts => ContactsStore::open()
            .account_types()
            .map_err(|_| refused("store_unreadable")),
        _ => Ok(EventStore::open().calendar_sources()),
    }
}

fn local_source(token: Token) -> Answer<String> {
    let local = match token {
        Token::Contacts => LOCAL_CONTACTS,
        _ => LOCAL_CALENDARS,
    };
    sources(token)?
        .into_iter()
        .find_map(|(id, kind)| (kind == local).then_some(id))
        .ok_or_else(|| refused("no_local_source"))
}

impl Place {
    /// The group's own identifier, without the prefix of its scope id.
    fn group(&self) -> &str {
        self.id.strip_prefix("g:").unwrap_or(&self.id)
    }

    /// Whether a newly opened store still has this place in its local account.
    fn is_listed(&self) -> Answer<bool> {
        // EventKit answers with nothing when it can't read its store. Only one
        // that still lists the account was read.
        if !sources(self.token)?
            .iter()
            .any(|(id, _)| *id == self.source)
        {
            return Err(refused("store_unreadable"));
        }
        let source = match self.token {
            Token::Calendar => EventStore::open()
                .event_calendars()
                .iter()
                .map(|calendar| calendar.details())
                .find(|details| details.reading.identifier == self.id)
                .map(|details| details.source_id),
            Token::Reminders => EventStore::open()
                .reminder_lists()
                .iter()
                .map(|list| list.details())
                .find(|details| details.reading.identifier == self.id)
                .map(|details| details.source_id),
            _ => {
                let store = ContactsStore::open();
                let unreadable = |_| refused("store_unreadable");
                let groups = store.groups().map_err(unreadable)?;
                if groups.iter().any(|group| group.identifier == self.group()) {
                    let accounts = store.containers_for_group(self.group());
                    let mut accounts = accounts.map_err(unreadable)?.into_iter();
                    Some(accounts.next().map(|account| account.identifier))
                } else {
                    None
                }
            }
        };
        match source {
            None => Ok(false),
            Some(Some(source)) if source == self.source => Ok(true),
            Some(_) => Err(refused("place_not_local")),
        }
    }

    /// Remove the place and the items noted in it, unless it holds anything
    /// else. Another program can still add something between that check and the
    /// removal, because no framework removes a place on a condition.
    fn remove(&mut self) -> Answer<()> {
        if !self.is_listed()? {
            // Somebody already removed it. A contact outlives its group.
            return if self.token == Token::Contacts {
                self.remove_contacts(&ContactsStore::open())
            } else {
                Ok(())
            };
        }
        match self.token {
            Token::Calendar => self.remove_calendar()?,
            Token::Reminders => self.remove_list()?,
            _ => self.remove_group()?,
        }
        if self.is_listed()? {
            return Err(refused("place_not_removed"));
        }
        Ok(())
    }

    fn holds_only(&self, ids: impl IntoIterator<Item = Option<String>>) -> Answer<()> {
        let mut ids = ids.into_iter();
        ids.all(|id| id.is_some_and(|id| self.items.contains(&id)))
            .then_some(())
            .ok_or_else(|| refused("holds_other_items"))
    }

    fn remove_calendar(&self) -> Answer<()> {
        let store = EventStore::open();
        let mut calendars = store.event_calendars().into_iter();
        let calendar = calendars
            .find(|calendar| calendar.reading().identifier == self.id)
            .ok_or_else(|| refused("store_unreadable"))?;
        // Look ten years back and ten years ahead.
        let now = now_ms().ok_or_else(|| refused("clock_unavailable"))?;
        for step in -5..5 {
            let from = now + step * (SEARCH_MS / 2);
            let events = calendar.occurrences_for_revision(from, from + SEARCH_MS / 2);
            self.holds_only(events.iter().map(|event| {
                let reading = event.reading();
                let (series, start) = event_identity(&reading)?;
                occurrence_id(series, start).ok()
            }))?;
        }
        calendar.remove_with_contents().map_err(save_failed)
    }

    fn remove_list(&self) -> Answer<()> {
        let store = EventStore::open();
        let mut lists = store.reminder_lists().into_iter();
        let list = lists
            .find(|list| list.reading().identifier == self.id)
            .ok_or_else(|| refused("store_unreadable"))?;
        let reminders = list.reminders().ok().flatten();
        let reminders = reminders.ok_or_else(|| refused("store_unreadable"))?;
        self.holds_only(reminders.into_iter().map(|item| Some(item.identifier)))?;
        list.remove_with_contents().map_err(save_failed)
    }

    fn remove_group(&mut self) -> Answer<()> {
        let store = ContactsStore::open();
        let unreadable = |_| refused("store_unreadable");
        let members = store.member_ids(MembershipPlace::Group(self.group()));
        self.holds_only(members.map_err(unreadable)?.into_iter().map(Some))?;
        self.remove_contacts(&store)?;
        let group = store
            .group_item(self.group())
            .map_err(|_| refused("store_unreadable"))?
            .ok_or_else(|| refused("store_unreadable"))?;
        store
            .remove_group(group, TRANSACTION_AUTHOR)
            .map_err(save_failed)
    }

    fn remove_contacts(&mut self, store: &ContactsStore) -> Answer<()> {
        while let Some(id) = self.items.last() {
            let found = store.contact_items(&[id]);
            for contact in found.map_err(|_| refused("store_unreadable"))? {
                store
                    .delete_contact(contact, TRANSACTION_AUTHOR)
                    .map_err(save_failed)?;
            }
            self.items.pop();
        }
        Ok(())
    }
}

fn now_ms() -> Option<i64> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    i64::try_from(now.ok()?.as_millis()).ok()
}
