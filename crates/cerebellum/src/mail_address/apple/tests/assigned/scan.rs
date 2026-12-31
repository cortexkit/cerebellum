use super::*;
use crate::mail_address::{
    assigned::scan::{
        Continuation, Incomplete, Reference, ReleasedPage, Revision, Row, Scan, ScanPage,
    },
    page::Position,
    PAGE_SIZE, SCAN_LIMIT,
};

mod attended;
mod open;
mod time;

const _: fn() = || {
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
    <Scan as NoDebug<_>>::check();
    <Scan as NoDisplay<_>>::check();
    <ScanPage as NoDebug<_>>::check();
    <ScanPage as NoDisplay<_>>::check();
    <ReleasedPage as NoDebug<_>>::check();
    <ReleasedPage as NoDisplay<_>>::check();
    <Incomplete as NoDebug<_>>::check();
    <Incomplete as NoDisplay<_>>::check();
    <Continuation as NoDebug<_>>::check();
    <Continuation as NoDisplay<_>>::check();
    <Row as NoDebug<_>>::check();
    <Row as NoDisplay<_>>::check();
    <Reference as NoDebug<_>>::check();
    <Reference as NoDisplay<_>>::check();
    <Revision as NoDebug<_>>::check();
    <Revision as NoDisplay<_>>::check();
};

fn all(_: &incoming_facts::Facts, _: i64) -> Decision {
    Decision::Match
}

fn junk(number: u64, date: i64) -> Letter {
    Letter {
        junk: true,
        ..sample("a", number, date)
    }
}

impl Trial {
    fn scan(
        &self,
        continuation: Option<Continuation>,
        decide: impl Fn(&incoming_facts::Facts, i64) -> Decision + Send + 'static,
    ) -> Scan {
        Scan {
            binding: self.binding.clone(),
            revision: Revision("synthetic rules revision".into()),
            query: query(Direction::OldestFirst),
            continuation,
            decide: Box::new(decide),
        }
    }

    async fn pass(&self, scan: Scan) -> ScanPage {
        self.worker
            .assigned_page(scan, Loopback::Refuse, soon())
            .await
            .unwrap()
            .unwrap()
    }
}

fn complete(page: ScanPage) -> Vec<Row> {
    let ScanPage::Complete(released) = page else {
        panic!("expected a complete scan of the first listing");
    };
    released.rows
}

fn more(page: ScanPage) -> (Vec<Row>, Continuation) {
    let ScanPage::More(released, next) = page else {
        panic!("expected another match beyond the page");
    };
    (released.rows, next)
}

fn incomplete(page: ScanPage, expected: Failure) -> Incomplete {
    let ScanPage::Incomplete(page) = page else {
        panic!("expected an incomplete scan");
    };
    assert_eq!(page.reason, expected);
    page
}

fn row_numbers(rows: &[Row]) -> Vec<u64> {
    rows.iter()
        .map(|row| row.reference.checked.number)
        .collect()
}

fn fact_numbers(events: &[Event], property: Fact) -> Vec<u64> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Fact(number, fact) if *fact == property => Some(*number),
            _ => None,
        })
        .collect()
}

fn scan_reads_only_headers_and_inbox(events: &[Event]) {
    assert!(events.iter().all(|event| match event {
        Event::Fact(_, fact) => matches!(
            fact,
            Fact::Junk
                | Fact::Headers
                | Fact::Sender
                | Fact::Subject
                | Fact::ToAddresses
                | Fact::CcAddresses
                | Fact::MessageId
        ),
        Event::Numbers(id) | Event::Dates(id) => id == "a",
        Event::AccountIds | Event::AccountProperty(..) | Event::Inboxes => true,
    }));
}

