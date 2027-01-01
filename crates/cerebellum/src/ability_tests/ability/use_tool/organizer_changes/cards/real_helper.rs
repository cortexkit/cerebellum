//! Whole changes, from the call to the saved item and the reply, with the code
//! of the real helper. Only EventKit and Contacts are replaced, by stores in
//! memory, so this shows that the host and the helper agree on revisions,
//! facts and results. Approvals is scripted.

use std::{net::Shutdown, os::unix::net::UnixStream, panic};

use cerebellum_ability::helper_server::{Server, SystemClock, UnixTransport};
use cerebellum_ability_pim::synthetic::{
    Calendar, Contact, Contents, Event, Group, Reminder, Step, World,
};

use super::{withdrawals::SETTINGS, *};
use crate::organizer_wording::unconfirmed_withdrawal;

const LIST: &str = "reminders.list";
const DAY: i64 = 86_400;
/// 4 March 2027, 10:00 UTC, in seconds.
const TEN: i64 = 1_804_154_400;

/// What the id of the only event starts with.
const MEETING: &str = "occ1.";

/// The helper processes and what goes wrong around them.
#[derive(Default)]
struct Processes {
    world: World,
    /// The helper's end of the channel of the running process.
    running: Arc<Mutex<Option<UnixStream>>>,
    /// Runs when an `apply` has left the host and hasn't reached the helper.
    before_apply: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    loses_the_next_reply: AtomicBool,
}

impl Processes {
    /// The helper process is killed in the middle of a save.
    fn dies(&self) -> Step {
        let running = self.running.clone();
        Box::new(move |_| {
            let channel = running.lock().unwrap().take().unwrap();
            channel.shutdown(Shutdown::Both).unwrap();
            // Unlike a panic, this prints nothing.
            panic::resume_unwind(Box::new("the helper was killed"))
        })
    }
}

/// Starts the real server of the helper and writes down what the host sends.
struct RealLauncher(Arc<Processes>, Arc<Helper>);

impl Launcher for RealLauncher {
    fn start<'a>(
        &'a self,
        _: UnitKind,
        _: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async {
            self.1.starts.fetch_add(1, Ordering::SeqCst);
            let (helper, relay) = UnixStream::pair()?;
            *self.0.running.lock().unwrap() = Some(helper.try_clone()?);
            let world = self.0.world.clone();
            let transport = UnixTransport::new(helper)?;
            std::thread::spawn(move || {
                Server::new(
                    transport,
                    SystemClock,
                    "build".into(),
                    move || world.open_store(),
                    || Some(()),
                    |_, ()| true,
                )
                .serve()
            });
            relay.set_nonblocking(true)?;
            let relay = tokio::net::UnixStream::from_std(relay)?;
            let (host, channel) = tokio::io::duplex(4096);
            tokio::spawn(pass_on(channel, relay, self.0.clone(), self.1.clone()));
            Ok(Box::new(HelperProcess::new(host, self.1.clone())) as Box<dyn Process>)
        })
    }
}

/// Ends when either side does, which closes the channel for the other one.
async fn pass_on(
    mut host: DuplexStream,
    mut helper: tokio::net::UnixStream,
    processes: Arc<Processes>,
    seen: Arc<Helper>,
) {
    let mut apply = false;
    while let Ok(reply) = read_frame::<Value>(&mut helper, REPLY_MAX).await {
        if apply && processes.loses_the_next_reply.swap(false, Ordering::SeqCst) {
            return;
        }
        if write_frame(&mut host, &reply, REPLY_MAX).await.is_err() {
            return;
        }
        let Ok(request) = read_frame::<Value>(&mut host, REQUEST_MAX).await else {
            return;
        };
        apply = request["method"] == "apply";
        seen.frames.lock().unwrap().push(request.clone());
        if apply {
            if let Some(run) = processes.before_apply.lock().unwrap().take() {
                run();
            }
        }
        if write_frame(&mut helper, &request, REQUEST_MAX)
            .await
            .is_err()
        {
            return;
        }
    }
}

