use crate::{
    ability_source::{QueueError, SourceLease, SourceOutcome, SourceUnit, UnitKind},
    TerminalArbiter,
};
use cerebellum_ability_service::for_tests::ability_source::{block, stop_poll, Fake, Request};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

fn gate() -> Arc<TerminalArbiter> {
    Arc::new(TerminalArbiter::new(
        subc_protocol::Frame::build(
            subc_protocol::FrameType::Request,
            subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, false),
            1,
            1,
            1,
            br#"{"method":"ability.call","params":{}}"#.to_vec(),
        )
        .unwrap(),
    ))
}

fn stop(terminal: &TerminalArbiter) {
    assert!(terminal.stop(crate::terminal_arbiter::TerminalCause::Cancelled));
    assert!(terminal.gate.stopped());
    assert!(
        !terminal.state.lock().unwrap().possibly_dispatched,
        "read-only handler marked a mutation"
    );
}

async fn lease(unit: &SourceUnit) -> SourceLease {
    unit.arrive_for_test(gate()).unwrap().wait().await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn queued_stop_leaves_no_source_call_or_dispatch_mark_and_unblocks_successor() {
    assert_eq!(stop_poll(), Duration::from_millis(250));
    let unit = SourceUnit::new(UnitKind::Eds);
    let source = Arc::new(Fake::default());
    let holder = lease(&unit).await;
    let stopped = gate();
    let ticket = unit.arrive_for_test(stopped.clone()).unwrap();
    let queued_source = source.clone();
    let waiting = tokio::spawn(async move {
        let mut lease = ticket.wait().await?;
        Ok(lease.request(queued_source, Request::Read(1)).await)
    });
    tokio::task::yield_now().await;
    let stop_time = Instant::now();
    stop(&stopped);
    tokio::time::advance(stop_poll()).await;
    assert!(matches!(waiting.await.unwrap(), Err(QueueError::Stopped)));
    assert!(stop_time.elapsed() <= Duration::from_secs(1));
    assert!(source.calls.lock().unwrap().is_empty());
    drop(holder);
    assert_eq!(
        lease(&unit).await.request(source, Request::Read(2)).await,
        SourceOutcome::Completed(Ok(2))
    );
}

#[tokio::test]
async fn stop_after_acquisition_starts_nothing_but_dispatched_work_finishes_without_data() {
    let unit = SourceUnit::new(UnitKind::Outlook);
    let source = Arc::new(Fake::default());
    let stopped = gate();
    let mut before_dispatch = unit
        .arrive_for_test(stopped.clone())
        .unwrap()
        .wait()
        .await
        .unwrap();
    stop(&stopped);
    assert_eq!(
        before_dispatch
            .request(source.clone(), Request::Read(1))
            .await,
        SourceOutcome::Stopped
    );
    assert!(source.calls.lock().unwrap().is_empty());
    drop(before_dispatch);

    let stopped = gate();
    let mut dispatched = unit
        .arrive_for_test(stopped.clone())
        .unwrap()
        .wait()
        .await
        .unwrap();
    let (blocked, release) = block();
    let dispatched_source = source.clone();
    let work = tokio::spawn(async move {
        let outcome = dispatched
            .request(dispatched_source.clone(), Request::Block(2, blocked))
            .await;
        assert_eq!(
            dispatched
                .request(dispatched_source, Request::Read(3))
                .await,
            SourceOutcome::Stopped
        );
        outcome
    });
    release.0.started.notified().await;
    stop(&stopped);
    tokio::task::yield_now().await;
    assert!(
        !work.is_finished(),
        "stop interrupted dispatched source work"
    );
    drop(release);
    assert_eq!(work.await.unwrap(), SourceOutcome::Discarded(Ok(())));
    assert_eq!(*source.calls.lock().unwrap(), [2]);
}