#[tokio::test]
async fn required_facts_are_gated_and_unfiltered_metadata_preserves_only_checked_values() {
    let trial = trial_with(vec![
        Letter {
            date: None,
            ..sample("a", 1, 1)
        },
        junk(2, 2),
        Letter {
            missing_headers: true,
            ..sample("a", 3, 3)
        },
        sample("a", 4, 4),
        Letter {
            headers: "To: billing@example.com\r\nCc: billing@example.com",
            ..sample("a", 5, 5)
        },
        Letter {
            headers: "From: billing@example.com\r\nTo: billing@example.com\r\nSubject: Hello",
            message_id: "<same@example.com>",
            ..sample("a", 6, 6)
        },
        sample("b", 7, 7),
        sample("sent", 8, 8),
        sample("drafts", 9, 9),
        Letter {
            headers: "To: billing@example.com",
            ..sample("a", 10, 10)
        },
    ]);
    trial.change(|mail| {
        for number in [4, 5] {
            mail.fact_overrides.insert(
                (number, Fact::ToAddresses),
                Value::Texts(vec![Some(ADDRESS.into()), None]),
            );
        }
        mail.fact_overrides.insert(
            (5, Fact::CcAddresses),
            Value::Texts(vec![Some(ADDRESS.into())]),
        );
        mail.fact_overrides
            .insert((5, Fact::Sender), Value::Text(None));
        mail.fact_overrides
            .insert((5, Fact::Subject), Value::Text(None));
        mail.fact_overrides.insert(
            (6, Fact::Sender),
            some_text("Fixture <billing@example.com>"),
        );
    });
    let scan = trial.scan(None, |facts, second| {
        match second {
            5 => assert!(facts.sender == Incoming::Absent && facts.subject == Incoming::Absent),
            6 => assert!(matches!(&facts.sender, Incoming::Value(address) if address == ADDRESS)),
            10 => assert!(
                facts.sender == Incoming::Unavailable && facts.subject == Incoming::Unavailable
            ),
            _ => panic!("a candidate without a checked receipt and proof reached the decision"),
        }
        Decision::Match
    });
    let revision = scan.revision.clone();
    let rows = complete(trial.pass(scan).await);
    assert_eq!(row_numbers(&rows), [5, 6, 10]);
    assert_eq!(
        (
            rows[0].sender(),
            rows[0].subject(),
            rows[0].received_second()
        ),
        (None, "", 5)
    );
    assert_eq!(
        (
            rows[1].sender(),
            rows[1].subject(),
            rows[1].received_second()
        ),
        (Some(ADDRESS), "Hello", 6)
    );
    assert_eq!((rows[2].sender(), rows[2].subject()), (None, ""));
    let reference = &rows[1].reference;
    assert!(reference.binding == trial.binding && reference.revision == revision);
    assert_eq!(
        reference.checked.message_id.as_deref(),
        Some("<same@example.com>")
    );
    let events = trial.events();
    assert_eq!(
        fact_numbers(&events, Fact::Junk),
        [2, 3, 4, 5, 6, 10, 5, 6, 10]
    );
    assert_eq!(
        fact_numbers(&events, Fact::Headers),
        [3, 4, 5, 6, 10, 5, 6, 10]
    );
    scan_reads_only_headers_and_inbox(&events);
}

#[tokio::test]
async fn receipt_second_and_both_rules_must_allow_the_same_message() {
    let trial = trial_with(vec![
        sample("a", 1, 100),
        sample("a", 2, 101),
        Letter {
            headers: "From: ada@example.com\r\nTo: billing@example.com\r\nSubject: Notice",
            source: Some("Subject: Notice\r\n\r\nHello"),
            ..sample("a", 3, 103)
        },
        sample("a", 4, 104),
        sample("a", 5, 105),
        Letter {
            headers: "From: other@example.com\r\nTo: billing@example.com\r\nSubject: Hello",
            ..sample("a", 6, 106)
        },
        sample("a", 7, 107),
    ]);
    trial.change(|mail| {
        mail.fact_overrides
            .insert((3, Fact::Subject), some_text("Notice"));
        mail.fact_overrides
            .insert((6, Fact::Sender), some_text("other@example.com"));
    });
    let rules = |facts: &incoming_facts::Facts, second| {
        if second == 107 {
            return Decision::Undecidable;
        }
        let strictly_after_activation_or_change = second > 100 && second != 104;
        let when_received =
            matches!(&facts.sender, Incoming::Value(sender) if sender == "ada@example.com");
        let current = matches!(&facts.subject, Incoming::Value(subject) if subject == "Hello");
        if strictly_after_activation_or_change && when_received && current {
            Decision::Match
        } else {
            Decision::NoMatch
        }
    };
    let page = incomplete(
        trial.pass(trial.scan(None, rules)).await,
        Failure::Undecidable,
    );
    assert_eq!(row_numbers(page.adapter_checked_rows()), [2, 5]);
    let events = trial.events();
    assert_eq!(
        fact_numbers(&events, Fact::Junk),
        [1, 2, 3, 4, 5, 6, 7, 2, 5]
    );
    scan_reads_only_headers_and_inbox(&events);

    let saved = page.continuation;
    let retry = incomplete(
        trial.pass(trial.scan(Some(saved.clone()), rules)).await,
        Failure::Undecidable,
    );
    assert!(retry.adapter_checked_rows().is_empty());
    assert!(retry.continuation == saved);
    assert_eq!(fact_numbers(&trial.events(), Fact::Junk), [7]);
}

