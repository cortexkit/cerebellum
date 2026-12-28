use super::*;
use crate::agent_grants::{AgentGrant, AgentGrants, GrantDemand, GrantHolder, GrantSubject};
use crate::browser_standing_grants::ManualWallClock;
use crate::computer_capability::app_launch::{
    tests::{open_app_terminal, reply},
    CreationCleanup,
};
use crate::grant_enforcement;
use crate::terminal_arbiter::{desktop_launch::finalize_stop, TerminalArbiter};
use std::sync::{atomic::AtomicUsize, mpsc};
use tokio::sync::{mpsc as writer, oneshot};

mod final_admission;

fn cancel_for(terminal: Option<&Arc<TerminalArbiter>>) -> CancelHandle {
    let cancel = CancelHandle::pending();
    if let Some(terminal) = terminal {
        cancel.bind_call(terminal.clone());
    }
    cancel
}

fn capture(
    terminal: Option<&Arc<TerminalArbiter>>,
    cancel: &CancelHandle,
) -> (DaemonCreation, CreationWaiter) {
    let end = Instant::now() + crate::test_support::HANG_GUARD;
    DaemonCreation::capture(
        terminal.map(|call| call.clone() as Arc<dyn DesktopCall>),
        cancel.clone(),
        end,
        end,
    )
    .unwrap()
}

async fn with_app_grant(cancel: CancelHandle, future: impl std::future::Future<Output = ()>) {
    let (_, grant) = tracked_app_grant();
    grant_enforcement::scope(cancel, async {
        grant_enforcement::track(&grant);
        future.await;
    })
    .await;
}

type Frame = &'static str;

fn reserve(
    writer: &writer::Sender<Frame>,
) -> Option<(writer::OwnedPermit<Frame>, writer::OwnedPermit<Frame>)> {
    Some((
        writer.clone().try_reserve_owned().ok()?,
        writer.clone().try_reserve_owned().ok()?,
    ))
}

#[tokio::test]
async fn stop_first_and_commit_first_finalize_before_the_worker_returns() {
    for commit_first in [false, true] {
        let terminal = open_app_terminal();
        let cancel = cancel_for(Some(&terminal));
        with_app_grant(cancel.clone(), async {
            let (attempt, waiter) = capture(Some(&terminal), &cancel);
            assert!(terminal.gate.begin_mutation());
            terminal.witness.mark_committed();
            let (writer, mut frames) = writer::channel(2);
            let (held, boundary) = oneshot::channel();
            let (release, held_worker) = mpsc::channel();
            let worker = tokio::task::spawn_blocking(move || {
                attempt
                    .handoff(
                        || reserve(&writer),
                        |(create, settle), cleanup| {
                            let mut checkpoint = Some(|| {
                                held.send(()).unwrap();
                                held_worker
                                    .recv_timeout(crate::test_support::HANG_GUARD)
                                    .unwrap();
                            });
                            if !commit_first {
                                checkpoint.take().unwrap()();
                            }
                            cleanup.commit()?;
                            drop(create.send("create"));
                            if commit_first {
                                checkpoint.take().unwrap()();
                            }
                            drop(settle);
                            panic!("worker unloaded after committing create");
                        },
                    )
                    .map(|((), _)| ())
            });
            boundary.await.unwrap();
            cancel.cancel();
            let body = {
                let mut state = terminal.state.lock().unwrap();
                if commit_first {
                    assert!(matches!(state.creation_cleanup, CreationCleanup::Pending));
                } else {
                    assert!(matches!(
                        state.creation_cleanup,
                        CreationCleanup::Released(_)
                    ));
                }
                // The worker has not acknowledged cleanup by the reply cutoff.
                finalize_stop(&mut state, Some(tokio::time::Instant::now()), false);
                state.reply_finalized = true;
                drop(state);
                reply(&terminal)
            };
            assert_eq!(body["detail"]["dispatched"], false);
            if commit_first {
                assert_eq!(body["outcome"], "dispatch_outcome_unknown");
                assert_eq!(body["detail"]["exit_confirmed"], false);
                assert_eq!(frames.try_recv().unwrap(), "create");
            } else {
                assert_eq!(body["outcome"], "cancelled");
                assert!(body["detail"].get("exit_confirmed").is_none());
                assert!(frames.is_empty());
            }
            release.send(()).unwrap();
            if commit_first {
                assert!(worker.await.unwrap_err().is_panic());
                assert!(matches!(
                    terminal.state.lock().unwrap().creation_cleanup,
                    CreationCleanup::Queued(_)
                ));
            } else {
                assert_eq!(worker.await.unwrap(), Err(CreateError::Stopped));
                assert!(matches!(
                    terminal.state.lock().unwrap().creation_cleanup,
                    CreationCleanup::Released(_)
                ));
            }
            assert_eq!(waiter.exit_unconfirmed(), commit_first);
            assert!(!waiter.latch.started());
            assert_eq!(frames.capacity(), 2);
            assert!(frames.is_empty());
            assert_eq!(reply(&terminal), body);
        })
        .await;
    }
}

