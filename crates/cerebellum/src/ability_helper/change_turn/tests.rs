use std::{
    io,
    path::Path,
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex as StdMutex,
    },
    task::{Context, Poll},
};

use cerebellum_ability::{helper_server::pim_changes::Text, Token};
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, DuplexStream, ReadBuf},
    task::yield_now,
};

use super::*;
use crate::{
    ability_changes::{
        image::StoredAbility,
        store::{mutations::GrantMutation, Store},
    },
    ability_helper::{
        read_frame, write_frame, Channel, Completion, ErrorCode, HelperFuture, Launcher,
        PermissionStatus, Request, TokenStatus,
    },
    terminal_arbiter::TerminalCause,
};

mod withdrawals;

const CALL: Duration = Duration::from_secs(60);

/// What the fake helper does with an `apply`.
#[derive(Clone)]
enum OnApply {
    Reply(Value),
    /// The dispatcher's own frame, as when its worker is still saving.
    TimeoutFrame,
    Malformed,
    Silent,
    Exits,
    /// Takes one byte of the frame and then no more.
    TakesOneByte,
}

struct Fake {
    on_apply: StdMutex<OnApply>,
    inspect_fails: watch::Sender<bool>,
    reply_released: watch::Sender<bool>,
    dies_when_killed: watch::Sender<bool>,
    refuses_writes: Arc<watch::Sender<bool>>,
    exit: watch::Sender<usize>,
    frames: StdMutex<Vec<Value>>,
    starts: AtomicUsize,
    kills: AtomicUsize,
}

impl Default for Fake {
    fn default() -> Self {
        let on = |value| watch::channel(value).0;
        Self {
            on_apply: StdMutex::new(OnApply::Reply(done())),
            inspect_fails: on(false),
            reply_released: on(true),
            dies_when_killed: on(true),
            refuses_writes: Arc::new(on(false)),
            exit: watch::channel(0).0,
            frames: StdMutex::default(),
            starts: AtomicUsize::new(0),
            kills: AtomicUsize::new(0),
        }
    }
}

impl Fake {
    fn count(&self, method: &str) -> usize {
        let frames = self.frames.lock().unwrap();
        frames.iter().filter(|f| f["method"] == method).count()
    }

    /// Helpers started and kills sent.
    fn processes(&self) -> (usize, usize) {
        (
            self.starts.load(Ordering::SeqCst),
            self.kills.load(Ordering::SeqCst),
        )
    }
}

struct FakeLauncher(Arc<Fake>);

impl Launcher for FakeLauncher {
    fn start<'a>(
        &'a self,
        _: UnitKind,
        _: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async {
            let number = self.0.starts.fetch_add(1, Ordering::SeqCst) + 1;
            // A small buffer, so that a helper that stops reading leaves the
            // rest of a frame unsent.
            let (host, helper) = tokio::io::duplex(64);
            tokio::spawn(serve(helper, self.0.clone()));
            Ok(Box::new(FakeProcess {
                number,
                channel: Some(FakeChannel(host, self.0.refuses_writes.clone())),
                fake: self.0.clone(),
            }) as Box<dyn Process>)
        })
    }
}

/// The host's end. It can refuse every write, as a broken socket does.
struct FakeChannel(DuplexStream, Arc<watch::Sender<bool>>);

impl AsyncRead for FakeChannel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for FakeChannel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if *self.1.borrow() {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

struct FakeProcess {
    number: usize,
    channel: Option<FakeChannel>,
    fake: Arc<Fake>,
}

impl Process for FakeProcess {
    fn channel(&mut self) -> &mut dyn Channel {
        self.channel.as_mut().unwrap()
    }
    fn has_exited(&mut self) -> io::Result<bool> {
        Ok(false)
    }
    fn kill(&mut self) -> io::Result<()> {
        self.fake.kills.fetch_add(1, Ordering::SeqCst);
        if *self.fake.dies_when_killed.borrow() {
            self.fake.exit.send_replace(self.number);
        }
        Ok(())
    }
    fn close_channel(&mut self) {
        self.channel = None;
    }
    fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
        Box::pin(async {
            let mut exit = self.fake.exit.subscribe();
            exit.wait_for(|number| *number == self.number)
                .await
                .unwrap();
            Ok(())
        })
    }
}

