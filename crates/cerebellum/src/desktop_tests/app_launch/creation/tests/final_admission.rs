//! Authority that lapses after a launch's full check, but before the create
//! commit or native resume, must refuse at that final step. The calling task,
//! which owns the grant watcher, is blocked throughout, so only the worker's
//! own checks can refuse.

use super::*;
use crate::ability_grants::{
    invocation::InvocationGuard, turn_on::AbilityVersion, AbilityGrants, GrantRow,
};
use crate::agent_grants::{
    AgentGrant, AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, GrantSubject,
    InMemoryAgentGrantStorage, LegacyGrantSource,
};
use crate::cingulate_client::ScriptedAnswer;
use crate::computer_capability::app_launch::WindowsLaunch;
use cerebellum_desktop::for_tests::app_launch::creation::InJobLaunch;
use serde_json::json;
use std::sync::Mutex;

const RENEWAL_OFFSET_MS: u64 = 60 * 1_000;

type Finish = Box<dyn FnOnce(bool) + Send>;
type Change = Box<dyn Fn() + Send + Sync>;
type Release = Box<dyn FnOnce() + Send>;

/// Saves like the in-memory storage. Once armed, the next save signals that
/// it started and then waits for its release, leaving that publication in
/// progress.
#[derive(Default)]
struct HeldSave {
    inner: InMemoryAgentGrantStorage,
    armed: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>>,
}

impl AgentGrantStorage for HeldSave {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        self.inner.load()
    }

    fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        let armed = self.armed.lock().unwrap().take();
        if let Some((saving, release)) = armed {
            saving.send(()).unwrap();
            let _ = release.recv();
        }
        self.inner.save(state)
    }
}

struct NoLegacy;

impl LegacyGrantSource for NoLegacy {
    fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
        Ok(AgentGrantStoreState::default())
    }
}

struct AppGrant {
    clock: GrantClock,
    store: Arc<AgentGrants>,
    storage: Arc<HeldSave>,
    row: AgentGrant,
    grant: GrantUse,
}

async fn app_grant() -> AppGrant {
    app_grant_setup(false).await.0
}

async fn app_grant_setup(renew: bool) -> (AppGrant, Option<Change>) {
    let clock = GrantClock::new();
    let storage = Arc::new(HeldSave::default());
    let store = clock.attach(AgentGrants::open(
        storage.clone(),
        &NoLegacy,
        Some("machine".into()),
    ));
    let approval = AppApproval::new(store.clone());
    let pending = if renew {
        // Once the first row is live, require uses it instead of raising a card.
        // Open the renewal in a second conversation before answering the first approval.
        let mut consent = approval.consent.clone();
        consent.caller.conversation_key = "renewal".into();
        let grants = approval.grants.clone();
        let need = approval.need.clone();
        let (done, result) = mpsc::channel();
        tokio::spawn(async move {
            let _ = done.send(
                grants
                    .require(&need, &consent, &CancelHandle::pending())
                    .await,
            );
        });
        let card = approval.service.card(1, 1).await;
        Some((card.header.corr, Mutex::new(result)))
    } else {
        None
    };
    let grant = approval.approve().await;
    let rows = store.live_rows(None, store.now_ms()).unwrap();
    assert_eq!(rows.as_slice(), std::slice::from_ref(grant.row()));
    let app = AppGrant {
        clock,
        store,
        storage,
        row: grant.row().clone(),
        grant,
    };
    let renewal = pending.map(|(corr, result)| {
        let (clock, store, original) = (app.clock.clone(), app.store.clone(), app.grant.clone());
        let answer: Change = Box::new(move || {
            clock.advance_ms(RENEWAL_OFFSET_MS);
            assert!(
                original.is_live(),
                "the original still authorizes before renewal"
            );
            let now = store.now_ms();
            assert!(approval.service.answer(
                corr,
                ScriptedAnswer::Answered(json!({
                    "decision": ALLOW_30M,
                    "answered_at_ms": now,
                    "answered_uptime_ms": store.accepted_uptime_ms(),
                })),
            ));
            let admission = result
                .lock()
                .unwrap()
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap()
                .unwrap();
            assert!(admission.waited && admission.commit());
            let renewed = store
                .authorize(
                    &original.row().holder,
                    GrantDemand::computer(&approval.need),
                )
                .unwrap();
            assert_eq!(
                renewed.row(),
                &AgentGrant {
                    granted_at_ms: GRANTED_AT_MS + RENEWAL_OFFSET_MS,
                    expires_at_ms: Some(EXPIRES_AT_MS + RENEWAL_OFFSET_MS),
                    card_ref: Some(format!("el_test_{corr}")),
                    ..original.row().clone()
                },
            );
            assert!(
                original.is_live(),
                "the renewed row still covers the original demand"
            );
        });
        answer
    });
    (app, renewal)
}

