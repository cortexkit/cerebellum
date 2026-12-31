use cerebellum_ability::mail_address::incoming::Fact as Incoming;

mod scan;
mod source;

use super::{
    super::{
        super::assigned::{
            accounts::{
                AccountKind, Binding, Inventory, Loopback, Property, RowReason, SelectionError,
            },
            Check, Decision, Failure, Result,
        },
        assigned::{Checked, Listing},
    },
    *,
};

const HEADERS: &str = "From: ada@example.com\r\nTo: billing@example.com\r\nSubject: Hello";
fn account_events() -> Vec<Event> {
    let mut events = vec![Event::AccountIds];
    for id in ["a", "b"] {
        for field in [
            AccountField::Name,
            AccountField::Enabled,
            AccountField::Addresses,
            AccountField::IncomingServer,
            AccountField::Kind,
        ] {
            events.push(Event::AccountProperty(id.into(), field));
        }
    }
    events.push(Event::AccountIds);
    events
}

const _: fn() = || {
    // Adding either formatting trait makes the corresponding inference ambiguous.
    trait NoDebug<Marker> {
        fn check() {}
    }
    impl<T> NoDebug<()> for T {}
    impl<T: std::fmt::Debug> NoDebug<u8> for T {}
    trait NoDisplay<Marker> {
        fn check() {}
    }
    impl<T> NoDisplay<()> for T {}
    impl<T: std::fmt::Display> NoDisplay<u8> for T {}
    <Listing as NoDebug<_>>::check();
    <Listing as NoDisplay<_>>::check();
    <Checked as NoDebug<_>>::check();
    <Checked as NoDisplay<_>>::check();
    <Check as NoDebug<_>>::check();
    <Check as NoDisplay<_>>::check();
};

struct Trial {
    raw: Arc<Fake>,
    worker: MailWorker,
    binding: Binding,
}

fn trial_with(letters: Vec<Letter>) -> Trial {
    let rig = rig(letters);
    rig.change(|mail| {
        mail.assigned_accounts = vec![account("a", ADDRESS), account("b", "receipts@example.com")];
        mail.assigned_places = Some(vec![None, Some("a"), Some("b")]);
    });
    Trial {
        raw: rig.raw,
        binding: binding(),
        worker: MailWorker::start(rig.source).unwrap().counting(rig.pauses),
    }
}

fn binding() -> Binding {
    Inventory::new(vec![account("a", ADDRESS)], Loopback::Refuse)
        .unwrap()
        .rows()[0]
        .select()
        .unwrap()
}

fn trial() -> Trial {
    trial_with(vec![sample("a", 1, 10), sample("b", 2, 20)])
}

fn account(id: &str, address: &str) -> Account {
    Account {
        id: id.into(),
        name: Property::Value(id.into()),
        enabled: Property::Value(true),
        addresses: Property::Value(vec![Some(address.into())]),
        incoming_server: Property::Value(Some("imap.example.com".into())),
        kind: Property::Value(AccountKind::Imap),
    }
}

fn sample(account: &'static str, number: u64, date: i64) -> Letter {
    Letter {
        headers: HEADERS,
        ..letter(account, number, date)
    }
}

fn strict(facts: &incoming_facts::Facts, second: i64) -> Decision {
    if matches!(&facts.sender, Incoming::Value(sender) if sender == "ada@example.com")
        && matches!(&facts.subject, Incoming::Value(subject) if subject == "Hello")
        && second == 10
    {
        Decision::Match
    } else {
        Decision::NoMatch
    }
}

use cerebellum_ability::mail_address::incoming as incoming_facts;

impl Trial {
    fn change(&self, change: impl FnOnce(&mut Mail)) {
        change(&mut self.raw.mail.lock().unwrap());
    }

    fn hook(&self, hook: impl FnMut(&Event, &mut Mail) -> Option<EventError> + Send + 'static) {
        self.change(|mail| mail.hook = Some(Box::new(hook)));
    }

    fn events(&self) -> Vec<Event> {
        std::mem::take(&mut self.raw.mail.lock().unwrap().events)
    }

    async fn picker(&self) -> Result<Inventory> {
        self.worker
            .assigned_picker(Loopback::Refuse, soon())
            .await
            .unwrap()
    }

    async fn check(&self) -> Result<usize> {
        self.check_with(strict).await
    }

    async fn check_with(
        &self,
        decide: impl Fn(&incoming_facts::Facts, i64) -> Decision + Send + 'static,
    ) -> Result<usize> {
        self.worker
            .assigned_check(
                Check {
                    binding: self.binding.clone(),
                    decide: Box::new(decide),
                },
                soon(),
            )
            .await
            .unwrap()
    }
}