#[tokio::test]
async fn expired_during_reservation_releases_both_permits_without_sending() {
    let terminal = open_app_terminal();
    let cancel = cancel_for(Some(&terminal));
    with_app_grant(cancel.clone(), async {
        let (mut attempt, waiter) = capture(Some(&terminal), &cancel);
        let (writer, frames) = writer::channel(2);
        let expires = attempt.deadline;
        let now = Arc::new(std::sync::Mutex::new(expires - Duration::from_millis(1)));
        let clock = now.clone();
        attempt.clock = Some(Box::new(move || *clock.lock().unwrap()));
        let result = attempt.handoff(
            || {
                let prepared = reserve(&writer);
                assert!(prepared.is_some());
                *now.lock().unwrap() = expires;
                prepared
            },
            |_, _| -> Result<(), _> { panic!("sent after expiry") },
        );
        assert!(matches!(result, Err(CreateError::TimedOut)));
        assert!(matches!(
            terminal.state.lock().unwrap().creation_cleanup,
            CreationCleanup::Released(_)
        ));
        assert_eq!(writer.capacity(), 2);
        assert!(frames.is_empty());
        assert!(!waiter.exit_unconfirmed());
    })
    .await;
}

#[tokio::test]
async fn bound_launch_rechecks_the_earliest_deadline_at_native_admission() {
    for terminal_call in [false, true] {
        for (process_secs, action_secs, winning_secs) in [(2, 4, 2), (4, 2, 2), (25, 30, 20)] {
            let terminal = terminal_call.then(open_app_terminal);
            let cancel = cancel_for(terminal.as_ref());
            with_app_grant(cancel.clone(), async {
                let base = Instant::now();
                let end = base + Duration::from_secs(winning_secs);
                let (mut attempt, waiter) = DaemonCreation::capture(
                    terminal.clone().map(|call| call as Arc<dyn DesktopCall>),
                    cancel.clone(),
                    base + Duration::from_secs(process_secs),
                    base + Duration::from_secs(action_secs),
                )
                .unwrap();
                let phase = Arc::new(AtomicUsize::new(0));
                let clock = phase.clone();
                attempt.clock = Some(Box::new(move || match clock.load(Ordering::Acquire) {
                    0 => base,
                    _ if clock.fetch_add(1, Ordering::AcqRel) < 3 => end - Duration::from_nanos(1),
                    _ => end,
                }));
                let (writer, mut frames) = writer::channel(2);
                let (settle, cleanup) = attempt
                    .handoff(
                        || reserve(&writer),
                        |(create, settle), cleanup| {
                            cleanup.commit()?;
                            drop(create.send("create"));
                            Ok(settle)
                        },
                    )
                    .unwrap();
                assert_eq!(cleanup.deadline(), end);
                let (_pair, cleanup) = cleanup.receive(|_| Ok(Some(()))).unwrap();
                let resume = cleanup.resume_authority();
                let cleanup = cleanup.into_cleanup();
                phase.store(1, Ordering::Release);
                assert_eq!(
                    resume.resume(|| panic!("the earliest deadline expired at native admission")),
                    Err(CreateError::TimedOut)
                );
                assert!(!cancel.is_cancelled());
                assert!(!waiter.latch.started());
                assert_eq!(frames.try_recv().unwrap(), "create");
                assert!(frames.is_empty());
                // Simulate bound cleanup confirming exit. The guard tests check
                // the native operations that are required for that confirmation.
                cleanup(true);
                drop(settle);
                assert!(!waiter.exit_unconfirmed());
            })
            .await;
        }
    }
}

