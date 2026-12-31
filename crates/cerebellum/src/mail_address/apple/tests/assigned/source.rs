mod tool;

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value as Json};
use subc_protocol::MachineId;
use tokio::{
    sync::oneshot,
    time::{timeout, Instant as AsyncInstant},
};

use super::*;

mod management;
use crate::mail_address::source::task::State as PageState;
use crate::{
    mail_address::{
        batches::{self, Handoff, Observation, Progress},
        source::{
            progress::{Loaded, ProgressFile},
            task::{NotChecked, Task},
        },
    },
    mail_restrictions::SourceRegistry as Registry,
};

const ONE: &str = "first-assignment";
const TWO: &str = "second-assignment";
const A: &str = Registry::FIRST;
const B: &str = Registry::SECOND;
const OTHER: &str = "receipts@example.com";

fn row(owner: &str, id: &str, account_id: &str, address: &str, revision: u64) -> Json {
    let machine = MachineId::parse(Registry::MACHINE).unwrap();
    let inventory = Inventory::new(vec![account(account_id, address)], Loopback::Refuse).unwrap();
    let picker = inventory.picker_reply(&machine).unwrap();
    json!({
        "agent_id": owner, "assignment_id": id, "revision": revision.to_string(),
        "address_id": picker["addresses"][0]["address_id"], "address": address,
        "rule": {"all_new": true}, "effective_ms": 1700,
        "history": [], "state": "active", "source": "apple_mail", "module_id": "cerebellum",
        "computer_id": Registry::MACHINE,
    })
}

fn reply(position: u64, row: Json) -> Json {
    Registry::reply(position, 1, "here", 0, vec![row])
}

struct Setup {
    task: Arc<Task>,
    worker: Arc<MailWorker>,
    raw: Arc<Fake>,
    now: Arc<AtomicU64>,
    hints: tokio::sync::mpsc::UnboundedReceiver<(String, u64, [u8; 16])>,
}

fn setup(registry: &Registry, letters: Vec<Letter>, now: u64) -> Setup {
    let Trial { raw, worker, .. } = trial_with(letters);
    let worker = Arc::new(worker);
    let now = Arc::new(AtomicU64::new(now));
    let clock = Arc::clone(&now);
    let (publish, hints) = tokio::sync::mpsc::unbounded_channel();
    let task = Arc::new(Task::simulated(
        registry,
        Arc::clone(&worker),
        move || Some(clock.load(Ordering::Acquire)),
        move |hint| {
            let _ = publish.send((hint.assignment.to_owned(), hint.revision, hint.change_id));
        },
    ));
    Setup {
        raw,
        worker,
        task,
        hints,
        now,
    }
}

async fn first() -> Registry {
    Registry::new(
        &[(A, 1, true)],
        &[(A, reply(1, row(A, ONE, "a", ADDRESS, 2)))],
    )
    .await
}

fn by() -> AsyncInstant {
    AsyncInstant::now() + Duration::from_secs(8)
}

impl Setup {
    fn change(&self, change: impl FnOnce(&mut Mail)) {
        change(&mut self.raw.mail.lock().unwrap());
    }

    fn events(&self) -> Vec<Event> {
        std::mem::take(&mut self.raw.mail.lock().unwrap().events)
    }

    fn hold(
        &self,
        mut on: impl FnMut(&Event) -> bool + Send + 'static,
    ) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        let mut entered = Some(entered);
        self.change(|mail| {
            mail.hook = Some(Box::new(move |event, _| {
                if on(event) {
                    if let Some(entered) = entered.take() {
                        let _ = entered.send(());
                        let _ = proceed.recv_timeout(crate::test_support::HANG_GUARD);
                    }
                }
                None
            }))
        });
        (wait, release)
    }

    async fn state(&self, id: &str, revision: u64, state: PageState) {
        let mut watch = self.task.watch();
        timeout(crate::test_support::HANG_GUARD, async {
            loop {
                if self
                    .task
                    .state(id, revision)
                    .is_some_and(|page| page.state == state)
                {
                    break;
                }
                assert!(watch.changed().await.is_some());
            }
        })
        .await
        .expect("the page must reach the requested state");
    }
}