struct Mac {
    rig: Rig,
    helper: Arc<Processes>,
}

impl std::ops::Deref for Mac {
    type Target = Rig;
    fn deref(&self) -> &Rig {
        &self.rig
    }
}

/// The Fonso may change what is in the lists "home" and "work", the calendar
/// "first" and the groups "family" and "team". The rest wasn't picked.
fn mac() -> Mac {
    let helper = Arc::new(Processes {
        world: World::new(contents()),
        ..Default::default()
    });
    let seen = Arc::new(Helper::default());
    let launcher = RealLauncher(helper.clone(), seen.clone());
    let mut rig = Rig::with_helper(Arc::new(launcher), seen, &["g:family", "g:team"]);
    // These tests are compiled only into a build with both review keys, which
    // offers changes without this switch.
    cerebellum_ability_service::for_tests::ability::set_serve_changes(
        &mut rig.management().abilities,
        false,
    );
    rig.turn_on();
    rig.approval_features(true, true);
    Mac { rig, helper }
}

fn contents() -> Contents {
    let place = |id: &str, name: &str| Calendar {
        id: id.into(),
        name: name.into(),
        account: "iCloud".into(),
        read_only: false,
    };
    let reminder = |id: &str, list: &str, title: &str| Reminder {
        id: id.into(),
        list: list.into(),
        title: title.into(),
        notes: Some("Two of them".into()),
        alerts: vec![TEN],
        ..Default::default()
    };
    let group = |id: &str, name: &str| Group {
        id: id.into(),
        name: name.into(),
        account: "icloud".into(),
    };
    let work = Some("work".to_owned());
    Contents {
        calendars: vec![place("first", "Home"), place("secret", "Surprises")],
        events: vec![Event {
            id: "meeting".into(),
            series: "series".into(),
            calendar: "first".into(),
            title: "Meeting".into(),
            start: TEN,
            end: TEN + 3600,
            location: Some("Room 1".into()),
            map_place: Some((41.5, 29.25)),
            notes: Some("Bring the plan".into()),
            alerts: vec![-600],
            time_zone: Some("Europe/Paris".into()),
            ..Default::default()
        }],
        lists: vec![
            place("home", "Groceries"),
            place("work", "Work"),
            place("secret", "Surprises"),
        ],
        reminders: vec![
            reminder("milk", "home", "Buy milk"),
            reminder("bread", "home", "Buy bread"),
            reminder("report", "work", "Send the report"),
        ],
        accounts: vec![("icloud".into(), "iCloud".into())],
        groups: vec![
            group("family", "Family"),
            group("team", "Team"),
            group("secret", "Surprises"),
        ],
        contacts: vec![Contact {
            id: "ada".into(),
            account: "icloud".into(),
            groups: vec!["family".into()],
            given_name: "Ada".into(),
            family_name: "Example".into(),
            nickname: "Ace".into(),
            phones: vec![(work.clone(), "+1 202 555 0101".into())],
            emails: vec![(work, "ada@example.test".into())],
            addresses: vec![(
                Some("home".into()),
                [
                    "1 Main Street",
                    "",
                    "Town",
                    "",
                    "Region",
                    "12345",
                    "Canada",
                    "CA",
                ]
                .map(str::to_owned),
            )],
            ..Default::default()
        }],
    }
}

impl Mac {
    fn contents(&self) -> Contents {
        self.helper.world.contents()
    }

    fn saves(&self) -> usize {
        self.helper.world.saves()
    }