fn lists() -> [Event; 5] {
    [
        Event::Inboxes,
        numbered("a"),
        dated("a"),
        numbered("a"),
        Event::Inboxes,
    ]
}

fn facts() -> [Event; 7] {
    [
        Fact::Junk,
        Fact::Headers,
        Fact::Sender,
        Fact::Subject,
        Fact::ToAddresses,
        Fact::CcAddresses,
        Fact::MessageId,
    ]
    .map(|fact| Event::Fact(1, fact))
}

#[tokio::test]
async fn picker_reads_settings_only_and_requires_passive_permission_for_the_same_process() {
    let trial = trial();
    let inventory = trial.picker().await.unwrap();
    assert!(!inventory.incomplete());
    assert_eq!(inventory.rows().len(), 2);
    assert_eq!(inventory.rows()[0].account_id(), "a");
    assert_eq!(trial.events(), account_events());

    for (state, expected) in [
        (State::NotAskedYet, Failure::NotPermitted),
        (State::Refused, Failure::NotPermitted),
        (State::Unknown, Failure::PermissionUnknown),
    ] {
        trial.change(|mail| mail.permission = Some(state));
        assert_eq!(trial.picker().await.err(), Some(expected));
        assert_eq!(trial.check().await, Err(expected));
        assert!(trial.events().is_empty());
    }
    trial.change(|mail| mail.process = 0);
    assert_eq!(trial.picker().await.err(), Some(Failure::NotRunning));
    assert_eq!(trial.check().await, Err(Failure::NotRunning));
    assert!(trial.events().is_empty());

    trial.change(|mail| {
        mail.process = 1;
        mail.permission = Some(State::Ready);
        mail.restart_during_permission = true;
    });
    assert_eq!(trial.picker().await.err(), Some(Failure::ProcessChanged));
    assert_eq!(trial.check().await, Err(Failure::ProcessChanged));
    assert!(trial.events().is_empty());
}

#[tokio::test]
async fn permission_or_process_change_discards_the_answer() {
    let picker = trial();
    picker.hook(|event, mail| {
        if matches!(event, Event::AccountProperty(_, AccountField::Name)) {
            mail.permission = Some(State::Refused);
        }
        None
    });
    assert_eq!(picker.picker().await.err(), Some(Failure::NotPermitted));
    assert_eq!(picker.events(), account_events());

    let trial = trial();
    trial.hook(|event, mail| {
        if *event == Event::Fact(1, Fact::Headers) {
            mail.process += 1;
        }
        None
    });
    assert_eq!(trial.check().await, Err(Failure::ProcessChanged));
    assert_eq!(trial.events().last(), Some(&Event::Fact(1, Fact::Headers)));
}

#[tokio::test]
async fn checked_inbox_and_release_order_never_read_the_other_account() {
    let trial = trial();
    assert_eq!(trial.check().await, Ok(1));
    let mut expected = account_events();
    expected.extend(lists());
    expected.extend(facts());
    expected.extend(facts());
    expected.extend(account_events());
    expected.extend(lists());
    assert_eq!(trial.events(), expected);
}

#[tokio::test]
async fn binding_must_still_be_selected_before_any_inbox_event() {
    for (change, expected) in [
        (0, SelectionError::Stale),
        (1, SelectionError::IncompleteInventory),
        (2, SelectionError::Unavailable(RowReason::Google)),
    ] {
        let trial = trial();
        trial.change(|mail| match change {
            0 => {
                mail.assigned_accounts[0].addresses =
                    Property::Value(vec![Some("other@example.com".into())])
            }
            1 => mail.assigned_accounts[1].addresses = Property::Unreadable,
            _ => {
                mail.assigned_accounts[0].addresses =
                    Property::Value(vec![Some(ADDRESS.into()), Some("alias@gmail.com".into())])
            }
        });
        assert_eq!(trial.check().await, Err(Failure::Selection(expected)));
        assert_eq!(trial.events(), account_events());
    }
}