#[tokio::test]
async fn an_incomplete_index_without_assignments_retries_after_a_minute() {
    let registry = Registry::new(&[(A, 1, true)], &[]).await;
    let before = registry.calls().1;
    tokio::time::pause();
    let _setup = setup(&registry, vec![], 12_000);
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(registry.calls().1 > before);
    let first = registry.calls().1;
    tokio::time::advance(Duration::from_secs(59)).await;
    assert_eq!(registry.calls().1, first);
    timeout(Duration::from_secs(2), async {
        while registry.calls().1 == first {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("an incomplete index must retry without a marker or a draw");
}

#[tokio::test]
async fn future_receipt_is_hinted_on_the_next_complete_check_and_not_repeated() {
    let registry = first().await;
    let mut setup = setup(
        &registry,
        vec![sample("a", 1, 10), sample("a", 2, 20)],
        10_000,
    );
    setup.state(ONE, 2, PageState::Ok).await;
    assert_eq!(setup.hints.try_recv().unwrap().0, ONE);
    assert!(setup.hints.try_recv().is_err());
    assert!(!setup
        .events()
        .iter()
        .any(|event| matches!(event, Event::Fact(2, _))));

    setup.now.store(20_000, Ordering::Release);
    let complete = setup.task.check_now(ONE, 2, by()).await.unwrap();
    assert_eq!(complete.checked_at_ms, 20_000);
    assert_eq!(complete.eligible.len(), 2);
    assert_eq!(setup.hints.try_recv().unwrap().1, 2);
    assert!(setup.hints.try_recv().is_err());
    assert!(setup
        .events()
        .iter()
        .all(|event| !matches!(event, Event::Fact(1, _))));

    setup.task.check_now(ONE, 2, by()).await.unwrap();
    assert!(setup.hints.try_recv().is_err());
    assert!(setup
        .events()
        .iter()
        .all(|event| !matches!(event, Event::Fact(_, _))));
    assert!(complete.file.read().unwrap().is_none());
}

#[tokio::test]
async fn no_local_active_assignment_has_no_mail_timer_and_only_indexes_limited_owners() {
    for limited in [false, true] {
        let limits = if limited {
            &[(A, 1, true)][..]
        } else {
            &[][..]
        };
        let rows = if limited {
            vec![(
                A,
                Registry::reply(1, 1, "elsewhere", 1, vec![row(A, ONE, "a", ADDRESS, 2)]),
            )]
        } else {
            vec![]
        };
        let registry = Registry::new(limits, &rows).await;
        let counts = registry.calls();
        let setup = setup(&registry, vec![], 10_000);
        let mut watch = setup.task.watch();
        let start = watch.counter();
        setup.task.addresses_changed([1; 32]).await;
        assert_ne!(watch.changed().await.unwrap(), start);
        if limited {
            setup.state(ONE, 2, PageState::FonsoElsewhere).await;
        }
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(3_600)).await;
        tokio::time::resume();
        assert_eq!(
            registry.calls(),
            (counts.0, counts.1 + usize::from(limited))
        );
        assert!(setup.events().is_empty());
        assert_eq!(setup.raw.states.load(Ordering::Relaxed), 0);
        if limited {
            assert_eq!(setup.task.state(ONE, 2).unwrap().next_check_ms, None);
        }
        let rows = rows
            .into_iter()
            .map(|(owner, mut row)| {
                row["log_position"] = json!("2");
                (owner, row)
            })
            .collect::<Vec<_>>();
        registry.replace(2, limits, &rows);
        registry.task.assignment_index(by()).await;
        timeout(crate::test_support::HANG_GUARD, async {
            while registry.calls() != (counts.0 + 1, counts.1 + 2 * usize::from(limited)) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(setup.events().is_empty());
    }
}

#[tokio::test]
async fn inaccessible_mail_or_account_changes_the_page_without_leaking_input() {
    let registry = first().await;
    let planted_subject = "unique planted subject";
    let setup = setup(&registry, vec![Letter {
        headers: "From: ada@example.com\r\nTo: billing@example.com\r\nSubject: unique planted subject",
        ..sample("a", 1, 10)
    }], 12_000);
    setup.state(ONE, 2, PageState::Ok).await;
    let mut invalid = String::new();
    for (state, change) in [
        (PageState::MailClosed, 0),
        (
            PageState::PermissionMissing(Some(MissingPermission::NotRequested)),
            1,
        ),
        (
            PageState::PermissionMissing(Some(MissingPermission::Denied)),
            2,
        ),
        (PageState::SignInNeeded, 3),
        (PageState::SignInNeeded, 4),
        (PageState::SignInNeeded, 5),
    ] {
        setup.change(|mail| {
            mail.process = u32::from(change != 0);
            mail.permission = Some(match change {
                1 => State::NotAskedYet,
                2 => State::Refused,
                _ => State::Ready,
            });
            let mut first = account("a", ADDRESS);
            if change == 3 {
                first.enabled = Property::Value(false);
            }
            let mut duplicate = account("b", ADDRESS);
            duplicate.name = first.name.clone();
            mail.assigned_accounts = match change {
                4 => vec![first, duplicate],
                5 => vec![account("b", OTHER)],
                _ => vec![first],
            };
        });
        setup.events();
        let error = setup.task.check_now(ONE, 2, by()).await.err().unwrap();
        assert_eq!(error, NotChecked::Unavailable(state));
        let page = setup.task.state(ONE, 2).unwrap();
        assert_eq!(page.state, state);
        assert_eq!(page.last_checked_ms, Some(12_000));
        assert!(setup
            .events()
            .iter()
            .all(|event| matches!(event, Event::AccountIds | Event::AccountProperty(..))));
        invalid.push_str(&format!("{error:?} {page:?}"));
    }
    let leaked = |text: &str| text.contains(ADDRESS) || text.contains(planted_subject);
    assert!(leaked(ADDRESS));
    assert!(leaked(planted_subject));
    assert!(!leaked(&invalid));
}

#[tokio::test]
async fn joining_one_check_does_not_read_another_inbox_and_drop_stops_the_next_event() {
    let registry = first().await;
    let setup = setup(&registry, vec![sample("a", 1, 10)], 12_000);
    let (in_fact, release) = setup.hold(|event| matches!(event, Event::Fact(1, Fact::Junk)));
    timeout(crate::test_support::HANG_GUARD, in_fact)
        .await
        .unwrap()
        .unwrap();
    let (first, second) = tokio::join!(
        setup
            .task
            .check_now(ONE, 2, AsyncInstant::now() + Duration::from_millis(50)),
        setup
            .task
            .check_now(ONE, 2, AsyncInstant::now() + Duration::from_millis(50)),
    );
    assert_eq!(
        first.err(),
        Some(NotChecked::Unavailable(PageState::Unknown))
    );
    assert_eq!(
        second.err(),
        Some(NotChecked::Unavailable(PageState::Unknown))
    );
    drop(setup.task);
    release.send(()).unwrap();
    // A foreground state observation waits for the thread to return without
    // asking for an Inbox. The original question may not start another event.
    let _ = setup
        .worker
        .assigned_picker(Loopback::Refuse, soon())
        .await
        .unwrap();
    let events = std::mem::take(&mut setup.raw.mail.lock().unwrap().events);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Fact(..)))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Dates(..)))
            .count(),
        1
    );
}