#[tokio::test]
async fn release_withholds_every_match_if_the_first_turns_to_junk_or_leaves() {
    for (outcome, reason) in [
        (true, Failure::MessageChanged),
        (false, Failure::MessageGone),
    ] {
        let trial = trial_with(vec![sample("a", 1, 1), sample("a", 2, 2)]);
        trial.hook(move |event, mail| {
            if *event == Event::Fact(2, Fact::Headers) {
                if outcome {
                    mail.letters[0].junk = true;
                } else {
                    // The fake still answers for this number after it leaves the Inbox.
                    mail.letters[0].account = "moved";
                }
            }
            None
        });
        let scan = trial.scan(None, all);
        let start = scan.start().unwrap();
        let page = incomplete(trial.pass(scan).await, reason);
        assert!(page.adapter_checked_rows().is_empty());
        assert!(page.continuation == start);
        assert!(fact_numbers(&trial.events(), Fact::Junk).starts_with(&[1, 2, 1]));
    }
}

#[tokio::test]
async fn more_requires_the_extra_match_to_pass_release_too() {
    let extra = (PAGE_SIZE + 1) as u64;
    let trial = trial_with((1..=extra).map(|id| sample("a", id, id as i64)).collect());
    let mut reads = 0;
    trial.hook(move |event, mail| {
        if *event == Event::Fact(extra, Fact::Junk) {
            reads += 1;
            if reads == 2 {
                mail.letters[PAGE_SIZE].headers = "To: other@example.com";
            }
        }
        None
    });
    let scan = trial.scan(None, all);
    let start = scan.start().unwrap();
    let page = incomplete(trial.pass(scan).await, Failure::MessageChanged);
    assert!(page.adapter_checked_rows().is_empty());
    assert!(page.continuation == start);
    let numbers = fact_numbers(&trial.events(), Fact::Junk);
    assert_eq!(numbers, (1..=extra).chain(1..=extra).collect::<Vec<_>>());
}

#[tokio::test]
async fn excluded_mail_leaving_and_new_mail_arriving_do_not_change_the_first_listing() {
    let trial = trial_with(vec![junk(1, 1), sample("a", 2, 2), junk(3, 3)]);
    trial.hook(|event, mail| {
        if *event == Event::Fact(3, Fact::Junk) {
            mail.letters[0].account = "moved";
            mail.letters.push(sample("a", 4, 4));
        }
        None
    });
    let rows = complete(trial.pass(trial.scan(None, all)).await);
    assert_eq!(row_numbers(&rows), [2]);
    assert_eq!(fact_numbers(&trial.events(), Fact::Junk), [1, 2, 3, 2]);
}

#[tokio::test]
async fn excluded_mail_changing_its_date_withholds_admitted_rows_and_progress() {
    let trial = trial_with(vec![junk(1, 1), sample("a", 2, 2)]);
    trial.hook(|event, mail| {
        if *event == Event::Fact(2, Fact::Headers) {
            mail.letters[0].date = None;
        }
        None
    });
    let scan = trial.scan(None, all);
    let start = scan.start().unwrap();
    let page = incomplete(trial.pass(scan).await, Failure::MessageChanged);
    assert!(page.adapter_checked_rows().is_empty());
    assert!(page.continuation == start);
}

#[tokio::test]
async fn failed_fact_stays_unsettled_and_later_mail_is_not_asked() {
    let trial = trial_with(vec![
        sample("a", 1, 1),
        sample("a", 2, 2),
        sample("a", 3, 3),
    ]);
    trial.hook(|event, _| {
        (*event == Event::Fact(2, Fact::Sender)).then_some(EventError::Unreadable)
    });
    let first = incomplete(trial.pass(trial.scan(None, all)).await, Failure::Fact);
    assert_eq!(row_numbers(first.adapter_checked_rows()), [1]);
    assert_eq!(fact_numbers(&trial.events(), Fact::Junk), [1, 2, 1]);

    let saved = first.continuation;
    let retry = incomplete(
        trial.pass(trial.scan(Some(saved.clone()), all)).await,
        Failure::Fact,
    );
    assert!(retry.continuation == saved);
    assert!(retry.adapter_checked_rows().is_empty());
    assert_eq!(fact_numbers(&trial.events(), Fact::Junk), [2]);

    trial.hook(|_, _| None);
    assert_eq!(
        row_numbers(&complete(trial.pass(trial.scan(Some(saved), all)).await)),
        [2, 3]
    );
    assert_eq!(fact_numbers(&trial.events(), Fact::Junk), [2, 3, 2, 3]);
}