#[tokio::test]
async fn incomplete_or_changed_inbox_lists_are_never_empty_success() {
    for places in [vec![Some("b")], vec![Some("a"), None, Some("a")]] {
        let trial = trial();
        trial.change(|mail| mail.assigned_places = Some(places));
        assert_eq!(trial.check().await, Err(Failure::Listing));
        assert_eq!(
            trial.events(),
            [account_events().as_slice(), &[Event::Inboxes]].concat()
        );
    }

    let empty = trial_with(vec![sample("b", 2, 20)]);
    assert_eq!(empty.check().await, Ok(0));
    assert_eq!(
        empty.events(),
        [
            account_events().as_slice(),
            &lists(),
            &account_events(),
            &lists()
        ]
        .concat()
    );
    empty.hook(|event, _| (*event == numbered("a")).then_some(EventError::Gone));
    assert_eq!(empty.check().await, Err(Failure::Listing));
    assert_eq!(
        empty.events(),
        [
            account_events().as_slice(),
            &[Event::Inboxes, numbered("a")]
        ]
        .concat()
    );

    let swapped = trial();
    swapped.hook(|event, mail| {
        if *event == dated("a") {
            mail.letters[0].number = 3;
        }
        None
    });
    assert_eq!(swapped.check().await, Err(Failure::Listing));
    assert_eq!(
        swapped.events(),
        [account_events().as_slice(), &lists()].concat()
    );

    let changed_places = trial();
    changed_places.hook(|event, mail| {
        if *event == dated("a") {
            mail.assigned_places.as_mut().unwrap().push(None);
        }
        None
    });
    assert_eq!(changed_places.check().await, Err(Failure::Listing));
    assert_eq!(
        changed_places.events(),
        [account_events().as_slice(), &lists()].concat()
    );

    let duplicate = trial_with(vec![sample("a", 1, 10), sample("a", 1, 20)]);
    assert_eq!(duplicate.check().await, Err(Failure::Listing));
    assert_eq!(
        duplicate.events(),
        [account_events().as_slice(), &lists()].concat()
    );
}

#[tokio::test]
async fn failed_fetch_is_not_a_missing_value_and_decision_is_gated() {
    let missing = trial();
    missing.change(|mail| mail.letters[0].missing_headers = true);
    missing.hook(|event, _| {
        (*event == Event::Fact(1, Fact::Sender)).then_some(EventError::Unreadable)
    });
    let decide = |_: &incoming_facts::Facts, _| {
        panic!("a message without recipient proof must not reach the decision")
    };
    assert_eq!(missing.check_with(decide).await, Ok(0));
    let read: Vec<_> = missing
        .events()
        .into_iter()
        .filter(|event| matches!(event, Event::Fact(..)))
        .collect();
    assert_eq!(
        read,
        [Event::Fact(1, Fact::Junk), Event::Fact(1, Fact::Headers)]
    );

    let failed = trial();
    failed.hook(|event, _| {
        (*event == Event::Fact(1, Fact::Headers)).then_some(EventError::Unreadable)
    });
    assert_eq!(failed.check_with(decide).await, Err(Failure::Fact));
    assert_eq!(failed.events().last(), Some(&Event::Fact(1, Fact::Headers)));

    let ineligible = trial_with(vec![
        Letter {
            date: None,
            ..sample("a", 1, 10)
        },
        Letter {
            junk: true,
            ..sample("a", 2, 10)
        },
    ]);
    assert_eq!(ineligible.check_with(decide).await, Ok(0));
    let read: Vec<_> = ineligible
        .events()
        .into_iter()
        .filter(|event| matches!(event, Event::Fact(..)))
        .collect();
    assert_eq!(read, [Event::Fact(2, Fact::Junk)]);

    let undecided = trial();
    assert_eq!(
        undecided.check_with(|_, _| Decision::Undecidable).await,
        Err(Failure::Undecidable)
    );
}