#[tokio::test]
async fn a_joined_check_releases_only_under_the_same_assignment_authority() {
    for changed in ["edit", "limit", "move", "closed", "unrelated", "none"] {
        let registry = first().await;
        let mut setup = setup(&registry, vec![sample("a", 1, 10)], 12_000);
        let (in_fact, release) = setup.hold(|event| matches!(event, Event::Fact(1, Fact::Junk)));
        timeout(crate::test_support::HANG_GUARD, in_fact)
            .await
            .unwrap()
            .unwrap();
        let updates = async {
            tokio::task::yield_now().await;
            let mut value = row(A, ONE, "a", ADDRESS, 2);
            match changed {
                "edit" => {
                    value["revision"] = json!("3");
                    value["rule"] = json!({"subject_contains":"different"});
                    registry.replace(2, &[(A, 1, true)], &[(A, reply(2, value))]);
                }
                "limit" => registry.replace(
                    2,
                    &[(A, 2, true)],
                    &[(A, Registry::reply(2, 2, "here", 0, vec![value]))],
                ),
                "move" => registry.replace(
                    2,
                    &[(A, 1, true)],
                    &[(A, Registry::reply(2, 1, "elsewhere", 1, vec![value]))],
                ),
                "closed" => registry.close(),
                "unrelated" => registry.replace(
                    2,
                    &[(A, 1, true), (B, 1, true)],
                    &[
                        (A, reply(2, value)),
                        (B, Registry::reply(2, 1, "here", 0, vec![])),
                    ],
                ),
                "none" => {}
                _ => unreachable!(),
            }
            release.send(()).unwrap();
        };
        let (first, second, ()) = tokio::join!(
            setup.task.check_now(ONE, 2, by()),
            setup.task.check_now(ONE, 2, by()),
            updates
        );
        if matches!(changed, "unrelated" | "none") {
            let first = first.unwrap();
            assert!(Arc::ptr_eq(&first, &second.unwrap()));
            assert_eq!(first.eligible.len(), 1);
            assert_eq!(setup.hints.try_recv().unwrap().0, ONE);
            assert!(setup.hints.try_recv().is_err());
            assert_eq!(
                setup
                    .events()
                    .iter()
                    .filter(|event| **event == Event::Fact(1, Fact::Junk))
                    .count(),
                1
            );
        } else {
            assert!(first.is_err() && second.is_err(), "{changed}");
            assert!(setup.hints.try_recv().is_err(), "{changed}");
            assert!(
                setup
                    .task
                    .state(ONE, 2)
                    .is_none_or(|page| page.last_checked_ms.is_none()),
                "{changed}"
            );
        }
    }
}

