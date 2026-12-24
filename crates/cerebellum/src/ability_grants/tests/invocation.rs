use std::{
    future::{poll_fn, Future},
    sync::Arc,
    task::Poll,
    time::Duration,
};

use tokio::{sync::oneshot, time::Instant};

use super::*;
use crate::{
    ability_grants::turn_on::AbilityVersion, grant_enforcement, CancelHandle, Frame, FrameType,
    TerminalArbiter,
};

fn bind(
    store: &Arc<AbilityGrants>,
    deadline: Option<Instant>,
    cancel: Option<CancelHandle>,
) -> Arc<InvocationGuard> {
    let Snapshot { row, stamp } = snapshot(store);
    let row = row.unwrap();
    let version = AbilityVersion {
        ability: ABILITY.into(),
        reach_digest: row.reach_digest.clone(),
        reach: row.reach.clone(),
        acts: row.acts_allowed,
    };
    InvocationGuard::bind(store, &row, stamp, version, deadline, cancel).unwrap()
}

async fn assert_waiting(mut waiting: std::pin::Pin<&mut impl Future>) {
    poll_fn(|cx| {
        assert!(waiting.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn revoke_aborts_the_owned_slot_while_the_plane_is_still_held() {
    let store = Arc::new(AbilityGrants::in_memory());
    save(&store, row());
    let guard = bind(&store, None, None);
    let (release, held) = oneshot::channel();
    let mut plane = tokio::spawn(async { held.await.unwrap() });
    let (reply, aborted) = oneshot::channel();
    let mut waiting =
        Box::pin(guard.await_or_abort(reply, &mut plane, |slot, code| slot.send(code).unwrap()));
    assert_waiting(waiting.as_mut()).await;

    store.revoke(AGENT, ABILITY).unwrap();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), waiting.as_mut())
            .await
            .unwrap()
            .is_none()
    );
    drop(waiting);
    assert_eq!(aborted.await.unwrap(), "ability_grant_required");
    assert_eq!(
        guard.check(),
        Err(GuardRefusal::Ended("ability_grant_required"))
    );
    assert!(!plane.is_finished());
    release.send(42).unwrap();
    assert_eq!(plane.await.unwrap(), 42);
}

#[tokio::test(start_paused = true)]
async fn failed_revoke_keeps_the_slot_live_but_failed_removal_aborts_it() {
    let home = DataHome::new();
    let mut store = home.store(Some(MACHINE));
    save(&store, row());
    store.grants.storage_mut().fault = Some(Fault::Rename);
    let store = Arc::new(store);
    let guard = bind(&store, None, None);
    let (release, held) = oneshot::channel::<()>();
    let mut plane = tokio::spawn(async { held.await.unwrap() });
    let (reply, mut aborted) = oneshot::channel();
    let mut waiting =
        Box::pin(guard.await_or_abort(reply, &mut plane, |slot, code| slot.send(code).unwrap()));
    assert_waiting(waiting.as_mut()).await;

    assert!(matches!(
        store.revoke(AGENT, ABILITY),
        Err(StoreError::Write(_))
    ));
    assert_waiting(waiting.as_mut()).await;
    assert_eq!(aborted.try_recv(), Err(oneshot::error::TryRecvError::Empty));
    assert_eq!(guard.check(), Ok(()));

    assert!(matches!(remove_ability(&store), Err(StoreError::Write(_))));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), waiting.as_mut())
            .await
            .unwrap()
            .is_none()
    );
    drop(waiting);
    assert_eq!(aborted.await.unwrap(), "ability_grant_required");
    release.send(()).unwrap();
    plane.await.unwrap();
}

#[tokio::test]
async fn failed_revoke_does_not_replace_the_held_plane_result() {
    let home = DataHome::new();
    let mut store = home.store(Some(MACHINE));
    save(&store, row());
    store.grants.storage_mut().fault = Some(Fault::Rename);
    let store = Arc::new(store);
    let guard = bind(&store, None, None);
    let (release, held) = oneshot::channel();
    let mut plane = tokio::spawn(async { held.await.unwrap() });
    let mut waiting = Box::pin(guard.await_or_abort((), &mut plane, |(), code| {
        panic!("a failed write must not abort the held reply: {code}");
    }));
    assert_waiting(waiting.as_mut()).await;
    assert!(matches!(
        store.revoke(AGENT, ABILITY),
        Err(StoreError::Write(_))
    ));
    assert_waiting(waiting.as_mut()).await;
    release.send(42).unwrap();
    let ((), returned) = waiting.await.unwrap();
    assert_eq!(returned.unwrap(), 42);
    assert_eq!(guard.check(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_read_failure_for_another_pair_wakes_the_bound_invocation() {
    let home = DataHome::new();
    let store = Arc::new(home.store(Some(MACHINE)));
    save(&store, row());
    let guard = bind(&store, None, None);
    let mut plane = tokio::spawn(std::future::pending::<()>());
    let (reply, aborted) = oneshot::channel();
    let mut waiting =
        Box::pin(guard.await_or_abort(reply, &mut plane, |slot, code| slot.send(code).unwrap()));
    assert_waiting(waiting.as_mut()).await;
    home.seed(b"unreadable store");
    assert!(matches!(
        store.snapshot("different-agent", ABILITY),
        Err(StoreError::Malformed(_))
    ));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), waiting.as_mut())
            .await
            .unwrap()
            .is_none()
    );
    drop(waiting);
    assert_eq!(aborted.await.unwrap(), "ability_grants_unavailable");
    plane.abort();
    assert!(plane.await.unwrap_err().is_cancelled());
}