    /// Read the item with `id` in its id, which the change after it needs.
    async fn read_one(&self, ability: &str, id: &str) -> Value {
        let (op, input) = match ability {
            CALENDAR => (
                "events.list",
                json!({"from_ms": (TEN - DAY) * 1000, "to_ms": (TEN + DAY) * 1000}),
            ),
            CONTACTS => ("contacts.list", json!({})),
            _ => (LIST, json!({})),
        };
        let (_, reply) = self.call(CHANNEL, ability, op, input, None).await;
        let items = reply["result"]["items"].as_array().unwrap();
        let item = items
            .iter()
            .find(|item| item["id"].as_str().unwrap().contains(id));
        let item = item.unwrap_or_else(|| panic!("no {id}: {reply}"));
        assert!(item["revision"].is_string(), "{item}");
        item.clone()
    }

    async fn milk(&self) -> Value {
        named("list", "home", &self.read_one(REMINDERS, "milk").await)
    }

    /// Make a change that needs a card, and answer it.
    async fn allowed(&self, ability: &str, action: &str, input: Value, choice: &str) -> Value {
        let change = self.change(ability, action, input);
        self.answered(change, |card| chosen(card, choice)).await.1
    }

    async fn allowed_once(&self, ability: &str, action: &str, input: Value) -> Value {
        self.allowed(ability, action, input, "once").await
    }

    async fn complete_milk(&self, key: &str) -> Value {
        self.call(CHANNEL, REMINDERS, COMPLETE, self.milk().await, Some(key))
            .await
            .1
    }
}

/// The input that names an item as a read or a change returned it.
fn named(place: &str, id: &str, item: &Value) -> Value {
    json!({place: id, "id": item["id"], "revision": item["revision"]})
}

fn with_fields(mut input: Value, fields: Value) -> Value {
    input["fields"] = fields;
    input
}

#[track_caller]
fn assert_done(reply: &Value) -> &Value {
    assert_eq!(reply["result"]["status"], "done", "{reply}");
    &reply["result"]
}

#[tokio::test]
async fn a_reminder_is_completed_then_reopened_and_no_resend_saves_again() {
    let mut mac = mac();
    let records = InMemoryCallRecordStorage::new();
    mac.rig.restart_records(&records);
    let mut expected = mac.contents();

    let (card, done) = mac
        .answered(mac.complete_milk("key"), |card| chosen(card, "once"))
        .await;
    let text = card["transient_preview"]["text"].as_str().unwrap();
    assert!(text.contains("List: “Groceries” (“iCloud”)"), "{text}");
    let saved = assert_done(&done).clone();
    assert_eq!(saved["id"], "milk");
    let completed = mac.contents().reminders[0].clone();
    assert!(completed.completed_at.is_some());
    assert_eq!(mac.saves(), 1);

    // Nothing is read in between.
    let reopen = named("list", "home", &saved);
    let reopened = mac.allowed_once(REMINDERS, REOPEN, reopen).await;
    assert_ne!(assert_done(&reopened)["revision"], saved["revision"]);
    expected.reminders[0].modified = 2;
    assert_eq!(mac.contents(), expected);

    let resend = || mac.call(CHANNEL, REMINDERS, COMPLETE, task("home", "1"), Some("key"));
    assert_eq!(resend().await.1, done);
    mac.rig.restart_records(&records);
    let resend = mac.call(CHANNEL, REMINDERS, COMPLETE, task("home", "1"), Some("key"));
    let (ty, reply) = resend.await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(reply["code"], "call_result_not_retained", "{reply}");
    assert_eq!((mac.saves(), mac.applies().len()), (2, 2));
}

