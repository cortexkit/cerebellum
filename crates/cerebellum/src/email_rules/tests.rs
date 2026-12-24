use std::fs;
use std::future::ready;
use std::time::Duration;

use cerebellum_core::format_floor::{read_floors, FormatFloor, FORMAT_FLOOR_FILE};
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use tokio::time::Instant;

use super::matching::{Evaluation, Path, Refusal, SendScope};
use super::*;
use crate::grant_revokes::FirstDrain;

mod from_card;
mod recovery;

const SELF_ID: &str = "0123456789abcdef0123456789abcdef";
const ACCOUNT: &str = "mail-1";
const SENDER: &str = "Personal@example.test";

fn computer() -> ComputerId {
    ComputerId::from_connected_devices_self(SELF_ID.into()).unwrap()
}

fn account(id: &str, addresses: &[&str]) -> ReviewedAccount {
    ReviewedAccount {
        mail_account_id: id.into(),
        addresses: addresses.iter().map(|address| (*address).into()).collect(),
    }
}

fn edit<'a>(
    computer: &'a ComputerId,
    accounts: &'a [ReviewedAccount],
    recipients: &'a RecipientScope,
) -> Add<'a> {
    Add {
        agent_id: "agent-alf",
        computer,
        accounts,
        recipients,
        effect: Effect::Allow,
        replaces: None,
    }
}

async fn add(store: &Store, recipients: &RecipientScope, effect: Effect) -> Rule {
    let rows = store
        .add(
            Add {
                effect,
                ..edit(
                    &computer(),
                    &[account(ACCOUNT, &[SENDER, "Alias@example.test"])],
                    recipients,
                )
            },
            || true,
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    rows.into_iter().next().unwrap()
}

fn scope<'a>(to: &'a [String]) -> SendScope<'a> {
    SendScope {
        agent_id: "agent-alf",
        sender: SENDER,
        mail_account_id: ACCOUNT,
        recipients: to,
    }
}

fn cutoff() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

async fn evaluate(store: &Store, scope: SendScope<'_>, drain: &FirstDrain) -> Evaluation {
    store
        .evaluate(scope, || ready(Some(computer())), drain, cutoff())
        .await
        .unwrap()
}

struct Disk {
    _scratch: ScratchDir,
    rules: std::path::PathBuf,
    floor: std::path::PathBuf,
}

impl Disk {
    fn new() -> Self {
        let scratch = ScratchDir::new("cerebellum-email-rules");
        let journal = scratch.join("journal");
        Self {
            _scratch: scratch,
            rules: journal.join(FILE),
            floor: journal.join(FORMAT_FLOOR_FILE),
        }
    }

    fn open(&self) -> Store {
        Store::new(Storage::at(
            self.rules.clone(),
            FormatFloor::at(&self.floor),
        ))
    }
}