fn null_request(revision: u64) -> batches::Request<'static> {
    batches::Request {
        revision,
        accepted_position: None,
        discard_batch_ref: None,
        settle_previous: None,
    }
}

#[tokio::test]
async fn renumbering_hints_once_and_hands_one_reset_to_progress_but_filing_away_does_not() {
    let registry = first().await;
    let mut setup = setup(
        &registry,
        vec![sample("a", 1, 10), sample("a", 2, 11)],
        12_000,
    );
    let first = setup.task.check_now(ONE, 2, by()).await.unwrap();
    let scope = first.file.scope(2);
    let Handoff::Proposed(batch) = Progress::new(scope)
        .next_batch(scope, null_request(2), first.observation(), 12_000)
        .unwrap()
    else {
        panic!("missing batch")
    };
    batch.commit(&first.file).unwrap();
    assert_eq!(setup.hints.try_recv().unwrap().0, ONE);

    setup.change(|mail| mail.letters.clear());
    let empty = setup.task.check_now(ONE, 2, by()).await.unwrap();
    assert!(!empty.proof_lost);
    assert!(empty.eligible.is_empty());
    assert!(setup.hints.try_recv().is_err());

    setup.change(|mail| mail.letters = vec![sample("a", 6, 10), sample("a", 7, 11)]);
    let lost = setup.task.check_now(ONE, 2, by()).await.unwrap();
    assert!(matches!(lost.observation(), Observation::ProofLost));
    assert_eq!(setup.hints.try_recv().unwrap().0, ONE);
    assert!(!lost.file.read().unwrap().unwrap().needs_baseline());

    setup.change(|mail| mail.letters.clear());
    let latched = setup.task.check_now(ONE, 2, by()).await.unwrap();
    assert!(latched.proof_lost);
    assert!(setup.hints.try_recv().is_err());
    let progress = latched.file.read().unwrap().unwrap();
    let Handoff::Proposed(reset) = progress
        .next_batch(scope, null_request(2), latched.observation(), 12_000)
        .unwrap()
    else {
        panic!("missing reset")
    };
    let (reset, _) = reset.commit(&latched.file).unwrap();
    let warning = reset.warning(scope).unwrap().unwrap().gap_id;

    setup.task.check_now(ONE, 2, by()).await.unwrap();
    assert_eq!(setup.task.state(ONE, 2).unwrap().gap.unwrap().id, warning);
    assert!(setup.hints.try_recv().is_err());
}

#[tokio::test]
async fn bulk_checks_share_the_thread_with_another_fonso_and_a_waiting_call() {
    let registry = Registry::new(
        &[(A, 1, true), (B, 1, true)],
        &[
            (A, reply(1, row(A, ONE, "a", ADDRESS, 2))),
            (B, reply(1, row(B, TWO, "b", OTHER, 2))),
        ],
    )
    .await;
    let letters = (1..=3_000)
        .map(|id| Letter {
            junk: true,
            ..sample("a", id, 10)
        })
        .chain([Letter {
            headers: "To: receipts@example.com\r\nSubject: Hello",
            to: vec![(OTHER, None)],
            ..sample("b", 3_001, 10)
        }])
        .collect();
    let setup = setup(&registry, letters, 12_000);
    let (in_fact, release) = setup.hold(|event| matches!(event, Event::Fact(1, Fact::Junk)));
    timeout(crate::test_support::HANG_GUARD, in_fact)
        .await
        .unwrap()
        .unwrap();
    let picker = setup.worker.assigned_picker(Loopback::Refuse, soon());
    let (picker, ()) = tokio::join!(picker, async {
        release.send(()).unwrap();
    });
    assert!(picker.unwrap().is_ok());
    setup.state(TWO, 2, PageState::Ok).await;
    setup.state(ONE, 2, PageState::Ok).await;
    let events = setup.events();
    let last = events
        .iter()
        .position(|event| *event == Event::Fact(3_000, Fact::Junk))
        .unwrap();
    let other = events
        .iter()
        .position(|event| *event == Event::Fact(3_001, Fact::Junk))
        .unwrap();
    assert!(other < last);
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, Event::Fact(1..=3_000, Fact::Junk)))
            .count(),
        3_000
    );
    assert!(events.iter().filter(|event| **event == dated("a")).count() > 2);
}