#[tokio::test]
async fn an_edit_leaves_every_field_alone_that_is_not_in_the_request() {
    let mac = mac();
    let mut expected = mac.contents();

    let event = mac.read_one(CALENDAR, MEETING).await;
    let edit = with_fields(
        named("calendar", "first", &event),
        json!({"title": "Review"}),
    );
    assert_done(&mac.allowed_once(CALENDAR, "events.edit", edit).await);
    expected.events[0].title = "Review".into();
    expected.events[0].modified = 1;
    assert_eq!(mac.contents(), expected);

    let ada = mac.read_one(CONTACTS, "ada").await;
    let phones = json!({"phones": [{"label": "home", "value": "+1 202 555 0199"}]});
    let edit = with_fields(named("group", "g:family", &ada), phones);
    let edited = mac.allowed_once(CONTACTS, "contacts.edit", edit).await;
    let edited = assert_done(&edited);
    expected.contacts[0].phones = vec![(Some("home".into()), "+1 202 555 0199".into())];
    assert_eq!(mac.contents(), expected);

    // The request has no country code, and the one of this country stays.
    let addresses = json!({"addresses": [{"label": "home", "street": "2 Main Street",
        "city": "Town", "region": "Region", "postal_code": "12345", "country": "Canada"}]});
    let edit = with_fields(named("group", "g:family", edited), addresses);
    assert_done(&mac.allowed_once(CONTACTS, "contacts.edit", edit).await);
    expected.contacts[0].addresses[0].1[0] = "2 Main Street".into();
    assert_eq!(mac.contents(), expected);
}

#[tokio::test]
async fn an_event_moved_to_another_day_is_edited_again_with_the_returned_id() {
    for new_series in [false, true] {
        let mac = mac();
        let mut expected = mac.contents();
        if new_series {
            // Some accounts replace an event instead of moving it.
            let replace: Step = Box::new(|contents| {
                contents.events[0].series = "replaced".into();
                Ok(())
            });
            mac.helper.world.after_next_save(replace);
            expected.events[0].series = "replaced".into();
        }
        let event = mac.read_one(CALENDAR, MEETING).await;
        let start = TEN + DAY;
        let time = json!({"start_ms": start * 1000, "end_ms": (start + 3600) * 1000});
        let edit = with_fields(named("calendar", "first", &event), time);
        let moved = mac.allowed_once(CALENDAR, "events.edit", edit).await;
        let moved = assert_done(&moved);
        assert_ne!(moved["id"], event["id"]);

        let edit = with_fields(named("calendar", "first", moved), json!({"notes": null}));
        let edited = mac.allowed_once(CALENDAR, "events.edit", edit).await;
        assert_eq!(assert_done(&edited)["id"], moved["id"]);
        let event = &mut expected.events[0];
        (event.start, event.end) = (start, start + 3600);
        (event.notes, event.modified) = (None, 2);
        assert_eq!(mac.contents(), expected);
    }
}

#[tokio::test]
async fn a_create_needs_no_read_and_a_delete_returns_only_the_id() {
    let time = json!({"title": "Lunch", "start_ms": TEN * 1000, "end_ms": (TEN + 60) * 1000});
    for (ability, place, id, items, fields) in [
        (
            REMINDERS,
            "list",
            "home",
            "reminders",
            json!({"title": "Buy tea", "due_ms": TEN * 1000}),
        ),
        (CALENDAR, "calendar", "first", "events", time),
        (
            CONTACTS,
            "group",
            "g:family",
            "contacts",
            json!({"given_name": "Eve"}),
        ),
    ] {
        let mac = mac();
        let before = mac.contents();
        let create = with_fields(json!({ (place): id }), fields);
        let created = mac
            .allowed_once(ability, &format!("{items}.create"), create)
            .await;
        let created = assert_done(&created);
        assert!(created["revision"].is_string(), "{created}");
        assert_ne!(mac.contents(), before);

        let delete = named(place, id, created);
        let deleted = mac
            .allowed_once(ability, &format!("{items}.delete"), delete)
            .await;
        assert_eq!(
            *assert_done(&deleted),
            json!({"status": "done", "id": created["id"]})
        );
        assert_eq!(mac.contents(), before);
        assert_eq!(mac.saves(), 2);
    }
}