#[tokio::test]
async fn empty_initialization_restart_last_revoke_and_lost_file_are_distinct() {
    let disk = Disk::new();
    let store = disk.open();
    assert!(store.list(None).await.unwrap().is_empty());
    assert_eq!(
        store.revoke_checked("unknown", DenialCheck::Absent).await,
        Ok(Removal::NotFound)
    );
    assert!(!disk.rules.exists());
    assert!(!disk.floor.exists());
    let to = ["Reader@example.org".into()];
    let drain = FirstDrain::default();
    let empty = evaluate(&store, scope(&to), &drain).await;
    let Path::Review(empty) = empty.path else {
        panic!("a fresh store must ask");
    };
    store.remove_review(&empty).await;

    // This is the durable state if the process stops after publishing the
    // empty file, but before raising its floor.
    fs::create_dir_all(disk.rules.parent().unwrap()).unwrap();
    fs::write(&disk.rules, br#"{"version":1,"rules":[]}"#).unwrap();
    let store = disk.open();
    assert!(store.list(None).await.unwrap().is_empty());
    assert!(!disk.floor.exists());
    let row = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    assert_eq!(
        read_floors(&disk.floor).unwrap(),
        [("email-rules".into(), 1)].into()
    );
    assert_eq!(
        disk.open().list(None).await.unwrap(),
        std::slice::from_ref(&row)
    );
    let persisted: Value = serde_json::from_slice(&fs::read(&disk.rules).unwrap()).unwrap();
    assert_eq!(
        persisted,
        json!({"version":1,"rules":[{
            "rule_id":row.rule_id,"agent_id":"agent-alf","computer":SELF_ID,"method":"apple_mail",
            "account":{"mail_account_id":ACCOUNT,"address":SENDER},
            "from":[SENDER,"Alias@example.test"],"recipients":{"kind":"anyone"},
            "effect":"allow","created_at":row.created_at,
        }]})
    );
    assert!(row.created_at > 1_000_000_000_000);
    assert!(store.revoke(&row.rule_id).await.unwrap());
    assert_eq!(disk.open().list(None).await.unwrap(), []);
    assert!(disk.rules.is_file());
    let floor = fs::read(&disk.floor).unwrap();
    fs::remove_file(&disk.rules).unwrap();
    let restarted = disk.open();
    assert_eq!(restarted.list(None).await, Err(Error::Unavailable));
    assert_eq!(
        restarted.revoke(&row.rule_id).await,
        Err(Error::Unavailable)
    );
    assert_eq!(
        restarted
            .add(
                edit(
                    &computer(),
                    &[account(ACCOUNT, &[SENDER])],
                    &RecipientScope::Anyone {}
                ),
                || true
            )
            .await,
        Err(Error::Unavailable)
    );
    assert!(matches!(
        restarted
            .evaluate(scope(&to), || ready(Some(computer())), &drain, cutoff())
            .await,
        Err(Refusal::RulesUnavailable)
    ));
    assert!(
        !disk.rules.exists(),
        "lost initialized data must not be recreated"
    );
    assert_eq!(fs::read(&disk.floor).unwrap(), floor);
}

#[tokio::test]
async fn first_add_publishes_only_empty_rules_if_it_cannot_raise_the_floor() {
    let disk = Disk::new();
    fs::create_dir_all(disk.floor.parent().unwrap().join(".format-floor.json.lock")).unwrap();
    let store = disk.open();
    assert_eq!(
        store
            .add(
                edit(
                    &computer(),
                    &[account(ACCOUNT, &[SENDER])],
                    &RecipientScope::Anyone {}
                ),
                || true
            )
            .await,
        Err(Error::Unavailable)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&disk.rules).unwrap()).unwrap(),
        json!({"version":1,"rules":[]})
    );
    assert!(!disk.floor.exists());
}

