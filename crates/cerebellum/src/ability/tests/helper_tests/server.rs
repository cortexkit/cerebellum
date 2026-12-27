use std::{
    cell::RefCell,
    collections::VecDeque,
    io,
    rc::Rc,
    sync::{mpsc, Arc, Mutex},
    thread::{self, ThreadId},
    time::{Duration, Instant},
};

use cerebellum_ability::{
    helper_server::{Clock, Server, Setup, Store, Transport, STORE_LIMIT},
    page::ScopeChoice,
    Token,
};
use serde_json::{json, Value};

use crate::ability_helper::{
    self as host, ErrorCode, PermissionStatus, Reply, Request, TokenStatus,
};

#[path = "server/choice_pages.rs"]
mod choice_pages;

type Reads = VecDeque<(Duration, VecDeque<u8>)>;
type Writes = Vec<(Duration, Vec<u8>)>;
type Calls = Arc<Mutex<Vec<(&'static str, ThreadId)>>>;

const WATCHDOG: Duration = Duration::from_secs(3);

enum Wait {
    Reply,
    ExpireAfter(mpsc::Receiver<()>),
    ReleaseAt(Duration, mpsc::Sender<()>),
    ReplyAtExpiry(mpsc::Sender<()>),
}

struct Script {
    origin: Instant,
    elapsed: Duration,
    reads: Reads,
    writes: Writes,
    waits: VecDeque<Wait>,
}

#[derive(Clone)]
struct Timeline(Rc<RefCell<Script>>);

impl Timeline {
    fn new(reads: Vec<(Duration, Vec<u8>)>, waits: Vec<Wait>) -> Self {
        Self(Rc::new(RefCell::new(Script {
            origin: Instant::now(),
            elapsed: Duration::ZERO,
            reads: reads
                .into_iter()
                .map(|(at, bytes)| (at, bytes.into()))
                .collect(),
            writes: Vec::new(),
            waits: waits.into(),
        })))
    }

    fn elapsed(&self) -> Duration {
        self.0.borrow().elapsed
    }

    async fn replies(&self) -> Vec<(Duration, Value)> {
        let writes = self.0.borrow().writes.clone();
        let bytes: Vec<_> = writes
            .iter()
            .flat_map(|(_, bytes)| bytes.iter().copied())
            .collect();
        let mut input = io::Cursor::new(bytes);
        let mut replies = Vec::new();
        for pair in writes.chunks(2) {
            let reply: Value = host::read_frame(&mut input, host::REPLY_MAX).await.unwrap();
            replies.push((pair[0].0, reply));
        }
        assert_eq!(input.position() as usize, input.get_ref().len());
        replies
    }

    fn serve(&self, store: TestStore) -> Calls {
        self.serve_with_checks(store, || Some(7), |_: &Timeline, identity| identity == 7)
    }

    fn serve_with_checks(
        &self,
        store: TestStore,
        check_self: impl FnOnce() -> Option<u8>,
        check_peer: impl FnOnce(&Self, u8) -> bool,
    ) -> Calls {
        let calls = store.calls.clone();
        Server::new(
            self.clone(),
            self.clone(),
            "test-build".into(),
            move || {
                store.record("factory");
                store
            },
            check_self,
            check_peer,
        )
        .serve();
        calls
    }
}

impl Clock for Timeline {
    fn now(&self) -> Instant {
        let script = self.0.borrow();
        script.origin + script.elapsed
    }

    fn recv_until<T>(
        &self,
        rx: &mpsc::Receiver<T>,
        deadline: Instant,
    ) -> Result<T, mpsc::RecvTimeoutError> {
        let mut script = self.0.borrow_mut();
        let until = deadline - script.origin;
        match script.waits.front() {
            Some(Wait::ReleaseAt(at, _)) if script.elapsed < *at => {
                script.elapsed = until;
                return Err(mpsc::RecvTimeoutError::Timeout);
            }
            _ => {}
        }
        match script.waits.pop_front() {
            Some(Wait::ExpireAfter(entered)) => {
                entered.recv_timeout(WATCHDOG).expect("store entered");
                script.elapsed = until;
                Err(mpsc::RecvTimeoutError::Timeout)
            }
            Some(Wait::ReplyAtExpiry(release)) => {
                script.elapsed = until;
                release.send(()).expect("store waiting for release");
                Ok(rx.recv_timeout(WATCHDOG).expect("worker replied at expiry"))
            }
            Some(Wait::ReleaseAt(_, release)) => {
                release.send(()).expect("store waiting for release");
                Ok(rx.recv_timeout(WATCHDOG).expect("worker replied"))
            }
            Some(Wait::Reply) | None => Ok(rx.recv_timeout(WATCHDOG).expect("worker replied")),
        }
    }
}

impl Transport for Timeline {
    fn read(&mut self, bytes: &mut [u8], deadline: Instant) -> io::Result<usize> {
        let mut script = self.0.borrow_mut();
        let until = deadline - script.origin;
        if let Some((at, _)) = script.reads.front() {
            if *at < until && script.elapsed < until {
                script.elapsed = script.elapsed.max(*at);
                let (_, input) = script.reads.front_mut().unwrap();
                let count = bytes.len().min(input.len());
                for byte in &mut bytes[..count] {
                    *byte = input.pop_front().unwrap();
                }
                if input.is_empty() {
                    script.reads.pop_front();
                }
                return Ok(count);
            }
        }
        script.elapsed = until;
        Err(io::ErrorKind::TimedOut.into())
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut script = self.0.borrow_mut();
        let at = script.elapsed;
        script.writes.push((at, bytes.to_vec()));
        Ok(())
    }
}

struct Block {
    entered: Option<mpsc::Sender<()>>,
    release: mpsc::Receiver<()>,
}

impl Block {
    fn wait(self) {
        if let Some(entered) = self.entered {
            entered.send(()).unwrap();
        }
        self.release.recv().unwrap();
    }
}

#[derive(Default)]
struct TestStore {
    calls: Calls,
    prompting: bool,
    choices: Arc<[ScopeChoice]>,
    call_result: Value,
    block_call: Option<Block>,
    block_proceed: Option<Block>,
}

impl TestStore {
    fn record(&self, method: &'static str) {
        self.calls
            .lock()
            .unwrap()
            .push((method, thread::current().id()));
    }
}

impl Store for TestStore {
    fn status(&mut self, tokens: &[Token], _: Instant) -> Result<Vec<TokenStatus>, ErrorCode> {
        self.record("status");
        Ok(tokens
            .iter()
            .map(|&token| TokenStatus {
                token,
                status: PermissionStatus::Granted,
            })
            .collect())
    }

    fn setup(&mut self, token: Token, _: Instant) -> Result<Setup, ErrorCode> {
        self.record("setup");
        assert_eq!(token, Token::Contacts);
        Ok(if self.prompting {
            Setup::Prompting
        } else {
            Setup::Decided(PermissionStatus::Denied)
        })
    }

    fn choices(
        &mut self,
        _: Token,
        _: &[String],
        _: Instant,
    ) -> Result<Vec<ScopeChoice>, ErrorCode> {
        self.record("choices");
        Ok(self.choices.to_vec())
    }

    fn call(
        &mut self,
        token: Token,
        op: &str,
        _: &Value,
        scope: &Value,
        _: Instant,
    ) -> Result<Value, ErrorCode> {
        self.record("call");
        assert_eq!(token, Token::Contacts);
        assert_eq!(op, "contacts.list");
        assert_eq!(scope, &json!({"group":["sample"]}));
        if let Some(block) = self.block_call.take() {
            block.wait();
        }
        Ok(std::mem::take(&mut self.call_result))
    }

    fn proceed(&mut self, token: Token) -> Result<PermissionStatus, ErrorCode> {
        self.record("proceed");
        assert_eq!(token, Token::Contacts);
        if let Some(block) = self.block_proceed.take() {
            block.wait();
        }
        Ok(PermissionStatus::Granted)
    }
}

fn assert_calls(calls: &Calls, expected: &[&str]) {
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        expected
    );
    if let Some((_, worker)) = calls.first() {
        assert_ne!(*worker, thread::current().id());
        assert!(calls.iter().all(|(_, id)| id == worker));
    }
}

