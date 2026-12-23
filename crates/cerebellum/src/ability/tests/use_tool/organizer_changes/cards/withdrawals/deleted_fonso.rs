//! The Fonso is deleted while one of its changes is open or under way.

use super::*;
use crate::deleted_fonso::remove_for_test;

/// The grants can't be removed here, so only the withdrawal of the opt-in can
/// end the card.
#[tokio::test]
async fn an_open_card_ends_with_its_fonso_even_if_the_grants_cannot_be_removed() {
    let rig = ready_with(|rig| {
        let grants = rig.management().ability_grants.as_mut().unwrap();
        Arc::get_mut(grants).unwrap().fail_saves();
    })
    .await;
    let (open, answer) = next_card(&rig);
    rig.expect_withdrawal();
    let delete = async {
        open.await.unwrap();
        remove_for_test(&rig.planes, AGENT).await;
    };
    let (reply, ()) = join!(rig.complete("1"), delete);
    assert_eq!(reply["outcome"], "withdrawn", "{reply}");
    let (_, on) = rig.access().unwrap();
    assert!(!on);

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
