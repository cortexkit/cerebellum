use std::time::Duration;

use cerebellum_ability::helper_server::pim_changes::expected_result;

use super::*;
use crate::synthetic::{Calendar, Contact, Contents, Event, Group, Reminder, World, ON_MY_MAC};

const NAME: &str = "Desk test 1";
const TOKENS: [Token; 3] = [Token::Calendar, Token::Reminders, Token::Contacts];

/// A Mac with a local and a synced account. Both have places, one of them with
/// the name that the test gives to its own.
fn contents() -> Contents {
    let place = |id: &str, account: &str| Calendar {
        id: id.into(),
        name: NAME.into(),
        account: account.into(),
        read_only: false,
    };
    let group = |id: &str, account: &str| Group {
        id: id.into(),
        name: NAME.into(),
        account: account.into(),
    };
    Contents {
        calendars: vec![place("mine", ON_MY_MAC), place("synced", "iCloud")],
        events: vec![Event {
            id: "meeting".into(),
            series: "meeting".into(),
            calendar: "mine".into(),
            title: "Meeting".into(),
            start: 1_804_154_400,
            end: 1_804_158_000,
            ..Default::default()
        }],
        lists: vec![place("mine", ON_MY_MAC), place("synced", "iCloud")],
        reminders: vec![reminder("milk", "mine")],
        accounts: vec![
            ("icloud".into(), "iCloud".into()),
            ("local".into(), ON_MY_MAC.into()),
        ],
        groups: vec![group("mine", "local"), group("synced", "icloud")],
        contacts: vec![Contact {
            id: "ada".into(),
            account: "local".into(),
            groups: vec!["mine".into()],
            given_name: "Ada".into(),
            ..Default::default()
        }],
    }
}

fn reminder(id: &str, list: &str) -> Reminder {
    Reminder {
        id: id.into(),
        list: list.into(),
        title: "Buy milk".into(),
        ..Default::default()
    }
}

struct Helper<S>(S);

fn helper(world: &World) -> Helper<impl Store> {
    Helper(world.clone().open_desk_store())
}

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(60)
}

fn keys(token: Token) -> (&'static str, &'static str, Value) {
    match token {
        Token::Calendar => (
            "events",
            "calendar",
            json!({"title": "Lunch", "start_ms": 1_804_154_400_000_i64, "end_ms": 1_804_158_000_000_i64}),
        ),
        Token::Reminders => ("reminders", "list", json!({"title": "Buy tea"})),
        _ => ("contacts", "group", json!({"given_name": "Eve"})),
    }
}

impl<S: Store> Helper<S> {
    fn ask(&mut self, token: Token, op: &str, args: Value) -> Value {
        let answer = self.0.call(token, op, &args, &json!({}), soon());
        answer.unwrap_or_else(|_| panic!("{op} must not end the helper"))
    }

    fn create_place(&mut self, token: Token) -> String {
        let answer = self.ask(token, CREATE_PLACE, json!({ "name": NAME }));
        assert_eq!(answer.as_object().unwrap().len(), 1, "{answer}");
        answer["id"].as_str().unwrap().to_owned()
    }

    fn remove_place(&mut self, token: Token) -> Value {
        self.ask(token, REMOVE_PLACE, json!({}))
    }

    /// Make a change in `place` as the host does. The scope is `scope`.
    fn change(
        &mut self,
        token: Token,
        verb: &str,
        input: Value,
        scope: &[&str],
    ) -> std::result::Result<(String, Option<String>), ChangeRefusal> {
        let (items, key, _) = keys(token);
        let op = format!("{items}.{verb}");
        let scope = json!({ (key): scope });
        let inspect = PimChangeRequest::Inspect {
            token,
            op: op.clone(),
            args: input.clone(),
            scope: scope.clone(),
        };
        let (change, _) = inspect.decode()?;
        let approved = match self.0.inspect(inspect, soon()) {
            InspectReply::Inspected { inspection } => *inspection,
            InspectReply::Refused { code } => return Err(code),
        };
        let expected = expected_result(&change, &approved).unwrap();
        let args = Box::new(cerebellum_ability::helper_server::pim_changes::ApplyArgs {
            input,
            expected,
            approved,
        });
        let apply = PimChangeRequest::Apply {
            token,
            op,
            args,
            scope,
        };
        match self.0.apply(apply, soon()) {
            ApplyReply::Done { id, revision, .. } => Ok((id, revision)),
            ApplyReply::Refused { code } => Err(code),
            ApplyReply::Unknown => panic!("an unknown outcome"),
        }
    }

    fn create_item(&mut self, token: Token, place: &str) -> (String, String) {
        let (_, key, fields) = keys(token);
        let input = json!({ (key): place, "fields": fields });
        let (id, revision) = self.change(token, "create", input, &[place]).unwrap();
        (id, revision.unwrap())
    }
}