async fn frame(request: &Request) -> Vec<u8> {
    let mut bytes = io::Cursor::new(Vec::new());
    host::write_frame(&mut bytes, request, host::REQUEST_MAX)
        .await
        .unwrap();
    bytes.into_inner()
}

fn call(args: Value) -> Request {
    Request::Call {
        token: Token::Contacts,
        op: "contacts.list".into(),
        args,
        scope: json!({"group":["sample"]}),
    }
}

const SETUP: Request = Request::Setup {
    token: Token::Contacts,
};

#[tokio::test]
async fn consent_can_park_past_the_backstop_and_complete_seventy_seconds_after_proceed() {
    let park = Duration::from_secs(65);
    let decision = park + Duration::from_secs(70);
    let next = decision + Duration::from_secs(59);
    let mut proceed = frame(&Request::Proceed).await;
    let rest = proceed.split_off(2);
    let status = frame(&Request::Status {
        tokens: vec![Token::Contacts],
    })
    .await;
    let (release, wait) = mpsc::channel();
    let timeline = Timeline::new(
        vec![
            (Duration::ZERO, frame(&SETUP).await),
            (Duration::ZERO, proceed),
            (park, rest),
            (next, status),
            (next, vec![]),
        ],
        vec![Wait::Reply, Wait::ReleaseAt(decision, release)],
    );
    let calls = timeline.serve(TestStore {
        prompting: true,
        block_proceed: Some(Block {
            entered: None,
            release: wait,
        }),
        ..Default::default()
    });
    assert_calls(&calls, &["factory", "setup", "proceed", "status"]);
    assert_eq!(
        timeline.replies().await,
        vec![
            (
                Duration::ZERO,
                json!({"type":"hello","build_commit":"test-build"})
            ),
            (Duration::ZERO, json!({"type":"prompting"})),
            (decision, json!({"type":"setup","status":"granted"})),
            (
                next,
                json!({"type":"status","tokens":[{"token":Token::Contacts,"status":"granted"}]})
            ),
        ]
    );
}

