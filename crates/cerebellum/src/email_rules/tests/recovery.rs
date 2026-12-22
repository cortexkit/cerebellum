use std::path::PathBuf;
use std::sync::Arc;

use super::*;
use crate::email_rules::matching::MarkedRules;
use crate::email_rules::storage::{fail, Boundary, Stage};

impl Disk {
    fn pending(&self) -> PathBuf {
        self.rules.with_extension("json.pending")
    }
}

fn disk_rows(path: &std::path::Path) -> Vec<Rule> {
    let document: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(document["version"], 1);
    serde_json::from_value(document["rules"].clone()).unwrap()
}

async fn add_for(disk_store: &Store, agent_id: &str) -> Rule {
    disk_store
        .add(
            Add {
                agent_id,
                ..edit(
                    &computer(),
                    &[account(ACCOUNT, &[SENDER])],
                    &RecipientScope::Anyone {},
                )
            },
            || true,
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
}

async fn mark_covered(store: &Store) -> MarkedRules {
    let to = ["Reader@example.org".into()];
    let drain = FirstDrain::default();
    let evaluation = evaluate(store, scope(&to), &drain).await;
    let marked = store
        .with_commit_rules(cutoff(), |rules| {
            rules.authorize(scope(&to), &evaluation, Some(&computer()), &drain)
        })
        .await
        .unwrap()
        .unwrap();
    assert!(marked.covered());
    marked
}

async fn authorize_issue(store: &Arc<Store>, marked: &MarkedRules) -> Result<(), Refusal> {
    let to = ["Reader@example.org".into()];
    let rules = Store::lock_issue_rules(store, |store| store, cutoff()).await?;
    rules
        .authorize_issue(scope(&to), marked, Some(&computer()))
        .map(drop)
}

#[tokio::test]
async fn interrupted_replacements_recover_stricter_rows_over_either_primary_image() {
    for (old_effect, next_effect) in [
        (Effect::Allow, Effect::Allow),
        (Effect::Allow, Effect::Block),
        (Effect::Block, Effect::Allow),
        (Effect::Block, Effect::Block),
    ] {
        for stage in [Stage::Before, Stage::Sync] {
            let disk = Disk::new();
            let store = disk.open();
            let old = add(&store, &RecipientScope::Anyone {}, old_effect).await;
            let unrelated = add_for(&store, "another-agent").await;
            let next_recipients =
                RecipientScope::parse("exact", Some("Reader@example.org")).unwrap();
            let next_computer = ComputerId::from_connected_devices_self("a".repeat(32)).unwrap();
            let next_accounts = [account("next-account", &["Next@example.test", SENDER])];
            fail(&disk.rules, Boundary::Final, stage);
            fail(&disk.rules, Boundary::Recovery, Stage::Before);
            assert_eq!(
                store
                    .add_for_settings(
                        Add {
                            replaces: Some(&old.rule_id),
                            effect: next_effect,
                            ..edit(&next_computer, &next_accounts, &next_recipients)
                        },
                        || true,
                    )
                    .await,
                Err(AddError::SaveUnconfirmed)
            );

            let pending = disk_rows(&disk.pending());
            let primary = disk_rows(&disk.rules);
            if stage == Stage::Before {
                assert_eq!(primary, [old.clone(), unrelated.clone()]);
            } else {
                assert_eq!(primary.len(), 2);
                assert_eq!(primary[0], unrelated);
                assert_eq!(primary[1].effect, next_effect);
                assert_ne!(primary[1].rule_id, old.rule_id);
            }
            let mut expected = Vec::new();
            if old_effect == Effect::Block {
                expected.push(old.clone());
            }
            expected.push(unrelated);
            if next_effect == Effect::Block {
                let new = pending.last().unwrap();
                assert_ne!(new.rule_id, old.rule_id);
                assert_eq!(new.agent_id, old.agent_id);
                assert_eq!(new.computer, next_computer);
                assert_eq!(new.method, Method::AppleMail);
                assert_eq!(
                    new.account.mail_account_id,
                    next_accounts[0].mail_account_id
                );
                assert_eq!(new.account.address, next_accounts[0].addresses[0]);
                assert_eq!(new.from, next_accounts[0].addresses);
                assert_eq!(new.recipients, next_recipients);
                assert_eq!(new.effect, Effect::Block);
                assert!(new.created_at > 1_000_000_000_000);
                if stage == Stage::Sync {
                    assert_eq!(new, &primary[1]);
                }
                expected.push(new.clone());
            }
            assert_eq!(pending, expected);

            if stage == Stage::Before {
                assert_eq!(store.list(None).await.unwrap(), expected);
            } else {
                drop(store);
                assert_eq!(disk.open().list(None).await.unwrap(), expected);
            }
            assert!(!disk.pending().exists());
            assert_eq!(disk_rows(&disk.rules), expected);
            assert_eq!(disk.open().list(None).await.unwrap(), expected);
        }
    }
}

#[tokio::test]
async fn first_add_does_not_install_pending_before_empty_store_and_floor_are_durable() {
    let disk = Disk::new();
    let store = disk.open();
    let computer = computer();
    let accounts = [account(ACCOUNT, &[SENDER])];
    let anyone = RecipientScope::Anyone {};
    let edit = || edit(&computer, &accounts, &anyone);
    fail(&disk.rules, Boundary::Initialize, Stage::Sync);
    assert_eq!(
        store.add_for_settings(edit(), || true).await,
        Err(AddError::Normal(Error::Unavailable))
    );
    assert!(!disk.pending().exists());
    assert!(!disk.floor.exists());
    assert!(disk_rows(&disk.rules).is_empty());
    drop(store);

    let store = disk.open();
    fail(&disk.pending(), Boundary::Pending, Stage::Before);
    assert_eq!(
        store.add_for_settings(edit(), || true).await,
        Err(AddError::Normal(Error::Unavailable))
    );
    assert!(!disk.pending().exists());
    assert_eq!(read_floors(&disk.floor).unwrap().get(FORMAT.name), Some(&1));

    fail(&disk.pending(), Boundary::Pending, Stage::Sync);
    assert_eq!(
        store.add_for_settings(edit(), || true).await,
        Err(AddError::SaveUnconfirmed)
    );
    assert!(!disk.pending().exists());
    assert!(disk_rows(&disk.rules).is_empty());
    assert!(disk.open().list(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn failed_final_cleanup_restores_stricter_revoke_and_reports_no_success() {
    for (effect, stage) in [
        (Effect::Allow, Stage::Before),
        (Effect::Allow, Stage::Sync),
        (Effect::Block, Stage::Before),
        (Effect::Block, Stage::Sync),
    ] {
        let disk = Disk::new();
        let store = disk.open();
        let rule = add(&store, &RecipientScope::Anyone {}, effect).await;
        fail(&disk.pending(), Boundary::Cleanup, stage);
        assert_eq!(store.revoke(&rule.rule_id).await, Err(Error::Unavailable));
        let safe: Vec<_> = (effect == Effect::Block)
            .then_some(rule.clone())
            .into_iter()
            .collect();
        assert!(!disk.pending().exists());
        assert_eq!(disk_rows(&disk.rules), safe);
        assert_eq!(store.list(None).await.unwrap(), safe);
        drop(store);
        let store = disk.open();
        assert_eq!(store.list(None).await.unwrap(), safe);
        assert_eq!(
            store.revoke(&rule.rule_id).await,
            Ok(effect == Effect::Block)
        );
        assert!(disk_rows(&disk.rules).is_empty());
    }
}

#[tokio::test]
async fn failed_cleanup_and_failed_restore_fence_the_visible_final_grant_even_without_pending() {
    let disk = Disk::new();
    let store = Arc::new(disk.open());
    let old = add(&store, &RecipientScope::Anyone {}, Effect::Block).await;
    let computer = computer();
    let accounts = [account(ACCOUNT, &[SENDER])];
    let anyone = RecipientScope::Anyone {};
    let replace = || Add {
        replaces: Some(&old.rule_id),
        ..edit(&computer, &accounts, &anyone)
    };
    let fail_restore = || {
        fail(&disk.pending(), Boundary::Rearm, Stage::Before);
        fail(&disk.rules, Boundary::Recovery, Stage::Before);
    };
    fail(&disk.pending(), Boundary::Cleanup, Stage::Sync);
    fail_restore();
    assert_eq!(
        store.add_for_settings(replace(), || true).await,
        Err(AddError::SaveUnconfirmed)
    );
    assert!(!disk.pending().exists());
    let final_rows = disk_rows(&disk.rules);
    assert_eq!(final_rows.len(), 1);
    assert_eq!(final_rows[0].effect, Effect::Allow);

    assert_eq!(
        Store::lock_issue_rules(&store, |store| store, cutoff())
            .await
            .map(drop),
        Err(Refusal::RulesUnavailable)
    );
    assert_eq!(disk_rows(&disk.rules), final_rows);
    fail_restore();
    assert_eq!(store.list(None).await, Err(Error::Unavailable));
    fail_restore();
    assert_eq!(
        store.add_for_settings(replace(), || true).await,
        Err(AddError::Normal(Error::Unavailable))
    );
    assert_eq!(disk_rows(&disk.rules), final_rows);
    assert_eq!(store.list(None).await.unwrap(), std::slice::from_ref(&old));
    assert_eq!(
        disk.open().list(None).await.unwrap(),
        std::slice::from_ref(&old)
    );
    let added = store.add_for_settings(replace(), || true).await.unwrap();
    assert_eq!(disk.open().list(None).await.unwrap(), added);
}

#[tokio::test]
async fn only_guarded_live_reads_can_recover_pending_and_retry_cleanup() {
    let disk = Disk::new();
    let store = disk.open();
    let rule = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let marked = mark_covered(&store).await;
    fail(&disk.rules, Boundary::Final, Stage::Before);
    fail(&disk.rules, Boundary::Recovery, Stage::Before);
    assert_eq!(store.revoke(&rule.rule_id).await, Err(Error::Unavailable));
    assert!(disk_rows(&disk.pending()).is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(disk.pending()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    drop(store);

    let store = Arc::new(disk.open());
    let before = fs::read(&disk.rules).unwrap();
    let pending = fs::read(disk.pending()).unwrap();
    assert_eq!(
        authorize_issue(&store, &marked).await,
        Err(Refusal::RulesUnavailable)
    );
    assert_eq!(
        store
            .add_for_settings(
                edit(
                    &computer(),
                    &[account(ACCOUNT, &[SENDER])],
                    &RecipientScope::Anyone {}
                ),
                || false
            )
            .await,
        Err(AddError::Normal(Error::Stopped))
    );
    assert_eq!(fs::read(&disk.rules).unwrap(), before);
    assert_eq!(fs::read(disk.pending()).unwrap(), pending);

    fail(&disk.pending(), Boundary::RecoveryCleanup, Stage::Sync);
    assert_eq!(store.revoke(&rule.rule_id).await, Err(Error::Unavailable));
    assert!(!disk.pending().exists());
    assert!(disk_rows(&disk.rules).is_empty());
    assert_eq!(
        authorize_issue(&store, &marked).await,
        Err(Refusal::RulesUnavailable)
    );
    assert_eq!(store.revoke(&rule.rule_id).await, Ok(false));
    assert!(!disk.pending().exists());
    assert!(disk.open().list(None).await.unwrap().is_empty());
}

#[tokio::test]
async fn either_file_can_hold_the_stricter_mail_rules_after_a_partial_restore() {
    for pending_stricter in [false, true] {
        let disk = Disk::new();
        let store = disk.open();
        let common = add_for(&store, "another-agent").await;
        let old = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
        let wider = fs::read(&disk.rules).unwrap();
        assert!(store.revoke(&old.rule_id).await.unwrap());
        let block = add(&store, &RecipientScope::Anyone {}, Effect::Block).await;
        let narrower = fs::read(&disk.rules).unwrap();
        drop(store);
        let (primary, pending) = if pending_stricter {
            (&wider, &narrower)
        } else {
            (&narrower, &wider)
        };
        fs::write(&disk.rules, primary).unwrap();
        fs::write(disk.pending(), pending).unwrap();
        let expected = vec![common, block];
        assert_eq!(disk.open().list(None).await.unwrap(), expected);
        assert!(!disk.pending().exists());
        assert_eq!(disk_rows(&disk.rules), expected);
        assert_eq!(disk.open().list(None).await.unwrap(), expected);
    }
}

#[tokio::test]
async fn pending_mail_rules_cannot_replace_an_unreadable_or_conflicting_primary() {
    let disk = Disk::new();
    let store = disk.open();
    let mut rule = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let pending = fs::read(&disk.rules).unwrap();
    drop(store);
    fs::write(disk.pending(), &pending).unwrap();
    rule.effect = Effect::Block;
    let conflict = serde_json::to_vec(&json!({"version":1,"rules":[rule]})).unwrap();
    for primary in [b"{broken".as_slice(), &conflict] {
        fs::write(&disk.rules, primary).unwrap();
        assert_eq!(disk.open().list(None).await, Err(Error::Unavailable));
        assert_eq!(fs::read(&disk.rules).unwrap(), primary);
        assert_eq!(fs::read(disk.pending()).unwrap(), pending);
    }
}

#[tokio::test]
async fn invalid_pending_is_not_absence_and_is_never_overwritten() {
    let disk = Disk::new();
    let store = Arc::new(disk.open());
    let rule = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let marked = mark_covered(&store).await;
    let primary = fs::read(&disk.rules).unwrap();
    let invalid = serde_json::to_vec(&json!({"version":1,"rules":[rule, rule]})).unwrap();
    let pending = disk.pending();
    for data in [
        b"{broken".as_slice(),
        br#"{"version":2,"rules":[]}"#,
        &invalid,
    ] {
        fs::write(&pending, data).unwrap();
        assert_eq!(
            authorize_issue(&store, &marked).await,
            Err(Refusal::RulesUnavailable)
        );
        assert_eq!(store.list(None).await, Err(Error::Unavailable));
        assert_eq!(store.revoke(&rule.rule_id).await, Err(Error::Unavailable));
        assert_eq!(
            store
                .add_for_settings(
                    edit(
                        &computer(),
                        &[account(ACCOUNT, &[SENDER])],
                        &RecipientScope::Anyone {}
                    ),
                    || true
                )
                .await,
            Err(AddError::Normal(Error::Unavailable))
        );
        assert_eq!(fs::read(&pending).unwrap(), data);
        assert_eq!(fs::read(&disk.rules).unwrap(), primary);
    }
    fs::remove_file(&pending).unwrap();
    fs::create_dir(&pending).unwrap();
    assert_eq!(store.list(None).await, Err(Error::Unavailable));
    assert!(pending.is_dir());
    assert_eq!(fs::read(&disk.rules).unwrap(), primary);
}

#[tokio::test]
async fn deleting_a_corrupt_rules_file_does_not_reopen_sending_before_a_safe_rewrite() {
    // Whether the damage is found by a rules read or by the last check before
    // a Send, the store must remember it after the file is gone.
    for found_at_issue in [false, true] {
        let disk = Disk::new();
        let store = Arc::new(disk.open());
        let rule = add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
        let marked = mark_covered(&store).await;
        let primary = fs::read(&disk.rules).unwrap();
        fs::write(disk.pending(), b"{broken").unwrap();
        if found_at_issue {
            assert_eq!(
                authorize_issue(&store, &marked).await,
                Err(Refusal::RulesUnavailable)
            );
        } else {
            assert_eq!(store.list(None).await, Err(Error::Unavailable));
        }
        fs::remove_file(disk.pending()).unwrap();

        assert_eq!(
            authorize_issue(&store, &marked).await,
            Err(Refusal::RulesUnavailable),
            "sending resumed because the corrupt file was deleted"
        );
        for (path, boundary, stage) in [
            (disk.pending(), Boundary::Rearm, Stage::Before),
            (disk.rules.clone(), Boundary::Recovery, Stage::Sync),
            (disk.pending(), Boundary::RecoveryCleanup, Stage::Sync),
        ] {
            fail(&path, boundary, stage);
            assert_eq!(store.list(None).await, Err(Error::Unavailable));
            assert_eq!(
                authorize_issue(&store, &marked).await,
                Err(Refusal::RulesUnavailable)
            );
        }
        assert_eq!(store.list(None).await.unwrap(), std::slice::from_ref(&rule));
        assert_eq!(authorize_issue(&store, &marked).await, Ok(()));
        assert!(!disk.pending().exists());
        assert_eq!(fs::read(&disk.rules).unwrap(), primary);
    }
}

#[tokio::test]
async fn a_corrupt_primary_stays_refused_after_it_and_its_format_floor_are_deleted() {
    let disk = Disk::new();
    let store = Arc::new(disk.open());
    add(&store, &RecipientScope::Anyone {}, Effect::Block).await;
    fs::write(&disk.rules, b"{broken").unwrap();
    assert_eq!(store.list(None).await, Err(Error::Unavailable));
    fs::remove_file(&disk.rules).unwrap();
    fs::remove_file(&disk.floor).unwrap();
    assert_eq!(store.list(None).await, Err(Error::Unavailable));
    assert_eq!(
        Store::lock_issue_rules(&store, |store| store, cutoff())
            .await
            .map(drop),
        Err(Refusal::RulesUnavailable)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn pending_symlinks_are_refused_including_dangling_ones() {
    let disk = Disk::new();
    let store = disk.open();
    add(&store, &RecipientScope::Anyone {}, Effect::Allow).await;
    let primary = fs::read(&disk.rules).unwrap();
    let pending = disk.pending();
    for target in [&disk.rules, &disk.rules.with_extension("missing")] {
        std::os::unix::fs::symlink(target, &pending).unwrap();
        assert_eq!(store.list(None).await, Err(Error::Unavailable));
        assert_eq!(fs::read_link(&pending).unwrap(), *target);
        assert_eq!(fs::read(&disk.rules).unwrap(), primary);
        fs::remove_file(&pending).unwrap();
    }
}

#[tokio::test]
async fn failed_replacement_withdraws_only_reviews_for_the_visible_narrowing() {
    let disk = Disk::new();
    let store = disk.open();
    let old_recipients = RecipientScope::parse("exact", Some("Other@example.org")).unwrap();
    let old = add(&store, &old_recipients, Effect::Allow).await;
    let drain = FirstDrain::default();
    let to = ["Reader@example.org".into()];
    let query = scope(&to);
    let next_account = SendScope {
        mail_account_id: "next-account",
        ..query
    };
    let unrelated = SendScope {
        agent_id: "another-agent",
        ..next_account
    };
    let mut reviews = Vec::new();
    for query in [query, next_account, unrelated] {
        let Path::Review(review) = evaluate(&store, query, &drain).await.path else {
            panic!("expected a review for this sender and recipient");
        };
        reviews.push(review);
    }

    let anyone = RecipientScope::Anyone {};
    let computer = computer();
    let accounts = [account(next_account.mail_account_id, &[SENDER])];
    let replace = || Add {
        replaces: Some(&old.rule_id),
        effect: Effect::Block,
        ..edit(&computer, &accounts, &anyone)
    };
    fail(&disk.pending(), Boundary::Pending, Stage::Before);
    assert_eq!(
        store.add_for_settings(replace(), || true).await,
        Err(AddError::Normal(Error::Unavailable))
    );
    assert_eq!(store.list(None).await.unwrap(), std::slice::from_ref(&old));

    fail(&disk.rules, Boundary::Final, Stage::Before);
    fail(&disk.rules, Boundary::Recovery, Stage::Before);
    assert_eq!(
        store.add_for_settings(replace(), || true).await,
        Err(AddError::SaveUnconfirmed)
    );
    assert_eq!(
        store.approve(&reviews[0], cutoff()).await,
        Err(Refusal::Withdrawn)
    );
    assert_eq!(
        store.approve(&reviews[1], cutoff()).await,
        Err(Refusal::Withdrawn)
    );
    assert_eq!(store.approve(&reviews[2], cutoff()).await, Ok(()));
    let recovered = store.list(None).await.unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].effect, Effect::Block);
    assert_eq!(
        recovered[0].account.mail_account_id,
        next_account.mail_account_id
    );
}