async fn serve(mut channel: DuplexStream, fake: Arc<Fake>) {
    let _ = serve_until_closed(&mut channel, &fake).await;
}

async fn serve_until_closed(channel: &mut DuplexStream, fake: &Fake) -> io::Result<()> {
    let hello = Reply::Hello {
        build_commit: "build".into(),
    };
    write_frame(channel, &hello, REPLY_MAX).await?;
    loop {
        let applying = fake.on_apply.lock().unwrap().clone();
        if matches!(applying, OnApply::TakesOneByte) {
            channel.read_u8().await?;
            std::future::pending::<()>().await;
        }
        let request: Value = read_frame(channel, REQUEST_MAX).await?;
        fake.frames.lock().unwrap().push(request.clone());
        let reply = match request["method"].as_str().unwrap() {
            "status" => Reply::Status {
                tokens: vec![TokenStatus {
                    token: Token::Reminders,
                    status: PermissionStatus::Granted,
                }],
            },
            "inspect" if *fake.inspect_fails.borrow() => Reply::Error {
                code: ErrorCode::AbilitySourceFailed,
            },
            "inspect" => Reply::Result {
                value: json!({"status": "refused", "code": "item_not_found"}),
            },
            "apply" => {
                let mut released = fake.reply_released.subscribe();
                released.wait_for(|released| *released).await.unwrap();
                match fake.on_apply.lock().unwrap().clone() {
                    OnApply::Reply(value) => Reply::Result { value },
                    OnApply::TimeoutFrame => Reply::Error {
                        code: ErrorCode::AbilitySourceTimeout,
                    },
                    OnApply::Malformed => Reply::Prompting,
                    OnApply::Silent => continue,
                    OnApply::Exits => return Ok(()),
                    OnApply::TakesOneByte => unreachable!(),
                }
            }
            method => panic!("unexpected {method}"),
        };
        write_frame(channel, &reply, REPLY_MAX).await?;
    }
}

fn done() -> Value {
    json!({"status": "done", "id": "task", "revision": "new"})
}

fn is_done() -> ApplyOutcome {
    ApplyOutcome::Done {
        id: "task".into(),
        revision: Some("new".into()),
        added_alerts: false,
    }
}

fn request(value: Value) -> PimChangeRequest {
    PimChangeRequest::from_frame(&serde_json::to_vec(&value).unwrap()).unwrap()
}

fn inspect_request() -> PimChangeRequest {
    request(json!({
        "method": "inspect", "token": Token::Reminders, "op": "reminders.complete",
        "args": {"list": "picked", "id": "task", "revision": "old"},
        "scope": {"list": ["picked"]},
    }))
}

fn inspect_frame() -> InspectFrame {
    InspectFrame::new(&inspect_request()).unwrap()
}

fn apply_request(op: &str, input: Value) -> PimChangeRequest {
    request(json!({
        "method": "apply", "token": Token::Reminders, "op": op, "scope": {"list": ["picked"]},
        "args": {
            "input": input,
            "approved": {
                "store": {"readable": [{"id": "picked", "resolution": {"unique": {
                    "source": "account", "kind": "list", "access": "write", "sharing": "unknown"
                }}}]},
                "place": {"name": "List", "account": "Account", "name_unique": "unknown"},
                "subject": {"kind": "existing", "fresh": {
                    "place": "picked", "item": "task", "revision": "old", "complete": "yes",
                    "details": {"reminders": {"recurring": "no", "due": "none"}}
                }, "before": {"store": "reminder", "values": {
                    "title": "Task", "notes": "", "due": {"kind": "none"},
                    "alerts": [], "done": false, "completion": {"kind": "none"}
                }}}
            },
            "expected": {"kind": "deleted"}
        }
    }))
}

fn apply_frame() -> ApplyFrame {
    ApplyFrame::new(&apply_request("reminders.complete", item())).unwrap()
}

fn item() -> Value {
    json!({"list": "picked", "id": "task", "revision": "old"})
}

fn status() -> Request {
    Request::Status {
        tokens: vec![Token::Reminders],
    }
}

