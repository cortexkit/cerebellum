use super::*;
use super::{
    confirmations::reached,
    list_mark::{mark_file, marked_rig_at, membership, MEMBER},
    offline::{live_reply, offline},
};
use crate::{
    ability::CommandHarness,
    ability_use::host_command::mail::tests::{Fake, Step, Step::*},
    journal::call_records::{
        CallRecordError, CallRecordStorage, CallRecords, InMemoryCallRecordStorage,
    },
    test_support::HANG_GUARD,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const OWNER: &str = CommandHarness::OWNER;
const HARDWARE: &str = "synthetic-hardware";

#[derive(Clone, Default)]
pub(super) struct TerminalFailure {
    bytes: InMemoryCallRecordStorage,
    pub(super) fail: Arc<AtomicBool>,
    pub(super) rejected: Arc<AtomicUsize>,
}

impl CallRecordStorage for TerminalFailure {
    fn load(&self) -> Result<Option<Vec<u8>>, CallRecordError> {
        self.bytes.load()
    }

    fn append(&self, bytes: &[u8]) -> Result<(), CallRecordError> {
        if self.fail.load(Ordering::Acquire) {
            self.rejected.fetch_add(1, Ordering::AcqRel);
            Err(CallRecordError::WriteFailed(
                "synthetic terminal write failure".into(),
            ))
        } else {
            self.bytes.append(bytes)
        }
    }

    fn replace(&self, bytes: &[u8]) -> Result<(), CallRecordError> {
        self.bytes.replace(bytes)
    }
}

async fn confirm(rig: &Rig, owner: &str) {
    let stamp = *rig.reader.lease.borrow();
    rig.reader.confirm_owner(stamp, owner, cutoff()).await;
}

#[tokio::test]
async fn mail_command_k6_native_return_and_the_exact_terminal_write_both_matter() {
    for (key, fail_write) in [
        (Some("terminal-saved"), false),
        (Some("terminal-failed"), true),
        (None, false),
    ] {
        let peer = Peer::default();
        let rig = rig(&peer);
        let mut fake = Fake::default();
        let reached = Arc::new(Notify::new());
        let (resume, wait) = std::sync::mpsc::channel::<()>();
        let wait = Mutex::new(Some(wait));
        let entered = reached.clone();
        fake.after_issue = Some(Arc::new(move |step| {
            if step == Save {
                entered.notify_one();
                wait.lock()
                    .unwrap()
                    .take()
                    .unwrap()
                    .recv_timeout(HANG_GUARD)
                    .unwrap();
            }
            None
        }));
        let mut call = call(&rig, &fake);
        let records = TerminalFailure::default();
        call.use_records(CallRecords::open(
            Box::new(records.clone()),
            crate::wall_clock_ms(),
        ));
        let (writer, mut outgoing) = call.start("create_draft", key).await;
        timeout_at(Instant::now() + HANG_GUARD, reached.notified())
            .await
            .unwrap();
        records.fail.store(fail_write, Ordering::Release);
        peer.inventory(inventory(2, &[(C, 1, true), (OWNER, 1, true)]));
        for owner in [C, OWNER] {
            peer.access(owner, access(2, 1, true, "here", 0));
            peer.0.lock().unwrap().ack.insert(
                owner.into(),
                Reply::Body(json!({"acked":true,"restriction_revision":"1"})),
            );
        }
        rig.refresh(Update::MarkerChanged).await.unwrap();
        rig.persist();
        let body = if key.is_some() {
            call.cancel(&writer).await;
            let body = timeout_at(
                Instant::now() + HANG_GUARD,
                CommandHarness::receive(&mut outgoing),
            )
            .await
            .unwrap();
            assert_eq!(body["result"]["status"], "uncertain", "{body}");
            assert_eq!(call.admitted().command_write_for_test(), Some(!fail_write));
            Some(body)
        } else {
            None
        };
        confirm(&rig, C).await;
        confirm(&rig, OWNER).await;
        assert_eq!(peer.count(ACK), 1, "only the other owner is drained");
        resume.send(()).unwrap();
        if let Some(body) = body {
            assert_eq!(body["effect_status"], "effect_indeterminate");
        }
        if key.is_none() {
            assert_eq!(
                timeout_at(cutoff(), CommandHarness::receive(&mut outgoing))
                    .await
                    .unwrap()["result"]["status"],
                "created"
            );
        }
        timeout_at(cutoff(), async {
            while call.admitted().flights_for_test() != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "{key:?}: {} holds; write {:?}; {} rejected appends",
                call.admitted().flights_for_test(),
                call.admitted().command_write_for_test(),
                records.rejected.load(Ordering::Acquire)
            )
        });
        if fail_write {
            // Readable started bytes and an available writer are not evidence
            // that the terminal write of this call succeeded.
            assert!(records.bytes.contents().is_some());
            records.fail.store(false, Ordering::Release);
            confirm(&rig, OWNER).await;
            assert_eq!(peer.count(ACK), 1);
        } else {
            timeout_at(cutoff(), async {
                while peer.count(ACK) != 2 {
                    confirm(&rig, OWNER).await;
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        }
    }
}

#[tokio::test]
async fn mail_command_k6_planes_report_a_failed_record_open_until_the_next_process() {
    let home = Arc::new(ScratchDir::new("mail-record-open"));
    let path = home.path().join("records.jsonl");
    std::fs::write(&path, b"not a call records file\n").unwrap();
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(OWNER, 1, true)]));
    peer.access(OWNER, access(1, 1, true, "here", 0));
    peer.0.lock().unwrap().ack.insert(
        OWNER.into(),
        Reply::Body(json!({"acked":true,"restriction_revision":"1"})),
    );
    let start = || {
        let store = Arc::new(AbilityGrants::at_data_home(
            home.path(),
            Some(HARDWARE.into()),
        ));
        let planes = crate::Planes::with_mail_records_at_for_test(store.clone(), path.clone());
        let rig = Rig::attach(home.clone(), store, peer.clone(), Some(ID), None);
        (planes, rig)
    };
    let (planes, rig) = start();
    assert!(!planes.calls.opened_without_error());
    assert_eq!(rig.result(OWNER).await.err(), Some(LIMITED));
    rig.persist();
    confirm(&rig, OWNER).await;
    assert_eq!(peer.count(ACK), 0);
    std::fs::remove_file(&path).unwrap();
    peer.inventory(inventory(2, &[(OWNER, 2, false)]));
    peer.access(OWNER, access(2, 2, false, "here", 0));
    rig.refresh(Update::MarkerChanged).await.unwrap();
    assert_eq!(rig.result(OWNER).await.err(), Some(LIMITED));
    assert_eq!(rig.saved()["decisions"][0]["restricted"], true);
    drop((rig, planes));
    let (planes, rig) = start();
    assert!(planes.calls.opened_without_error());
    peer.0.lock().unwrap().ack.insert(
        OWNER.into(),
        Reply::Body(json!({"acked":true,"restriction_revision":"2"})),
    );
    let writer = tokio::spawn({
        let reader = rig.reader.clone();
        async move { reader.drive_writer().await }
    });
    assert!(rig.result(OWNER).await.is_ok());
    confirm(&rig, OWNER).await;
    assert_eq!(peer.count(ACK), 1);
    writer.abort();
    let _ = writer.await;
}