impl AppGrant {
    /// Expire the tracked row by the store's own clock.
    fn expire(&self) -> Change {
        let clock = self.clock.clone();
        Box::new(move || clock.advance_ms(GRANT_WINDOW_MS))
    }

    /// Make the same row lasting without changing the app or its signer.
    fn make_lasting(&self) -> Change {
        let (store, row) = (self.store.clone(), self.row.clone());
        Box::new(move || {
            let replacement = AgentGrant {
                expires_at_ms: None,
                ..row.clone()
            };
            let id = store.upsert(replacement.clone(), store.now_ms()).unwrap();
            assert_eq!(id, row.id);
            let current = store
                .authorize(
                    &row.holder,
                    GrantDemand::App {
                        bundle: APP.into(),
                        code: Arc::new(SignedByFixtureTeam),
                    },
                )
                .unwrap();
            assert_eq!(current.row(), &replacement);
        })
    }

    /// Publish a row for another app. The tracked row is untouched.
    fn publish_unrelated(&self) -> Change {
        let store = self.store.clone();
        let row = AgentGrant {
            id: String::new(),
            subject: GrantSubject::App("com.example.Other".into()),
            expires_at_ms: None,
            card_ref: None,
            ..self.row.clone()
        };
        Box::new(move || {
            store.upsert(row.clone(), store.now_ms()).unwrap();
        })
    }

    /// Start publishing a row for another app on a separate thread, and
    /// return once its durable write has begun. The write finishes only after
    /// the returned release runs.
    fn publication_in_progress(&self) -> (Change, Release) {
        let (saving, in_save) = mpsc::channel();
        let (release, released) = mpsc::channel();
        *self.storage.armed.lock().unwrap() = Some((saving, released));
        let writer = Arc::new(Mutex::new(None));
        let started = writer.clone();
        let publish = Arc::new(self.publish_unrelated());
        let in_save = Mutex::new(in_save);
        let start: Change = Box::new(move || {
            let publish = publish.clone();
            *started.lock().unwrap() = Some(std::thread::spawn(move || (**publish)()));
            in_save
                .lock()
                .unwrap()
                .recv_timeout(crate::test_support::HANG_GUARD)
                .unwrap();
        });
        let release: Release = Box::new(move || {
            drop(release);
            if let Some(writer) = writer.lock().unwrap().take() {
                writer.join().unwrap();
            }
        });
        (start, release)
    }
}

/// `start` makes another thread call `hold`, which takes a lock and then
/// calls `locked`; `start` returns once the lock is held, and the lock stays
/// held until the returned release runs. No step sleeps.
fn busy_on_demand(hold: impl Fn(&dyn Fn()) + Send + Sync + 'static) -> (Change, Release) {
    let (locked, held) = mpsc::channel::<()>();
    let (release, released) = mpsc::channel::<()>();
    let released = Mutex::new(Some(released));
    let holder = Arc::new(Mutex::new(None));
    let started = holder.clone();
    let hold = Arc::new(hold);
    let held = Mutex::new(held);
    let start: Change = Box::new(move || {
        let (hold, locked) = (hold.clone(), locked.clone());
        let released = released.lock().unwrap().take().unwrap();
        *started.lock().unwrap() = Some(std::thread::spawn(move || {
            (*hold)(&|| {
                locked.send(()).unwrap();
                let _ = released.recv();
            });
        }));
        held.lock()
            .unwrap()
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
    });
    let release: Release = Box::new(move || {
        drop(release);
        if let Some(holder) = holder.lock().unwrap().take() {
            holder.join().unwrap();
        }
    });
    (start, release)
}

