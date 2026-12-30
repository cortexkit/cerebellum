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

/// What the save of a card's answer gets.
async fn add_locked(store: &Store, add: Add<'_>) -> Result<Vec<Rule>, AddError> {
    let mut state = store.state.lock().await;
    store.add_locked(&mut state, add, || true)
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
async fn an_interrupted_add_recovers_the_older_rules_over_either_primary_image() {
    for stage in [Stage::Before, Stage::Sync] {
        let disk = Disk::new();
        let store = disk.open();
        let old = add(&store, &RecipientScope::Anyone {}, Effect::Block).await;
        let unrelated = add_for(&store, "another-agent").await;
        let older = [old, unrelated];
        let recipients = RecipientScope::parse("exact", Some("Reader@example.org")).unwrap();
        let accounts = [account("next-account", &["Next@example.test", SENDER])];
        fail(&disk.rules, Boundary::Final, stage);
        fail(&disk.rules, Boundary::Recovery, Stage::Before);
        assert_eq!(
            add_locked(&store, edit(&computer(), &accounts, &recipients)).await,
            Err(AddError::SaveUnconfirmed)
        );
        assert_eq!(disk_rows(&disk.pending()), older);
        let primary = disk_rows(&disk.rules);
        assert_eq!(primary[..2], older);
        assert_eq!(primary.len(), if stage == Stage::Before { 2 } else { 3 });

        if stage == Stage::Before {
            assert_eq!(store.list(None).await.unwrap(), older);
        } else {
            drop(store);
            assert_eq!(disk.open().list(None).await.unwrap(), older);
        }
        assert!(!disk.pending().exists());
        assert_eq!(disk_rows(&disk.rules), older);
        assert_eq!(disk.open().list(None).await.unwrap(), older);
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
        add_locked(&store, edit()).await,
        Err(AddError::Normal(Error::Unavailable))
    );
    assert!(!disk.pending().exists());
    assert!(!disk.floor.exists());
    assert!(disk_rows(&disk.rules).is_empty());
    drop(store);

    let store = disk.open();
    fail(&disk.pending(), Boundary::Pending, Stage::Before);
    assert_eq!(
        add_locked(&store, edit()).await,
        Err(AddError::Normal(Error::Unavailable))
    );
    assert!(!disk.pending().exists());
    assert_eq!(read_floors(&disk.floor).unwrap().get(FORMAT.name), Some(&1));

    fail(&disk.pending(), Boundary::Pending, Stage::Sync);
    assert_eq!(
        add_locked(&store, edit()).await,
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
    let next = || edit(&computer, &accounts, &anyone);
    let fail_restore = || {
        fail(&disk.pending(), Boundary::Rearm, Stage::Before);
        fail(&disk.rules, Boundary::Recovery, Stage::Before);
    };
    fail(&disk.pending(), Boundary::Cleanup, Stage::Sync);
    fail_restore();
    assert_eq!(
        add_locked(&store, next()).await,
        Err(AddError::SaveUnconfirmed)
    );
    assert!(!disk.pending().exists());
    let final_rows = disk_rows(&disk.rules);
    assert_eq!(final_rows.len(), 2);
    assert_eq!(final_rows[1].effect, Effect::Allow);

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
        add_locked(&store, next()).await,
        Err(AddError::Normal(Error::Unavailable))
    );
    assert_eq!(disk_rows(&disk.rules), final_rows);
    assert_eq!(store.list(None).await.unwrap(), std::slice::from_ref(&old));
    assert_eq!(
        disk.open().list(None).await.unwrap(),
        std::slice::from_ref(&old)
    );
    let added = add_locked(&store, next()).await.unwrap();
    assert_eq!(
        disk.open().list(None).await.unwrap(),
        [&[old][..], &added].concat()
    );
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
            .add(
                edit(
                    &computer(),
                    &[account(ACCOUNT, &[SENDER])],
                    &RecipientScope::Anyone {}
                ),
                || false
            )
            .await,
        Err(Error::Stopped)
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
        br#"{"version":3,"rules":[]}"#,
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