#[tokio::test]
async fn mail_command_k6_a_make_without_a_final_save_still_needs_its_terminal_write() {
    let peer = Peer::default();
    let rig = rig(&peer);
    let mut fake = Fake::default();
    let records = TerminalFailure::default();
    let fail = records.fail.clone();
    let store = rig.store.clone();
    when(&mut fake, Make, move || {
        fail.store(true, Ordering::Release);
        store.observe_mail_limit(OWNER, NonZeroU64::MIN).unwrap();
    });
    let mut call = call(&rig, &fake);
    call.use_records(CallRecords::open(
        Box::new(records.clone()),
        crate::wall_clock_ms(),
    ));
    let body = call.call("create_draft", Some("only-made")).await;
    assert_eq!(body["outcome"], LIMITED.code(), "{body}");
    assert_eq!(body["residual_message"], true);
    assert!(fake.steps().contains(&Make));
    assert!(!fake.steps().contains(&Save));

    peer.inventory(inventory(2, &[(OWNER, 1, true)]));
    peer.access(OWNER, access(2, 1, true, "here", 0));
    peer.0.lock().unwrap().ack.insert(
        OWNER.into(),
        Reply::Body(json!({"acked":true,"restriction_revision":"1"})),
    );
    rig.refresh(Update::MarkerChanged).await.unwrap();
    rig.persist();
    timeout_at(cutoff(), async {
        while call.admitted().flights_for_test() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "{} holds; write {:?}; {} rejected appends",
            call.admitted().flights_for_test(),
            call.admitted().command_write_for_test(),
            records.rejected.load(Ordering::Acquire)
        )
    });
    assert_eq!(call.admitted().command_write_for_test(), Some(false));
    assert_eq!(records.rejected.load(Ordering::Acquire), 1);
    records.fail.store(false, Ordering::Release);
    confirm(&rig, OWNER).await;
    assert_eq!(peer.count(ACK), 0);
}