#[derive(Clone, Copy, Debug)]
enum At {
    Create,
    Resume,
}

struct Run {
    result: Result<(), CreateError>,
    frames: Vec<Frame>,
    resumed: usize,
    finish: Option<Finish>,
}

/// Create and resume on a plain thread. `change` runs once, after the full
/// check and immediately before the final admission check of the step `at`.
/// `after_commit` runs once the create frame is committed, before resume's
/// full check.
fn launch(
    mut attempt: DaemonCreation,
    at: At,
    change: Change,
    after_commit: Option<Release>,
) -> Run {
    let target = match at {
        At::Create => 0,
        At::Resume => 1,
    };
    let admissions = AtomicUsize::new(0);
    before_daemon_creation_admission(
        &mut attempt,
        Box::new(move || {
            if admissions.fetch_add(1, Ordering::AcqRel) == target {
                change();
            }
        }),
    );
    let (writer, mut frames) = writer::channel(2);
    let (done, outcome) = mpsc::channel();
    std::thread::spawn(move || {
        let worker = move || -> (Result<(), CreateError>, usize, Option<Finish>) {
            let (settle, cleanup) = match attempt.handoff(
                || reserve(&writer),
                |(create, settle), cleanup| {
                    cleanup.commit()?;
                    drop(create.send("create"));
                    Ok(settle)
                },
            ) {
                Ok(sent) => sent,
                Err(error) => return (Err(error), 0, None),
            };
            if let Some(after_commit) = after_commit {
                after_commit();
            }
            let (_pair, cleanup) = match cleanup.receive(|_| Ok(Some(()))) {
                Ok(received) => received,
                Err(error) => return (Err(error), 0, None),
            };
            let resume = cleanup.resume_authority();
            let finish: Finish = Box::new(cleanup.into_cleanup());
            let mut resumed = 0;
            let result = resume.resume(|| {
                resumed += 1;
                Ok(())
            });
            // The settlement permit is never used: nothing is sent after resume.
            drop(settle);
            (
                result.map(|native| native.expect("the scripted resume succeeds")),
                resumed,
                Some(finish),
            )
        };
        let _ = done.send(worker());
    });
    // A final admission that waited for a busy store would never answer.
    let (result, resumed, finish) = outcome
        .recv_timeout(crate::test_support::HANG_GUARD)
        .expect("the worker waited at its final admission check");
    let mut sent = Vec::new();
    while let Ok(frame) = frames.try_recv() {
        sent.push(frame);
    }
    Run {
        result,
        frames: sent,
        resumed,
        finish,
    }
}

/// The refusal left no irreversible effect beyond the create frame (sent
/// only when the resume step refused) and still owes, then reports, cleanup.
fn assert_refused(
    run: Run,
    at: At,
    terminal: Option<&Arc<TerminalArbiter>>,
    cancel: &CancelHandle,
    waiter: &CreationWaiter,
) {
    assert_eq!(run.result, Err(CreateError::Stopped), "{at:?}");
    assert_eq!(run.resumed, 0, "{at:?}: native resume ran");
    assert!(!cancel.is_cancelled(), "{at:?}: the grant watcher ran");
    assert!(waiter.stopped(), "{at:?}");
    assert!(!waiter.started(), "{at:?}");
    let state = |terminal: &TerminalArbiter| {
        let state = terminal.state.lock().unwrap();
        (state.windows_launch, state.creation_cleanup)
    };
    match at {
        At::Create => {
            assert!(run.frames.is_empty(), "the create frame was committed");
            assert!(run.finish.is_none());
            assert!(!waiter.creation_committed());
            assert!(!waiter.exit_unconfirmed());
            if let Some(terminal) = terminal {
                let (launch, cleanup) = state(terminal);
                assert!(launch == WindowsLaunch::Preparing);
                assert!(matches!(cleanup, CreationCleanup::Released(_)));
            }
        }
        At::Resume => {
            assert_eq!(run.frames, ["create"]);
            assert!(
                waiter.exit_unconfirmed(),
                "the suspended child still needs cleanup"
            );
            if let Some(terminal) = terminal {
                let (launch, cleanup) = state(terminal);
                assert!(launch == WindowsLaunch::Preparing);
                assert!(matches!(cleanup, CreationCleanup::Pending));
            }
            // Simulate bound cleanup confirming that the child exited.
            (run.finish.expect("the create was committed"))(true);
            assert!(!waiter.exit_unconfirmed());
            if let Some(terminal) = terminal {
                let (launch, cleanup) = state(terminal);
                assert!(launch == WindowsLaunch::Preparing);
                assert!(matches!(cleanup, CreationCleanup::Released(_)));
            }
        }
    }
}

