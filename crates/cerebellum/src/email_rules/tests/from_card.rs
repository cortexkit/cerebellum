use super::*;
use crate::email_rules::from_card::NotSaved;

fn scope(recipients: &[String]) -> SendScope<'_> {
    SendScope {
        agent_id: "agent-alf",
        mail_account_id: ACCOUNT,
        sender: SENDER,
        recipients,
    }
}

async fn save(
    store: &Store,
    recipients: &[String],
    evaluation: &Evaluation,
    drain: &FirstDrain,
    live: bool,
) -> Result<(String, bool), NotSaved> {
    let rules = store.lock_commit_rules(cutoff()).await.unwrap();
    let saved = store
        .save_from_card(
            rules,
            scope(recipients),
            evaluation,
            Some(&computer()),
            drain,
            || live,
        )
        .await?;
    Ok((saved.id, saved.created))
}

/// A card is filed although the rule is there, when revocations from other
/// devices haven't been applied yet.
#[tokio::test(start_paused = true)]
async fn the_same_rule_is_used_again_and_not_saved_twice() {
    let store = Store::default();
    let zoe = ["zoe@example.org".to_owned()];
    let recipients = RecipientScope::parse("exact", Some("zoe@EXAMPLE.org")).unwrap();
    let there = store
        .add(
            edit(&computer(), &[account(ACCOUNT, &[SENDER])], &recipients),
            || true,
        )
        .await
        .unwrap();
    let behind = FirstDrain::default();
    behind.begin();
    let evaluation = evaluate(&store, scope(&zoe), &behind).await;
    assert!(matches!(evaluation.path, Path::Review(_)));

    let ready = FirstDrain::default();
    assert_eq!(
        save(&store, &zoe, &evaluation, &ready, true).await,
        Ok((there[0].rule_id.clone(), false))
    );
    assert_eq!(store.list(None).await.unwrap(), there);
    // The answer is spent.
    assert_eq!(
        save(&store, &zoe, &evaluation, &ready, true).await,
        Err(NotSaved::Refused(Refusal::Withdrawn))
    );
}

/// The signed permission is taken in without the lock of the rules, so nothing else may
/// use this answer meanwhile, and no rule is written for it.
#[tokio::test]
async fn an_accepted_signed_answer_closes_its_review_and_writes_no_rule() {
    let zoe = ["zoe@example.org".to_owned()];
    let ready = FirstDrain::default();
    let busy = FirstDrain::default();
    busy.begin();
    let withdrawn = || Err(NotSaved::Refused(Refusal::Withdrawn));
    for (drain, live, first) in [
        (&ready, true, Ok(())),
        (&ready, false, Err(NotSaved::Stopped)),
        (&busy, true, withdrawn()),
    ] {
        let store = Store::default();
        let evaluation = evaluate(&store, scope(&zoe), &ready).await;
        let accept = async |drain, live| {
            let rules = store.lock_commit_rules(cutoff()).await.unwrap();
            let here = computer();
            let here = Some(&here);
            Store::accept_signed_from_card(
                rules,
                scope(&zoe),
                &evaluation,
                here,
                drain,
                None,
                || live,
            )
        };
        assert_eq!(accept(drain, live).await, first);
        if first != withdrawn() {
            assert_eq!(accept(&ready, true).await, withdrawn(), "it's spent");
        }
        let saved = save(&store, &zoe, &evaluation, &ready, true).await;
        assert_eq!(saved.is_ok(), first == withdrawn());
        let rules = store.list(None).await.unwrap().len();
        assert_eq!(rules, usize::from(first == withdrawn()));
    }
}

/// A rule that differs in one part doesn't cover the email, so relying on it
/// would tell the person that something was saved that isn't there.
#[tokio::test]
async fn a_rule_that_differs_in_one_part_is_not_taken_for_the_one_on_the_card() {
    let zoe = ["zoe@example.org".to_owned()];
    let exact = |address| RecipientScope::parse("exact", Some(address)).unwrap();
    let to_zoe = exact("zoe@example.org");
    let to_ada = exact("ada@example.org");
    let here = computer();
    let elsewhere = ComputerId::from_connected_devices_self("0".repeat(32)).unwrap();
    let own = [account(ACCOUNT, &[SENDER])];
    let other_account = [account("mail-2", &[SENDER])];
    let other_sender = [account(ACCOUNT, &["work@example.test"])];
    for (part, rule) in [
        (
            "agent",
            Add {
                agent_id: "agent-other",
                ..edit(&here, &own, &to_zoe)
            },
        ),
        ("computer", edit(&elsewhere, &own, &to_zoe)),
        ("account", edit(&here, &other_account, &to_zoe)),
        ("sender", edit(&here, &other_sender, &to_zoe)),
        ("recipient", edit(&here, &own, &to_ada)),
    ] {
        let store = Store::default();
        let there = store.add(rule, || true).await.unwrap();
        let ready = FirstDrain::default();
        let evaluation = evaluate(&store, scope(&zoe), &ready).await;
        let (id, created) = save(&store, &zoe, &evaluation, &ready, true).await.unwrap();
        assert!(created, "{part}");
        assert_ne!(id, there[0].rule_id, "{part}");
        assert_eq!(store.list(None).await.unwrap().len(), 2, "{part}");
    }
}