#[tokio::test]
async fn eof_after_proceed_does_not_wait_for_the_blocked_worker() {
    let (entered, entry) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let timeline = Timeline::new(
        vec![
            (Duration::ZERO, frame(&SETUP).await),
            (Duration::ZERO, frame(&Request::Proceed).await),
            (Duration::from_millis(30), vec![]),
        ],
        vec![Wait::Reply, Wait::ExpireAfter(entry)],
    );
    let calls = timeline.serve(TestStore {
        prompting: true,
        block_proceed: Some(Block {
            entered: Some(entered),
            release: wait,
        }),
        ..Default::default()
    });
    assert_eq!(timeline.elapsed(), Duration::from_millis(30));
    assert_calls(&calls, &["factory", "setup", "proceed"]);
    assert_eq!(timeline.replies().await.len(), 2);
    release.send(()).unwrap();
}

#[tokio::test]
async fn setup_only_enters_the_permission_api_after_proceed() {
    let inputs = vec![
        (Duration::ZERO, frame(&Request::Proceed).await),
        (Duration::ZERO, frame(&SETUP).await),
        (Duration::ZERO, vec![]),
    ];
    for (prompting, setup) in [
        (false, json!({"type":"setup","status":"denied"})),
        (true, json!({"type":"prompting"})),
    ] {
        let timeline = Timeline::new(inputs.clone(), vec![]);
        let calls = timeline.serve(TestStore {
            prompting,
            ..Default::default()
        });
        assert_calls(&calls, &["factory", "setup"]);
        let replies = timeline.replies().await;
        assert_eq!(replies.len(), 3);
        assert_eq!(
            replies[1].1,
            json!({"type":"error","code":"ability_source_failed"})
        );
        assert_eq!(replies[2].1, setup);
    }
}

#[tokio::test]
async fn idle_and_partial_frames_expire_but_eof_exits_immediately() {
    let zero = Duration::ZERO;
    let partial = frame(&SETUP).await;
    for (inputs, elapsed) in [
        (vec![(zero, vec![])], zero),
        (vec![], Duration::from_secs(60)),
        (
            vec![(Duration::from_secs(55), partial[..2].to_vec())],
            Duration::from_secs(60),
        ),
        (
            vec![(Duration::from_secs(55), partial[..6].to_vec())],
            Duration::from_secs(60),
        ),
    ] {
        let timeline = Timeline::new(inputs, vec![]);
        let calls = timeline.serve(TestStore::default());
        assert_calls(&calls, &[]);
        assert_eq!(timeline.elapsed(), elapsed);
        assert_eq!(timeline.replies().await.len(), 1);
    }
}