fn assert_launched(run: Run, terminal: Option<&Arc<TerminalArbiter>>, waiter: &CreationWaiter) {
    assert_eq!(run.result, Ok(()));
    assert_eq!(run.frames, ["create"]);
    assert_eq!(run.resumed, 1);
    assert!(waiter.started());
    if let Some(terminal) = terminal {
        assert!(terminal.state.lock().unwrap().windows_launch == WindowsLaunch::Resumed);
    }
    (run.finish.unwrap())(true);
}

#[tokio::test]
async fn an_app_grant_expiring_after_its_read_refuses_create_and_resume_in_both_call_shapes() {
    for at in [At::Create, At::Resume] {
        for terminal in [None, Some(open_app_terminal())] {
            let cancel = cancel_for(terminal.as_ref());
            let app = app_grant().await;
            grant_enforcement::scope(cancel.clone(), async {
                grant_enforcement::track(&app.grant);
                let (attempt, waiter) = capture(terminal.as_ref(), &cancel);
                let run = launch(attempt, at, app.expire(), None);
                assert!(!app.grant.is_live(), "the tracked grant itself expired");
                assert_refused(run, at, terminal.as_ref(), &cancel, &waiter);
            })
            .await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_publication_after_the_full_check_refuses_but_an_earlier_one_is_used() {
    for terminal_call in [false, true] {
        for at in [At::Create, At::Resume] {
            for (unrelated, renew) in [(true, false), (false, false), (false, true)] {
                let terminal = terminal_call.then(open_app_terminal);
                let cancel = cancel_for(terminal.as_ref());
                let (app, renewal) = app_grant_setup(renew).await;
                let change = renewal.unwrap_or_else(|| {
                    if unrelated {
                        app.publish_unrelated()
                    } else {
                        app.make_lasting()
                    }
                });
                grant_enforcement::scope(cancel.clone(), async {
                    grant_enforcement::track(&app.grant);
                    let (attempt, waiter) = capture(terminal.as_ref(), &cancel);
                    let run = launch(attempt, at, change, None);
                    assert!(
                        app.grant.is_live(),
                        "the tracked grant still covers the call"
                    );
                    assert_refused(run, at, terminal.as_ref(), &cancel, &waiter);
                })
                .await;
            }
        }
        // An update before the launch is the row the full check proves, so
        // the final check admits it, as ordinary rechecks do.
        for renew in [false, true] {
            let terminal = terminal_call.then(open_app_terminal);
            let cancel = cancel_for(terminal.as_ref());
            let (app, renewal) = app_grant_setup(renew).await;
            renewal.unwrap_or_else(|| app.make_lasting())();
            grant_enforcement::scope(cancel.clone(), async {
                grant_enforcement::track(&app.grant);
                let (attempt, waiter) = capture(terminal.as_ref(), &cancel);
                let run = launch(attempt, At::Resume, Box::new(|| {}), None);
                assert_launched(run, terminal.as_ref(), &waiter);
            })
            .await;
        }
    }
}

#[tokio::test]
async fn a_grant_publication_in_progress_refuses_final_admission_without_waiting() {
    for at in [At::Create, At::Resume] {
        for terminal in [None, Some(open_app_terminal())] {
            let cancel = cancel_for(terminal.as_ref());
            let app = app_grant().await;
            grant_enforcement::scope(cancel.clone(), async {
                grant_enforcement::track(&app.grant);
                let (attempt, waiter) = capture(terminal.as_ref(), &cancel);
                let (start, release) = app.publication_in_progress();
                let run = launch(attempt, at, start, None);
                release();
                assert!(app.grant.is_live(), "the publication was for another app");
                assert_refused(run, at, terminal.as_ref(), &cancel, &waiter);
            })
            .await;
        }
    }
}

#[tokio::test]
async fn a_concurrent_grant_reader_does_not_refuse_final_admission() {
    for at in [At::Create, At::Resume] {
        for terminal in [None, Some(open_app_terminal())] {
            let cancel = cancel_for(terminal.as_ref());
            let app = app_grant().await;
            grant_enforcement::scope(cancel.clone(), async {
                grant_enforcement::track(&app.grant);
                let (attempt, waiter) = capture(terminal.as_ref(), &cancel);
                let store = app.store.clone();
                let (start, release) = busy_on_demand(move |locked| {
                    let _reading = store.hold_state_for_test();
                    locked();
                });
                // Resume's full check reads the rows, so a reader holding them
                // across the create commit lets go once the commit is made.
                let run = match at {
                    At::Create => launch(attempt, at, start, Some(release)),
                    At::Resume => {
                        let run = launch(attempt, at, start, None);
                        release();
                        run
                    }
                };
                assert_launched(run, terminal.as_ref(), &waiter);
            })
            .await;
        }
    }
}

fn ability_invocation() -> (Arc<AbilityGrants>, GrantRow, Arc<InvocationGuard>) {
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
    }))
    .unwrap();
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
            reach_digest: row.reach_digest.clone(),
            reach: row.reach.clone(),
            acts: true,
        },
        None,
        None,
    )
    .unwrap();
    (store, row, guard)
}

