use super::*;
use cerebellum_core::format_floor::read_mail_restriction_floor;
use cerebellum_permissions::fleet_permissions::tests::Desk;
use cortexkit_test_support::ScratchDir;

const NEW_MEMBER: &str = "00000000000000000000000000000002";

pub(super) fn marked_rig(desk: &Desk, peer: Peer, open: bool, limit: Option<usize>) -> Rig {
    marked_rig_at(
        desk,
        Arc::new(ScratchDir::new("mail-list-read")),
        peer,
        open,
        limit,
    )
}

#[tokio::test]
async fn w12_current_list_writes_mark_without_raising_the_old_format_floor() {
    let desk = Desk::new();
    membership(&desk, Some(MEMBER)).await;
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    let rig = marked_rig(&desk, peer, true, None);
    reached(|| mark_file(&rig).exists()).await;
    let path = mark_file(&rig);
    let mark: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(mark["version"], 1);
    assert_eq!(mark["membership"], MEMBER);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    assert!(!rig.files().exists());
    assert_eq!(read_mail_restriction_floor(rig.home.path()).unwrap(), None);
}

#[tokio::test]
async fn w12_pending_true_blocks_the_mark_but_unapplied_false_does_not() {
    for restricted in [true, false] {
        let desk = Desk::new();
        membership(&desk, Some(MEMBER)).await;
        let peer = Peer::default();
        peer.inventory(inventory(1, &[(A, 1, restricted)]));
        peer.access(A, access(1, 1, restricted, "here", 0));
        let rig = marked_rig(&desk, peer.clone(), true, None);
        let inventory = rig.snapshot().await.unwrap();
        let published = rig.reader.inventory.borrow().clone();
        let mark = rig.reader.mark.as_ref().unwrap();
        rig.store
            .remember_mail_list(
                &inventory,
                published.stamp,
                mark,
                published.member.as_ref().unwrap(),
            )
            .unwrap();
        assert!(!rig.files().join("limits.json").exists());
        if restricted {
            assert!(!mark_file(&rig).exists());
            let _jobs = rig.background();
            reached(|| mark_file(&rig).exists()).await;
            assert_eq!(rig.saved()["decisions"][0]["restricted"], true);
        } else {
            assert!(mark_file(&rig).exists());
            peer.inventory(offline(2, &[]));
            live_reply(&peer, A, Reply::HubNotReady);
            live_reply(&peer, B, Reply::HubNotReady);
            assert_eq!(rig.result(A).await.err(), Some(UNKNOWN));
            assert!(rig.result(B).await.is_ok());
            assert!(!rig.files().join("limits.json").exists());
        }
    }
}

#[tokio::test]
async fn w17_first_book_requires_another_list_on_a_quiet_watch() {
    let desk = Desk::new();
    let peer = Peer::default();
    peer.inventory(inventory(1, &[]));
    let rig = marked_rig(&desk, peer.clone(), true, None);
    rig.snapshot().await.unwrap();
    assert_eq!(peer.count(RESTRICTIONS), 1);
    assert!(!mark_file(&rig).exists());

    let later = Arc::new(Notify::new());
    peer.0.lock().unwrap().default_inventory = Some(Reply::Held(later.clone(), inventory(2, &[])));
    membership(&desk, Some(MEMBER)).await;
    reached(|| peer.count(RESTRICTIONS) == 2).await;
    assert!(!mark_file(&rig).exists());
    later.notify_one();
    reached(|| mark_file(&rig).exists()).await;
    assert_eq!(peer.count(RESTRICTIONS), 2);
}

#[tokio::test]
async fn w18_membership_change_during_list_cannot_write_a_mark() {
    for next in [NEW_MEMBER, MEMBER] {
        let desk = Desk::new();
        membership(&desk, Some(MEMBER)).await;
        let peer = Peer::default();
        let first = Arc::new(Notify::new());
        let later = Arc::new(Notify::new());
        peer.0.lock().unwrap().inventory.extend([
            (json!({}), Reply::Held(first.clone(), inventory(1, &[]))),
            (json!({}), Reply::Held(later.clone(), inventory(2, &[]))),
        ]);
        let rig = marked_rig(&desk, peer.clone(), true, None);
        reached(|| peer.count(RESTRICTIONS) == 1).await;

        membership(&desk, None).await;
        membership(&desk, Some(next)).await;
        first.notify_one();
        reached(|| peer.count(RESTRICTIONS) == 2).await;
        assert!(!mark_file(&rig).exists());
        later.notify_one();
        reached(|| mark_file(&rig).exists()).await;
    }
}

/// After a change of group the register can still answer for the last group, or
/// name none. Such a list says nothing about the limits of the present group.
#[tokio::test(start_paused = true)]
async fn w21_a_list_of_another_group_writes_no_mark_and_is_read_again() {
    for earlier in [json!("fleet-before"), Value::Null] {
        let desk = Desk::new();
        membership(&desk, Some(MEMBER)).await;
        let peer = Peer::default();
        let mut list = inventory(1, &[]);
        if earlier.is_null() {
            list.as_object_mut().unwrap().remove("fleet_id");
        } else {
            list["fleet_id"] = earlier;
        }
        peer.inventory(list);
        let rig = marked_rig(&desk, peer.clone(), true, None);
        rig.snapshot().await.unwrap();
        let before = peer.count(RESTRICTIONS);
        sleep(RETRY_DELAY - Duration::from_secs(1)).await;
        assert_eq!(peer.count(RESTRICTIONS), before);
        assert!(!mark_file(&rig).exists());

        peer.inventory(inventory(1, &[]));
        sleep(Duration::from_secs(2)).await;
        reached(|| mark_file(&rig).exists()).await;
        assert_eq!(peer.count(RESTRICTIONS), before + 1);
    }
}

#[test]
fn pages_of_two_groups_are_not_one_list() {
    use cerebellum_permissions::ability_grants::mail_limit::replies::{InventoryPages, Page};
    let mut first = inventory(1, &[(A, 1, true)]);
    first["next_cursor"] = json!("more");
    for (state, unusable) in [("current", false), ("offline", true)] {
        first["sync_state"] = json!(state);
        let mut second = inventory(1, &[(B, 1, true)]);
        second["sync_state"] = json!(state);
        second["fleet_id"] = json!("fleet-before");
        let mut pages = InventoryPages::new(Some(1)).unwrap();
        assert!(matches!(pages.push(first.clone()), Page::Next(_)));
        match pages.push(second) {
            Page::Changed => assert!(!unusable),
            Page::Unusable => assert!(unusable),
            _ => panic!("{state}: taken as one list"),
        }
    }
    for (name, is_offline) in [("shared", false), ("offline", true)] {
        match InventoryPages::new(None)
            .unwrap()
            .push(recorded_result(name))
        {
            Page::Complete(list) => assert_eq!(list.offline(), is_offline, "{name}"),
            _ => panic!("{name} isn't read"),
        }
    }
    let mut unreadable = inventory(1, &[]);
    unreadable["fleet_id"] = json!(7);
    assert!(matches!(
        InventoryPages::new(None).unwrap().push(unreadable),
        Page::Unusable
    ));
}