#[tokio::test]
async fn exactly_a_full_page_is_complete_without_an_extra_match() {
    let full = PAGE_SIZE as u64;
    let trial = trial_with((1..=full).map(|id| sample("a", id, id as i64)).collect());
    for trailing in [0, 12] {
        trial.change(|mail| {
            mail.letters
                .extend((full + 1..=full + trailing).map(|id| junk(id, id as i64)))
        });
        let rows = complete(trial.pass(trial.scan(None, all)).await);
        assert_eq!(row_numbers(&rows), (1..=full).collect::<Vec<_>>());
        assert_eq!(
            fact_numbers(&trial.events(), Fact::Junk),
            (1..=full + trailing).chain(1..=full).collect::<Vec<_>>()
        );
    }
}

#[tokio::test]
async fn tied_seconds_page_in_order_and_the_extra_is_checked_again() {
    let mut order: Vec<_> = (1..=(PAGE_SIZE as u64 + 3)).collect();
    order.sort_by_key(|&number| Position::for_number("a", number, 5));
    for (direction, turn_extra_to_junk) in [
        (Direction::OldestFirst, false),
        (Direction::NewestFirst, true),
    ] {
        if direction == Direction::NewestFirst {
            order.reverse();
        }
        // Exclude one candidate inside the page and one directly after its last match.
        let excluded = [order[1], order[PAGE_SIZE + 1]];
        let trial = trial_with(
            order
                .iter()
                .rev()
                .map(|&number| {
                    if excluded.contains(&number) {
                        junk(number, 5)
                    } else {
                        sample("a", number, 5)
                    }
                })
                .collect(),
        );
        let request = |next| {
            let mut scan = trial.scan(next, all);
            scan.query.direction = direction;
            scan.query.oldest_second = Some(5);
            scan.query.newest_second = Some(5);
            scan
        };
        let expected: Vec<_> = order
            .iter()
            .copied()
            .filter(|id| !excluded.contains(id))
            .collect();
        let (first, next) = more(trial.pass(request(None)).await);
        assert_eq!(row_numbers(&first), expected[..PAGE_SIZE]);
        let extra = expected[PAGE_SIZE];
        let mut read = order.clone();
        read.extend_from_slice(&expected);
        assert_eq!(fact_numbers(&trial.events(), Fact::Junk), read);
        if turn_extra_to_junk {
            trial.change(|mail| {
                mail.letters
                    .iter_mut()
                    .find(|mail| mail.number == extra)
                    .unwrap()
                    .junk = true
            });
        }
        let last = complete(trial.pass(request(Some(next))).await);
        assert_eq!(
            row_numbers(&last),
            if turn_extra_to_junk {
                &[][..]
            } else {
                &expected[PAGE_SIZE..]
            }
        );
        let events = trial.events();
        let reads = fact_numbers(&events, Fact::Junk);
        assert_eq!(
            reads,
            if turn_extra_to_junk {
                vec![extra]
            } else {
                vec![extra, extra]
            }
        );
        scan_reads_only_headers_and_inbox(&events);
    }
}