fn rig(peer: &Peer) -> Rig {
    let home = Arc::new(ScratchDir::new("mail-commands"));
    let setup = AbilityGrants::at_data_home(home.path(), Some(HARDWARE.into()));
    for owner in [OWNER, B] {
        CommandHarness::save_existing(&setup, owner);
        peer.access(owner, access(1, 0, false, "here", 0));
    }
    drop(setup);
    peer.inventory(inventory(1, &[]));
    Rig::at_home(home, peer.clone(), true, Some(ID), None, true)
}

fn call(rig: &Rig, fake: &Fake) -> CommandHarness {
    CommandHarness::new(rig.store.clone(), fake, OWNER)
}

fn when(fake: &mut Fake, stage: Step, change: impl Fn() + std::marker::Send + Sync + 'static) {
    fake.hook = Some(Arc::new(move |step| {
        if step == stage {
            change();
        }
        None
    }));
}

async fn marked_command(desk: &crate::fleet_permissions::tests::Desk, peer: &Peer) -> Rig {
    membership(desk, Some(MEMBER)).await;
    let home = Arc::new(ScratchDir::new("ordinary-mail-command"));
    let setup = AbilityGrants::at_data_home(home.path(), Some("hardware".into()));
    CommandHarness::save_existing(&setup, OWNER);
    drop(setup);
    peer.inventory(inventory(1, &[]));
    peer.access(OWNER, access(1, 0, false, "here", 0));
    let rig = marked_rig_at(desk, home, peer.clone(), true, None);
    reached(|| mark_file(&rig).exists()).await;
    rig
}

#[tokio::test]
async fn w1_marked_draft_and_send_do_not_wait_for_the_live_answer_on_either_watch() {
    for closed in [false, true] {
        for (action, event, status) in [("create_draft", Save, "created"), ("send", Send, "sent")] {
            let desk = crate::fleet_permissions::tests::Desk::new();
            let peer = Peer::default();
            let rig = marked_command(&desk, &peer).await;
            let fake = Fake::sole_owner();
            let command = call(&rig, &fake);
            command.allow_send().await;
            peer.inventory(offline(2, &[]));
            live_reply(&peer, OWNER, Reply::Silent);
            if closed {
                rig.lease.update(Update::Closed);
            }
            let began = Instant::now();
            let reply = command.call(action, Some("offline-command")).await;
            assert_eq!(reply["result"]["status"], status, "{reply}");
            assert!(fake.steps().contains(&event));
            // The command runs on real threads. Waiting for the live answer would
            // take 19 seconds, so a slow machine has room here.
            assert!(
                began.elapsed() < Duration::from_secs(5),
                "{action}: {reply}"
            );
        }
    }
}

#[tokio::test]
async fn w16_reopened_watch_after_offline_draft_keeps_the_c10_receipt() {
    let mut baseline = None;
    for without_hub in [false, true] {
        let desk = crate::fleet_permissions::tests::Desk::new();
        let peer = Peer::default();
        let rig = marked_command(&desk, &peer).await;
        let mut fake = Fake::sole_owner();
        let lease = rig.lease.0.clone();
        let endpoint = peer.clone();
        fake.after_issue = Some(Arc::new(move |step| {
            assert_eq!(step, Save);
            endpoint.inventory(inventory(3, &[]));
            endpoint.access(OWNER, access(3, 0, false, "here", 0));
            lease.update(if without_hub {
                Update::Opened
            } else {
                Update::MarkerChanged
            });
            None
        }));
        let command = call(&rig, &fake);
        command.allow_send().await;
        if without_hub {
            peer.inventory(offline(2, &[]));
            live_reply(&peer, OWNER, Reply::Silent);
            rig.lease.update(Update::Closed);
        }
        let reply = command.call("create_draft", Some("c10-receipt")).await;
        assert_eq!(fake.steps().iter().filter(|&&step| step == Save).count(), 1);
        assert_eq!(reply["result"], json!({"status":"created"}), "{reply}");
        assert_eq!(reply["message"], "The draft was created.");
        assert!(reply.get("retryable").is_none());
        if let Some(baseline) = &baseline {
            assert_eq!(&reply, baseline);
        } else {
            baseline = Some(reply);
        }
    }
}