#[tokio::test]
async fn an_item_out_of_reach_is_refused_without_a_card_or_a_word_about_it() {
    let mac = mac();
    let guess = task("home", "guessed");
    let reply = mac.change(REMINDERS, COMPLETE, guess).await;
    assert_eq!(reply["outcome"], "read_required", "{reply}");
    assert_eq!(mac.inspections(), 0);

    let milk = mac.milk().await;
    let world = &mac.helper.world;
    world.edit(|contents| contents.reminders[0].list = "secret".into());
    let moved = mac.change(REMINDERS, COMPLETE, milk).await;
    assert_eq!(moved["outcome"], "item_not_found", "{moved}");

    let ada = named("group", "g:family", &mac.read_one(CONTACTS, "ada").await);
    let delete = || mac.change(CONTACTS, "contacts.delete", ada.clone());
    world.edit(|contents| contents.contacts[0].linked_to = Some("another".into()));
    let linked = delete().await;
    assert_eq!(linked["outcome"], "contact_out_of_scope", "{linked}");
    world.edit(|contents| contents.contacts[0].linked_to = None);

    // The card would have to name a group that the person didn't pick.
    world.edit(|contents| contents.contacts[0].groups.push("secret".into()));
    let ada = named("group", "g:family", &mac.read_one(CONTACTS, "ada").await);
    let grouped = mac.change(CONTACTS, "contacts.delete", ada).await;
    assert_eq!(grouped["outcome"], "contact_out_of_scope", "{grouped}");
    for reply in [moved, linked, grouped] {
        let reply = reply.to_string();
        assert!(!["milk", "Surprises", "secret", "Ada"]
            .iter()
            .any(|text| reply.contains(text)));
    }
    assert!(mac.cards().is_empty());
    assert_eq!(mac.saves(), 0);
}

#[tokio::test]
async fn an_item_edited_while_the_card_is_open_is_not_saved() {
    let mac = mac();
    let (_, reply) = mac
        .answered(mac.complete_milk("key"), |card| {
            let world = &mac.helper.world;
            world.edit(|contents| contents.reminders[0].title = "Buy oat milk".into());
            chosen(card, "once")
        })
        .await;
    assert_eq!(reply["outcome"], "item_changed", "{reply}");
    assert_eq!((mac.saves(), mac.applies().len()), (0, 0));
}

#[tokio::test]
async fn a_fact_that_changes_after_the_last_look_stops_the_save_in_the_helper() {
    type Change = fn(&mut Contents);
    let title = json!({"title": "Review"});
    let phones = json!({"phones": []});
    let cases: [(&str, &str, &Value, Change); 6] = [
        (CALENDAR, "invitees", &title, |contents| {
            contents.events[0]
                .invitees
                .push("guest@example.test".into())
        }),
        (CALENDAR, "access", &title, |contents| {
            contents.calendars[0].read_only = true
        }),
        (CALENDAR, "the name", &title, |contents| {
            contents.calendars[0].name = "Family".into()
        }),
        (
            CALENDAR,
            "a second place of that name",
            &title,
            |contents| contents.calendars[1].name = "Home".into(),
        ),
        (CONTACTS, "a link", &phones, |contents| {
            contents.contacts[0].linked_to = Some("another".into())
        }),
        (CONTACTS, "another group", &phones, |contents| {
            contents.contacts[0].groups.push("team".into())
        }),
    ];
    for (ability, case, fields, change) in cases {
        let mac = mac();
        let world = mac.helper.world.clone();
        let changed = {
            let world = World::new(mac.contents());
            world.edit(change);
            world.contents()
        };
        *mac.helper.before_apply.lock().unwrap() = Some(Box::new(move || world.edit(change)));
        let item = mac
            .read_one(ability, if ability == CALENDAR { MEETING } else { "ada" })
            .await;
        let (action, input) = match ability {
            CALENDAR => ("events.edit", named("calendar", "first", &item)),
            _ => ("contacts.edit", named("group", "g:family", &item)),
        };
        let input = with_fields(input, fields.clone());
        let reply = mac.allowed_once(ability, action, input).await;
        assert_eq!(reply["outcome"], "item_changed", "{case}: {reply}");
        assert_eq!((mac.saves(), mac.applies().len()), (0, 1), "{case}");
        assert_eq!(mac.contents(), changed, "{case}");
    }
}