#[tokio::test]
async fn replace_is_atomic_agent_scoped_and_never_reuses_ids() {
    let disk = Disk::new();
    let store = disk.open();
    let anyone = RecipientScope::Anyone {};
    let first = add(&store, &anyone, Effect::Block).await;
    let second = add(&store, &anyone, Effect::Allow).await;
    let different_computer = ComputerId::from_connected_devices_self("a".repeat(32)).unwrap();
    let next_accounts = [account(ACCOUNT, &["Alias@example.test", SENDER])];
    let replacement = || Add {
        replaces: Some(&first.rule_id),
        ..edit(&different_computer, &next_accounts, &anyone)
    };
    assert_eq!(
        store.replacement_effect("agent-alf", &first.rule_id).await,
        Ok(Effect::Block)
    );
    assert_eq!(
        store
            .add(
                Add {
                    agent_id: "different-agent",
                    ..replacement()
                },
                || true
            )
            .await,
        Err(Error::RuleUnknown)
    );
    let guard = store.state.lock().await;
    let live = std::cell::Cell::new(true);
    let save = store.add(replacement(), || live.get());
    tokio::pin!(save);
    std::future::poll_fn(|cx| {
        assert!(std::future::Future::poll(save.as_mut(), cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    live.set(false);
    drop(guard);
    assert_eq!(save.await, Err(Error::Stopped));
    assert_eq!(
        store.list(None).await.unwrap(),
        [first.clone(), second.clone()]
    );

    // On a restart the floor lock is taken before the replacement publishes.
    // An I/O failure leaves both existing rows byte-for-byte unchanged.
    let floor_lock = disk.floor.parent().unwrap().join(".format-floor.json.lock");
    fs::remove_file(&floor_lock).unwrap();
    fs::create_dir(&floor_lock).unwrap();
    let before = fs::read(&disk.rules).unwrap();
    assert_eq!(
        disk.open().add(replacement(), || true).await,
        Err(Error::Unavailable)
    );
    assert_eq!(fs::read(&disk.rules).unwrap(), before);
    fs::remove_dir(&floor_lock).unwrap();

    let new = disk
        .open()
        .add(replacement(), || true)
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(new.computer, different_computer);
    assert_eq!(new.account.address, "Alias@example.test");
    assert_eq!(new.from, ["Alias@example.test", SENDER]);
    assert!(is_rule_id(&new.rule_id));
    assert!(hex128(new.rule_id.strip_prefix(PREFIX).unwrap()));
    assert_ne!(new.rule_id, first.rule_id);
    assert_ne!(new.rule_id, second.rule_id);
    assert!(!store.revoke(&first.rule_id).await.unwrap());
    assert_eq!(
        store.add(replacement(), || true).await,
        Err(Error::RuleUnknown)
    );
    assert_eq!(store.list(None).await.unwrap(), [second, new]);
}

#[tokio::test]
async fn unreadable_and_newer_rows_never_count_as_an_empty_store() {
    let disk = Disk::new();
    let store = disk.open();
    let row = add(&store, &RecipientScope::Anyone {}, Effect::Block).await;
    for bad in [br#"{"version":2,"rules":[]}"#.as_slice(), b"{malformed"] {
        fs::write(&disk.rules, bad).unwrap();
        assert_eq!(store.list(None).await, Err(Error::Unavailable));
        assert_eq!(store.revoke(&row.rule_id).await, Err(Error::Unavailable));
        assert_eq!(fs::read(&disk.rules).unwrap(), bad);
    }
}

#[tokio::test]
async fn matching_requires_exact_sender_scope_all_recipients_and_no_block() {
    let store = Store::default();
    let drain = FirstDrain::default();
    let exact = RecipientScope::parse("exact", Some("Reader@example.org")).unwrap();
    let domain = RecipientScope::parse("domain", Some("EXAMPLE.ORG")).unwrap();
    let exact_allow = add(&store, &exact, Effect::Allow).await;
    let domain_allow = add(&store, &domain, Effect::Allow).await;
    let case = ["Reader@EXAMPLE.ORG".into()];
    let two = ["Reader@example.org".into(), "Other@example.org".into()];
    let outside = ["Reader@example.org".into(), "Other@sub.example.org".into()];
    let local_case = ["reader@example.org".into()];
    let mut both = vec![exact_allow.rule_id, domain_allow.rule_id.clone()];
    both.sort();
    for (query, expected) in [
        (scope(&case), both),
        (scope(&two), vec![domain_allow.rule_id.clone()]),
        (scope(&local_case), vec![domain_allow.rule_id.clone()]),
        (
            SendScope {
                sender: "Alias@EXAMPLE.TEST",
                ..scope(&two)
            },
            vec![domain_allow.rule_id],
        ),
        (
            SendScope {
                sender: "alias@example.test",
                ..scope(&two)
            },
            vec![],
        ),
        (
            SendScope {
                sender: "NewAlias@example.test",
                ..scope(&two)
            },
            vec![],
        ),
        (
            SendScope {
                mail_account_id: "new-account",
                ..scope(&two)
            },
            vec![],
        ),
        (
            SendScope {
                agent_id: "different-agent",
                ..scope(&two)
            },
            vec![],
        ),
        (scope(&outside), vec![]),
    ] {
        let evaluated = evaluate(&store, query, &drain).await;
        assert_eq!(evaluated.computer, computer());
        match evaluated.path {
            Path::Covered(mut ids) => {
                ids.sort();
                assert_eq!(ids, expected);
            }
            Path::Review(review) => {
                assert!(expected.is_empty());
                store.remove_review(&review).await;
            }
            Path::Blocked => panic!("no block installed"),
        }
    }
    let anywhere = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    assert!(
        matches!(evaluate(&store, scope(&outside), &drain).await.path, Path::Covered(ids) if ids == [anywhere.rule_id])
    );
    add(
        &store,
        &RecipientScope::parse("exact", Some("Unrelated@example.org")).unwrap(),
        Effect::Block,
    )
    .await;
    assert!(matches!(
        evaluate(&store, scope(&two), &drain).await.path,
        Path::Covered(_)
    ));
    add(&store, &exact, Effect::Block).await;
    drain.begin();
    assert!(matches!(
        evaluate(&store, scope(&two), &drain).await.path,
        Path::Blocked
    ));
    assert!(store.state.lock().await.reviews.is_empty());
}

/// Most mail systems deliver "Boss@" and "boss@" to the same person, and many
/// also "boss+anything@".
#[tokio::test]
async fn a_block_for_one_address_holds_for_every_spelling_of_the_mailbox() {
    for (in_rule, written, other) in [
        ("boss@example.org", "BOSS@example.org", "boss2@example.org"),
        (
            "boss@example.org",
            "boss+x@example.org",
            "b.oss@example.org",
        ),
        (
            "boss+a@example.org",
            "boss@example.org",
            "a+boss@example.org",
        ),
        (
            "boss@gmail.com",
            "b.oss+x@googlemail.com",
            "boss2@gmail.com",
        ),
    ] {
        let store = Store::default();
        let drain = FirstDrain::default();
        let to = [written.to_owned()];
        // The sender is written in another way than in the rule, too.
        let from_alias = SendScope {
            sender: "aLIAS+news@Example.Test",
            ..scope(&to)
        };
        add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
        let before = evaluate(&store, scope(&to), &drain).await;
        let marked = store
            .with_commit_rules(cutoff(), |rules| {
                rules.authorize(scope(&to), &before, Some(&computer()), &drain)
            })
            .await
            .unwrap()
            .unwrap();
        let issue = || {
            store.with_commit_rules(cutoff(), |rules| {
                rules.authorize_issue(scope(&to), &marked, Some(&computer()))
            })
        };
        let handoff = issue().await.unwrap().unwrap();

        let boss = RecipientScope::parse("exact", Some(in_rule)).unwrap();
        let block = add(&store, &boss, Effect::Block).await;
        // A new "Don't allow" waits for the email that is just leaving, and one
        // that comes before its last step stops it.
        assert!(handoff.blocked_by(&block), "{written}");
        assert_eq!(issue().await.unwrap().err(), Some(Refusal::Blocked));
        for query in [scope(&to), from_alias] {
            let evaluated = evaluate(&store, query, &drain).await;
            assert!(matches!(evaluated.path, Path::Blocked), "{written}");
        }
        let other = [other.to_owned()];
        let evaluated = evaluate(&store, scope(&other), &drain).await;
        assert!(matches!(evaluated.path, Path::Covered(_)), "{other:?}");
    }
}

/// The person allowed only the spelling that they saw.
#[tokio::test]
async fn an_allow_for_one_address_covers_no_other_spelling() {
    let store = Store::default();
    let drain = FirstDrain::default();
    let boss = RecipientScope::parse("exact", Some("boss@gmail.com")).unwrap();
    add(&store, &boss, Effect::Allow).await;
    for (to, covered) in [
        ("boss@gmail.com", true),
        ("boss+x@gmail.com", false),
        ("b.oss@gmail.com", false),
        ("boss@googlemail.com", false),
        ("Boss@gmail.com", false),
    ] {
        let to = [to.to_owned()];
        let evaluated = evaluate(&store, scope(&to), &drain).await;
        assert_eq!(
            matches!(evaluated.path, Path::Covered(_)),
            covered,
            "{to:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_drain_wait_releases_the_lock_rechecks_all_rows_and_waits_only_once() {
    let store = Store::default();
    let first = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let drain = FirstDrain::default();
    drain.begin();
    let reads = std::cell::Cell::new(0);
    let to = ["Reader@example.org".into()];
    let cutoff = cutoff();
    let mut evaluating = std::pin::pin!(store.evaluate(
        scope(&to),
        || {
            reads.set(reads.get() + 1);
            ready(Some(computer()))
        },
        &drain,
        cutoff
    ));
    tokio::select! {
        biased;
        result = &mut evaluating => panic!("covered while revoke was pending: {result:?}"),
        _ = tokio::task::yield_now() => {}
    }
    assert_eq!(reads.get(), 1);
    let revoked =
        tokio::time::timeout(Duration::from_millis(10), store.revoke(&first.rule_id)).await;
    assert_eq!(
        revoked.unwrap(),
        Ok(true),
        "the revoke must get the lock during the wait"
    );
    let Path::Review(review) = evaluating.await.unwrap().path else {
        panic!("revoked allow still covered");
    };
    assert_eq!(reads.get(), 2);
    store.remove_review(&review).await;

    add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let start = Instant::now();
    let Path::Review(review) = evaluate(&store, scope(&to), &drain).await.path else {
        panic!("pending drain must ask");
    };
    assert_eq!(
        start.elapsed(),
        Duration::from_secs(2),
        "waited more than once"
    );
    store.remove_review(&review).await;
}

#[tokio::test]
async fn only_successful_changes_withdraw_open_reviews_and_approved_is_one_use() {
    let store = Store::default();
    let drain = FirstDrain::default();
    let to = ["Reader@example.org".into()];
    let query = scope(&to);
    let before = evaluate(&store, query, &drain).await;
    let Path::Review(mut review) = before.path else {
        panic!("no rule covers");
    };
    assert!(!store.revoke("not-found").await.unwrap());
    let change = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    assert!(store.revoke(&change.rule_id).await.unwrap());
    tokio::time::timeout(crate::test_support::HANG_GUARD, review.withdrawn())
        .await
        .unwrap();
    assert_eq!(
        store.approve(&review, cutoff()).await,
        Err(Refusal::Withdrawn)
    );
    store.remove_review(&review).await;

    let approved = evaluate(&store, query, &drain).await;
    let Path::Review(review) = &approved.path else {
        panic!("no rule covers");
    };
    store.approve(review, cutoff()).await.unwrap();
    let allow = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    assert!(store.revoke(&allow.rule_id).await.unwrap());
    assert_eq!(
        store
            .with_commit_rules(cutoff(), |rules| rules
                .authorize(query, &approved, Some(&computer()), &drain)
                .map(drop))
            .await,
        Ok(Ok(()))
    );
    assert_eq!(
        store
            .with_commit_rules(cutoff(), |rules| rules
                .authorize(query, &approved, Some(&computer()), &drain)
                .map(drop))
            .await,
        Ok(Err(Refusal::Withdrawn))
    );
    store.remove_review(review).await;
    assert!(store.state.lock().await.reviews.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn failed_allow_replacement_does_not_restore_the_old_or_activate_the_new_allow() {
    let disk = Disk::new();
    let store = disk.open();
    let old = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let recipients = RecipientScope::parse("exact", Some("Reader@example.org")).unwrap();
    fail_next_directory_sync(&disk.rules);
    let result = store
        .add(
            Add {
                replaces: Some(&old.rule_id),
                ..edit(&computer(), &[account(ACCOUNT, &[SENDER])], &recipients)
            },
            || true,
        )
        .await;
    assert!(result.is_err(), "acknowledged an unsynced Mail replacement");
    assert!(store.list(None).await.unwrap().is_empty());
    drop(store);
    assert!(disk.open().list(None).await.unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn visible_revoke_withdraws_affected_reviews_even_if_directory_sync_fails() {
    let disk = Disk::new();
    let store = disk.open();
    let recipients = RecipientScope::parse("exact", Some("Other@example.org")).unwrap();
    let rule = add(&store, &recipients, Effect::Allow).await;
    let drain = FirstDrain::default();
    let to = ["Reader@example.org".into()];
    let query = scope(&to);
    let Path::Review(affected) = evaluate(&store, query, &drain).await.path else {
        panic!("the Allow does not cover this recipient");
    };
    let different_account = SendScope {
        mail_account_id: "mail-2",
        ..query
    };
    let Path::Review(unaffected) = evaluate(&store, different_account, &drain).await.path else {
        panic!("the Allow does not cover this account");
    };

    fail_next_directory_sync(&disk.rules);
    assert_eq!(
        store
            .revoke_checked(&rule.rule_id, DenialCheck::Absent)
            .await,
        Err(Error::Unavailable)
    );
    assert_eq!(
        store.approve(&affected, cutoff()).await,
        Err(Refusal::Withdrawn)
    );
    assert_eq!(store.approve(&unaffected, cutoff()).await, Ok(()));
}

#[tokio::test]
async fn commit_uses_live_blocks_and_only_original_allow_ids() {
    let store = Store::default();
    let drain = FirstDrain::default();
    let to = ["Reader@example.org".into()];
    let query = scope(&to);
    let first = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let second = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let evaluation = evaluate(&store, query, &drain).await;
    assert!(matches!(&evaluation.path, Path::Covered(ids) if ids.len() == 2));

    assert!(store.revoke(&first.rule_id).await.unwrap());
    assert_eq!(commit(&store, query, &evaluation, &drain).await, Ok(()));
    drain.begin();
    assert_eq!(
        commit(&store, query, &evaluation, &drain).await,
        Err(Refusal::Withdrawn)
    );
    let drain = FirstDrain::default();
    assert!(store.revoke(&second.rule_id).await.unwrap());
    let later = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    assert_eq!(
        commit(&store, query, &evaluation, &drain).await,
        Err(Refusal::Withdrawn)
    );

    let covered = evaluate(&store, query, &drain).await;
    let moved = ComputerId::from_connected_devices_self("b".repeat(32)).unwrap();
    for (device, expected) in [
        (None, Refusal::DeviceUnavailable),
        (Some(&moved), Refusal::Withdrawn),
    ] {
        assert_eq!(
            store
                .with_commit_rules(cutoff(), |rules| rules
                    .authorize(query, &covered, device, &drain)
                    .map(drop))
                .await,
            Ok(Err(expected))
        );
    }

    assert!(store.revoke(&later.rule_id).await.unwrap());
    let uncovered = evaluate(&store, query, &drain).await;
    let Path::Review(review) = &uncovered.path else {
        panic!("expected a review");
    };
    store.approve(review, cutoff()).await.unwrap();
    add(&store, &RecipientScope::Anyone {}, Effect::Block).await;
    for evaluation in [&covered, &uncovered] {
        assert_eq!(
            commit(&store, query, evaluation, &drain).await,
            Err(Refusal::Blocked)
        );
    }
    store.remove_review(review).await;
}

async fn still_holds(
    store: &Store,
    query: SendScope<'_>,
    evaluation: &Evaluation,
    drain: &FirstDrain,
) -> Result<(), Refusal> {
    let holds = |rules: matching::CommitRules<'_>| {
        rules.still_holds(query, evaluation, Some(&computer()), drain)
    };
    store.with_commit_rules(cutoff(), holds).await.unwrap()
}

#[tokio::test]
async fn an_allowance_holds_only_until_the_card_is_used_or_withdrawn() {
    let store = Store::default();
    let drain = FirstDrain::default();
    let to = ["person@example.test".into()];
    let query = scope(&to);
    let used = evaluate(&store, query, &drain).await;
    let withdrawn = evaluate(&store, query, &drain).await;
    let Path::Review(review) = &used.path else {
        panic!("no rule covers it");
    };
    assert_eq!(still_holds(&store, query, &used, &drain).await, Ok(()));
    store.approve(review, cutoff()).await.unwrap();
    for _ in 0..2 {
        // Asking doesn't use the answer up.
        assert_eq!(still_holds(&store, query, &used, &drain).await, Ok(()));
    }
    assert_eq!(commit(&store, query, &used, &drain).await, Ok(()));
    let gone = Err(Refusal::Withdrawn);
    assert_eq!(still_holds(&store, query, &used, &drain).await, gone);

    // A change of the account's rules withdraws a card that is still open.
    let elsewhere = RecipientScope::parse("exact", Some("else@example.org")).unwrap();
    assert_eq!(still_holds(&store, query, &withdrawn, &drain).await, Ok(()));
    add(&store, &elsewhere, Effect::Allow).await;
    assert_eq!(still_holds(&store, query, &withdrawn, &drain).await, gone);
}

#[tokio::test]
async fn a_rule_does_not_hold_while_revocations_are_applied() {
    let store = Store::default();
    let drain = FirstDrain::default();
    let to = ["person@example.test".into()];
    let query = scope(&to);
    add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let covered = evaluate(&store, query, &drain).await;
    assert!(matches!(covered.path, Path::Covered(_)));
    assert_eq!(still_holds(&store, query, &covered, &drain).await, Ok(()));
    drain.begin();
    assert_eq!(
        still_holds(&store, query, &covered, &drain).await,
        Err(Refusal::Withdrawn)
    );
}

async fn commit(
    store: &Store,
    query: SendScope<'_>,
    evaluation: &Evaluation,
    drain: &FirstDrain,
) -> Result<(), Refusal> {
    store
        .with_commit_rules(cutoff(), |rules| {
            rules
                .authorize(query, evaluation, Some(&computer()), drain)
                .map(drop)
        })
        .await?
}

/// The Fonso is deleted while its email is on its way, and its rules are still
/// in the file.
#[tokio::test]
async fn an_allow_rule_that_is_still_there_sends_nothing_for_a_deleted_fonso() {
    let disk = Disk::new();
    let ended = crate::deleted_fonso::EndedAgents::default();
    let store = disk.open().with_ended_agents(ended.clone());
    let allowed = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let to = ["reader@example.org".to_owned()];
    let drain = FirstDrain::default();
    let covered = evaluate(&store, scope(&to), &drain).await;
    assert!(matches!(covered.path, Path::Covered(_)));
    let marked = store
        .with_commit_rules(cutoff(), |rules| {
            rules
                .authorize(scope(&to), &covered, Some(&computer()), &drain)
                .unwrap()
        })
        .await
        .unwrap();

    ended.insert("agent-alf");

    store
        .with_commit_rules(cutoff(), |rules| {
            assert!(matches!(
                rules.authorize(scope(&to), &covered, Some(&computer()), &drain),
                Err(Refusal::Withdrawn)
            ));
            // Asked again right before the email is handed over.
            assert!(matches!(
                rules.authorize_issue(scope(&to), &marked, Some(&computer())),
                Err(Refusal::Withdrawn)
            ));
        })
        .await
        .unwrap();
    let asks = evaluate(&store, scope(&to), &drain).await;
    assert!(matches!(asks.path, Path::Review(_)));
    assert_eq!(store.list_for_permissions(None).await.unwrap(), []);
    // The removal must still find it.
    assert_eq!(store.list(None).await.unwrap(), [allowed]);
    assert_eq!(
        store.agents_with_rules().await.unwrap(),
        ["agent-alf".to_owned()].into()
    );
}

#[tokio::test]
async fn a_dont_allow_rule_of_a_deleted_fonso_still_refuses() {
    let disk = Disk::new();
    let ended = crate::deleted_fonso::EndedAgents::default();
    let store = disk.open().with_ended_agents(ended.clone());
    add(&store, &RecipientScope::Anyone {}, Effect::Block).await;
    ended.insert("agent-alf");
    let to = ["reader@example.org".to_owned()];
    let refused = evaluate(&store, scope(&to), &FirstDrain::default()).await;
    assert!(matches!(refused.path, Path::Blocked));
}