#[tokio::test]
async fn blocked_store_times_out_once_per_request_without_queueing_more_work() {
    let (entered, entry) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let first = Duration::ZERO;
    let again = STORE_LIMIT + Duration::from_millis(100);
    let timeline = Timeline::new(
        vec![
            (first, frame(&call(Value::Null)).await),
            (again, frame(&SETUP).await),
            (again, vec![]),
        ],
        vec![Wait::ExpireAfter(entry)],
    );
    let calls = timeline.serve(TestStore {
        block_call: Some(Block {
            entered: Some(entered),
            release: wait,
        }),
        call_result: json!("stale"),
        ..Default::default()
    });
    assert_calls(&calls, &["factory", "call"]);
    let timeout = json!({"type":"error","code":"ability_source_timeout"});
    let replies = timeline.replies().await;
    assert_eq!(replies.len(), 3);
    assert!(replies[1].0 < crate::ability_source::SOURCE_LIMIT);
    assert_eq!(
        replies[1..],
        [(STORE_LIMIT, timeout.clone()), (again, timeout)]
    );
    release.send(()).unwrap();
}

#[tokio::test]
async fn a_result_that_arrives_at_expiry_is_not_sent_or_used_as_the_next_reply() {
    let (release, wait) = mpsc::channel();
    let timeline = Timeline::new(
        vec![
            (Duration::ZERO, frame(&call(Value::Null)).await),
            (STORE_LIMIT, frame(&SETUP).await),
            (STORE_LIMIT, vec![]),
        ],
        vec![Wait::ReplyAtExpiry(release)],
    );
    let calls = timeline.serve(TestStore {
        block_call: Some(Block {
            entered: None,
            release: wait,
        }),
        call_result: json!("stale"),
        ..Default::default()
    });
    let replies = timeline.replies().await;
    assert_eq!(replies.len(), 3);
    assert_eq!(
        replies[1].1,
        json!({"type":"error","code":"ability_source_timeout"})
    );
    assert_eq!(replies[2].1, json!({"type":"setup","status":"denied"}));
    assert_calls(&calls, &["factory", "call", "setup"]);
}

#[tokio::test]
async fn refused_helper_rechecks_eof_after_a_missed_close_notification() {
    // The host sends one request, gets the refusal and closes its write half.
    // A read already in progress can time out before the next read sees EOF.
    struct MissedClose {
        timeline: Timeline,
        timeout: io::ErrorKind,
        reads: usize,
    }
    impl Transport for MissedClose {
        fn read(&mut self, buf: &mut [u8], deadline: Instant) -> io::Result<usize> {
            self.reads += 1;
            match self.reads {
                1 => self.timeline.read(buf, deadline),
                2 => {
                    let mut script = self.timeline.0.borrow_mut();
                    script.elapsed = deadline - script.origin;
                    Err(self.timeout.into())
                }
                3 => self.timeline.read(buf, deadline),
                _ => panic!("a refused helper read again after EOF"),
            }
        }

        fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
            self.timeline.write_all(bytes)
        }
    }

    for timeout in [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock] {
        let timeline = Timeline::new(
            vec![
                (Duration::ZERO, frame(&SETUP).await),
                (Duration::ZERO, vec![]),
            ],
            vec![],
        );
        Server::new(
            MissedClose {
                timeline: timeline.clone(),
                timeout,
                reads: 0,
            },
            timeline.clone(),
            "test-build".into(),
            || -> TestStore { panic!("a rejected request reached the store") },
            || Some(7),
            |_, _| false,
        )
        .serve();
        assert!(timeline.0.borrow().reads.is_empty(), "EOF was never read");
        assert_eq!(timeline.elapsed(), Duration::from_secs(1));
        let replies = timeline.replies().await;
        assert_eq!(replies.len(), 2);
        assert_eq!(
            replies[1].1,
            json!({"type":"error","code":"helper_unverified"})
        );
    }
}

