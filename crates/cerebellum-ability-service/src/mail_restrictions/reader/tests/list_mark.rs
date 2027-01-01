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
