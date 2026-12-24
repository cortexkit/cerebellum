//! The Fonso is deleted while one of its changes is open or under way.

use super::*;
use crate::deleted_fonso::remove_for_test;

/// The grants stay on disk here. They don't count any more, and the opt-in is
/// withdrawn all the same.
#[tokio::test]
async fn an_open_card_ends_with_its_fonso_even_if_the_grants_cannot_be_removed() {
    let rig = ready_with(|rig| {
        let grants = rig.management().ability_grants.as_mut().unwrap();
        Arc::get_mut(grants).unwrap().fail_saves();
    })
    .await;
    let (row, on) = rig.access().unwrap();
    assert!(on);
    let (open, answer) = next_card(&rig);
    rig.expect_withdrawal();
    let delete = async {
        open.await.unwrap();
        remove_for_test(&rig.planes, AGENT).await;
    };
    let (reply, ()) = join!(rig.complete("1"), delete);
    assert_eq!(reply["outcome"], "withdrawn", "{reply}");
    assert!(rig.access().is_none());
    // What is loaded holds the store's lock, which the last call below needs.
    let changes = rig.changes().load(|| true).unwrap();
    assert!(matches!(changes.live_opt_in(&row), Ok(None)));
    drop(changes);

    let card = rig.cards().pop().unwrap();
    answer.send(chosen(&card, "always")).unwrap();
    rig.card_is_withdrawn().await;
    rig.assert_not_sent().await;
    assert!(rig.rules().is_empty());
    rig.assert_refused("1", "writes_not_allowed").await;
}

#[tokio::test]
async fn a_change_that_the_helper_already_has_is_waited_for_and_adds_no_standing_approval() {
    for by_rule in [true, false] {
        let rig = ready().await;
        if by_rule {
            rig.save_complete_rule();
        }
        let HeldApply { arrived, release } = rig.hold_apply();
        let delete = async {
            arrived.await.unwrap();
            let removal = remove_for_test(&rig.planes, AGENT);
            tokio::pin!(removal);
            // Shorter than a withdrawal waits at most.
            let early = tokio::time::timeout(Duration::from_millis(250), &mut removal).await;
            assert!(early.is_err(), "it didn't wait for the change");
            assert!(rig.access().is_none());
            assert!(rig.rules().is_empty());
            release.send(()).unwrap();
            removal.await;
        };
        let change = async {
            if by_rule {
                rig.complete("1").await
            } else {
                rig.complete_answered("1", "always").await.1
            }
        };
        let (reply, ()) = join!(change, delete);
        assert_eq!(reply["result"]["status"], "done", "{reply}");
        if !by_rule {
            assert!(said(&reply).ends_with(NOT_SAVED), "{reply}");
        }
        assert!(rig.rules().is_empty());
        assert_eq!(rig.applies().len(), 1);
        rig.assert_refused("1", "writes_not_allowed").await;
    }
}

/// The approval allows nothing any more. Permissions still names it, because a
/// change that it allowed can still be saved.
#[tokio::test]
async fn permissions_lists_a_removed_approval_until_its_running_change_has_ended() {
    for deleted in [false, true] {
        let rig = ready().await;
        let rule = rig.save_complete_rule();
        let listed = async || {
            let params = json!({"agent_id": AGENT});
            rig.operate(PERMISSIONS, "permissions.list", params, false)
                .await
        };
        let before = listed().await;
        assert_eq!(before["grants"][0]["id"], json!(rule.id), "{before}");
        let HeldApply { arrived, release } = rig.hold_apply();
        let withdraw = async {
            arrived.await.unwrap();
            // Both end while the change is still held.
            if deleted {
                remove_for_test(&rig.planes, AGENT).await;
            } else {
                let params = json!({"agent_id": AGENT, "ability": REMINDERS});
                let method = "ability_access.revoke";
                let reply = rig.operate(SETTINGS, method, params, false).await;
                assert_eq!(reply, unconfirmed_withdrawal());
            }
            assert!(rig.rules().is_empty());
            assert_eq!(listed().await, before, "deleted: {deleted}");
            release.send(()).unwrap();
        };
        let (reply, ()) = join!(rig.complete("1"), withdraw);
        assert_eq!(reply["result"]["status"], "done", "{reply}");
        assert_eq!(listed().await, json!({"grants": []}), "deleted: {deleted}");
    }
}