#[tokio::test]
async fn always_allowing_completions_in_groceries_allows_nothing_else() {
    let mac = mac();
    let milk = mac.milk().await;
    assert_done(&mac.allowed(REMINDERS, COMPLETE, milk, "always").await);
    let bread = mac.read_one(REMINDERS, "bread").await;
    let done = mac
        .change(REMINDERS, COMPLETE, named("list", "home", &bread))
        .await;
    let bread = named("list", "home", assert_done(&done));
    assert_eq!(mac.cards().len(), 1);

    let report = mac.read_one(REMINDERS, "report").await;
    let report = named("list", "work", &report);
    let edit = with_fields(bread.clone(), json!({"title": "Buy rolls"}));
    for (action, input) in [
        (REOPEN, bread.clone()),
        ("reminders.edit", edit),
        ("reminders.delete", bread),
        (COMPLETE, report),
    ] {
        let reply = mac.allowed(REMINDERS, action, input, "deny").await;
        assert_eq!(reply["outcome"], "declined", "{action}: {reply}");
    }
    assert_eq!((mac.saves(), mac.cards().len()), (2, 5));
}

#[tokio::test]
async fn a_helper_that_is_killed_around_the_save_leaves_the_change_uncertain() {
    for case in ["before the save", "after the save", "before the reply"] {
        let mac = mac();
        let helper = &mac.helper;
        match case {
            "before the save" => helper.world.before_next_save(helper.dies()),
            "after the save" => helper.world.after_next_save(helper.dies()),
            _ => helper.loses_the_next_reply.store(true, Ordering::SeqCst),
        }
        let (_, reply) = mac
            .answered(mac.complete_milk("key"), |card| chosen(card, "once"))
            .await;
        assert_eq!(reply["result"], json!({"status": "uncertain"}), "{case}");
        assert!(said(&reply).contains("Read the item again"), "{reply}");
        let saved = mac.contents().reminders[0].completed_at.is_some();
        assert_eq!(saved, case != "before the save");

        let resend = mac.call(CHANNEL, REMINDERS, COMPLETE, task("home", "1"), Some("key"));
        assert_eq!(resend.await.1, reply, "{case}");
        assert_eq!((mac.saves(), mac.applies().len()), (1, 1), "{case}");

        // A new helper takes the next change.
        let next = mac.read_one(REMINDERS, "bread").await;
        let next = named("list", "home", &next);
        assert_done(&mac.allowed_once(REMINDERS, COMPLETE, next).await);
        assert_eq!(mac.helpers_started(), 2, "{case}");
    }
}

