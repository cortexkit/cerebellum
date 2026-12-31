use super::*;
use crate::mail_address::assigned::open::{Body, Open, OpenResult, Opened};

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
    <Open as NoDebug<_>>::check();
    <Open as NoDisplay<_>>::check();
    <OpenResult as NoDebug<_>>::check();
    <OpenResult as NoDisplay<_>>::check();
    <Opened as NoDebug<_>>::check();
    <Opened as NoDisplay<_>>::check();
    <Body as NoDebug<_>>::check();
    <Body as NoDisplay<_>>::check();
};

impl Trial {
    async fn references(
        &self,
        decide: impl Fn(&incoming_facts::Facts, i64) -> Decision + Send + 'static,
    ) -> Vec<Reference> {
        let rows = complete(self.pass(self.scan(None, decide)).await);
        scan_reads_only_headers_and_inbox(&self.events());
        rows.into_iter().map(|row| row.reference).collect()
    }

    async fn reference(&self) -> Reference {
        let mut refs = self.references(strict).await;
        assert_eq!(refs.len(), 1);
        refs.remove(0)
    }

    async fn open(&self, reference: Reference) -> OpenResult {
        self.worker
            .assigned_open(open_request(reference, strict), Loopback::Refuse, soon())
            .await
            .unwrap()
    }
}

fn open_request(
    reference: Reference,
    decide: impl Fn(&incoming_facts::Facts, i64) -> Decision + Send + 'static,
) -> Open {
    Open {
        binding: reference.binding.clone(),
        revision: reference.revision.clone(),
        reference,
        decide: Box::new(decide),
    }
}

fn success(result: OpenResult) -> Opened {
    let OpenResult::Opened(opened) = result else {
        panic!("expected a checked open");
    };
    *opened
}

fn shown(body: &Body) -> Option<&str> {
    match body {
        Body::Text(text) => Some(text),
        Body::NoText | Body::Undecodable => None,
    }
}

fn body_events(events: &[Event]) -> Vec<Event> {
    assert!(!events
        .iter()
        .any(|event| matches!(event, Event::Fact(_, Fact::Read | Fact::AttachmentNames))));
    events
        .iter()
        .filter(|event| matches!(event, Event::Fact(_, Fact::Source | Fact::Content)))
        .cloned()
        .collect()
}

fn checked_open_requests(requests: &[Fact]) -> Vec<Event> {
    let mut events = [
        account_events().as_slice(),
        &lists(),
        &[Event::Fact(1, Fact::Size)],
    ]
    .concat();
    for next in requests.iter().copied().map(Some).chain([None]) {
        events.extend(facts());
        events.extend(account_events());
        events.extend(lists());
        if let Some(request) = next {
            events.push(Event::Fact(1, request));
        }
    }
    events
}

#[tokio::test]
async fn the_checked_number_controls_open_even_with_two_identical_ids_and_seconds() {
    let mut first = sample("a", 1, 10);
    first.message_id = "<same@example.com>";
    let mut second = first.clone();
    second.number = 2;
    second.source = Some("Subject: Hello\r\n\r\nOther body");
    let trial = trial_with(vec![first, second]);
    let refs = trial.references(strict).await;
    assert_eq!(refs.len(), 2);
    let first = refs
        .iter()
        .find(|reference| reference.checked.number == 1)
        .unwrap();
    let second = refs
        .iter()
        .find(|reference| reference.checked.number == 2)
        .unwrap();
    let length = 20_000;
    let text = "z".repeat(length);
    // A replacement that differs only in the body is not detectable from the checked inputs.
    trial.change(|mail| {
        mail.fact_overrides.insert(
            (1, Fact::Source),
            some_text(&format!("Subject: Hello\r\n\r\n{text}")),
        );
    });
    let opened = success(trial.open(first.clone()).await);
    assert_eq!(shown(&opened.body), Some(text.as_str()));
    assert_eq!(opened.row.sender(), Some("ada@example.com"));
    assert_eq!(opened.row.subject(), "Hello");
    assert_eq!(opened.row.received_second(), 10);
    assert!(opened.row.reference.checked == first.checked);
    assert!(opened.row.reference.binding == first.binding);
    assert!(opened.row.reference.revision == first.revision);
    assert_eq!(trial.events(), checked_open_requests(&[Fact::Source]));

    let opened = success(trial.open(second.clone()).await);
    assert_eq!(shown(&opened.body), Some("Other body"));
    let events = trial.events();
    assert_eq!(body_events(&events), [Event::Fact(2, Fact::Source)]);
    assert!(!events
        .iter()
        .any(|event| matches!(event, Event::Fact(1, _))));
}