#[tokio::test]
async fn mail_command_c6_marker_refresh_stops_at_the_temporary_signature() {
    for (stage, continues) in [
        (Make, true),
        (ReadBack, true),
        (MakeSignature, false),
        (SetSignature, false),
    ] {
        let peer = Peer::default();
        let rig = rig(&peer);
        let mut fake = Fake::default();
        let lease = Lease(rig.lease.0.clone());
        when(&mut fake, stage, move || {
            lease.update(Update::MarkerChanged)
        });
        let body = call(&rig, &fake).call("create_draft", None).await;
        let steps = fake.steps();
        if continues {
            assert_eq!(body["result"]["status"], "created", "{stage:?}: {body}");
            assert!(steps.contains(&Save));
            assert_eq!(peer.count(RESTRICTIONS), 2);
        } else {
            assert_eq!(body["outcome"], UNKNOWN.code(), "{stage:?}: {body}");
            assert_eq!(body["residual_message"], true);
            assert!(body.get("retryable").is_none());
            assert!(
                steps.ends_with(&[stage, DeleteSignature, ListAgain]),
                "{steps:?}"
            );
            assert_eq!(peer.count(ACCESS), 2, "no registry wait while text exists");
        }
    }
}

#[tokio::test]
async fn mail_command_o5_a_stalled_owner_yields_the_text_lock_and_does_not_delay_confirmation() {
    for (stage, holds_text_lock) in [(Accounts, false), (Make, true)] {
        let peer = Peer::default();
        let rig = rig(&peer);
        peer.inventory(inventory(1, &[(C, 1, true)]));
        peer.access(C, access(1, 1, true, "here", 0));
        peer.0.lock().unwrap().ack.insert(
            C.into(),
            Reply::Body(json!({"acked":true,"restriction_revision":"1"})),
        );
        rig.refresh(Update::MarkerChanged).await.unwrap();
        rig.persist();

        let mut fake_a = Fake::default();
        let stunned = Arc::new(Notify::new());
        let called = Arc::clone(&stunned);
        let resume = Arc::new(Notify::new());
        let held = Arc::clone(&resume);
        let script = peer.clone();
        let lease = Lease(rig.lease.0.clone());
        when(&mut fake_a, stage, move || {
            script.0.lock().unwrap().access.insert(
                OWNER.into(),
                Reply::Held(held.clone(), access(1, 0, false, "here", 0)),
            );
            if holds_text_lock {
                lease.update(Update::MarkerChanged);
            }
            called.notify_one();
        });
        let mut fake_b = Fake::default();
        fake_b.share_text_lock_with(&fake_a);
        let a = call(&rig, &fake_a);
        let a = tokio::spawn(async move { a.call("create_draft", None).await });
        timeout_at(Instant::now() + HANG_GUARD, stunned.notified())
            .await
            .unwrap();
        let began = Instant::now();
        let b = CommandHarness::new(rig.store.clone(), &fake_b, B);
        let stamp = *rig.reader.lease.borrow();
        rig.reader.confirm_owner(stamp, C, cutoff()).await;
        assert_eq!(peer.count(ACK), 1);
        let b = timeout_at(began + Duration::from_secs(3), b.call("create_draft", None))
            .await
            .unwrap();
        assert_eq!(b["result"]["status"], "created", "{b}");
        if holds_text_lock {
            let a = timeout_at(began + Duration::from_secs(3), a)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(a["outcome"], UNKNOWN.code(), "{a}");
            assert_eq!(a["residual_message"], true);
        } else {
            assert!(!a.is_finished());
            peer.access(OWNER, access(1, 0, false, "here", 0));
            resume.notify_one();
            let a = timeout_at(cutoff(), a).await.unwrap().unwrap();
            assert_eq!(a["result"]["status"], "created", "{a}");
        }
    }
}