#[tokio::test]
async fn nothing_is_saved_while_a_revocation_is_processed_or_after_the_call_ended() {
    let zoe = ["zoe@example.org".to_owned()];
    let ready = FirstDrain::default();
    let busy = FirstDrain::default();
    busy.begin();
    for (drain, live, why) in [
        (&busy, true, NotSaved::Refused(Refusal::Withdrawn)),
        (&ready, false, NotSaved::Stopped),
    ] {
        let store = Store::default();
        let evaluation = evaluate(&store, scope(&zoe), &ready).await;
        assert_eq!(save(&store, &zoe, &evaluation, drain, live).await, Err(why));
        assert!(store.list(None).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_saved_rule_withdraws_the_other_open_cards_of_its_account() {
    let store = Store::default();
    let ready = FirstDrain::default();
    let (zoe, ada) = (["zoe@example.org".to_owned()], ["ada@example.org".into()]);
    let answered = evaluate(&store, scope(&zoe), &ready).await;
    let other = evaluate(&store, scope(&ada), &ready).await;
    assert!(save(&store, &zoe, &answered, &ready, true).await.is_ok());
    assert_eq!(
        save(&store, &ada, &other, &ready, true).await,
        Err(NotSaved::Refused(Refusal::Withdrawn))
    );
    assert_eq!(store.list(None).await.unwrap().len(), 1);
}

#[tokio::test]
async fn several_recipients_never_become_a_rule() {
    let store = Store::default();
    let ready = FirstDrain::default();
    let both = ["zoe@example.org".to_owned(), "ada@example.org".to_owned()];
    let evaluation = evaluate(&store, scope(&both), &ready).await;
    let rules = store.lock_commit_rules(cutoff()).await.unwrap();
    assert!(!store.can_save_from_card(&rules, scope(&both), &computer(), Some(&computer())));
    drop(rules);
    assert_eq!(
        save(&store, &both, &evaluation, &ready, true).await,
        Err(NotSaved::Failed)
    );
    assert!(store.list(None).await.unwrap().is_empty());
}

/// The first save creates the folder and the file.
#[tokio::test]
async fn a_store_without_a_folder_can_be_offered_and_saved_to() {
    let disk = Disk::new();
    let store = disk.open();
    let ready = FirstDrain::default();
    let zoe = ["zoe@example.org".to_owned()];
    let evaluation = evaluate(&store, scope(&zoe), &ready).await;
    let rules = store.lock_commit_rules(cutoff()).await.unwrap();
    assert!(store.can_save_from_card(&rules, scope(&zoe), &computer(), Some(&computer())));
    drop(rules);
    assert!(save(&store, &zoe, &evaluation, &ready, true).await.is_ok());
}

/// The card was filed before the "Don't allow" was there.
#[tokio::test]
async fn a_block_in_other_capital_letters_keeps_the_rule_from_being_offered_and_saved() {
    let store = Store::default();
    let ready = FirstDrain::default();
    let zoe = ["zoe@example.org".to_owned()];
    let evaluation = evaluate(&store, scope(&zoe), &ready).await;
    let offered = || async {
        let rules = store.lock_commit_rules(cutoff()).await.unwrap();
        let here = computer();
        store.can_save_from_card(&rules, scope(&zoe), &here, Some(&here))
    };
    assert!(offered().await);
    let block = RecipientScope::parse("exact", Some("Zoe@example.org")).unwrap();
    add(&store, &block, Effect::Block).await;
    assert!(!offered().await);
    assert_eq!(
        save(&store, &zoe, &evaluation, &ready, true).await,
        Err(NotSaved::Refused(Refusal::Blocked))
    );
    assert_eq!(store.list(None).await.unwrap().len(), 1);
}