#[tokio::test]
async fn release_rechecks_observed_membership_date_facts_and_eligibility() {
    for (change, expected) in [
        (0, Failure::MessageGone),
        (1, Failure::MessageChanged),
        (2, Failure::MessageChanged),
        (3, Failure::Selection(SelectionError::Stale)),
    ] {
        let trial = trial();
        let mut reads = 0;
        trial.hook(move |event, mail| {
            if *event == Event::Fact(1, Fact::Headers) {
                reads += 1;
                if reads == 2 {
                    match change {
                        0 => mail.letters[0].account = "moved",
                        1 => mail.letters[0].date = Some(11),
                        2 => mail.letters[0].headers = "From: ada@example.com\r\nTo: billing@example.com\r\nSubject: Hello\r\nX-Test: changed",
                        _ => mail.assigned_accounts[0].incoming_server = Property::Value(Some("new.example.com".into())),
                    }
                }
            }
            None
        });
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        assert_eq!(
            trial
                .check_with(move |facts, second| {
                    seen.fetch_add(1, Ordering::SeqCst);
                    strict(facts, second)
                })
                .await,
            Err(expected)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let events = trial.events();
        let start = account_events().len() + lists().len() + facts().len();
        let finish = start + facts().len();
        assert_eq!(&events[start..finish], &facts());
        match change {
            2 => assert_eq!(events.len(), finish),
            3 => assert_eq!(&events[finish..], &account_events()),
            _ => assert_eq!(
                &events[finish..],
                [account_events().as_slice(), &lists()].concat()
            ),
        }
    }
}

#[tokio::test]
async fn assigned_uses_pause_and_restart_but_not_legacy_listings_or_slow_mails() {
    let trial = trial();
    trial.hook(|event, _| (*event == numbered("a")).then_some(EventError::TimedOut));
    assert_eq!(trial.check().await, Err(Failure::Deadline));
    assert_eq!(trial.worker.pauses(), 1);
    assert_eq!(trial.events().last(), Some(&numbered("a")));
    assert_eq!(trial.picker().await.err(), Some(Failure::Deadline));
    assert!(trial.events().is_empty());
    trial.change(|mail| {
        mail.threads.push((
            1,
            Threads {
                blocked: 64,
                state: 0x11,
            },
        ))
    });
    assert_eq!(trial.check().await, Err(Failure::RestartNeeded));
    assert_eq!(trial.picker().await.err(), Some(Failure::RestartNeeded));
    assert!(trial.events().is_empty());

    let mut rig = rig(vec![sample("a", 1, 10)]);
    rig.change(|mail| mail.assigned_accounts = vec![account("a", ADDRESS)]);
    let started = Instant::now();
    rig.source.skipped.store(61, Ordering::SeqCst);
    for now in [started, started + Duration::from_secs(61)] {
        rig.source
            .slow
            .unanswered((("a".into(), 1), slow::Part::Whole), TIME_FOR_ONE, now);
    }
    let live = Trial {
        raw: rig.raw,
        binding: binding(),
        worker: MailWorker::start(rig.source).unwrap(),
    };
    assert_eq!(live.check().await, Ok(1));
    assert_eq!(
        live.events()
            .iter()
            .filter(|event| **event == Event::Fact(1, Fact::Junk))
            .count(),
        2
    );
    let page = live
        .worker
        .page(query(Direction::NewestFirst, 1), soon())
        .await
        .unwrap();
    assert!(matches!(page.entries(), [Entry::Unreadable(_)]));
    assert!(!live.events().contains(&Event::Fact(1, Fact::Junk)));
}

#[tokio::test]
async fn assigned_on_a_new_process_leaves_restart_detection_to_the_next_legacy_read() {
    let trial = trial_with(vec![sample("a", 1, 10)]);
    let page = || trial.worker.page(query(Direction::NewestFirst, 1), soon());
    assert_eq!(
        page().await.unwrap().entries()[0]
            .position()
            .unwrap()
            .received_second,
        10
    );
    trial.change(|mail| {
        mail.process += 1;
        mail.letters[0].date = Some(20);
    });
    assert!(trial.picker().await.is_ok());
    assert_eq!(
        page().await.unwrap().entries()[0]
            .position()
            .unwrap()
            .received_second,
        20
    );
}

#[test]
fn a_refused_picker_does_not_shorten_the_pause_for_an_unresponsive_inbox() {
    for ready in [true, false] {
        let mut rig = rig(vec![sample("a", 1, 10)]);
        rig.change(|mail| mail.assigned_accounts = vec![account("a", ADDRESS)]);
        rig.hook(|event, _| (*event == numbered("a")).then_some(EventError::TimedOut));
        assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
        rig.source.pause.end_now();
        rig.events();
        if !ready {
            rig.change(|mail| mail.permission = Some(State::Refused));
        }
        let picker = rig.source.assigned_picker(Loopback::Refuse, soon());
        if ready {
            assert_eq!(picker.unwrap().rows().len(), 1);
            assert!(!rig.events().is_empty());
        } else {
            assert_eq!(picker.err(), Some(Failure::NotPermitted));
            assert!(rig.events().is_empty());
        }
        rig.change(|mail| mail.permission = Some(State::Ready));
        assert_eq!(rig.newest(9).err(), Some(TIMED_OUT));
        rig.hook(|_, _| None);
        rig.source.skipped.fetch_add(90, Ordering::SeqCst);
        if !ready {
            assert_eq!(rig.newest(9).err(), Some(SourceError::Deadline));
            rig.source.skipped.fetch_add(31, Ordering::SeqCst);
        }
        assert_eq!(numbers(&rig.newest(9).unwrap()), [Some(1)]);
    }
}