#[derive(Clone, Copy, Debug)]
enum InvocationChange {
    Unchanged,
    /// The invocation's own grant is revoked: a completed publication.
    Revoked,
    /// Another pair's revoke has started its publication but not finished.
    PublicationInProgress,
    /// An ordinary reader holds the store's lock.
    ReaderHolding,
}

/// Start revoking another pair on a separate thread and return once that
/// publication holds the count; it finishes after the returned release runs.
fn ability_publication_in_progress(store: &Arc<AbilityGrants>) -> (Change, Release) {
    let (in_publication, release) = store.pause_next_publication_for_test();
    let in_publication = Mutex::new(in_publication);
    let writer = Arc::new(Mutex::new(None));
    let started = writer.clone();
    let store = store.clone();
    let start: Change = Box::new(move || {
        let store = store.clone();
        *started.lock().unwrap() = Some(std::thread::spawn(move || {
            store.revoke("other", "other-ability").unwrap();
        }));
        in_publication
            .lock()
            .unwrap()
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
    });
    let release: Release = Box::new(move || {
        drop(release);
        if let Some(writer) = writer.lock().unwrap().take() {
            writer.join().unwrap();
        }
    });
    (start, release)
}

#[tokio::test]
async fn a_nested_ability_invocation_is_rechecked_at_final_admission_without_waiting() {
    use InvocationChange::*;
    for change in [Unchanged, Revoked, PublicationInProgress, ReaderHolding] {
        for at in [At::Create, At::Resume] {
            for terminal in [None, Some(open_app_terminal())] {
                let (store, row, guard) = ability_invocation();
                let cancel = cancel_for(terminal.as_ref());
                let (_, grant) = tracked_app_grant().await;
                grant_enforcement::scope(cancel.clone(), async {
                    grant_enforcement::track_invocation(&guard);
                    scope_app_grant(cancel.clone(), &grant, async {
                        let (attempt, waiter) = capture(terminal.as_ref(), &cancel);
                        let (hook, release): (Change, Option<Release>) = match change {
                            Unchanged => (Box::new(|| {}), None),
                            Revoked => {
                                let store = store.clone();
                                let row = row.clone();
                                (
                                    Box::new(move || {
                                        store.revoke(&row.agent_id, &row.ability).unwrap();
                                    }),
                                    None,
                                )
                            }
                            PublicationInProgress => {
                                let (start, release) = ability_publication_in_progress(&store);
                                (start, Some(release))
                            }
                            ReaderHolding => {
                                let store = store.clone();
                                let (start, release) = busy_on_demand(move |locked| {
                                    let _reading = store.hold_process_for_test();
                                    locked();
                                });
                                (start, Some(release))
                            }
                        };
                        // Resume's full check reads the store, so a reader
                        // holding it across the create commit lets go after it.
                        let (after_commit, release) = match (change, at) {
                            (ReaderHolding, At::Create) => (release, None),
                            _ => (None, release),
                        };
                        let run = launch(attempt, at, hook, after_commit);
                        if let Some(release) = release {
                            release();
                        }
                        match change {
                            Unchanged | ReaderHolding => {
                                assert_launched(run, terminal.as_ref(), &waiter);
                            }
                            Revoked | PublicationInProgress => {
                                assert_refused(run, at, terminal.as_ref(), &cancel, &waiter);
                            }
                        }
                        assert_eq!(guard.check().is_ok(), !matches!(change, Revoked));
                    })
                    .await;
                })
                .await;
            }
        }
    }
}

