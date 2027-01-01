use super::fixture;
use crate::{Planes, TerminalArbiter};
use cerebellum_ability::tokens::{Platform, Token};
use cerebellum_ability_service::{
    ability::AbilityPlane,
    ability_helper::*,
    ability_source::UnitKind,
    for_tests::ability::{status::FakeStatus, stores},
};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    future::Future,
    io,
    path::Path,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    time::Duration,
};

#[derive(Clone, Copy)]
pub enum Fault {
    None,
    Oversized,
    Malformed,
    Exit,
}

#[derive(Clone)]
pub struct Config {
    pub commit: &'static str,
    pub start_error: bool,
    pub status: PermissionStatus,
    pub status_delay: Duration,
    pub prompting: bool,
    pub hang: bool,
    pub hang_call: bool,
    pub hang_after_proceed: bool,
    pub setup_status: Option<PermissionStatus>,
    pub fault: Fault,
    pub unverified_at: Option<&'static str>,
    pub timeout_at: Option<&'static str>,
    pub result: Value,
    pub choice_replies: VecDeque<Option<Value>>,
    pub choice_delay: Duration,
    pub stop_at_prompt: Option<Arc<TerminalArbiter>>,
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
pub struct Fake {
    pub config: Mutex<Config>,
    pub frames: Mutex<Vec<Value>>,
    pub starts: AtomicUsize,
    pub kills: AtomicUsize,
    pub reaps: AtomicUsize,
    pub closes: AtomicUsize,
    pub drops: AtomicUsize,
    pub request_apis: AtomicUsize,
    pub idle_exited: AtomicBool,
    pub hold_reply: AtomicBool,
    pub hold_reap: AtomicBool,
    pub reap_wake: tokio::sync::Notify,
}

pub struct FakeLauncher(pub Arc<Fake>);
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
                assert!(gate.stop(crate::TerminalCause::Cancelled));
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

pub fn fixture_helper(config: Config) -> (Planes, Arc<Fake>) {
    let mut planes = fixture(Arc::new(FakeStatus::default()), Platform::MacOs);
    let abilities = super::super::abilities_mut(&mut planes).reader_mut();
    let fake = install_helper(abilities, config);
    (planes, fake)
}

pub async fn rows(planes: &Planes) -> Vec<Value> {
    planes
        .activity_lines_for_test()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

pub fn install_helper(abilities: &mut AbilityPlane, config: Config) -> Arc<Fake> {
    let fake = Arc::new(Fake {
        config: Mutex::new(config),
        ..Default::default()
    });
    stores::set_helper(
        abilities,
        "same-commit".into(),
        Arc::new(FakeLauncher(fake.clone())),
    );
    fake
}

pub fn for_permission_setup_test() -> (AbilityPlane, impl Fn(PermissionStatus)) {
    let mut abilities = stores::plane(Platform::MacOs, Arc::new(FakeStatus::default()));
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

pub fn for_access_setup_tests(unavailable: bool) -> AbilityPlane {
    let mut abilities = stores::plane(Platform::MacOs, Arc::new(FakeStatus::default()));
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
