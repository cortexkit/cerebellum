//! Another call holds the permissions, or they can't be read, while a Save or
//! Send is about to happen.

use super::*;
use std::{
    sync::mpsc::{channel, Sender},
    thread,
};

/// The action, its last event, how it ends, and what it says about a message
/// that is left behind.
const COMMANDS: [(&str, Step, &str, &str); 2] = [
    (
        "create_draft",
        Save,
        "created",
        "The draft wasn't finished. An incomplete one may be in Drafts in Apple Mail.",
    ),
    ("send", Send, "sent", NOT_SENT),
];

/// `then` runs when the call has done everything before `step`.
async fn rig_at(
    step: Step,
    then: impl Fn(&Arc<AbilityGrants>) + std::marker::Send + Sync + 'static,
) -> (Fixture, Fake) {
    let mut fake = Fake::default();
    let mut f = rig_for(&fake, false);
    let store = Arc::clone(
        f.planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .unwrap(),
    );
    fake.hook = Some(Arc::new(move |actual| {
        if actual == step {
            then(&store);
        }
        None
    }));
    with_adapter(&mut f, fake.driver());
    add(&f, Effect::Allow).await;
    (f, fake)
}

async fn call(f: &Fixture, action: &str) -> Value {
    let request = command(action, SEND, "", Some("busy"));
    wire_call(f, request).await.1
}

/// Hold the permissions as a call does that reads them. `until` runs in that
/// time and lets go of them when it returns.
fn hold_permissions(
    store: &Arc<AbilityGrants>,
    until: impl FnOnce() + std::marker::Send + 'static,
) {
    let store = Arc::clone(store);
    let (has_them, held) = channel();
    thread::spawn(move || {
        let _held = store.hold_process_for_test();
        has_them.send(()).unwrap();
        until();
    });
    held.recv().unwrap();
}

fn times(fake: &Fake, event: Step) -> usize {
    fake.steps().iter().filter(|step| **step == event).count()
}

fn assert_given_up(reply: &Value, outcome: &str, left: &str, fake: &Fake, event: Step) {
    let expected = json!({"outcome": outcome, "message": left, "residual_message": true});
    assert_eq!(*reply, expected, "{event:?}");
    assert_eq!(times(fake, event), 0, "{event:?}");
    evidence(fake, true, false);
}

#[tokio::test]
async fn a_call_that_reads_the_permissions_delays_the_email_and_never_ends_it() {
    for (action, event, status, _) in COMMANDS {
        let (f, fake) = rig_at(event, |store| {
            let waits = store.tell_next_wait_for_test();
            hold_permissions(store, move || waits.recv_timeout(HANG_GUARD).unwrap());
        })
        .await;
        let reply = call(&f, action).await;
        assert_eq!(reply["result"]["status"], status, "{reply}");
        assert_eq!(reply["residual_message"], Value::Null);
        assert_eq!(times(&fake, event), 1, "{action}");
        evidence(&fake, true, true);
    }
}

#[tokio::test]
async fn a_permission_taken_back_while_the_step_waits_is_withdrawn() {
    for (action, event, _, left) in COMMANDS {
        let (f, fake) = rig_at(event, |store| {
            let waits = store.tell_next_wait_for_test();
            let (publishing, publish) = store.pause_next_publication_for_test();
            let revoking = Arc::clone(store);
            thread::spawn(move || revoking.revoke(AGENT, MAIL_DRAFTS).unwrap());
            publishing.recv_timeout(HANG_GUARD).unwrap();
            // The permission still stands in the store, which the revoke holds.
            thread::spawn(move || {
                waits.recv_timeout(HANG_GUARD).unwrap();
                drop(publish);
            });
        })
        .await;
        let reply = call(&f, action).await;
        assert_given_up(&reply, "withdrawn", left, &fake, event);
        let now = f.store().snapshot(AGENT, MAIL_DRAFTS).unwrap();
        assert!(now.row.is_none());
    }
}

#[tokio::test]
async fn permissions_that_never_get_free_end_the_step_in_time_and_are_not_a_withdrawal() {
    for (action, event, _, left) in COMMANDS {
        let (started, reached) = channel();
        let (release, held) = channel::<()>();
        let held = Mutex::new(Some(held));
        let (f, fake) = rig_at(event, move |store| {
            let held = held.lock().unwrap().take().unwrap();
            hold_permissions(store, move || {
                let _ = held.recv_timeout(HANG_GUARD);
            });
            started.send(Instant::now()).unwrap();
        })
        .await;
        let reply = call(&f, action).await;
        let waited = reached.recv().unwrap().elapsed();
        assert_given_up(&reply, "ability_grants_unavailable", left, &fake, event);
        assert!(waited < Duration::from_secs(10), "{waited:?}");
        drop::<Sender<()>>(release);
    }
}

/// Another call that holds the permissions, to deliver what it read, also looks
/// at the drain of revocations. If the Send held the drain while it waits for the
/// permissions, neither of the two could go on.
#[tokio::test]
async fn a_drain_can_begin_while_the_send_waits_for_the_permissions() {
    let drain = Arc::new(std::sync::OnceLock::<Arc<crate::agent_grants::AgentGrants>>::new());
    let begins = Arc::clone(&drain);
    let (f, fake) = rig_at(Send, move |store| {
        let waits = store.tell_next_wait_for_test();
        let grants = Arc::clone(begins.get().unwrap());
        hold_permissions(store, move || {
            waits.recv_timeout(HANG_GUARD).unwrap();
            grants.revoke_drain.begin();
        });
    })
    .await;
    let grants = Arc::clone(f.planes.management.agent_grants());
    assert!(drain.set(grants).is_ok());
    let reply = call(&f, "send").await;
    // Not `ability_grants_unavailable`, with which a wait for each other ends.
    assert_given_up(&reply, "withdrawn", NOT_SENT, &fake, Send);
}

#[tokio::test]
async fn permissions_that_cannot_be_read_are_not_a_withdrawal() {
    fn break_store(store: &Arc<AbilityGrants>) {
        let store = Arc::clone(store);
        let broken = thread::spawn(move || {
            let _held = store.hold_process_for_test();
            panic!("the test makes the permissions unreadable");
        });
        assert!(broken.join().is_err());
    }
    for (action, event, _, left) in COMMANDS {
        for stage in [FinalSignature, event] {
            let (f, fake) = rig_at(stage, break_store).await;
            let reply = call(&f, action).await;
            assert_given_up(&reply, "ability_grants_unavailable", left, &fake, event);
        }

        // Right after the call has claimed the Save or Send.
        let mut fake = Fake::default();
        let mut f = rig_for(&fake, false);
        let store = Arc::clone(
            f.planes
                .management
                .abilities
                .ability_grants
                .as_ref()
                .unwrap(),
        );
        fake.checks.after_mark = Some(Arc::new(move || break_store(&store)));
        with_adapter(&mut f, fake.driver());
        add(&f, Effect::Allow).await;
        let reply = call(&f, action).await;
        assert_given_up(&reply, "ability_grants_unavailable", left, &fake, event);
    }
}