#[test]
fn only_places_and_items_of_this_process_can_be_changed() {
    for token in TOKENS {
        let world = World::new(contents());
        let mut helper = helper(&world);
        let (_, key, fields) = keys(token);
        let (other, item) = match token {
            Token::Calendar => ("mine", occurrence_id("meeting", 1_804_154_400_000).unwrap()),
            Token::Reminders => ("mine", "milk".into()),
            _ => ("g:mine", "ada".into()),
        };
        let create = |place: &str| json!({ (key): place, "fields": fields });
        let edit = |place: &str, id: &str| json!({ (key): place, "id": id, "revision": "1" });
        let place_unavailable = Err(ChangeRefusal::PlaceUnavailable);

        // Nothing at all before this process has created its own place.
        let early = helper.change(token, "create", create(other), &[other]);
        assert_eq!(early, place_unavailable);

        let place = helper.create_place(token);
        let own = helper.create_item(token, &place);
        let before = world.contents();
        for (verb, input, scope, refusal) in [
            (
                "create",
                create(other),
                vec![other],
                ChangeRefusal::PlaceUnavailable,
            ),
            (
                "delete",
                edit(other, &item),
                vec![other],
                ChangeRefusal::PlaceUnavailable,
            ),
            // The place is its own, but the request reaches further.
            (
                "delete",
                edit(&place, &own.0),
                vec![place.as_str(), other],
                ChangeRefusal::PlaceUnavailable,
            ),
            // An item it didn't create.
            (
                "delete",
                edit(&place, &item),
                vec![place.as_str()],
                ChangeRefusal::ItemNotFound,
            ),
        ] {
            let refused = helper.change(token, verb, input, &scope);
            assert_eq!(refused, Err(refusal), "{verb} in {scope:?}");
        }
        assert_eq!(world.contents(), before);
    }
}

#[test]
fn a_run_leaves_everything_else_as_it_was() {
    let world = World::new(contents());
    let mut helper = helper(&world);
    for token in TOKENS {
        let (_, key, _) = keys(token);
        assert_eq!(
            helper.ask(token, LOCAL_SOURCE, json!({})),
            json!({"found": true})
        );
        let place = helper.create_place(token);
        let (kept, _) = helper.create_item(token, &place);
        let (id, revision) = helper.create_item(token, &place);
        let input = json!({ (key): place, "id": id, "revision": revision });
        let deleted = helper.change(token, "delete", input, &[&place]).unwrap();
        assert_eq!(deleted, (id, None));
        assert!(!kept.is_empty());
    }
    let during = world.contents();
    assert_eq!(during.calendars[2].account, ON_MY_MAC);
    assert_eq!(during.lists[2].account, ON_MY_MAC);
    assert_eq!(during.groups[2].account, "local");
    for token in TOKENS {
        assert_eq!(helper.remove_place(token), json!({"removed": true}));
    }
    assert_eq!(world.contents(), contents());
}

#[test]
fn without_a_local_account_nothing_is_created() {
    let mut synced = contents();
    synced.accounts.truncate(1);
    let world = World::new(synced.clone());
    let mut helper = helper(&world);
    for token in TOKENS {
        for (op, args) in [
            (LOCAL_SOURCE, json!({})),
            (CREATE_PLACE, json!({ "name": NAME })),
        ] {
            assert_eq!(
                helper.ask(token, op, args),
                json!({"refused": "no_local_source"})
            );
        }
    }
    assert_eq!((world.saves(), world.contents()), (0, synced));
}

#[test]
fn something_else_in_its_place_is_neither_changed_nor_removed_with_it() {
    for token in TOKENS {
        let world = World::new(contents());
        let mut helper = helper(&world);
        let place = helper.create_place(token);
        helper.create_item(token, &place);
        world.edit(|contents| match token {
            Token::Calendar => contents.events[0].calendar = place.clone(),
            Token::Reminders => contents.reminders[0].list = place.clone(),
            _ => contents.contacts[0].groups.push(place[2..].into()),
        });
        let before = world.contents();
        // Its own place doesn't make somebody else's item its own.
        let (_, key, _) = keys(token);
        let item = match token {
            Token::Calendar => occurrence_id("meeting", 1_804_154_400_000).unwrap(),
            Token::Reminders => "milk".into(),
            _ => "ada".into(),
        };
        let input = json!({ (key): place, "id": item, "revision": "1" });
        let deleted = helper.change(token, "delete", input, &[&place]);
        assert_eq!(deleted, Err(ChangeRefusal::ItemNotFound));
        let refused = json!({"refused": "holds_other_items"});
        assert_eq!(helper.remove_place(token), refused);
        assert_eq!(world.contents(), before);
    }
}

#[test]
fn a_place_is_removed_only_by_the_process_that_created_it_and_never_by_an_id() {
    let world = World::new(contents());
    let mut first = helper(&world);
    for token in TOKENS {
        let place = first.create_place(token);
        let again = first.ask(token, CREATE_PLACE, json!({ "name": NAME }));
        assert_eq!(again, json!({"refused": "already_created"}));
        for args in [json!({ "id": place }), json!({ "id": "mine" })] {
            let answer = first.ask(token, REMOVE_PLACE, args);
            assert_eq!(answer, json!({"refused": "invalid_request"}));
        }
    }
    let before = world.contents();
    let mut second = helper(&world);
    for token in TOKENS {
        assert_eq!(
            second.remove_place(token),
            json!({"refused": "not_created_by_this_helper"})
        );
    }
    assert_eq!(world.contents(), before);
}

#[test]
fn a_contact_is_removed_even_if_its_group_is_already_gone() {
    let world = World::new(contents());
    let mut helper = helper(&world);
    let place = helper.create_place(Token::Contacts);
    helper.create_item(Token::Contacts, &place);
    world.edit(|contents| {
        contents.groups.pop();
        contents.contacts[1].groups.clear();
    });
    assert_eq!(
        helper.remove_place(Token::Contacts),
        json!({"removed": true})
    );
    assert_eq!(world.contents(), contents());
}

#[test]
fn a_failed_removal_can_be_tried_again() {
    let world = World::new(contents());
    let mut helper = helper(&world);
    helper.create_place(Token::Reminders);
    world.before_next_save(Box::new(|_| Err(("EKErrorDomain", 5))));
    assert_eq!(
        helper.remove_place(Token::Reminders),
        json!({"refused": "save_failed", "error": "EKErrorDomain/5"})
    );
    assert_eq!(
        helper.remove_place(Token::Reminders),
        json!({"removed": true})
    );
    assert_eq!(world.contents(), contents());
}