#[tokio::test]
async fn fresh_limit_residence_disk_watch_and_machine_gate_every_mail_question() {
    for (case, expected) in [
        ("agreement", None),
        ("disk", Some(PageState::Pending)),
        ("elsewhere", Some(PageState::FonsoElsewhere)),
        ("watch", None),
        ("machine", None),
    ] {
        let row = row(A, ONE, "a", ADDRESS, 2);
        let reply = Registry::reply(
            1,
            if case == "agreement" { 2 } else { 1 },
            if case == "elsewhere" {
                "elsewhere"
            } else {
                "here"
            },
            0,
            vec![row],
        );
        let registry = Registry::with_authority(
            &[(A, 1, true)],
            &[(A, reply)],
            case != "disk",
            (case != "machine").then_some(Registry::MACHINE),
        )
        .await;
        if case == "watch" {
            registry.close();
        }
        let mut setup = setup(&registry, vec![sample("a", 1, 10)], 12_000);
        assert!(setup.task.check_now(ONE, 2, by()).await.is_err(), "{case}");
        if let Some(state) = expected {
            setup.state(ONE, 2, state).await;
        }
        assert!(setup.events().is_empty(), "{case}");
        assert_eq!(setup.raw.states.load(Ordering::Relaxed), 0, "{case}");
        assert!(setup.hints.try_recv().is_err(), "{case}");
    }
}

#[tokio::test]
async fn the_next_check_uses_twenty_times_a_slow_completion() {
    let registry = first().await;
    let setup = setup(&registry, vec![sample("a", 1, 10)], 12_000);
    let (in_fact, release) = setup.hold(|event| matches!(event, Event::Fact(1, Fact::Junk)));
    timeout(crate::test_support::HANG_GUARD, in_fact)
        .await
        .unwrap()
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::time::resume();
    release.send(()).unwrap();
    setup.state(ONE, 2, PageState::Ok).await;
    assert!(setup.task.state(ONE, 2).unwrap().next_check_ms.unwrap() >= 112_000);
}