#[tokio::test]
async fn mail_command_o1_only_its_own_saved_limit_stops_the_final_event() {
    for (action, stage, success) in [("create_draft", Save, "created"), ("send", Send, "sent")] {
        for owner in [B, OWNER] {
            let peer = Peer::default();
            let rig = rig(&peer);
            let mut fake = Fake::default();
            let store = rig.store.clone();
            when(&mut fake, stage, move || {
                store.observe_mail_limit(owner, NonZeroU64::MIN).unwrap();
                store.write_mail_registry_state().unwrap();
            });
            let call = call(&rig, &fake);
            if stage == Send {
                call.allow_send().await;
            }
            let body = call.call(action, Some("final-event")).await;
            assert!(fake.steps().contains(&Make));
            assert_eq!(rig.saved()["decisions"][0]["agent_id"], owner);
            if owner == OWNER {
                assert_eq!(body["outcome"], LIMITED.code(), "{body}");
                assert_eq!(body["residual_message"], true);
                assert!(body.get("retryable").is_none());
                assert!(!fake.steps().contains(&stage));
            } else {
                assert_eq!(body["result"]["status"], success, "{body}");
                assert!(fake.steps().contains(&stage));
            }
        }
    }
}

#[tokio::test]
async fn mail_command_c2_a_limit_before_make_leaves_nothing() {
    let peer = Peer::default();
    let rig = rig(&peer);
    let mut fake = Fake::default();
    let store = rig.store.clone();
    when(&mut fake, ListSignatures, move || {
        store.observe_mail_limit(OWNER, NonZeroU64::MIN).unwrap();
    });
    let body = call(&rig, &fake).call("create_draft", None).await;
    assert_eq!(body["outcome"], LIMITED.code(), "{body}");
    assert!(body.get("residual_message").is_none());
    assert!(!fake.steps().contains(&Make));
}

#[tokio::test]
async fn mail_command_o3_a_position_change_before_make_or_save_reads_a_new_pair() {
    for stage in [Accounts, FinalSignature] {
        let peer = Peer::default();
        let rig = rig(&peer);
        let mut fake = Fake::default();
        let script = peer.clone();
        when(&mut fake, stage, move || {
            script.inventory(inventory(2, &[]));
            script.access(OWNER, access(2, 0, false, "here", 0));
        });
        let body = call(&rig, &fake).call("create_draft", None).await;
        assert_eq!(body["result"]["status"], "created", "{body}");
        assert!(fake.steps().contains(&Save));
        assert_eq!(peer.count(RESTRICTIONS), 2);
    }
}

#[tokio::test]
async fn mail_command_c3_a_silent_answer_ends_before_opening_the_native_event() {
    for (action, step, event) in [
        ("create_draft", Accounts, Make),
        ("create_draft", FinalSignature, Save),
        ("send", FinalSignature, Send),
    ] {
        let peer = Peer::default();
        let rig = rig(&peer);
        let mut fake = Fake::default();
        fake.time_for_a_call = Some(Duration::from_secs(5));
        let script = peer.clone();
        when(&mut fake, step, move || {
            script
                .0
                .lock()
                .unwrap()
                .access
                .insert(OWNER.into(), Reply::Silent);
        });
        let call = call(&rig, &fake);
        if event == Send {
            call.allow_send().await;
        }
        let before = Instant::now();
        let response = tokio::spawn(async move { call.call(action, Some("silent")).await });
        timeout_at(before + HANG_GUARD, async {
            let expected = if event == Make { 2 } else { 3 };
            while peer.count(ACCESS) < expected {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        // Stall the access request before the native event, not the independent
        // access request that checks whether the reply may leave.
        peer.access(OWNER, access(1, 0, false, "here", 0));
        let reply = timeout_at(before + HANG_GUARD, response)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply["outcome"], UNKNOWN.code(), "{event:?}: {reply}");
        assert!(!fake.steps().contains(&event));
        assert!(before.elapsed() < Duration::from_secs(6));
        assert_eq!(reply["residual_message"] == true, event != Make);
    }
}