#[tokio::test]
async fn reservation_failure_is_failed_and_returns_the_first_writer_permit() {
    let terminal = open_app_terminal();
    let cancel = cancel_for(Some(&terminal));
    with_app_grant(cancel.clone(), async {
        let (attempt, waiter) = capture(Some(&terminal), &cancel);
        let (writer, frames) = writer::channel(1);
        let result = attempt.handoff(
            || reserve(&writer),
            |_, _| -> Result<(), _> { panic!("sent without both permits") },
        );
        assert!(matches!(result, Err(CreateError::Failed)));
        assert!(matches!(
            terminal.state.lock().unwrap().creation_cleanup,
            CreationCleanup::Released(_)
        ));
        assert_eq!(writer.capacity(), 1);
        assert!(frames.is_empty());
        assert!(!waiter.exit_unconfirmed());
    })
    .await;
}

#[tokio::test]
async fn dropping_a_standalone_waiter_closes_its_latch_before_the_worker_starts() {
    let cancel = cancel_for(None);
    with_app_grant(cancel.clone(), async {
        let (attempt, waiter) = capture(None, &cancel);
        drop(waiter);
        let result = attempt.handoff(
            || -> Option<()> { panic!("a detached worker tried to reserve") },
            |_, _| -> Result<(), _> { panic!("a detached worker tried to send") },
        );
        assert!(matches!(result, Err(CreateError::Stopped)));
        assert!(!cancel.is_cancelled());
    })
    .await;
}

#[cfg(ability_package_host_reviewed)]
#[tokio::test]
async fn worker_from_finished_ability_block_cannot_touch_the_next_launch() {
    let terminal = open_app_terminal();
    terminal.register_packaged_invocation();
    let cancel = cancel_for(Some(&terminal));
    with_app_grant(cancel.clone(), async {
        assert!(terminal.begin_ability_block(terminal.witness.linked()));
        let (old, old_waiter) = capture(Some(&terminal), &cancel);
        let (writer, frames) = writer::channel(2);
        let (reserved, reservation_held) = oneshot::channel();
        let (release, can_return) = mpsc::channel();
        let worker = tokio::task::spawn_blocking(move || {
            old.handoff(
                || {
                    let prepared = reserve(&writer).unwrap();
                    reserved.send(()).unwrap();
                    can_return
                        .recv_timeout(crate::test_support::HANG_GUARD)
                        .unwrap();
                    Some(prepared)
                },
                |_, _| -> Result<(), _> { panic!("a retired block tried to create") },
            )
            .map(|(_, _)| ())
        });
        reservation_held.await.unwrap();
        assert_eq!(
            terminal.finish_ability_block(None, false, false),
            (false, true)
        );
        assert!(old_waiter.latch.stopped());

        assert!(terminal.begin_ability_block(terminal.witness.linked()));
        let (current, current_waiter) = capture(Some(&terminal), &cancel);
        let (terminal, permit) = current.terminal.as_ref().unwrap();
        assert!(terminal.begin_daemon_creation(*permit));
        drop(old_waiter);
        release.send(()).unwrap();
        assert_eq!(worker.await.unwrap(), Err(CreateError::Stopped));
        assert!(terminal.daemon_creation_pending(*permit));
        assert!(!current_waiter.latch.stopped());
        assert!(frames.is_empty());
        assert_eq!(frames.capacity(), 2);
    })
    .await;
}