fn gate() -> TerminalArbiter {
    TerminalArbiter::new(
        subc_protocol::Frame::build(
            subc_protocol::FrameType::Request,
            crate::control_flags(),
            19,
            1,
            7,
            b"{}".to_vec(),
        )
        .unwrap(),
    )
}

fn deadline(after: Duration) -> ChangeDeadline {
    ChangeDeadline::new(Instant::now() + after)
}

#[derive(Clone, Default)]
struct Ends(Arc<StdMutex<Vec<HandoffEnd>>>);

impl Ends {
    fn all(&self) -> Vec<HandoffEnd> {
        self.0.lock().unwrap().clone()
    }

    /// A commit that registers a handoff.
    async fn commit(self) -> Result<Self, &'static str> {
        Ok(self)
    }
}

impl Handoff for Ends {
    fn ended(self, end: HandoffEnd) {
        self.0.lock().unwrap().push(end);
    }
}

struct Host {
    fake: Arc<Fake>,
    turns: Arc<ChangeTurns>,
    gate: TerminalArbiter,
    ends: Ends,
}

impl Host {
    fn just_started() -> Self {
        let fake = Arc::new(Fake::default());
        let manager = Manager::with_directory(
            UnitKind::Pim,
            "build".into(),
            Arc::new(FakeLauncher(fake.clone())),
            Some("/".into()),
        );
        Self {
            fake,
            turns: Arc::new(ChangeTurns::new(Arc::new(manager))),
            gate: gate(),
            ends: Ends::default(),
        }
    }

    /// Past the time in which an older host's helper could still be saving.
    async fn running() -> Self {
        let host = Self::just_started();
        tokio::time::advance(STARTUP_HOLD).await;
        host
    }

    async fn session(&self) -> ChangeSession {
        let turn = self.turns.take(deadline(CALL), &self.gate).await;
        let turn = turn.ok().unwrap();
        turn.open_session(&self.gate).await.ok().unwrap()
    }

    async fn apply(&self) -> Result<ApplyOutcome, NotSent<&'static str>> {
        let session = self.session().await;
        session
            .apply(apply_frame(), self.ends.clone().commit())
            .await
    }

    async fn first_inspect(&self) -> Result<InspectReply, ChangeStop> {
        self.turns
            .inspect(&inspect_frame(), deadline(CALL), &self.gate)
            .await
    }

    async fn read(&self, limit: Duration) -> Result<(), Failure> {
        let end = Instant::now() + limit;
        match self.turns.helper.request(status(), end, &self.gate).await? {
            Completion::Reply(Reply::Status { .. }) => Ok(()),
            _ => panic!("expected a status"),
        }
    }

    /// The turn and the session are free, without any time passing.
    async fn assert_released(&self) {
        let before = Instant::now();
        drop(self.session().await);
        assert_eq!(Instant::now(), before);
    }
}