/// A launch without the service: the child already exists suspended, and
/// `change` runs before resume's full check or right before its final one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_launch_without_the_service_rechecks_its_grant_before_resume() {
    #[derive(Debug, Clone, Copy)]
    enum Lapse {
        Unchanged,
        Expired,
        MadeLasting,
        Renewed,
        Unrelated,
        Publishing,
    }
    use Lapse::*;
    for lapse in [
        Unchanged,
        Expired,
        MadeLasting,
        Renewed,
        Unrelated,
        Publishing,
    ] {
        for terminal in [None, Some(open_app_terminal())] {
            let cancel = cancel_for(terminal.as_ref());
            let allowed = matches!(lapse, Unchanged);
            let (app, renewal) = app_grant_setup(matches!(lapse, Renewed)).await;
            let no_release: Release = Box::new(|| {});
            let (start, release) = match lapse {
                Unchanged => (Box::new(|| {}) as Change, no_release),
                Expired => (app.expire(), no_release),
                MadeLasting => (app.make_lasting(), no_release),
                Renewed => (renewal.unwrap(), no_release),
                Unrelated => (app.publish_unrelated(), no_release),
                Publishing => app.publication_in_progress(),
            };
            grant_enforcement::scope(cancel.clone(), async {
                grant_enforcement::track(&app.grant);
                let latch = terminal
                    .as_ref()
                    .map_or_else(Arc::default, |terminal| terminal.arm_open_app());
                let mut launch = InJobLaunch::capture(
                    terminal.clone().map(|call| call as Arc<dyn DesktopCall>),
                    cancel.clone(),
                    latch.clone(),
                    Instant::now() + crate::test_support::HANG_GUARD,
                )
                .unwrap();
                before_in_job_admission(&mut launch, start);
                assert!(launch.begin_creation());
                let (done, outcome) = mpsc::channel();
                std::thread::spawn(move || done.send(launch.resume(|| Ok(()))));
                // A final check that waited for a busy store would never answer.
                let resumed = outcome
                    .recv_timeout(crate::test_support::HANG_GUARD)
                    .expect("the worker waited at its final admission check");
                release();
                assert_eq!(resumed, allowed.then_some(Ok(())), "{lapse:?}");
                assert_eq!(latch.started(), allowed, "{lapse:?}");
                assert_eq!(latch.stopped(), !allowed, "{lapse:?}");
                assert!(!cancel.is_cancelled(), "{lapse:?}: the grant watcher ran");
            })
            .await;
        }
    }
}

/// An approved program whose identity can stop being readable, while its
/// approval stays as it was.
struct Program(Arc<AtomicBool>);

impl crate::computer_grants::AppCode for Program {
    fn identity(
        &self,
    ) -> Result<crate::computer_grants::AppIdentity, crate::computer_grants::AppIdentityUnreadable>
    {
        crate::computer_grants::SignedByFixtureTeam.identity()
    }

    fn satisfies(
        &self,
        requirement: &str,
    ) -> Result<bool, crate::computer_grants::AppIdentityUnreadable> {
        if self.0.load(Ordering::Acquire) {
            crate::computer_grants::SignedByFixtureTeam.satisfies(requirement)
        } else {
            Err(crate::computer_grants::AppIdentityUnreadable::Failed {
                detail: "the file changed".into(),
            })
        }
    }
}

