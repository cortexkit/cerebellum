use std::{
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    sync::Arc,
    time::Duration,
};

use cerebellum_permissions::bus_health::BUS_UNREACHABLE_AFTER;
use cortexkit_bus_client::ConnectionState;
use tokio::{sync::watch, time::Instant};

use super::*;

struct FakeConnection {
    state: watch::Sender<ConnectionState>,
    changes: watch::Sender<u64>,
}

type TestDial = ((), watch::Receiver<u64>, watch::Receiver<ConnectionState>);

fn connected() -> (TestDial, FakeConnection) {
    let (state, state_rx) = watch::channel(ConnectionState::Connected);
    let (changes, changes_rx) = watch::channel(0);
    (
        ((), changes_rx, state_rx),
        FakeConnection { state, changes },
    )
}

#[tokio::test(start_paused = true)]
async fn marker_and_revoke_share_one_dial_even_after_the_revoke_wait_times_out() {
    let dials = Arc::new(AtomicUsize::new(0));
    let (send, mut connections) = tokio::sync::mpsc::unbounded_channel();
    let bus = SharedBus::with_dial({
        let dials = dials.clone();
        move || {
            dials.fetch_add(1, Relaxed);
            let send = send.clone();
            async move {
                tokio::time::sleep(Duration::from_secs(8)).await;
                let (client, driver) = connected();
                assert!(send.send(driver).is_ok());
                Ok(client)
            }
        }
    });
    let revoke_window = Duration::from_secs(5);
    assert!(tokio::time::timeout(revoke_window, bus.acquire())
        .await
        .is_err());
    let (marker, revoke) = tokio::join!(
        bus.acquire(),
        tokio::time::timeout(revoke_window, bus.acquire())
    );
    assert_eq!(
        dials.load(Relaxed),
        1,
        "the marker and revoke retry must join the original dial"
    );
    assert!(Arc::ptr_eq(&marker.unwrap(), &revoke.unwrap().unwrap()));
    let first = connections.recv().await.unwrap();

    // Dropping the credential change sender makes this generation terminal.
    drop(first.changes);
    let (marker, revoke) = tokio::join!(bus.acquire(), bus.acquire());
    assert!(Arc::ptr_eq(&marker.unwrap(), &revoke.unwrap()));
    assert_eq!(
        dials.load(Relaxed),
        2,
        "one shared replacement for a terminal client"
    );
}

#[tokio::test(start_paused = true)]
async fn shared_health_ages_failed_dials_and_tracks_established_reconnects() {
    let dials = Arc::new(AtomicUsize::new(0));
    let (send, mut connections) = tokio::sync::mpsc::unbounded_channel();
    let bus = SharedBus::with_dial(move || {
        let fail = dials.fetch_add(1, Relaxed) == 0;
        let send = send.clone();
        async move {
            if fail {
                tokio::time::sleep(BUS_UNREACHABLE_AFTER).await;
                return Err(());
            }
            let (client, driver) = connected();
            assert!(send.send(driver).is_ok());
            Ok(client)
        }
    });
    let almost = BUS_UNREACHABLE_AFTER - Duration::from_secs(1);
    assert!(tokio::time::timeout(almost, bus.acquire()).await.is_err());
    assert!(!bus.unreachable_at(Instant::now(), 0));
    assert!(bus.acquire().await.is_err());
    assert!(bus.unreachable_at(Instant::now(), 0));
    assert!(bus.acquire().await.is_ok());
    assert!(!bus.unreachable_at(Instant::now(), 0));

    let client = connections.recv().await.unwrap();
    client
        .state
        .send_replace(ConnectionState::Reconnecting { since_unix_ms: 0 });
    assert!(!bus.unreachable_at(Instant::now(), almost.as_millis() as u64));
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(bus.unreachable_at(Instant::now(), BUS_UNREACHABLE_AFTER.as_millis() as u64));
    client.state.send_replace(ConnectionState::Connected);
    assert!(!bus.unreachable_at(Instant::now(), BUS_UNREACHABLE_AFTER.as_millis() as u64));
}