#[tokio::test(start_paused = true)]
async fn regrant_does_not_restore_an_invocation_and_grant_loss_wins_over_a_late_deadline() {
    let store = Arc::new(AbilityGrants::in_memory());
    save(&store, row());
    let guard = bind(&store, Some(Instant::now() + Duration::from_secs(2)), None);
    assert_eq!(guard.check(), Ok(()));
    store.revoke(AGENT, ABILITY).unwrap();
    save(&store, row());
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));

    tokio::time::advance(Duration::from_secs(3)).await;
    assert_eq!(guard.check(), Err(GuardRefusal::Deadline));
    guard.end("ability_deadline");
    assert_eq!(guard.grant_loss_code(), Some("ability_grant_required"));
}

#[tokio::test]
async fn commit_refusal_does_not_cancel_or_stop_the_outer_call() {
    let store = Arc::new(AbilityGrants::in_memory());
    save(&store, row());
    let cancel = CancelHandle::pending();
    let guard = bind(&store, None, Some(cancel.clone()));
    let request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        1,
        1,
        1,
        b"{}".to_vec(),
    )
    .unwrap();
    let terminal = Arc::new(TerminalArbiter::new(request));
    crate::CALL_TERMINAL
        .scope(
            terminal.clone(),
            grant_enforcement::scope(cancel.clone(), async {
                grant_enforcement::track_invocation(&guard);
                assert!(grant_enforcement::commit_current());
                assert!(terminal.gate.begin_mutation());
                store.revoke(AGENT, ABILITY).unwrap();
                // Give the grant watcher a turn; ability-grant loss is not cancellation.
                tokio::task::yield_now().await;
                assert!(!grant_enforcement::commit_current());
                assert!(!terminal.gate.begin_mutation());
                assert!(!terminal.gate.stopped());
            }),
        )
        .await;
    assert!(!cancel.is_cancelled());
}

#[test]
fn input_origins_and_expected_apps_must_match_the_bound_pick_and_target() {
    use super::super::invocation::CommitRefused;

    let store = Arc::new(AbilityGrants::in_memory());
    let mut row = row();
    row.reach.sites.push("https://other.example".into());
    row.picks.sites.push("https://example.com".into());
    save(&store, row);
    let cancel = CancelHandle::pending();
    let guard = bind(&store, None, Some(cancel.clone()));
    assert_eq!(guard.check_origin(Some("https://example.com")), Ok(()));
    assert_eq!(
        guard.check_origin(Some("https://other.example")),
        Err(CommitRefused::OutOfReach)
    );
    assert_eq!(guard.check_origin(None), Err(CommitRefused::OutOfReach));

    let app = guard.for_app((42, 1));
    assert_eq!(app.check(Some(&(42, 1))), Ok(()));
    assert_eq!(app.check(Some(&(42, 2))), Err(CommitRefused::OutOfReach));
    assert_eq!(app.check(None), Err(CommitRefused::OutOfReach));
    cancel.cancel();
    assert_eq!(
        app.check(Some(&(42, 1))),
        Err(CommitRefused::Guard(GuardRefusal::Ended("cancelled")))
    );
}

/// The agent is deleted while its ability works, and its row can't be removed
/// yet.
#[tokio::test(start_paused = true)]
async fn a_row_that_is_still_there_allows_a_deleted_agent_nothing() {
    let home = DataHome::new();
    let ended = crate::deleted_fonso::EndedAgents::default();
    let store = Arc::new(home.store(Some(MACHINE)).with_ended_agents(ended.clone()));
    save(&store, row());
    let guard = bind(&store, None, None);
    let stamp = snapshot(&store).stamp;
    let publication = guard.launch_publication().unwrap();
    let live = || store.with_current_stamp(AGENT, ABILITY, stamp, |live| live);
    assert!(live());
    assert!(guard.hold_final(publication).is_some());
    // The last check before an email is handed to Mail.
    #[cfg(any(mail_command_worker, mail_reviewed))]
    assert_eq!(guard.with_checked_grant(Duration::ZERO, |_| ()), Ok(()));
    {
        let mut waiting = Box::pin(guard.wait_for_refusal());
        assert_waiting(waiting.as_mut()).await;
        store.end_agent(AGENT).unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), waiting)
                .await
                .unwrap(),
            GuardRefusal::GrantChanged
        );
    }
    assert!(!live());
    assert!(guard.hold_final(publication).is_none());
    #[cfg(any(mail_command_worker, mail_reviewed))]
    assert_eq!(
        guard.with_checked_grant(Duration::ZERO, |_| panic!("nothing is handed over")),
        Err::<(), _>(GuardRefusal::GrantChanged)
    );
    assert_eq!(snapshot(&store).row, None);
    assert_eq!(store.rows_for_agent(AGENT).unwrap(), []);
    // The removal must still find it.
    assert_eq!(store.agents_with_rows().unwrap(), [AGENT.to_owned()].into());
}