/// Nobody stops these launches, so neither route may report a stop.
#[tokio::test]
async fn a_launch_whose_program_is_no_longer_confirmed_is_not_reported_as_stopped() {
    let app = app_grant().await;
    let grant_for = |readable: &Arc<AtomicBool>| {
        app.store
            .authorize(
                &app.row.holder,
                GrantDemand::App {
                    bundle: APP.into(),
                    code: Arc::new(Program(readable.clone())),
                },
            )
            .unwrap()
    };
    let cancel = cancel_for(None);
    grant_enforcement::scope(cancel.clone(), async {
        let readable = Arc::new(AtomicBool::new(true));
        grant_enforcement::track(&grant_for(&readable));
        let latch = Arc::default();
        let deadline = Instant::now() + crate::test_support::HANG_GUARD;
        let in_job = InJobLaunch::capture(None, cancel.clone(), latch, deadline).unwrap();
        assert!(in_job.begin_creation());
        let (daemon, waiter) = capture(None, &cancel);
        let lost = readable.clone();
        let (in_job, daemon) = std::thread::spawn(move || {
            lost.store(false, Ordering::Release);
            assert_eq!(in_job.resume(|| panic!("the program is unconfirmed")), None);
            let daemon = daemon.handoff(
                || Some(()),
                |_, _| -> Result<(), _> { panic!("the program is unconfirmed") },
            );
            (in_job.refusal(), daemon.map(drop))
        })
        .join()
        .unwrap();
        assert_eq!(in_job, CreateError::ProgramUnconfirmed);
        assert_eq!(daemon, Err(CreateError::ProgramUnconfirmed));
        assert!(waiter.stopped());
        assert!(!cancel.is_cancelled());
    })
    .await;
}

#[tokio::test]
async fn a_launch_without_the_service_names_a_stop_and_an_expired_deadline() {
    for (expired, stopped, expected) in [
        (true, false, CreateError::TimedOut),
        (false, true, CreateError::Stopped),
        (true, true, CreateError::Stopped),
    ] {
        for created in [false, true] {
            let cancel = cancel_for(None);
            let app = app_grant().await;
            grant_enforcement::scope(cancel.clone(), async {
                grant_enforcement::track(&app.grant);
                let now = Instant::now();
                let deadline = if expired {
                    now
                } else {
                    now + crate::test_support::HANG_GUARD
                };
                let launch =
                    InJobLaunch::capture(None, cancel.clone(), Arc::default(), deadline).unwrap();
                if stopped {
                    cancel.cancel();
                }
                if created {
                    assert_eq!(launch.resume(|| panic!("the launch had ended")), None);
                } else {
                    assert!(!launch.begin_creation());
                }
                assert_eq!(launch.refusal(), expected);
            })
            .await;
        }
    }
}

#[tokio::test]
async fn a_launch_without_the_service_needs_a_grant_that_is_still_valid() {
    let cancel = cancel_for(None);
    let app = app_grant().await;
    let deadline = Instant::now() + crate::test_support::HANG_GUARD;
    let capture = |latch: &Arc<LaunchLatch>| {
        InJobLaunch::capture(None, cancel.clone(), latch.clone(), deadline)
    };
    grant_enforcement::scope(cancel.clone(), async {
        let latch = Arc::default();
        assert!(capture(&latch).is_none(), "the call selected no grant");
        grant_enforcement::track(&app.grant);
        let launch = capture(&latch).unwrap();
        app.expire()();
        let worker = std::thread::spawn(move || launch.resume(|| panic!("the grant expired")));
        assert_eq!(worker.join().unwrap(), None);
        assert!(latch.stopped());
        assert!(!cancel.is_cancelled(), "the grant watcher ran");
    })
    .await;
}

/// The call was stopped, or its permission taken back, just before the resume.
#[tokio::test]
async fn a_launch_without_the_service_ends_when_its_call_may_no_longer_act() {
    let cancel = cancel_for(None);
    let app = app_grant().await;
    let deadline = Instant::now() + crate::test_support::HANG_GUARD;
    grant_enforcement::scope(cancel.clone(), async {
        grant_enforcement::track(&app.grant);
        let latch: Arc<LaunchLatch> = Arc::default();
        let launch = InJobLaunch::capture(None, cancel.clone(), latch.clone(), deadline).unwrap();
        let resumed = launch.resume_with(|| None::<()>, |()| panic!("the call may not act"));
        assert_eq!(resumed, None);
        assert_eq!(launch.refusal(), CreateError::Stopped);
        assert!(latch.stopped());
    })
    .await;
}