fn tracked_app_grant() -> (Arc<ManualWallClock>, crate::agent_grants::GrantUse) {
    let clock = Arc::new(ManualWallClock::at(100));
    let store = Arc::new(AgentGrants::in_memory(Some("machine".into())).with_clock(clock.clone()));
    let holder = GrantHolder::Head {
        agent_id: "head".into(),
    };
    let bundle = "com.example.Editor".to_owned();
    store
        .seed_grant(
            AgentGrant {
                id: String::new(),
                holder: holder.clone(),
                subject: GrantSubject::App(bundle.clone()),
                browser_target: None,
                machine_uuid: "machine".into(),
                granted_at_ms: 100,
                expires_at_ms: Some(200),
                card_ref: Some("card".into()),
                max_level: 3,
                hazards: vec![],
                team_id: Some("TESTTEAM".into()),
                designated_requirement: Some(
                    "certificate leaf[subject.OU] = \"FIXTURE001\"".into(),
                ),
            },
            100,
        )
        .unwrap();
    let grant = store
        .authorize(
            &holder,
            GrantDemand::App {
                bundle,
                code: Arc::new(crate::computer_grants::SignedByFixtureTeam),
            },
        )
        .unwrap();
    (clock, grant)
}

#[tokio::test]
async fn blocking_worker_rechecks_the_admitted_grant_even_before_the_watcher_runs() {
    let cancel = cancel_for(None);
    let (clock, grant) = tracked_app_grant();
    grant_enforcement::scope(cancel.clone(), async {
        grant_enforcement::track(&grant);
        let (attempt, waiter) = capture(None, &cancel);
        assert!(grant.is_live());
        let result = std::thread::spawn(move || {
            attempt
                .handoff(
                    || {
                        clock.advance_ms(100);
                        assert!(
                            grant_enforcement::commit_current(),
                            "the blocking thread has no task-local grant"
                        );
                        Some(())
                    },
                    |_, _| -> Result<(), _> { panic!("the actual grant expired") },
                )
                .map(|(_, _)| ())
        })
        .join()
        .unwrap();
        // The outer scope could not poll its watcher while joining the worker.
        assert!(!cancel.is_cancelled());
        assert_eq!(result, Err(CreateError::Stopped));
        assert!(waiter.latch.stopped());
        assert!(!waiter.exit_unconfirmed());
    })
    .await;
}

#[tokio::test]
async fn nested_computer_scope_keeps_the_ability_invocation_in_the_worker_witness() {
    use crate::ability_grants::{
        invocation::InvocationGuard, turn_on::AbilityVersion, AbilityGrants, GrantRow,
    };

    let store = Arc::new(AbilityGrants::in_memory());
    let row: GrantRow = serde_json::from_value(serde_json::json!({
        "agent_id": "head",
        "ability": "editor",
        "reach": {
            "apps": [{ "title": "Editor", "windows": { "publisher": "Example", "exe": "editor.exe" } }],
            "sites": [],
            "stores": []
        },
        "reach_digest": "sha256:example",
        "acts_allowed": true,
        "picks": { "apps": ["Editor"], "sites": [], "stores": {} },
        "granted_at_ms": 1,
        "machine_uuid": "machine"
    })).unwrap();
    let snapshot = || store.snapshot(&row.agent_id, &row.ability).unwrap();
    store
        .compare_and_write(row.clone(), snapshot().stamp)
        .unwrap()
        .unwrap();
    let saved = snapshot();
    let guard = InvocationGuard::bind(
        &store,
        &saved.row.unwrap(),
        saved.stamp,
        AbilityVersion {
            ability: row.ability.clone(),
            reach_digest: row.reach_digest,
            reach: row.reach,
            acts: true,
        },
        None,
        None,
    )
    .unwrap();
    let cancel = cancel_for(None);
    grant_enforcement::scope(cancel.clone(), async {
        grant_enforcement::track_invocation(&guard);
        with_app_grant(cancel.clone(), async {
            let (attempt, waiter) = capture(None, &cancel);
            guard.check().unwrap();
            store.revoke(&row.agent_id, &row.ability).unwrap();
            let worker = tokio::task::spawn_blocking(move || {
                attempt
                    .handoff(
                        || Some(()),
                        |_, _| -> Result<(), _> { panic!("the ability invocation was revoked") },
                    )
                    .map(|(_, _)| ())
            });
            assert_eq!(worker.await.unwrap(), Err(CreateError::Stopped));
            assert!(waiter.latch.stopped());
            assert!(!waiter.exit_unconfirmed());
            assert!(!cancel.is_cancelled());
        })
        .await;
    })
    .await;
}

