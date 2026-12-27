use super::*;
use crate::ability_grants::{
    card_picks::{OfferedPicks, Target},
    Reach,
};
use crate::{
    ability::helper::Helpers, ability_helper::*, ability_source::SOURCE_LIMIT,
    terminal_arbiter::TerminalCause,
};
use std::{
    collections::VecDeque,
    future::Future,
    io,
    path::Path,
    pin::Pin,
    sync::atomic::AtomicBool,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    time::{advance, Duration, Instant},
};

#[path = "helper_tests/offers.rs"]
mod offers;
#[path = "helper_tests/server.rs"]
mod server;
#[path = "helper_tests/wire.rs"]
mod wire;

#[derive(Clone, Copy)]
enum Fault {
    None,
    Oversized,
    Malformed,
    Exit,
}

#[derive(Clone)]
struct Config {
    commit: &'static str,
    start_error: bool,
    status: PermissionStatus,
    status_delay: Duration,
    prompting: bool,
    hang: bool,
    hang_call: bool,
    hang_after_proceed: bool,
    setup_status: Option<PermissionStatus>,
    fault: Fault,
    unverified_at: Option<&'static str>,
    timeout_at: Option<&'static str>,
    result: Value,
    choice_replies: VecDeque<Option<Value>>,
    choice_delay: Duration,
    stop_at_prompt: Option<Arc<TerminalArbiter>>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            commit: "same-commit",
            start_error: false,
            status: PermissionStatus::Granted,
            status_delay: Duration::ZERO,
            prompting: false,
            hang: false,
            hang_call: false,
            hang_after_proceed: false,
            setup_status: None,
            fault: Fault::None,
            unverified_at: None,
            timeout_at: None,
            result: json!({"items":[]}),
            choice_replies: VecDeque::new(),
            choice_delay: Duration::ZERO,
            stop_at_prompt: None,
        }
    }
}

#[derive(Default)]
struct Fake {
    config: Mutex<Config>,
    frames: Mutex<Vec<Value>>,
    starts: AtomicUsize,
    kills: AtomicUsize,
    reaps: AtomicUsize,
    closes: AtomicUsize,
    drops: AtomicUsize,
    request_apis: AtomicUsize,
    idle_exited: AtomicBool,
    hold_reply: AtomicBool,
    hold_reap: AtomicBool,
    reap_wake: tokio::sync::Notify,
}

struct FakeLauncher(Arc<Fake>);
impl Launcher for FakeLauncher {
    fn start<'a>(
        &'a self,
        kind: UnitKind,
        path: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async move {
            assert!(path.is_absolute());
            assert_eq!(path.parent(), std::env::current_exe().unwrap().parent());
            assert_eq!(
                path.file_name().unwrap(),
                if kind == UnitKind::Pim {
                    "ck-cerebellum-pim"
                } else {
                    "ck-cerebellum-fda"
                }
            );
            self.0.starts.fetch_add(1, Ordering::SeqCst);
            let config = self.0.config.lock().unwrap().clone();
            if config.start_error {
                return Err(io::Error::other("absent, not startable or unverified"));
            }
            self.0.idle_exited.store(false, Ordering::SeqCst);
            let mut channel = FakeChannel {
                fake: self.0.clone(),
                input: vec![],
                output: VecDeque::new(),
                eof: false,
                reply_delay: None,
                stop_after_read: None,
            };
            channel.reply(Reply::Hello {
                build_commit: config.commit.into(),
            });
            Ok(Box::new(FakeProcess { channel }) as Box<dyn Process>)
        })
    }
}