#[tokio::test]
async fn a_save_counts_as_done_only_if_the_item_reads_back_as_approved() {
    type Around = fn(&mut Contents) -> Result<(), (&'static str, isize)>;
    let cases: [(&str, bool, Around, &str); 7] = [
        (
            "a listed error",
            true,
            |_| Err(("EKErrorDomain", 6)),
            "not_saved",
        ),
        (
            "another error",
            true,
            |_| Err(("EKErrorDomain", 5)),
            "uncertain",
        ),
        (
            "an error after the save",
            false,
            |_| Err(("EKErrorDomain", 5)),
            "uncertain",
        ),
        (
            "another title",
            false,
            |contents| {
                contents.reminders[0].title = "Something else".into();
                Ok(())
            },
            "uncertain",
        ),
        (
            "still open",
            false,
            |contents| {
                contents.reminders[0].completed_at = None;
                Ok(())
            },
            "uncertain",
        ),
        (
            "another list",
            false,
            |contents| {
                contents.reminders[0].list = "work".into();
                Ok(())
            },
            "uncertain",
        ),
        (
            "an edit by another program just before the save",
            true,
            |contents| {
                contents.reminders[0].notes = None;
                Ok(())
            },
            "uncertain",
        ),
    ];
    for (case, before, step, outcome) in cases {
        let mac = mac();
        let world = &mac.helper.world;
        if before {
            world.before_next_save(Box::new(step));
        } else {
            world.after_next_save(Box::new(step));
        }
        let milk = mac.milk().await;
        let reply = mac.allowed_once(REMINDERS, COMPLETE, milk).await;
        let said = match outcome {
            "uncertain" => &reply["result"]["status"],
            _ => &reply["outcome"],
        };
        assert_eq!(said, outcome, "{case}: {reply}");
        assert_eq!((mac.saves(), mac.applies().len()), (1, 1), "{case}");
    }
}

#[tokio::test]
async fn an_alert_that_the_app_adds_to_a_new_event_is_mentioned() {
    let mac = mac();
    let add: Step = Box::new(|contents| {
        contents.events.last_mut().unwrap().alerts.push(-900);
        Ok(())
    });
    mac.helper.world.after_next_save(add);
    let create = json!({"calendar": "first", "fields": {
        "title": "Lunch", "start_ms": TEN * 1000, "end_ms": (TEN + 60) * 1000}});
    let reply = mac.allowed_once(CALENDAR, "events.create", create).await;
    assert_done(&reply);
    assert!(said(&reply).contains("added an alert by itself"), "{reply}");
}

#[tokio::test]
async fn a_contact_that_its_account_does_not_let_go_is_reported_as_not_deleted() {
    let mac = mac();
    let before = mac.contents();
    let refuse: Step = Box::new(|_| Err(("CNErrorDomain", 207)));
    mac.helper.world.before_next_save(refuse);
    let ada = named("group", "g:family", &mac.read_one(CONTACTS, "ada").await);
    let delete = || async {
        mac.call(
            CHANNEL,
            CONTACTS,
            "contacts.delete",
            ada.clone(),
            Some("key"),
        )
        .await
        .1
    };
    let (_, reply) = mac.answered(delete(), |card| chosen(card, "once")).await;
    assert_eq!(reply["outcome"], "not_saved", "{reply}");
    assert!(said(&reply).starts_with("Nothing was changed"), "{reply}");
    assert_eq!(delete().await, reply);
    assert_eq!(mac.contents(), before);
    assert_eq!((mac.saves(), mac.applies().len()), (1, 1));
}

/// The person removes the grant while the helper is saving. The helper then
/// ends the save, or is killed in it.
#[tokio::test]
async fn a_removed_grant_waits_for_the_save_that_the_helper_has_begun() {
    for is_killed in [false, true] {
        let mac = mac();
        let milk = mac.milk().await;
        let (begins, begun) = oneshot::channel();
        let (go_on, waits) = std::sync::mpsc::channel::<()>();
        let dies = mac.helper.dies();
        let save: Step = Box::new(move |contents| {
            let _ = begins.send(());
            let _ = waits.recv();
            if is_killed {
                return dies(contents);
            }
            Ok(())
        });
        mac.helper.world.before_next_save(save);
        let remove = async {
            begun.await.unwrap();
            let params = json!({"agent_id": AGENT, "ability": REMINDERS});
            let removed = mac.operate(SETTINGS, "ability_access.revoke", params, false);
            let go_on = async {
                mac.until(|rig| rig.access().is_none()).await;
                go_on.send(()).unwrap();
            };
            tokio::join!(removed, go_on).0
        };
        let change = mac.allowed(REMINDERS, COMPLETE, milk, "always");
        let (change, removed) = tokio::join!(change, remove);
        let (status, reply) = if is_killed {
            ("uncertain", unconfirmed_withdrawal())
        } else {
            ("done", json!({"result": {"state": "none"}}))
        };
        assert_eq!(change["result"]["status"], status, "{change}");
        assert!(said(&change).ends_with(NOT_SAVED), "{change}");
        assert_eq!(removed, reply);
        let completed = mac.contents().reminders[0].completed_at.is_some();
        assert_eq!(completed, !is_killed);
        assert_eq!((mac.saves(), mac.applies().len()), (1, 1));
        assert!(mac.rules().is_empty());
    }
}