#[tokio::test]
async fn restart_reads_only_the_window_and_preserves_a_gap_while_the_fonso_is_away() {
    const NOW: u64 = 8 * 24 * 60 * 60 * 1000;
    let registry = first().await;
    let setup1 = setup(
        &registry,
        vec![sample("a", 1, 1), sample("a", 2, (NOW / 1000 - 1) as i64)],
        NOW,
    );
    let complete = setup1.task.check_now(ONE, 2, by()).await.unwrap();
    assert_eq!(complete.eligible.len(), 1);
    assert!(setup1
        .events()
        .iter()
        .all(|event| !matches!(event, Event::Fact(1, _))));
    let scope = complete.file.scope(2);
    let Handoff::Proposed(batch) = Progress::new(scope)
        .next_batch(scope, null_request(2), complete.observation(), NOW)
        .unwrap()
    else {
        panic!("missing batch")
    };
    batch.commit(&complete.file).unwrap();
    drop(setup1);

    let mut setup2 = setup(
        &registry,
        // Receipt 3 is after the assignment's activation, but before the saved cutoff.
        vec![sample("a", 1, 3), sample("a", 2, (NOW / 1000 - 1) as i64)],
        NOW + 1000,
    );
    let again = setup2.task.check_now(ONE, 2, by()).await.unwrap();
    assert_eq!(again.eligible.len(), 1);
    assert!(setup2
        .events()
        .iter()
        .all(|event| !matches!(event, Event::Fact(1, _))));
    assert!(setup2.hints.try_recv().is_err());

    // Simulate an interrupted or mistaken removal after a batch left the
    // source. A previously returned position changes how absence is loaded.
    ProgressFile::prune(registry.home(), std::iter::empty::<&str>(), || true).unwrap();
    let Loaded::LostPosition(proposal) = complete.file.load(2, true, NOW + 1000).unwrap() else {
        panic!("absence replays history")
    };
    let (lost, ()) = proposal.commit(&complete.file).unwrap();
    let gap = lost.warning(scope).unwrap().unwrap().gap_id;

    let Handoff::Proposed(reconcile) = lost
        .next_batch(
            scope,
            null_request(2),
            Observation::Reconciled(batches::Scan {
                oldest_undecided: None,
                checked_at_ms: again.checked_at_ms,
                eligible: &again.eligible,
            }),
            NOW + 1000,
        )
        .unwrap()
    else {
        panic!("missing baseline")
    };
    let (baseline, reply) = reconcile.commit(&complete.file).unwrap();
    assert!(matches!(
        reply,
        batches::Reply::Nothing {
            position: None,
            more: false
        }
    ));
    assert!(setup2
        .task
        .check_now(ONE, 2, by())
        .await
        .unwrap()
        .eligible
        .is_empty());
    assert!(setup2.hints.try_recv().is_err());

    registry.replace(
        2,
        &[(A, 1, true)],
        &[(
            A,
            Registry::reply(2, 1, "elsewhere", 1, vec![row(A, ONE, "a", ADDRESS, 2)]),
        )],
    );
    setup2.state(ONE, 2, PageState::FonsoElsewhere).await;
    drop(setup2);
    let setup3 = setup(&registry, vec![], NOW + 1000);
    setup3.state(ONE, 2, PageState::FonsoElsewhere).await;
    assert_eq!(setup3.task.state(ONE, 2).unwrap().gap.unwrap().id, gap);
    assert!(setup3.events().is_empty());
    let mut watch = setup3.task.watch();
    let before = watch.counter();
    baseline
        .acknowledge_gap(scope, &gap)
        .unwrap()
        .unwrap()
        .commit(&complete.file)
        .unwrap();
    setup3.task.progress_changed(ONE, 2).await;
    assert_ne!(watch.changed().await.unwrap(), before);
    assert!(setup3.task.state(ONE, 2).unwrap().gap.is_none());
    assert!(setup3.events().is_empty());
}

#[tokio::test]
async fn only_a_complete_index_prunes_former_assignments_and_leaves_other_entries() {
    let registry = Registry::new(
        &[(A, 1, true), (B, 1, true)],
        &[(
            A,
            Registry::reply(1, 1, "elsewhere", 1, vec![row(A, ONE, "a", ADDRESS, 2)]),
        )],
    )
    .await;
    let kept = ProgressFile::new(registry.home(), ONE, [1; 32]).unwrap();
    let removed = ProgressFile::new(registry.home(), "former-assignment", [2; 32]).unwrap();
    for file in [&kept, &removed] {
        Progress::missing(file.scope(2), 12_000)
            .unwrap()
            .commit(file)
            .unwrap();
    }
    let tree = cerebellum_core::format_floor::module_directory(registry.home()).join("mail-source");
    let unrelated = tree.join(format!("{}.json", "A".repeat(64)));
    std::fs::write(&unrelated, b"unrelated").unwrap();
    let directory = tree.join(format!("{}.json", "b".repeat(64)));
    std::fs::create_dir(&directory).unwrap();
    #[cfg(unix)]
    let symlink = {
        let link = tree.join(format!("{}.json", "c".repeat(64)));
        std::os::unix::fs::symlink(&unrelated, &link).unwrap();
        link
    };
    let setup = setup(&registry, vec![], 12_000);
    setup.state(ONE, 2, PageState::FonsoElsewhere).await;
    assert!(removed.read().unwrap().is_some());

    registry.replace(
        2,
        &[(A, 1, true), (B, 1, true)],
        &[
            (
                A,
                Registry::reply(2, 1, "elsewhere", 1, vec![row(A, ONE, "a", ADDRESS, 2)]),
            ),
            (B, Registry::reply(2, 1, "elsewhere", 1, vec![])),
        ],
    );
    timeout(crate::test_support::HANG_GUARD, async {
        loop {
            // Windows refuses to open a file whose removal is just under way.
            if matches!(removed.read(), Ok(None)) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(kept.read().unwrap().is_some());
    assert_eq!(std::fs::read(unrelated).unwrap(), b"unrelated");
    assert!(directory.is_dir());
    #[cfg(unix)]
    assert!(std::fs::symlink_metadata(symlink).unwrap().is_symlink());
    assert!(setup.events().is_empty());
}