struct FakeProcess {
    channel: FakeChannel,
}
impl Drop for FakeProcess {
    fn drop(&mut self) {
        self.channel.fake.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl Process for FakeProcess {
    fn channel(&mut self) -> &mut dyn Channel {
        &mut self.channel
    }
    fn has_exited(&mut self) -> io::Result<bool> {
        Ok(self.channel.fake.idle_exited.load(Ordering::SeqCst))
    }
    fn kill(&mut self) -> io::Result<()> {
        self.channel.fake.kills.fetch_add(1, Ordering::SeqCst);
        self.channel.eof = true;
        Ok(())
    }
    fn close_channel(&mut self) {
        self.channel.fake.closes.fetch_add(1, Ordering::SeqCst);
        self.channel.eof = true;
    }
    fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
        Box::pin(async {
            while self.channel.fake.hold_reap.load(Ordering::SeqCst) {
                self.channel.fake.reap_wake.notified().await;
            }
            self.channel.fake.reaps.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

struct FakeChannel {
    fake: Arc<Fake>,
    input: Vec<u8>,
    output: VecDeque<u8>,
    eof: bool,
    reply_delay: Option<Pin<Box<tokio::time::Sleep>>>,
    stop_after_read: Option<Arc<TerminalArbiter>>,
}
impl FakeChannel {
    fn reply(&mut self, reply: Reply) {
        let body = serde_json::to_vec(&reply).unwrap();
        self.output.extend((body.len() as u32).to_be_bytes());
        self.output.extend(body);
    }

    fn delay_reply(&mut self, delay: Duration) {
        if !delay.is_zero() {
            self.reply_delay = Some(Box::pin(tokio::time::sleep(delay)));
        }
    }

    fn request(&mut self, request: Value) {
        self.fake.frames.lock().unwrap().push(request.clone());
        let config = self.fake.config.lock().unwrap().clone();
        match config.fault {
            Fault::Oversized => {
                self.output.extend(((REPLY_MAX + 1) as u32).to_be_bytes());
                return;
            }
            Fault::Malformed => {
                self.output.extend([0, 0, 0, 1, b'{']);
                return;
            }
            Fault::Exit => {
                self.eof = true;
                return;
            }
            Fault::None => {}
        }
        let method = request["method"].as_str().unwrap();
        if config.unverified_at == Some(method) {
            self.reply(Reply::Error {
                code: ErrorCode::HelperUnverified,
            });
            return;
        }
        if config.timeout_at == Some(method) {
            self.reply(Reply::Error {
                code: ErrorCode::AbilitySourceTimeout,
            });
            return;
        }
        match method {
            "status" if !config.hang => {
                self.delay_reply(config.status_delay);
                let tokens: Vec<Token> = serde_json::from_value(request["tokens"].clone()).unwrap();
                self.reply(Reply::Status {
                    tokens: tokens
                        .into_iter()
                        .map(|token| TokenStatus {
                            token,
                            status: config.status,
                        })
                        .collect(),
                });
            }
            "setup" if config.prompting => {
                self.reply(Reply::Prompting);
                self.stop_after_read = config.stop_at_prompt;
            }
            "setup" if !config.hang => self.reply(Reply::Setup {
                status: config.status,
            }),
            "proceed" => {
                self.fake.request_apis.fetch_add(1, Ordering::SeqCst);
                if !config.hang && !config.hang_after_proceed {
                    let status = config.setup_status.unwrap_or(config.status);
                    self.fake.config.lock().unwrap().status = status;
                    self.reply(Reply::Setup { status });
                }
            }
            "choices" => {
                let result = self.fake.config.lock().unwrap().choice_replies.pop_front();
                if let Some(value) = result.unwrap_or(Some(config.result)) {
                    self.delay_reply(config.choice_delay);
                    self.reply(Reply::Result { value });
                }
            }
            "call" if !config.hang_call => self.reply(Reply::Result {
                value: config.result,
            }),
            _ => {}
        }
    }
}

impl AsyncRead for FakeChannel {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.fake.hold_reply.load(Ordering::SeqCst) {
            return Poll::Pending;
        }
        if let Some(delay) = self.reply_delay.as_mut() {
            if delay.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.reply_delay = None;
        }
        if self.output.is_empty() {
            return if self.eof {
                Poll::Ready(Ok(()))
            } else {
                Poll::Pending
            };
        }
        while buf.remaining() > 0 {
            let Some(byte) = self.output.pop_front() else {
                break;
            };
            buf.put_slice(&[byte]);
        }
        if self.output.is_empty() {
            if let Some(gate) = self.stop_after_read.take() {
                assert!(gate.stop(TerminalCause::Cancelled));
            }
        }
        Poll::Ready(Ok(()))
    }
}
impl AsyncWrite for FakeChannel {
    fn poll_write(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.input.extend_from_slice(bytes);
        while self.input.len() >= 4 {
            let len = u32::from_be_bytes(self.input[..4].try_into().unwrap()) as usize;
            assert!(len <= REQUEST_MAX);
            if self.input.len() < len + 4 {
                break;
            }
            let request = serde_json::from_slice(&self.input[4..len + 4]).unwrap();
            self.input.drain(..len + 4);
            self.request(request);
        }
        Poll::Ready(Ok(bytes.len()))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn fixture_helper(config: Config) -> (Planes, Arc<Fake>) {
    let mut planes = fixture(Arc::new(FakeStatus::default()), Platform::MacOs);
    let abilities = &mut Arc::get_mut(&mut planes.management).unwrap().abilities;
    let fake = install_helper(abilities, config);
    (planes, fake)
}

fn install_helper(abilities: &mut AbilityPlane, config: Config) -> Arc<Fake> {
    let fake = Arc::new(Fake {
        config: Mutex::new(config),
        ..Default::default()
    });
    abilities.helpers = Some(Helpers::new(
        "same-commit".into(),
        Arc::new(FakeLauncher(fake.clone())),
    ));
    fake
}

impl AbilityPlane {
    pub(crate) fn for_permission_setup_test() -> (Self, impl Fn(PermissionStatus)) {
        let mut abilities = Self::new(Platform::MacOs, Arc::new(FakeStatus::default()), true);
        let fake = install_helper(
            &mut abilities,
            Config {
                status: PermissionStatus::Denied,
                ..Config::default()
            },
        );
        (abilities, move |status| {
            fake.config.lock().unwrap().status = status
        })
    }

    pub(crate) fn for_access_setup_tests(unavailable: bool) -> Self {
        let mut abilities = Self::new(Platform::MacOs, Arc::new(FakeStatus::default()), true);
        install_helper(
            &mut abilities,
            Config {
                status: if unavailable {
                    PermissionStatus::SourceMissing
                } else {
                    PermissionStatus::Undecided
                },
                prompting: true,
                setup_status: Some(PermissionStatus::Denied),
                ..Config::default()
            },
        );
        abilities
    }
}

fn setup_request(token: Token) -> Value {
    json!({"method":SETUP, "params":{"token":token.as_str()}})
}
async fn rows(planes: &Planes) -> Vec<Value> {
    planes
        .browser
        .journal_export_for_test()
        .await
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}
async fn dispatch_setup(
    planes: &Planes,
    gate: Arc<TerminalArbiter>,
) -> Result<Option<Value>, Refusal> {
    let body = setup_request(Token::Contacts);
    dispatch(
        &planes.management.abilities,
        &planes.browser,
        &facts("prefrontal"),
        SETUP,
        body.as_object().unwrap(),
        gate,
    )
    .await
}

#[tokio::test]
async fn helper_first_need_revision_and_launch_failures_are_fail_closed() {
    for (config, expected) in [
        (
            Config {
                start_error: true,
                ..Default::default()
            },
            "helper_unverified",
        ),
        (
            Config {
                commit: "another-commit",
                ..Default::default()
            },
            "helper_revision_mismatch",
        ),
    ] {
        let (planes, fake) = fixture_helper(config);
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        let described = body(&reserved(&planes, json!({"method":DESCRIBE})).await);
        assert!(described["tokens"]
            .as_array()
            .unwrap()
            .iter()
            .all(|token| token["unavailable_reason"] == expected));
        assert!(fake.frames.lock().unwrap().is_empty());
        assert_eq!(
            body(&reserved(&planes, setup_request(Token::Contacts)).await)["code"],
            expected
        );
    }
}

#[tokio::test]
async fn helper_peer_verification_error_refuses_every_request_and_reaps() {
    let token = Token::Contacts;
    let choices = json!({"method":SCOPE_CHOICES,"params":{"token":token,"key":"group"}});
    for (method, request_body, expected) in [
        ("status", list(token, 10), &["status"][..]),
        ("setup", setup_request(token), &["setup"][..]),
        ("choices", choices, &["status", "choices"][..]),
        ("call", list(token, 10), &["status", "call"][..]),
        ("proceed", setup_request(token), &["setup", "proceed"][..]),
    ] {
        let (planes, fake) = fixture_helper(Config {
            prompting: method == "proceed",
            unverified_at: Some(method),
            ..Default::default()
        });
        assert_refusal(&reserved(&planes, request_body).await, "helper_unverified");
        assert_eq!(
            fake.frames
                .lock()
                .unwrap()
                .iter()
                .map(|frame| frame["method"].as_str().unwrap())
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
        assert_eq!(fake.kills.load(Ordering::SeqCst), 1);
        assert_eq!(fake.closes.load(Ordering::SeqCst), 1);
        assert_eq!(fake.reaps.load(Ordering::SeqCst), 1);

        *fake.config.lock().unwrap() = Config::default();
        assert_eq!(
            body(&reserved(&planes, setup_request(token)).await),
            json!({"state":"granted"})
        );
        assert_eq!(fake.starts.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn probed_macos_13_keeps_contacts_available_without_starting_pim_for_other_tokens() {
    let (mut planes, fake) = fixture_helper(Config::default());
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .macos_14_or_newer = macos_14_or_newer(Ok(13));

    for token in [Token::Calendar, Token::Reminders] {
        assert_refusal(
            &reserved(&planes, setup_request(token)).await,
            "os_unsupported",
        );
    }
    assert_eq!(fake.starts.load(Ordering::SeqCst), 0);

    let description = body(&reserved(&planes, json!({"method":DESCRIBE})).await);
    let tokens = description["tokens"].as_array().unwrap();
    for token in [Token::Calendar, Token::Reminders] {
        let entry = tokens
            .iter()
            .find(|row| row["token"] == token.as_str())
            .unwrap();
        assert_eq!(entry["unavailable_reason"], "os_unsupported");
    }
    let contacts = tokens
        .iter()
        .find(|row| row["token"] == Token::Contacts.as_str())
        .unwrap();
    assert_eq!(contacts["available"], true);
    {
        let frames = fake.frames.lock().unwrap();
        assert_eq!(frames.len(), 2);
        assert!(frames.contains(&json!({"method":"status", "tokens":[Token::Contacts]})));
        assert!(
            frames.contains(&json!({"method":"status", "tokens":[Token::Messages, Token::Mail]}))
        );
    }
    assert_eq!(
        body(&reserved(&planes, setup_request(Token::Contacts)).await),
        json!({"state":"granted"})
    );
}

#[tokio::test]
async fn helper_peer_verification_describe_preserves_os_unsupported() {
    for (major, version_supported) in [(14, true), (13, false)] {
        let (mut planes, fake) = fixture_helper(Config {
            unverified_at: Some("status"),
            ..Default::default()
        });
        Arc::get_mut(&mut planes.management)
            .unwrap()
            .abilities
            .macos_14_or_newer = macos_14_or_newer(Ok(major));
        let description = body(&reserved(&planes, json!({"method":DESCRIBE})).await);
        let tokens = description["tokens"].as_array().unwrap();
        assert_eq!(tokens.len(), 5);
        for token in [
            Token::Calendar,
            Token::Reminders,
            Token::Contacts,
            Token::Messages,
            Token::Mail,
        ] {
            let entry = tokens
                .iter()
                .find(|row| row["token"] == token.as_str())
                .unwrap();
            let reason =
                if !version_supported && matches!(token, Token::Calendar | Token::Reminders) {
                    "os_unsupported"
                } else {
                    "helper_unverified"
                };
            assert_eq!(entry["available"], false);
            assert_eq!(entry["unavailable_reason"], reason);
        }
        let frames = fake.frames.lock().unwrap();
        let pim = frames
            .iter()
            .find(|frame| {
                frame["tokens"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(Token::Contacts))
            })
            .unwrap();
        assert_eq!(
            pim["tokens"],
            if version_supported {
                json!([Token::Calendar, Token::Reminders, Token::Contacts])
            } else {
                json!([Token::Contacts])
            }
        );
        assert_eq!(fake.reaps.load(Ordering::SeqCst), 2);
    }
}

fn contacts_status() -> Request {
    Request::Status {
        tokens: vec![Token::Contacts],
    }
}

fn contacts_gate() -> TerminalArbiter {
    TerminalArbiter::new(request(setup_request(Token::Contacts)))
}

#[tokio::test]
async fn helper_matching_unknown_commits_are_refused() {
    let fake = Arc::new(Fake {
        config: Mutex::new(Config {
            commit: "unknown",
            ..Default::default()
        }),
        ..Default::default()
    });
    let manager = Manager::new(
        UnitKind::Pim,
        "unknown".into(),
        Arc::new(FakeLauncher(fake.clone())),
    );
    let result = manager
        .request(
            contacts_status(),
            Instant::now() + SOURCE_LIMIT,
            &contacts_gate(),
        )
        .await;
    assert!(matches!(result, Err(Failure::RevisionMismatch)));
    assert!(fake.frames.lock().unwrap().is_empty());
    assert_eq!(fake.reaps.load(Ordering::SeqCst), 1);
}

async fn assert_granted_status(manager: &Manager, gate: &TerminalArbiter) {
    let Ok(Completion::Reply(Reply::Status { tokens })) = manager
        .request(contacts_status(), Instant::now() + SOURCE_LIMIT, gate)
        .await
    else {
        panic!("expected a status reply");
    };
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].token, Token::Contacts);
    assert_eq!(tokens[0].status, PermissionStatus::Granted);
}

#[tokio::test(start_paused = true)]
async fn helper_dropped_exchange_does_not_read_an_abandoned_reply() {
    let fake = Arc::new(Fake::default());
    let manager = Manager::new(
        UnitKind::Pim,
        "same-commit".into(),
        Arc::new(FakeLauncher(fake.clone())),
    );
    let gate = contacts_gate();
    assert_granted_status(&manager, &gate).await;

    fake.config.lock().unwrap().status = PermissionStatus::Denied;
    fake.hold_reply.store(true, Ordering::SeqCst);
    let mut abandoned =
        Box::pin(manager.request(contacts_status(), Instant::now() + SOURCE_LIMIT, &gate));
    tokio::select! {
        biased;
        _ = &mut abandoned => panic!("the reply should still be held"),
        _ = tokio::task::yield_now() => {},
    }
    assert_eq!(fake.frames.lock().unwrap().len(), 2);
    drop(abandoned);

    // The old channel has Denied queued; only a new session can return Granted.
    fake.config.lock().unwrap().status = PermissionStatus::Granted;
    fake.hold_reply.store(false, Ordering::SeqCst);
    assert_granted_status(&manager, &gate).await;
    assert_eq!(fake.starts.load(Ordering::SeqCst), 2);
    assert_eq!(fake.drops.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn helper_dropped_terminate_does_not_reuse_the_session() {
    let fake = Arc::new(Fake::default());
    let manager = Manager::new(
        UnitKind::Pim,
        "same-commit".into(),
        Arc::new(FakeLauncher(fake.clone())),
    );
    let gate = contacts_gate();
    fake.config.lock().unwrap().fault = Fault::Malformed;
    fake.hold_reap.store(true, Ordering::SeqCst);
    let mut abandoned =
        Box::pin(manager.request(contacts_status(), Instant::now() + SOURCE_LIMIT, &gate));
    tokio::select! {
        biased;
        _ = &mut abandoned => panic!("termination should be waiting for reap"),
        _ = tokio::task::yield_now() => {},
    }
    assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fake.kills.load(Ordering::SeqCst), 1);
    assert_eq!(fake.closes.load(Ordering::SeqCst), 1);
    assert_eq!(fake.reaps.load(Ordering::SeqCst), 0);
    drop(abandoned);
    assert_eq!(fake.drops.load(Ordering::SeqCst), 1);

    fake.config.lock().unwrap().fault = Fault::None;
    fake.hold_reap.store(false, Ordering::SeqCst);
    assert_granted_status(&manager, &gate).await;
    assert_eq!(fake.starts.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn helper_idle_death_is_reaped_and_replaced_and_channel_expires_at_thirty_seconds() {
    let (planes, fake) = fixture_helper(Config::default());
    reserved(&planes, setup_request(Token::Contacts)).await;
    assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
    fake.idle_exited.store(true, Ordering::SeqCst);
    assert_eq!(
        body(&reserved(&planes, setup_request(Token::Contacts)).await),
        json!({"state":"granted"})
    );
    assert_eq!(fake.starts.load(Ordering::SeqCst), 2);
    assert_eq!(fake.reaps.load(Ordering::SeqCst), 1);
    advance(Duration::from_secs(29)).await;
    assert_eq!(fake.closes.load(Ordering::SeqCst), 1);
    advance(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(fake.closes.load(Ordering::SeqCst), 2);
    assert_eq!(fake.reaps.load(Ordering::SeqCst), 2);
    assert_eq!(fake.kills.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn helper_source_deadline_bad_frames_and_inflight_exit_kill_and_reap() {
    for (config, expected) in [
        (
            Config {
                hang: true,
                ..Default::default()
            },
            "ability_source_timeout",
        ),
        (
            Config {
                fault: Fault::Oversized,
                ..Default::default()
            },
            "ability_source_failed",
        ),
        (
            Config {
                fault: Fault::Malformed,
                ..Default::default()
            },
            "ability_source_failed",
        ),
        (
            Config {
                fault: Fault::Exit,
                ..Default::default()
            },
            "ability_source_failed",
        ),
    ] {
        let (planes, fake) = fixture_helper(config);
        let before = Instant::now();
        assert_eq!(
            body(&reserved(&planes, setup_request(Token::Contacts)).await)["code"],
            expected
        );
        if expected == "ability_source_timeout" {
            assert_eq!(Instant::now() - before, Duration::from_secs(10));
        }
        assert_eq!(fake.kills.load(Ordering::SeqCst), 1);
        assert_eq!(fake.reaps.load(Ordering::SeqCst), 1);
        assert_eq!(rows(&planes).await[0]["detail"]["outcome"], expected);
    }
}

#[tokio::test]
async fn helper_decided_permissions_never_prompt_and_fda_setup_has_only_its_optional_path() {
    for status in [
        PermissionStatus::Granted,
        PermissionStatus::Denied,
        PermissionStatus::Restricted,
        PermissionStatus::WriteOnly,
    ] {
        let (planes, fake) = fixture_helper(Config {
            status,
            ..Default::default()
        });
        let expected = if status == PermissionStatus::Granted {
            "granted"
        } else {
            "denied"
        };
        assert_eq!(
            body(&reserved(&planes, setup_request(Token::Contacts)).await),
            json!({"state":expected})
        );
        assert_eq!(fake.request_apis.load(Ordering::SeqCst), 0);
        if status != PermissionStatus::Granted {
            assert_eq!(
                body(&reserved(&planes, list(Token::Contacts, 10)).await)["code"],
                "permission_missing"
            );
        }
    }
    for (status, state) in [
        (PermissionStatus::PermissionMissing, "needs_person_action"),
        (PermissionStatus::FormatUnrecognized, "granted"),
        (PermissionStatus::Granted, "granted"),
    ] {
        let (planes, _) = fixture_helper(Config {
            status,
            ..Default::default()
        });
        let reply = body(&reserved(&planes, setup_request(Token::Mail)).await);
        assert_eq!(reply["state"], state);
        assert_eq!(
            reply.as_object().unwrap().contains_key("executable_path"),
            state == "needs_person_action"
        );
        if state == "needs_person_action" {
            assert!(reply["executable_path"]
                .as_str()
                .unwrap()
                .ends_with("ck-cerebellum-fda"));
        }
    }
    let (planes, _) = fixture_helper(Config {
        status: PermissionStatus::SourceMissing,
        ..Default::default()
    });
    assert_eq!(
        body(&reserved(&planes, setup_request(Token::Mail)).await)["code"],
        "source_missing"
    );
}

#[tokio::test(start_paused = true)]
async fn helper_prompt_proceed_grants_or_denies_and_park_lapse_is_unanswered() {
    for status in [PermissionStatus::Granted, PermissionStatus::Denied] {
        let (planes, fake) = fixture_helper(Config {
            status,
            prompting: true,
            ..Default::default()
        });
        let reply = body(&reserved(&planes, setup_request(Token::Contacts)).await);
        assert_eq!(
            reply["state"],
            if status == PermissionStatus::Granted {
                "granted"
            } else {
                "denied"
            }
        );
        assert_eq!(fake.request_apis.load(Ordering::SeqCst), 1);
        assert_eq!(fake.frames.lock().unwrap()[1], json!({"method":"proceed"}));
    }
    let (planes, fake) = fixture_helper(Config {
        prompting: true,
        hang: true,
        ..Default::default()
    });
    let before = Instant::now();
    assert_eq!(
        body(&reserved(&planes, setup_request(Token::Contacts)).await),
        json!({"state":"unanswered"})
    );
    assert_eq!(Instant::now() - before, Duration::from_secs(120));
    assert_eq!(fake.kills.load(Ordering::SeqCst), 1);
    assert_eq!(fake.reaps.load(Ordering::SeqCst), 1);
    assert_eq!(rows(&planes).await[0]["detail"]["outcome"], "unanswered");
}

#[tokio::test]
async fn helper_cancelled_after_prompting_sends_no_proceed_and_commits_stopped() {
    let gate = Arc::new(TerminalArbiter::new(request(setup_request(
        Token::Contacts,
    ))));
    let (planes, fake) = fixture_helper(Config {
        prompting: true,
        stop_at_prompt: Some(gate.clone()),
        ..Default::default()
    });
    assert!(dispatch_setup(&planes, gate).await.unwrap().is_none());
    assert_eq!(
        fake.frames.lock().unwrap().as_slice(),
        &[json!({"method":"setup","token":Token::Contacts.as_str()})]
    );
    assert_eq!(fake.request_apis.load(Ordering::SeqCst), 0);
    assert_eq!(fake.kills.load(Ordering::SeqCst), 1);
    assert_eq!(fake.reaps.load(Ordering::SeqCst), 1);
    assert_eq!(rows(&planes).await[0]["detail"]["outcome"], "stopped");
}

#[tokio::test(start_paused = true)]
async fn helper_open_prompt_stop_kills_within_one_second_and_holds_unit_until_reaped_and_committed()
{
    let gate = Arc::new(TerminalArbiter::new(request(setup_request(
        Token::Contacts,
    ))));
    let (planes, fake) = fixture_helper(Config {
        prompting: true,
        hang: true,
        ..Default::default()
    });
    fake.hold_reap.store(true, Ordering::SeqCst);
    let work = dispatch_setup(&planes, gate.clone());
    tokio::pin!(work);
    tokio::select! {
        biased;
        _ = &mut work => panic!("prompt must stay open"),
        _ = tokio::task::yield_now() => {},
    }
    assert_eq!(fake.request_apis.load(Ordering::SeqCst), 1);
    advance(Duration::from_secs(31)).await;
    assert_eq!(
        fake.closes.load(Ordering::SeqCst),
        0,
        "a parked setup is not idle"
    );
    assert!(gate.stop(TerminalCause::Cancelled));
    let stopped_at = Instant::now();
    tokio::select! {
        biased;
        _ = &mut work => panic!("reap is held"),
        _ = tokio::time::sleep(Duration::from_millis(250)) => {},
    }
    assert_eq!(fake.kills.load(Ordering::SeqCst), 1);
    assert!(Instant::now() - stopped_at <= Duration::from_secs(1));
    assert!(rows(&planes).await.is_empty(), "commit must follow reap");
    let unit = planes
        .management
        .abilities
        .units
        .for_token(Token::Contacts)
        .unwrap();
    let next_gate = Arc::new(TerminalArbiter::new(request(setup_request(
        Token::Contacts,
    ))));
    let next = unit.arrive(next_gate).unwrap().wait();
    tokio::pin!(next);
    tokio::select! { biased; _ = &mut next => panic!("unit must remain held"), _ = tokio::task::yield_now() => {} }
    fake.hold_reap.store(false, Ordering::SeqCst);
    fake.reap_wake.notify_one();
    assert!(work.await.unwrap().is_none());
    assert_eq!(rows(&planes).await[0]["detail"]["outcome"], "stopped");
    drop(next.await.unwrap());
    *fake.config.lock().unwrap() = Config::default();
    assert_eq!(
        body(&reserved(&planes, setup_request(Token::Contacts)).await),
        json!({"state":"granted"})
    );
    assert_eq!(fake.starts.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn helper_busy_prompt_or_hang_and_older_os_precedence_have_no_source_or_journal_effects() {
    for prompting in [false, true] {
        let (mut planes, fake) = fixture_helper(Config {
            prompting,
            hang: true,
            ..Default::default()
        });
        Arc::get_mut(&mut planes.management)
            .unwrap()
            .abilities
            .macos_14_or_newer = false;
        let gate = Arc::new(TerminalArbiter::new(request(setup_request(
            Token::Contacts,
        ))));
        let work = dispatch_setup(&planes, gate.clone());
        tokio::pin!(work);
        tokio::select! { biased; _ = &mut work => panic!("park must stay open"), _ = tokio::task::yield_now() => {} }
        let before = Instant::now();
        let frames = fake.frames.lock().unwrap().len();
        assert_eq!(
            body(&reserved(&planes, list(Token::Calendar, 10)).await)["code"],
            "os_unsupported"
        );
        assert_eq!(Instant::now(), before);
        assert_eq!(fake.frames.lock().unwrap().len(), frames);
        assert!(rows(&planes).await.is_empty());
        assert_eq!(
            body(&reserved(&planes, list(Token::Contacts, 10)).await)["code"],
            "ability_source_timeout"
        );
        assert_eq!(Instant::now() - before, Duration::from_secs(10));
        assert_eq!(fake.frames.lock().unwrap().len(), frames);
        assert!(rows(&planes).await.is_empty());
        assert!(gate.stop(TerminalCause::Cancelled));
        assert!(work.await.unwrap().is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn helper_older_os_describe_keeps_os_reason_over_missing_revision_and_hung_contacts() {
    for (config, reason) in [
        (
            Config {
                start_error: true,
                ..Default::default()
            },
            "helper_unverified",
        ),
        (
            Config {
                commit: "different",
                ..Default::default()
            },
            "helper_revision_mismatch",
        ),
        (
            Config {
                hang: true,
                ..Default::default()
            },
            "source_unresponsive",
        ),
    ] {
        let (mut planes, fake) = fixture_helper(config);
        Arc::get_mut(&mut planes.management)
            .unwrap()
            .abilities
            .macos_14_or_newer = false;
        for token in [Token::Calendar, Token::Reminders] {
            assert_eq!(
                body(&reserved(&planes, setup_request(token)).await)["code"],
                "os_unsupported"
            );
        }
        assert_eq!(fake.starts.load(Ordering::SeqCst), 0);
        let description = body(&reserved(&planes, json!({"method":DESCRIBE})).await);
        let tokens = description["tokens"].as_array().unwrap();
        assert_eq!(tokens[0]["unavailable_reason"], "os_unsupported");
        assert_eq!(tokens[1]["unavailable_reason"], "os_unsupported");
        assert_eq!(tokens[2]["unavailable_reason"], reason);
        for request in fake.frames.lock().unwrap().iter() {
            let tokens = request["tokens"].as_array().unwrap();
            assert!(!tokens.contains(&json!(Token::Calendar)));
            assert!(!tokens.contains(&json!(Token::Reminders)));
        }
        assert!(rows(&planes).await.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn helper_choices_repage_with_accounts_and_fail_closed_on_invalid_pages() {
    use cerebellum_ability::page::{build_choices_page, ScopeChoice};

    let token = Token::Calendar;
    let raw_cursor = build_choices_page(
        token,
        "calendar",
        Some(1),
        None,
        ["a", "b"].map(|id| ScopeChoice {
            id: id.into(),
            label: "Work".into(),
            kind: None,
            account: None,
            detail: None,
        }),
    )
    .unwrap()
    .next_cursor
    .unwrap();
    let first =
        json!({"choices":[{"id":"a","label":"Work","account":"iCloud"}],"next_cursor":raw_cursor});
    let second = json!({"choices":[{"id":"b","label":"Work","account":"Outlook"}]});
    let (planes, fake) = fixture_helper(Config {
        choice_replies: [
            Some(first.clone()),
            Some(second.clone()),
            Some(first.clone()),
            Some(second),
        ]
        .into(),
        ..Default::default()
    });
    let request = json!({"method":SCOPE_CHOICES,"params":{"token":token.as_str(),"key":"calendar","limit":1}});
    assert_eq!(
        body(&reserved(&planes, request.clone()).await),
        json!({
            "choices":[{"id":"a","label":"Work (iCloud)"}],"next_cursor":raw_cursor
        })
    );
    let mut continuation = request.clone();
    continuation["params"]["cursor"] = json!(raw_cursor);
    assert_eq!(
        body(&reserved(&planes, continuation).await),
        json!({
            "choices":[{"id":"b","label":"Work (Outlook)"}]
        })
    );
    let cursors: Vec<_> = fake
        .frames
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame["method"] == "choices")
        .map(|frame| frame["cursor"].clone())
        .collect();
    assert_eq!(
        cursors,
        [
            Value::Null,
            json!(raw_cursor),
            Value::Null,
            json!(raw_cursor)
        ]
    );

    for bad in [
        json!({"choices":[{"id":"b","label":"Work","account":5}]}),
        json!({"choices":[{"id":"b","label":"Work","provider":"Outlook"}]}),
        first.clone(),
    ] {
        fake.config.lock().unwrap().choice_replies = [Some(first.clone()), Some(bad)].into();
        let response = body(&reserved(&planes, request.clone()).await);
        assert_eq!(response["code"], "ability_source_failed");
        assert!(response.get("choices").is_none());
    }

    fake.config.lock().unwrap().choice_replies = [Some(first), None].into();
    let response = body(&reserved(&planes, request).await);
    assert_eq!(response["code"], "ability_source_timeout");
    assert!(response.get("choices").is_none());
}

#[tokio::test(start_paused = true)]
async fn helper_choices_cap_each_account_and_the_bytes_one_enumeration_holds() {
    use cerebellum_ability::page::{build_choices_page, ScopeChoice, CHOICE_LABEL_BYTES};

    let token = Token::Calendar;
    let request =
        json!({"method":SCOPE_CHOICES,"params":{"token":token.as_str(),"key":"calendar"}});
    let (planes, fake) = fixture_helper(Config::default());
    for (bytes, accepted) in [(CHOICE_LABEL_BYTES, true), (CHOICE_LABEL_BYTES + 1, false)] {
        fake.config.lock().unwrap().choice_replies = [Some(
            json!({"choices":[{"id":"a","label":"Work","account":"a".repeat(bytes)}]}),
        )]
        .into();
        let response = body(&reserved(&planes, request.clone()).await);
        assert_eq!(
            response.get("code").is_none(),
            accepted,
            "{bytes}: {response}"
        );
    }

    // Eleven full pages, each within every per-page limit, hold more than
    // 8 MiB of ids, labels and accounts. The last page ends the enumeration,
    // so only the total cap can refuse it.
    const PAGE: usize = 200;
    const PAGES: usize = 11;
    let id = |index: usize| format!("{index:06}{}", "x".repeat(2042));
    let cursor_choices: Vec<_> = (0..PAGE * PAGES)
        .map(|index| ScopeChoice {
            id: id(index),
            label: "Work".into(),
            kind: None,
            account: None,
            detail: None,
        })
        .collect();
    let mut cursor: Option<String> = None;
    let mut replies = VecDeque::new();
    for page in 0..PAGES {
        let next = build_choices_page(
            token,
            "calendar",
            Some(PAGE),
            cursor.as_deref(),
            cursor_choices.clone(),
        )
        .unwrap()
        .next_cursor;
        let choices: Vec<_> = (page * PAGE..(page + 1) * PAGE)
            .map(|index| {
                json!({"id": id(index), "label": "L".repeat(1024), "account": "A".repeat(1024)})
            })
            .collect();
        let mut reply = json!({ "choices": choices });
        if let Some(next) = &next {
            reply["next_cursor"] = json!(next);
        }
        replies.push_back(Some(reply));
        cursor = next;
    }
    assert!(cursor.is_none(), "the last page must end the enumeration");
    fake.frames.lock().unwrap().clear();
    fake.config.lock().unwrap().choice_replies = replies;
    let response = body(&reserved(&planes, request).await);
    assert_eq!(response["code"], "ability_source_failed", "{response}");
    let pages_read = fake
        .frames
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame["method"] == "choices")
        .count();
    assert_eq!(pages_read, PAGES);
}

#[tokio::test(start_paused = true)]
async fn helper_choices_count_detail_utf8_bytes_at_the_cumulative_boundary() {
    use cerebellum_ability::page::{build_choices_page, ScopeChoice};

    const BUDGET: usize = 8 * 1024 * 1024;
    const PAGE: usize = 200;
    const ID_AND_LABEL_BYTES: usize = 10;
    const DETAIL_BYTES: usize = 1024;
    const CHOICE_BYTES: usize = ID_AND_LABEL_BYTES + DETAIL_BYTES;
    let token = Token::Calendar;
    let count = BUDGET / CHOICE_BYTES + 1;
    let last_detail_bytes = BUDGET % CHOICE_BYTES - ID_AND_LABEL_BYTES;
    let detail = |bytes| "é".repeat(bytes / 2);
    let mut replies = VecDeque::new();
    for start in (0..count).step_by(PAGE) {
        // The extra choice makes the builder emit a cursor for nonfinal pages.
        let choices = (start..(start + PAGE + 1).min(count)).map(|index| ScopeChoice {
            id: format!("{index:06}"),
            label: "Work".into(),
            kind: None,
            account: None,
            detail: Some(detail(if index == count - 1 {
                last_detail_bytes
            } else {
                DETAIL_BYTES
            })),
        });
        let page = build_choices_page(token, "calendar", Some(PAGE), None, choices).unwrap();
        replies.push_back(Some(serde_json::to_value(page).unwrap()));
    }

    let request =
        json!({"method":SCOPE_CHOICES,"params":{"token":token,"key":"calendar","limit":1}});
    let (planes, fake) = fixture_helper(Config::default());
    fake.config.lock().unwrap().choice_replies = replies.clone();
    let response = body(&reserved(&planes, request.clone()).await);
    assert_eq!(response["choices"][0]["id"], "000000");
    assert_eq!(response["choices"][0]["detail"], detail(DETAIL_BYTES));

    // Only the last detail changes, putting the same enumeration one byte over.
    let last_page = replies.back_mut().unwrap().as_mut().unwrap();
    assert!(last_page.get("next_cursor").is_none());
    last_page["choices"][(count - 1) % PAGE]["detail"] = json!(detail(last_detail_bytes) + "x");
    fake.frames.lock().unwrap().clear();
    fake.config.lock().unwrap().choice_replies = replies;
    let response = body(&reserved(&planes, request).await);
    assert_eq!(response["code"], "ability_source_failed");
    assert!(response.get("choices").is_none());
    assert!(response.get("next_cursor").is_none());
    let pages_read = fake
        .frames
        .lock()
        .unwrap()
        .iter()
        .filter(|frame| frame["method"] == "choices")
        .count();
    assert_eq!(pages_read, count.div_ceil(PAGE));
}

#[tokio::test(start_paused = true)]
async fn helper_slow_preflight_leaves_only_the_remaining_source_budget_for_a_stalled_call() {
    let (planes, fake) = fixture_helper(Config {
        status_delay: Duration::from_secs(7),
        hang_call: true,
        ..Default::default()
    });
    let before = Instant::now();
    assert_refusal(
        &reserved(&planes, list(Token::Contacts, 10)).await,
        "ability_source_timeout",
    );
    assert_eq!(Instant::now() - before, SOURCE_LIMIT);
    let frames = fake.frames.lock().unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["method"], "status");
    assert_eq!(frames[1]["method"], "call");
}

#[tokio::test(start_paused = true)]
async fn helper_delayed_choice_pages_share_one_source_budget() {
    use cerebellum_ability::page::{build_choices_page, ScopeChoice};

    let token = Token::Contacts;
    let choices = ["a", "b"].map(|id| ScopeChoice {
        id: id.into(),
        label: id.into(),
        kind: Some(cerebellum_ability::items::GroupKind::Group),
        account: None,
        detail: None,
    });
    let first = build_choices_page(token, "group", Some(1), None, choices.clone()).unwrap();
    let cursor = first.next_cursor.clone().unwrap();
    let second = build_choices_page(token, "group", Some(1), Some(&cursor), choices).unwrap();
    let (planes, fake) = fixture_helper(Config {
        choice_replies: [
            Some(serde_json::to_value(first).unwrap()),
            Some(serde_json::to_value(second).unwrap()),
        ]
        .into(),
        choice_delay: Duration::from_secs(6),
        ..Default::default()
    });
    let before = Instant::now();
    let request = json!({"method":SCOPE_CHOICES,"params":{"token":token,"key":"group"}});
    assert_refusal(&reserved(&planes, request).await, "ability_source_timeout");
    assert_eq!(Instant::now() - before, SOURCE_LIMIT);
    let frames = fake.frames.lock().unwrap();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["method"], "status");
    assert_eq!(frames[1]["method"], "choices");
    assert_eq!(frames[1]["cursor"], Value::Null);
    assert_eq!(frames[2]["method"], "choices");
    assert_eq!(frames[2]["cursor"], cursor);
}

#[tokio::test(start_paused = true)]
async fn helper_timeout_retires_the_channel_and_the_next_request_requires_a_fresh_hello() {
    let (planes, fake) = fixture_helper(Config {
        timeout_at: Some("call"),
        ..Default::default()
    });
    assert_refusal(
        &reserved(&planes, list(Token::Contacts, 10)).await,
        "ability_source_timeout",
    );
    assert_eq!(fake.starts.load(Ordering::SeqCst), 1);
    assert_eq!(fake.kills.load(Ordering::SeqCst), 1);
    assert_eq!(fake.reaps.load(Ordering::SeqCst), 1);
    {
        let mut config = fake.config.lock().unwrap();
        config.timeout_at = None;
        config.commit = "different-build";
    }
    assert_refusal(
        &reserved(&planes, setup_request(Token::Contacts)).await,
        "helper_revision_mismatch",
    );
    assert_eq!(fake.starts.load(Ordering::SeqCst), 2);
    assert_eq!(
        fake.frames.lock().unwrap().len(),
        2,
        "new hello must pass before dispatch"
    );
    *fake.config.lock().unwrap() = Config::default();
    assert_eq!(
        body(&reserved(&planes, setup_request(Token::Contacts)).await),
        json!({"state":"granted"})
    );
    assert_eq!(fake.starts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn helper_scope_check_discards_whole_page_and_cursor_and_get_id_cap_sends_nothing() {
    let token = Token::Calendar;
    let args = validate_args(
        token,
        "events.list",
        &json!({"from_ms":0,"to_ms":30,"limit":1}),
    )
    .unwrap();
    let scope = validate_scope(token, &json!({"calendar":["bound"]})).unwrap();
    let page = cerebellum_ability::page::build_page(
        token,
        "events.list",
        &args,
        &scope,
        [item(token, "one", "bound"), item(token, "two", "bound")].map(TaggedItem::from_item),
    )
    .unwrap();
    let mut value = serde_json::to_value(page).unwrap();
    assert!(value.get("next_cursor").is_some());
    let (planes, fake) = fixture_helper(Config {
        result: value.clone(),
        ..Default::default()
    });
    assert_eq!(body(&reserved(&planes, list(token, 1)).await), value);
    value["items"][0]["calendar"] = json!("outside");
    fake.config.lock().unwrap().result = value;
    let refused = body(&reserved(&planes, list(token, 1)).await);
    assert_eq!(refused["code"], "ability_source_failed");
    assert!(refused.get("items").is_none());
    assert!(refused.get("next_cursor").is_none());
    assert_eq!(fake.kills.load(Ordering::SeqCst), 1);
    let before = fake.frames.lock().unwrap().len();
    let starts = fake.starts.load(Ordering::SeqCst);
    let entries = rows(&planes).await.len();
    assert_eq!(
        body(
            &reserved(
                &planes,
                call(token, "events.get", json!({"id":"x".repeat(2049)}))
            )
            .await
        )["code"],
        "ability_args_invalid"
    );
    assert_eq!(fake.frames.lock().unwrap().len(), before);
    assert_eq!(fake.starts.load(Ordering::SeqCst), starts);
    assert_eq!(rows(&planes).await.len(), entries);
}

#[tokio::test(start_paused = true)]
async fn helper_frames_use_big_endian_lengths_and_enforce_both_byte_caps() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut writer, mut reader) = tokio::io::duplex(32);
    write_frame(&mut writer, &json!({"x":1}), REQUEST_MAX)
        .await
        .unwrap();
    let mut bytes = [0; 11];
    reader.read_exact(&mut bytes).await.unwrap();
    assert_eq!(&bytes, b"\0\0\0\x07{\"x\":1}");
    assert!(
        write_frame(&mut writer, &"x".repeat(REQUEST_MAX), REQUEST_MAX)
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(1), reader.read_u8())
            .await
            .is_err(),
        "oversized request sent bytes"
    );
    let (mut writer, mut reader) = tokio::io::duplex(REQUEST_MAX.max(REPLY_MAX) + 4);
    let maximum = "x".repeat(REQUEST_MAX - 2);
    write_frame(&mut writer, &maximum, REQUEST_MAX)
        .await
        .unwrap();
    assert_eq!(
        read_frame::<String>(&mut reader, REQUEST_MAX)
            .await
            .unwrap(),
        maximum
    );
    let maximum = "x".repeat(REPLY_MAX - 2);
    write_frame(&mut writer, &maximum, REPLY_MAX).await.unwrap();
    assert_eq!(
        read_frame::<String>(&mut reader, REPLY_MAX).await.unwrap(),
        maximum
    );
    writer.write_u32((REPLY_MAX + 1) as u32).await.unwrap();
    assert!(
        read_frame::<Value>(&mut reader, REPLY_MAX).await.is_err(),
        "reject header before reading or allocating its body"
    );
}