#[tokio::test]
async fn empty_and_unusable_source_are_different_and_fallback_uses_its_own_check() {
    const UNDECODABLE: &str = "Content-Type: text/plain; charset=utf-7\r\n\r\nx";
    let cases = [
        (
            Some("Subject: Hello\r\n\r\n"),
            Some("shown"),
            &[Fact::Source][..],
            Body::NoText,
        ),
        (
            Some("Content-Type: application/pdf\r\n\r\nx"),
            Some("shown"),
            &[Fact::Source],
            Body::NoText,
        ),
        (
            None,
            Some("  \r\n"),
            &[Fact::Source, Fact::Content],
            Body::NoText,
        ),
        (
            Some("\r\n\r\n\u{20ac}"),
            Some(" uncut \r\n"),
            &[Fact::Source, Fact::Content],
            Body::Text(" uncut \r\n".into()),
        ),
        (
            Some("Content-Type: multipart/mixed; boundary=x\r\n\r\nno part"),
            Some("shown"),
            &[Fact::Source, Fact::Content],
            Body::Text("shown".into()),
        ),
        (
            Some(UNDECODABLE),
            Some("shown"),
            &[Fact::Source, Fact::Content],
            Body::Text("shown".into()),
        ),
        (
            Some(UNDECODABLE),
            None,
            &[Fact::Source, Fact::Content],
            Body::Undecodable,
        ),
        (
            Some("not requested"),
            Some("shown"),
            &[Fact::Content],
            Body::Text("shown".into()),
        ),
    ];
    for (source, content, requests, expected) in cases {
        let mut letter = sample("a", 1, 10);
        letter.source = source;
        letter.content = content;
        if requests == [Fact::Content] {
            letter.size = 4 * 1024 * 1024 + 1;
        }
        let trial = trial_with(vec![letter]);
        let reference = trial.reference().await;
        let opened = success(trial.open(reference).await);
        match expected {
            Body::NoText => assert!(matches!(opened.body, Body::NoText)),
            Body::Undecodable => assert!(matches!(opened.body, Body::Undecodable)),
            Body::Text(text) => assert_eq!(shown(&opened.body), Some(text.as_str())),
        }
        assert_eq!(
            trial.events(),
            checked_open_requests(requests),
            "{source:?}"
        );
    }
}

#[tokio::test]
async fn a_reference_cannot_be_used_with_another_binding_address_or_revision() {
    let trial = trial();
    let reference = trial.reference().await;
    for (id, address) in [("b", ADDRESS), ("a", "receipts@example.com")] {
        let inventory = Inventory::new(vec![account(id, address)], Loopback::Refuse).unwrap();
        let mut open = open_request(reference.clone(), strict);
        open.binding = inventory.rows()[0].select().unwrap();
        let result = trial
            .worker
            .assigned_open(open, Loopback::Refuse, soon())
            .await
            .unwrap();
        assert!(matches!(result, OpenResult::Refused));
        assert!(trial.events().is_empty());
    }
    let mut open = open_request(reference, strict);
    open.revision = Revision("different synthetic rules revision".into());
    let result = trial
        .worker
        .assigned_open(open, Loopback::Refuse, soon())
        .await
        .unwrap();
    assert!(matches!(result, OpenResult::Refused));
    assert!(trial.events().is_empty());
}

const BOTH: &str =
    "From: ada@example.com\r\nTo: billing@example.com\r\nCc: billing@example.com\r\nSubject: Hello";