/// Let every task run until it waits, without letting time pass.
async fn settle() {
    for _ in 0..200 {
        yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_open_card_does_not_block_another_change_but_a_running_one_does() {
    let host = Host::running().await;
    // The first inspection returns the facts for a card. No turn is held.
    host.first_inspect().await.ok().unwrap();
    assert_eq!(host.apply().await, Ok(is_done()));

    let running = host.session().await;
    let mut next = pin!(host.turns.take(deadline(CALL), &host.gate));
    tokio::select! {
        biased;
        _ = &mut next => panic!("two changes held the turn"),
        _ = sleep(Duration::from_secs(20)) => {}
    }
    drop(running);
    assert!(next.await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_change_whose_time_passes_in_the_queue_is_expired() {
    let host = Host::running().await;
    let running = host.session().await;
    let before = Instant::now();
    let queued = host
        .turns
        .take(deadline(Duration::from_secs(25)), &host.gate);
    assert_eq!(queued.await.err(), Some(ChangeStop::Expired));
    assert_eq!(Instant::now() - before, Duration::from_secs(15));

    let mut queued = pin!(host.turns.take(deadline(CALL), &host.gate));
    tokio::select! {
        biased;
        _ = &mut queued => panic!("two changes held the turn"),
        _ = settle() => {}
    }
    assert!(host.gate.stop(TerminalCause::Cancelled));
    assert_eq!(queued.await.err(), Some(ChangeStop::Cancelled));
    drop(running);
    assert_eq!(host.fake.count("apply"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_change_that_is_not_sent_releases_a_healthy_helper_at_once() {
    let host = Host::running().await;
    // The second inspection refuses, so the caller just lets go.
    let mut session = host.session().await;
    let inspected = session.inspect(&inspect_frame(), &host.gate).await;
    assert!(matches!(
        inspected.ok().unwrap(),
        InspectReply::Refused {
            code: ChangeRefusal::ItemNotFound
        }
    ));
    drop(session);
    host.assert_released().await;

    // The commit refuses.
    let refused = host
        .session()
        .await
        .apply(apply_frame(), async { Err::<Ends, _>("withdrawn") });
    assert_eq!(refused.await, Err(NotSent::Commit("withdrawn")));
    host.assert_released().await;
    assert!(host.ends.all().is_empty());

    // The commit registers the handoff, but the last start time has passed.
    let soon = deadline(SOURCE_LIMIT + Duration::from_secs(1));
    let turn = host.turns.take(soon, &host.gate).await.ok().unwrap();
    let session = turn.open_session(&host.gate).await.ok().unwrap();
    let late = session.apply(apply_frame(), async {
        sleep(Duration::from_secs(2)).await;
        host.ends.clone().commit().await
    });
    assert_eq!(late.await, Err(NotSent::Stopped(ChangeStop::Expired)));
    assert_eq!(host.ends.all(), [HandoffEnd::Refused]);
    host.assert_released().await;

    assert_eq!(host.fake.count("apply"), 0);
    assert_eq!(host.fake.processes(), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn a_failed_first_write_is_not_sent_and_does_not_wait_for_an_exit() {
    let host = Host::running().await;
    host.fake.dies_when_killed.send_replace(false);
    let session = host.session().await;
    host.fake.refuses_writes.send_replace(true);
    let before = Instant::now();
    let failed = session.apply(apply_frame(), host.ends.clone().commit());
    assert_eq!(
        failed.await,
        Err(NotSent::Stopped(ChangeStop::HelperUnavailable))
    );
    assert_eq!(Instant::now(), before);
    assert_eq!(host.ends.all(), [HandoffEnd::Refused]);
    host.fake.refuses_writes.send_replace(false);
    host.assert_released().await;
    assert_eq!(host.fake.count("apply"), 0);
}

#[tokio::test(start_paused = true)]
async fn a_failed_inspect_ends_the_helper_like_any_failed_read() {
    let host = Host::running().await;
    host.fake.inspect_fails.send_replace(true);
    let mut session = host.session().await;
    let failed = session.inspect(&inspect_frame(), &host.gate).await;
    assert_eq!(failed.err(), Some(ChangeStop::HelperUnavailable));
    assert_eq!(host.fake.processes(), (1, 1));
    drop(session);
    host.assert_released().await;
}

#[tokio::test(start_paused = true)]
async fn a_valid_reply_ends_the_turn_and_keeps_the_helper() {
    let host = Host::running().await;
    assert_eq!(host.apply().await, Ok(is_done()));
    *host.fake.on_apply.lock().unwrap() =
        OnApply::Reply(json!({"status": "refused", "code": "not_saved"}));
    assert_eq!(
        host.apply().await,
        Ok(ApplyOutcome::Refused(ChangeRefusal::NotSaved))
    );
    assert_eq!(host.ends.all(), [HandoffEnd::Done, HandoffEnd::Refused]);
    host.assert_released().await;
    assert_eq!(host.fake.processes(), (1, 0));
    assert_eq!(host.fake.count("apply"), 2);
}

#[tokio::test(start_paused = true)]
async fn every_reply_that_proves_nothing_kills_the_helper_and_waits_for_its_exit() {
    for (name, on_apply, answered_after) in [
        ("unknown", OnApply::Reply(json!({"status": "unknown"})), 0),
        (
            "done without a revision",
            OnApply::Reply(json!({"status": "done", "id": "task"})),
            0,
        ),
        ("error", OnApply::TimeoutFrame, 0),
        ("malformed", OnApply::Malformed, 0),
        ("closed", OnApply::Exits, 0),
        ("missing", OnApply::Silent, 10),
        ("part of the request", OnApply::TakesOneByte, 10),
    ] {
        let host = Host::running().await;
        host.fake.dies_when_killed.send_replace(false);
        *host.fake.on_apply.lock().unwrap() = on_apply;
        let session = host.session().await;
        let before = Instant::now();
        let outcome = session
            .apply(apply_frame(), host.ends.clone().commit())
            .await;
        // The caller gets its answer without waiting for the exit.
        assert_eq!(outcome, Ok(ApplyOutcome::Uncertain), "{name}");
        assert_eq!(
            Instant::now() - before,
            Duration::from_secs(answered_after),
            "{name}"
        );
        settle().await;
        assert_eq!(host.fake.processes(), (1, 1), "{name}");
        assert!(host.ends.all().is_empty(), "{name}");
        let mut next = pin!(host.turns.take(deadline(CALL), &host.gate));
        tokio::select! {
            biased;
            _ = &mut next => panic!("{name}: the helper may still be saving"),
            _ = sleep(Duration::from_secs(4)) => {}
        }
        host.fake.exit.send_replace(1);
        assert!(next.await.is_ok(), "{name}");
        assert_eq!(host.ends.all(), [HandoffEnd::Uncertain], "{name}");
        assert!(host.fake.count("apply") <= 1, "{name}");
        assert_eq!(host.fake.processes().0, 1, "{name}");
    }
}

#[tokio::test(start_paused = true)]
async fn changes_are_refused_while_a_killed_helper_has_not_exited_but_reads_go_on() {
    let host = Host::running().await;
    host.fake.dies_when_killed.send_replace(false);
    *host.fake.on_apply.lock().unwrap() = OnApply::Reply(json!({"status": "unknown"}));
    assert_eq!(host.apply().await, Ok(ApplyOutcome::Uncertain));

    // Both already wait when the host stops waiting for the exit.
    let before = Instant::now();
    let (queued, inspected) = tokio::join!(
        host.turns.take(deadline(CALL), &host.gate),
        host.first_inspect()
    );
    assert_eq!(queued.err(), Some(ChangeStop::HelperUnavailable));
    assert_eq!(inspected.err(), Some(ChangeStop::HelperUnavailable));
    assert_eq!(Instant::now() - before, Duration::from_secs(5));

    sleep(Duration::from_secs(600)).await;
    let before = Instant::now();
    let queued = host.turns.take(deadline(CALL), &host.gate).await;
    assert_eq!(queued.err(), Some(ChangeStop::HelperUnavailable));
    assert_eq!(
        host.first_inspect().await.err(),
        Some(ChangeStop::HelperUnavailable)
    );
    assert_eq!(host.read(SOURCE_LIMIT).await, Ok(()));
    assert_eq!(Instant::now(), before);
    assert_eq!(host.fake.count("inspect"), 0);
    assert_eq!(host.fake.starts.load(Ordering::SeqCst), 2);
    assert!(host.ends.all().is_empty());

    host.fake.exit.send_replace(1);
    settle().await;
    assert_eq!(host.ends.all(), [HandoffEnd::Uncertain]);
    *host.fake.on_apply.lock().unwrap() = OnApply::Reply(done());
    host.first_inspect().await.ok().unwrap();
    assert_eq!(host.apply().await, Ok(is_done()));
    assert_eq!(host.fake.count("apply"), 2);
}

#[tokio::test(start_paused = true)]
async fn a_new_host_holds_changes_for_ten_seconds_but_not_reads_or_first_inspections() {
    let host = Host::just_started();
    let started = Instant::now();
    assert_eq!(host.read(SOURCE_LIMIT).await, Ok(()));
    host.first_inspect().await.ok().unwrap();
    assert_eq!(Instant::now(), started);

    let short = host
        .turns
        .take(deadline(Duration::from_secs(15)), &host.gate);
    assert_eq!(short.await.err(), Some(ChangeStop::Expired));
    assert_eq!(Instant::now() - started, Duration::from_secs(5));
    assert_eq!(host.apply().await, Ok(is_done()));
    assert_eq!(Instant::now() - started, Duration::from_secs(10));
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_call_does_not_end_an_exchange_that_has_begun() {
    let host = Host::running().await;
    host.fake.reply_released.send_replace(false);
    let session = host.session().await;
    {
        let mut apply = pin!(session.apply(apply_frame(), host.ends.clone().commit()));
        tokio::select! {
            biased;
            _ = &mut apply => panic!("the reply is held"),
            _ = settle() => {}
        }
        assert!(host.gate.stop(TerminalCause::Cancelled));
    }
    settle().await;
    assert_eq!(host.fake.count("apply"), 1);
    assert_eq!(host.fake.processes(), (1, 0));
    assert!(host.ends.all().is_empty());
    // It still holds the turn.
    let other = gate();
    let queued = host.turns.take(deadline(Duration::from_secs(12)), &other);
    assert_eq!(queued.await.err(), Some(ChangeStop::Expired));

    host.fake.reply_released.send_replace(true);
    settle().await;
    assert_eq!(host.ends.all(), [HandoffEnd::Done]);
    assert_eq!(host.fake.processes(), (1, 0));
    assert!(host.turns.take(deadline(CALL), &other).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_read_that_gives_up_behind_a_change_leaves_its_helper_alone() {
    let host = Host::running().await;
    host.fake.reply_released.send_replace(false);
    let (outcome, ()) = tokio::join!(host.apply(), async {
        settle().await;
        let read = host.read(Duration::from_secs(3)).await;
        assert_eq!(read, Err(Failure::TimedOut));
        host.fake.reply_released.send_replace(true);
    });
    assert_eq!(outcome, Ok(is_done()));
    assert_eq!(host.fake.processes(), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn a_withdrawal_commits_while_a_change_holds_the_turn_and_the_session() {
    let home = ScratchDir::new("organizer-change-turn");
    let store = Store::open(&home);
    let withdraw = || {
        let mut store = store.load(|| true).unwrap();
        let pairs = [("fonso", StoredAbility::Reminders)];
        store
            .with_grant_mutation(&pairs, GrantMutation::Revoke, || {}, || ())
            .unwrap();
        assert_eq!(store.remove_rule("change-rule-none", |_| {}), Ok(false));
    };
    let host = Host::running().await;
    host.fake.reply_released.send_replace(false);
    let (outcome, ()) = tokio::join!(host.apply(), async {
        settle().await;
        assert_eq!(host.fake.count("apply"), 1);
        assert!(host.turns.turn.try_lock().is_err());
        assert!(host.turns.helper.session.try_lock().is_err());
        let before = Instant::now();
        withdraw();
        assert_eq!(Instant::now(), before);
        host.fake.reply_released.send_replace(true);
    });
    assert_eq!(outcome, Ok(is_done()));
}

#[test]
fn a_reply_must_match_the_change_and_a_frame_its_method_and_size() {
    let finished = |frame: &ApplyFrame, value| frame.finished(Reply::Result { value }).is_some();
    let edit = apply_frame();
    let delete = ApplyFrame::new(&apply_request("reminders.delete", item())).unwrap();
    let create = ApplyFrame::new(&apply_request(
        "reminders.create",
        json!({"list": "picked", "fields": {"title": "New"}}),
    ))
    .unwrap();
    let alerts = json!({"status": "done", "id": "x", "revision": "r", "added_alerts": true});
    assert!(finished(&create, alerts.clone()));
    assert!(!finished(&edit, alerts));
    assert!(finished(&edit, done()));
    assert!(!finished(&delete, done()));
    assert!(finished(&delete, json!({"status": "done", "id": "task"})));
    assert!(!finished(&delete, json!({"status": "done", "id": "other"})));
    assert!(!finished(
        &create,
        json!({"status": "done", "id": "", "revision": "r"})
    ));

    assert_eq!(
        ApplyFrame::new(&inspect_request()).err(),
        Some(FrameError::Invalid)
    );
    let mut request = apply_request("reminders.complete", item());
    assert_eq!(InspectFrame::new(&request).err(), Some(FrameError::Invalid));
    let PimChangeRequest::Apply { args, .. } = &mut request else {
        unreachable!()
    };
    args.approved.place.name = Text::new(Some(&"x".repeat(REQUEST_MAX)));
    let oversized = ApplyFrame::new(&request).err();
    assert_eq!(oversized, Some(FrameError::TooLarge));
}