#[tokio::test]
async fn verification_failure_sends_one_error_and_discards_even_malformed_input() {
    let tail = Duration::from_secs(3);
    for (self_verified, eof) in [(false, true), (true, false)] {
        let mut inputs = vec![
            (Duration::ZERO, vec![0, 0, 0, 1, b'{']),
            (tail, frame(&SETUP).await),
        ];
        if eof {
            inputs.push((tail, vec![]));
        }
        let timeline = Timeline::new(inputs, vec![]);
        let calls = timeline.serve_with_checks(
            TestStore::default(),
            || {
                assert_eq!(timeline.0.borrow().writes.len(), 2, "hello precedes checks");
                self_verified.then_some(7)
            },
            |_, identity| {
                assert!(self_verified, "peer check needs a verified identity");
                assert_eq!(identity, 7);
                false
            },
        );
        assert_calls(&calls, &[]);
        assert_eq!(
            timeline.elapsed(),
            if eof { tail } else { Duration::from_secs(60) }
        );
        assert_eq!(
            timeline.replies().await,
            vec![
                (
                    Duration::ZERO,
                    json!({"type":"hello","build_commit":"test-build"})
                ),
                (
                    Duration::ZERO,
                    json!({"type":"error","code":"helper_unverified"})
                ),
            ]
        );
    }
}

#[tokio::test]
async fn oversized_empty_or_undecodable_request_frames_end_silently() {
    for bad in [
        (host::REQUEST_MAX as u32 + 1).to_be_bytes().to_vec(),
        vec![0, 0, 0, 0],
        vec![0, 0, 0, 1, b'{'],
    ] {
        let timeline = Timeline::new(vec![(Duration::ZERO, bad)], vec![]);
        let calls = timeline.serve(TestStore::default());
        assert_calls(&calls, &[]);
        assert_eq!(
            timeline.elapsed(),
            Duration::ZERO,
            "do not wait for an oversized body"
        );
        assert_eq!(timeline.replies().await.len(), 1);
    }
}

#[tokio::test]
async fn frames_interoperate_at_the_host_limits_and_an_oversized_reply_has_no_header() {
    let zero = Duration::ZERO;
    let overhead = serde_json::to_vec(&call(json!(""))).unwrap().len();
    let request = frame(&call(json!("x".repeat(host::REQUEST_MAX - overhead)))).await;
    assert_eq!(request.len(), 4 + host::REQUEST_MAX);
    let overhead = serde_json::to_vec(&Reply::Result { value: json!("") })
        .unwrap()
        .len();
    for extra in [0, 1] {
        let length = 4 * 1024 * 1024 - overhead + extra;
        let timeline = Timeline::new(vec![(zero, request.clone()), (zero, vec![])], vec![]);
        let calls = timeline.serve(TestStore {
            call_result: json!("x".repeat(length)),
            ..Default::default()
        });
        assert_calls(&calls, &["factory", "call"]);
        let replies = timeline.replies().await;
        if extra == 0 {
            assert_eq!(replies.len(), 2);
            assert_eq!(replies[1].1["value"].as_str().unwrap().len(), length);
            assert_eq!(timeline.0.borrow().writes[3].1.len(), 4 * 1024 * 1024);
        } else {
            assert_eq!(replies.len(), 1);
            assert_eq!(timeline.0.borrow().writes.len(), 2);
        }
    }
}

#[cfg(unix)]
#[test]
fn unix_transport_bounds_a_read_when_the_peer_holds_a_partial_frame_open() {
    use std::{io::Write, os::unix::net::UnixStream};

    use cerebellum_ability::helper_server::UnixTransport;

    let (stream, mut peer) = UnixStream::pair().unwrap();
    let mut transport = UnixTransport::new(stream).unwrap();
    peer.write_all(&[0, 0]).unwrap();
    let mut partial = [0; 4];
    let count = transport
        .read(&mut partial, Instant::now() + WATCHDOG)
        .unwrap();
    assert_eq!(count, 2);
    let error = transport
        .read(
            &mut partial[count..],
            Instant::now() + Duration::from_millis(20),
        )
        .unwrap_err();
    assert!(matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ));
    drop(peer);
    assert_eq!(
        transport
            .read(&mut partial[count..], Instant::now() + WATCHDOG)
            .unwrap(),
        0
    );
}