#[tokio::test]
async fn a_changed_message_is_refused_and_a_body_already_read_is_discarded() {
    type Change = (&'static str, fn(&mut Mail));
    let changes: &[Change] = &[
        ("To", |mail| mail.letters[0].to.clear()),
        ("Cc", |mail| {
            mail.fact_overrides
                .insert((1, Fact::CcAddresses), Value::Texts(vec![]));
        }),
        ("junk", |mail| mail.letters[0].junk = true),
        (
            "reused number with same second, different raw block",
            |mail| {
                mail.letters[0].headers = concat!(
                "From: ada@example.com\r\nTo: billing@example.com\r\nCc: billing@example.com\r\n",
                "Subject: Hello\r\nX-Synthetic-Note: replacement"
            );
            },
        ),
        ("sender", |mail| {
            mail.fact_overrides
                .insert((1, Fact::Sender), some_text("nora@example.com"));
        }),
        ("displayed sender name only", |mail| {
            mail.fact_overrides.insert(
                (1, Fact::Sender),
                some_text("Ada Renamed <ada@example.com>"),
            );
        }),
        ("subject", |mail| {
            mail.fact_overrides
                .insert((1, Fact::Subject), some_text("Changed"));
        }),
        ("unrelated recipient", |mail| {
            mail.letters[0].to.push(("nora@example.com", None))
        }),
        ("received second", |mail| mail.letters[0].date = Some(11)),
        ("undated", |mail| mail.letters[0].date = None),
        ("another account", |mail| mail.letters[0].account = "b"),
        ("Inbox place", |mail| {
            mail.assigned_places = Some(vec![None, Some("b"), Some("a")])
        }),
    ];
    for &(name, change) in changes {
        for after_body in [false, true] {
            let trial = trial();
            trial.change(|mail| {
                mail.letters[0].headers = BOTH;
                mail.fact_overrides.insert(
                    (1, Fact::CcAddresses),
                    Value::Texts(vec![Some(ADDRESS.into())]),
                );
            });
            let reference = trial.reference().await;
            if after_body {
                trial.hook(move |event, mail| {
                    if *event == Event::Fact(1, Fact::Source) {
                        change(mail);
                    }
                    None
                });
            } else {
                trial.change(change);
            }
            let opened = trial.open(reference).await;
            assert!(
                matches!(opened, OpenResult::Refused),
                "{name}, after body: {after_body}"
            );
            let expected: Vec<_> = after_body
                .then_some(Event::Fact(1, Fact::Source))
                .into_iter()
                .collect();
            assert_eq!(body_events(&trial.events()), expected, "{name}");
        }
    }
}

#[tokio::test]
async fn a_different_unavailable_subject_still_refuses_open() {
    for after_body in [false, true] {
        let trial = trial();
        trial.change(|mail| {
            mail.fact_overrides
                .insert((1, Fact::Subject), Value::Text(None));
        });
        let reference = trial.references(all).await.remove(0);
        assert!(matches!(
            reference.checked.facts.subject,
            Incoming::Unavailable
        ));
        let change = |mail: &mut Mail| {
            mail.fact_overrides
                .insert((1, Fact::Subject), some_text("Other unavailable value"));
        };
        if after_body {
            trial.hook(move |event, mail| {
                if *event == Event::Fact(1, Fact::Source) {
                    change(mail);
                }
                None
            });
        } else {
            trial.change(change);
        }
        let result = trial
            .worker
            .assigned_open(open_request(reference, all), Loopback::Refuse, soon())
            .await
            .unwrap();
        assert!(matches!(result, OpenResult::Refused));
        assert_eq!(body_events(&trial.events()).len(), usize::from(after_body));
    }
}

#[tokio::test]
async fn an_inbox_move_during_the_facts_is_caught_by_listing_last() {
    for after_body in [false, true] {
        let trial = trial();
        let reference = trial.reference().await;
        let mut reads = 0;
        trial.hook(move |event, mail| {
            if *event == Event::Fact(1, Fact::Headers) {
                reads += 1;
                if reads == if after_body { 2 } else { 1 } {
                    // The number survives and every fact still answers the same way.
                    mail.letters[0].account = "b";
                }
            }
            None
        });
        assert!(matches!(trial.open(reference).await, OpenResult::Refused));
        let events = trial.events();
        assert_eq!(
            fact_numbers(&events, Fact::MessageId).len(),
            1 + usize::from(after_body)
        );
        assert_eq!(body_events(&events).len(), usize::from(after_body));
    }
}

#[tokio::test]
async fn a_swap_inside_either_listing_before_source_withholds_the_body_request() {
    for swap_in_recheck in [false, true] {
        let trial = trial();
        let reference = trial.reference().await;
        let mut dates = 0;
        trial.hook(move |event, mail| {
            if event == &dated("a") {
                dates += 1;
                if dates == if swap_in_recheck { 2 } else { 1 } {
                    mail.letters[0].number = 123;
                }
            }
            None
        });
        assert!(matches!(
            trial.open(reference).await,
            OpenResult::Incomplete(Failure::Listing)
        ));
        assert!(body_events(&trial.events()).is_empty());
    }
}

#[tokio::test]
async fn a_change_after_unusable_source_prevents_the_content_request() {
    let trial = trial();
    let reference = trial.reference().await;
    trial.hook(|event, mail| {
        if *event == Event::Fact(1, Fact::Source) {
            mail.letters[0].source = None;
            mail.letters[0].junk = true;
        }
        None
    });
    assert!(matches!(trial.open(reference).await, OpenResult::Refused));
    assert_eq!(body_events(&trial.events()), [Event::Fact(1, Fact::Source)]);
}

#[tokio::test]
async fn lost_eligibility_never_releases_a_body_or_starts_the_fallback() {
    type Change = (SelectionError, fn(&mut Mail));
    let changes: &[Change] = &[
        (SelectionError::Stale, |mail| {
            mail.assigned_accounts[0].addresses =
                Property::Value(vec![Some("new@example.com".into())]);
        }),
        (SelectionError::Stale, |mail| {
            mail.assigned_accounts[0].incoming_server =
                Property::Value(Some("new.example.com".into()));
        }),
        (SelectionError::Unavailable(RowReason::Google), |mail| {
            mail.assigned_accounts[0].addresses =
                Property::Value(vec![Some(ADDRESS.into()), Some("new@gmail.com".into())]);
        }),
        (SelectionError::Unavailable(RowReason::Ambiguous), |mail| {
            mail.assigned_accounts[1].addresses = Property::Value(vec![Some(ADDRESS.into())]);
            mail.assigned_accounts[1].name = mail.assigned_accounts[0].name.clone();
        }),
    ];
    for &(reason, change) in changes {
        for at in [Fact::Size, Fact::Source, Fact::Content] {
            let trial = trial();
            let reference = trial.reference().await;
            trial.hook(move |event, mail| {
                if *event == Event::Fact(1, at) {
                    change(mail);
                }
                if *event == Event::Fact(1, Fact::Source) {
                    mail.letters[0].source = None;
                }
                None
            });
            let result = trial.open(reference).await;
            assert!(
                matches!(result, OpenResult::Incomplete(Failure::Selection(found)) if found == reason)
            );
            let expected = match at {
                Fact::Size => vec![],
                Fact::Source => vec![Event::Fact(1, Fact::Source)],
                Fact::Content => vec![Event::Fact(1, Fact::Source), Event::Fact(1, Fact::Content)],
                _ => unreachable!(),
            };
            assert_eq!(body_events(&trial.events()), expected);
        }
    }
}

#[tokio::test]
async fn failed_events_are_incomplete_and_an_object_gone_fact_is_refused() {
    for (fact, error, expected) in [
        (Fact::Size, EventError::Unreadable, Failure::Fact),
        (Fact::Headers, EventError::Unreadable, Failure::Fact),
        (Fact::Source, EventError::Unreadable, Failure::Fact),
        (Fact::Source, EventError::TimedOut, Failure::Deadline),
        (Fact::Content, EventError::TimedOut, Failure::Deadline),
        (Fact::Content, EventError::Os(-1743), Failure::NotPermitted),
        (Fact::Sender, EventError::Gone, Failure::MessageGone),
    ] {
        let trial = trial();
        let reference = trial.reference().await;
        trial.change(|mail| mail.letters[0].source = None);
        trial.hook(move |event, _| (*event == Event::Fact(1, fact)).then_some(error));
        let result = trial.open(reference).await;
        if expected == Failure::MessageGone {
            assert!(matches!(result, OpenResult::Refused));
        } else {
            assert!(matches!(result, OpenResult::Incomplete(found) if found == expected));
        }
        let events = trial.events();
        assert_eq!(events.last(), Some(&Event::Fact(1, fact)));
        assert_eq!(
            body_events(&events).len(),
            match fact {
                Fact::Source => 1,
                Fact::Content => 2,
                _ => 0,
            }
        );
    }
    let trial = trial();
    let reference = trial.reference().await;
    trial.hook(|event, mail| {
        if *event == Event::Fact(1, Fact::Source) {
            mail.process += 1;
        }
        None
    });
    assert!(matches!(
        trial.open(reference).await,
        OpenResult::Incomplete(Failure::ProcessChanged)
    ));
    assert_eq!(body_events(&trial.events()), [Event::Fact(1, Fact::Source)]);
}

#[tokio::test]
async fn only_the_checked_subject_can_admit_a_message_with_the_word_in_its_body() {
    let trial = trial();
    fn keyword(facts: &incoming_facts::Facts, _: i64) -> Decision {
        if matches!(&facts.subject, Incoming::Value(subject) if subject.contains("invoice")) {
            Decision::Match
        } else {
            Decision::NoMatch
        }
    }
    trial.change(|mail| mail.letters[0].source = Some("Subject: Hello\r\n\r\ninvoice"));
    assert!(trial.references(keyword).await.is_empty());
    trial.change(|mail| {
        mail.letters[0].headers =
            "From: ada@example.com\r\nTo: billing@example.com\r\nSubject: invoice";
        mail.fact_overrides
            .insert((1, Fact::Subject), some_text("invoice"));
    });
    let reference = trial.references(keyword).await.remove(0);
    let result = trial
        .worker
        .assigned_open(
            open_request(reference.clone(), keyword),
            Loopback::Refuse,
            soon(),
        )
        .await
        .unwrap();
    assert_eq!(shown(&success(result).body), Some("invoice"));
    assert_eq!(body_events(&trial.events()), [Event::Fact(1, Fact::Source)]);

    // At open the decision still runs; the unchanged header evidence is not an authorization.
    for (decide, undecidable) in [(Decision::NoMatch, false), (Decision::Undecidable, true)] {
        let open = open_request(reference.clone(), move |_, second| {
            assert_eq!(second, 10);
            decide
        });
        let result = trial
            .worker
            .assigned_open(open, Loopback::Refuse, soon())
            .await
            .unwrap();
        if undecidable {
            assert!(matches!(
                result,
                OpenResult::Incomplete(Failure::Undecidable)
            ));
        } else {
            assert!(matches!(result, OpenResult::Refused));
        }
        assert!(body_events(&trial.events()).is_empty());
    }
}

#[tokio::test]
async fn optional_metadata_and_self_addressed_mail_use_the_same_checked_open() {
    for (headers, sender, expected) in [
        ("To: billing@example.com", None, None),
        (
            "From: billing@example.com\r\nTo: billing@example.com",
            Some(ADDRESS),
            Some(ADDRESS),
        ),
    ] {
        let trial = trial();
        trial.change(|mail| {
            mail.letters[0].headers = headers;
            mail.fact_overrides
                .insert((1, Fact::Sender), Value::Text(sender.map(str::to_owned)));
            mail.fact_overrides
                .insert((1, Fact::Subject), Value::Text(None));
        });
        let reference = trial.references(all).await.remove(0);
        let result = trial
            .worker
            .assigned_open(open_request(reference, all), Loopback::Refuse, soon())
            .await
            .unwrap();
        let opened = success(result);
        assert_eq!(opened.row.sender(), expected);
        assert_eq!(opened.row.subject(), "");
        assert_eq!(opened.row.received_second(), 10);
        assert_eq!(trial.events(), checked_open_requests(&[Fact::Source]));
    }
}

#[tokio::test]
async fn a_body_request_that_outlasts_the_worker_deadline_delivers_nothing() {
    let trial = trial();
    let reference = trial.reference().await;
    let (release, stalled) = std::sync::mpsc::channel();
    let (signal, entered) = tokio::sync::oneshot::channel();
    let mut signal = Some(signal);
    trial.hook(move |event, _| {
        if *event == Event::Fact(1, Fact::Source) {
            signal.take().unwrap().send(()).unwrap();
            stalled.recv_timeout(HANG_GUARD).unwrap();
        }
        None
    });

    let deadline = Instant::now() + Duration::from_secs(3);
    let (entered, answer) = tokio::join!(
        tokio::time::timeout_at(deadline.into(), entered),
        trial
            .worker
            .assigned_open(open_request(reference, strict), Loopback::Refuse, deadline),
    );
    release.send(()).unwrap();
    entered.unwrap().unwrap();
    assert_eq!(answer.err(), Some(SourceError::Deadline));
    // The next question can't return until the blocking open releases the permit.
    trial.picker().await.unwrap();
    let events = trial.events();
    assert_eq!(body_events(&events), [Event::Fact(1, Fact::Source)]);
    assert_eq!(fact_numbers(&events, Fact::Headers), [1]);
}