#[tokio::test]
async fn foreign_continuations_send_no_event_and_stale_bindings_send_no_inbox_event() {
    let trial = trial();
    trial.hook(|event, _| (*event == Event::Fact(1, Fact::Junk)).then_some(EventError::Unreadable));
    let saved = incomplete(trial.pass(trial.scan(None, all)).await, Failure::Fact).continuation;
    trial.events();
    for change in 0..6 {
        let mut scan = trial.scan(Some(saved.clone()), all);
        match change {
            0 => {
                scan.binding =
                    Inventory::new(vec![account("b", "receipts@example.com")], Loopback::Refuse)
                        .unwrap()
                        .rows()[0]
                        .select()
                        .unwrap();
            }
            1 => scan.revision = Revision("next revision".into()),
            2 => scan.query.direction = Direction::NewestFirst,
            3 => scan.query.oldest_second = Some(0),
            4 => scan.query.newest_second = Some(15),
            _ => scan.query.after = Some(Position::for_number("a", 1, 10)),
        }
        assert_eq!(
            trial
                .worker
                .assigned_page(scan, Loopback::Refuse, soon())
                .await
                .unwrap()
                .err(),
            Some(Failure::Continuation)
        );
        assert!(trial.events().is_empty());
    }
    trial.change(|mail| {
        mail.assigned_accounts[0].addresses =
            Property::Value(vec![Some("other@example.com".into())])
    });
    let page = incomplete(
        trial.pass(trial.scan(Some(saved.clone()), all)).await,
        Failure::Selection(SelectionError::Stale),
    );
    assert!(page.continuation == saved && page.adapter_checked_rows().is_empty());
    assert_eq!(trial.events(), account_events());
}

#[tokio::test]
async fn preflight_refusals_do_not_look_like_empty_inboxes() {
    for (state, reason) in [
        (
            State::NotAskedYet,
            Failure::NotPermitted(Some(MissingPermission::NotRequested)),
        ),
        (
            State::Refused,
            Failure::NotPermitted(Some(MissingPermission::Denied)),
        ),
        (State::Unknown, Failure::PermissionUnknown),
    ] {
        let trial = trial();
        trial.change(|mail| mail.permission = Some(state));
        let scan = trial.scan(None, all);
        let start = scan.start().unwrap();
        let page = incomplete(trial.pass(scan).await, reason);
        assert!(page.continuation == start);
        assert!(trial.events().is_empty());
    }
    let trial = trial();
    trial.change(|mail| mail.restart_during_permission = true);
    incomplete(
        trial.pass(trial.scan(None, all)).await,
        Failure::ProcessChanged,
    );
    assert!(trial.events().is_empty());
}

#[tokio::test]
async fn scan_limit_counts_only_dated_in_bounds_candidates_and_exact_end_is_complete() {
    let last = SCAN_LIMIT as u64;
    let mut letters: Vec<_> = (1..=last).map(|id| junk(id, id as i64)).collect();
    letters.extend((last + 1..=2 * last + 1).map(|id| Letter {
        date: None,
        ..sample("a", id, 0)
    }));
    letters.push(sample("a", 2 * last + 2, 0));
    let trial = trial_with(letters);
    let request = |next| {
        let mut scan = trial.scan(next, all);
        scan.query.oldest_second = Some(1);
        scan
    };
    assert!(complete(trial.pass(request(None)).await).is_empty());
    let expected: Vec<_> = (1..=last).collect();
    assert_eq!(fact_numbers(&trial.events(), Fact::Junk), expected);

    let final_match = 2 * last + 4;
    trial.change(|mail| {
        mail.letters.extend([
            junk(final_match - 1, last as i64 + 1),
            sample("a", final_match, last as i64 + 2),
        ])
    });
    let first = incomplete(trial.pass(request(None)).await, Failure::ScanLimit);
    assert!(first.adapter_checked_rows().is_empty());
    assert_eq!(fact_numbers(&trial.events(), Fact::Junk), expected);
    let rows = complete(trial.pass(request(Some(first.continuation))).await);
    assert_eq!(row_numbers(&rows), [final_match]);
    assert_eq!(
        fact_numbers(&trial.events(), Fact::Junk),
        [final_match - 1, final_match, final_match]
    );
}

#[tokio::test]
async fn reference_distinguishes_display_inputs_even_when_checked_facts_match() {
    let trial = trial();
    let first = complete(trial.pass(trial.scan(None, all)).await);
    trial.change(|mail| {
        mail.fact_overrides
            .insert((1, Fact::Sender), some_text("Fixture <ada@example.com>"));
        mail.fact_overrides
            .insert((1, Fact::CcAddresses), Value::Texts(vec![None]));
    });
    let second = complete(trial.pass(trial.scan(None, all)).await);
    trial.change(|mail| {
        mail.fact_overrides.insert(
            (1, Fact::CcAddresses),
            Value::Texts(vec![Some(String::new())]),
        );
    });
    let third = complete(trial.pass(trial.scan(None, all)).await);
    let [first, second, third] = [&first, &second, &third].map(|rows| &rows[0].reference.checked);
    assert!(first.facts == second.facts && second.facts == third.facts);
    assert!(first != second && second != third);
}