#[tokio::test]
async fn real_grant_loss_stops_an_outstanding_create_in_both_call_shapes() {
    for terminal in [None, Some(open_app_terminal())] {
        let cancel = cancel_for(terminal.as_ref());
        let (clock, grant) = tracked_app_grant();
        grant_enforcement::scope(cancel.clone(), async {
            grant_enforcement::track(&grant);
            let (attempt, waiter) = capture(terminal.as_ref(), &cancel);
            let (writer, mut frames) = writer::channel(2);
            let (entered, waiting_for_reply) = oneshot::channel();
            let (deliver_reply, reply_arrived) = mpsc::channel();
            let pair_dropped = Arc::new(AtomicBool::new(false));
            struct Pair(Arc<AtomicBool>);
            impl Drop for Pair {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::Release);
                }
            }
            let worker = tokio::task::spawn_blocking(move || -> Result<(), CreateError> {
                let (settle, cleanup) = attempt.handoff(
                    || reserve(&writer),
                    |(create, settle), cleanup| {
                        cleanup.commit()?;
                        drop(create.send("create"));
                        Ok(settle)
                    },
                )?;
                let mut entered = Some(entered);
                let (_app, cleanup) = cleanup.receive(|_| {
                    entered.take().unwrap().send(()).unwrap();
                    Ok(Some(
                        reply_arrived
                            .recv_timeout(crate::test_support::HANG_GUARD)
                            .unwrap(),
                    ))
                })?;
                let resume = cleanup.resume_authority();
                let finish_cleanup = cleanup.into_cleanup();
                let result = resume.resume(|| panic!("late pair reached resume"));
                drop(settle);
                finish_cleanup(false);
                result.map(|_| ())
            });
            waiting_for_reply.await.unwrap();
            assert_eq!(frames.try_recv().unwrap(), "create");
            clock.advance_ms(100);
            tokio::time::timeout(crate::test_support::HANG_GUARD, cancel.cancelled())
                .await
                .unwrap();
            assert!(
                deliver_reply.send(Pair(pair_dropped.clone())).is_ok(),
                "worker is waiting for its reply"
            );
            assert_eq!(worker.await.unwrap(), Err::<(), _>(CreateError::Stopped));
            assert!(pair_dropped.load(Ordering::Acquire));
            assert!(!waiter.latch.started());
            assert!(waiter.exit_unconfirmed());
            assert!(frames.is_empty());
            assert_eq!(frames.capacity(), 2);
            if let Some(terminal) = &terminal {
                let mut state = terminal.state.lock().unwrap();
                assert!(matches!(state.creation_cleanup, CreationCleanup::Queued(_)));
                finalize_stop(&mut state, None, false);
                drop(state);
                let body = reply(terminal);
                assert_eq!(body["outcome"], "cancelled");
                assert_eq!(body["detail"]["dispatched"], false);
                assert_eq!(body["detail"]["exit_confirmed"], false);
            }
        })
        .await;
    }
}
