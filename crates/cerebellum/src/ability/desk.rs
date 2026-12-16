//! Owner-run checks of `ck-cerebellum-pim` and `ck-cerebellum-fda` placed next to
//! the example executable. Neither the daemon nor its journal or grant files are used.

use std::{
    ffi::OsString,
    fs::File,
    io::{BufRead, BufReader, Write},
    os::fd::AsFd,
    sync::{Arc, Mutex},
};

use cerebellum_ability::{Platform, Token};
use cerebellum_core::identity::{ProfileDisposition, RouteIdentity, RouteSurface, SessionKind};
use rustix::termios::{tcgetattr, tcsetattr, LocalModes, OptionalActions, Termios};
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::time::Instant;
use zeroize::Zeroizing;

use super::{AbilityPlane, ScopeChoice, StoreCall};
use crate::{
    ability_grants::{
        card_picks::{PickError, PickRequest},
        turn_on::AbilityVersion,
        AbilityGrants, GrantRow, InvocationGuard, Picks, Reach, Stamp,
    },
    ability_helper::{Completion, Failure, Manager, PermissionStatus, Reply, Request, TokenStatus},
    ability_source::{UnitKind, SOURCE_LIMIT},
    browser::BrowserPlane,
    terminal_arbiter::TerminalArbiter,
    AcceptedBindFacts,
};

const PROBE_ID: &str = "macos-abilities-desk-check";
const USAGE: &str = "usage: macos_abilities_desk_check status | cleanup-check | \
                     (setup | choices | read) <calendar|reminders|contacts|messages|mail>";
const HALF_WINDOW_MS: i64 = 46 * 24 * 60 * 60 * 1_000;
type Verdict<T = ()> = Result<T, &'static str>;

#[derive(Clone, Copy)]
enum Arm {
    Status,
    Setup(Token),
    Choices(Token),
    Read(Token),
    CleanupCheck,
}

impl Arm {
    fn parse(args: &[OsString]) -> Verdict<Self> {
        match args {
            [arm] if arm == "status" => Ok(Self::Status),
            [arm] if arm == "cleanup-check" => Ok(Self::CleanupCheck),
            [arm, token] => {
                let name = token.to_str().ok_or(USAGE)?;
                let token = Platform::MacOs
                    .tokens()
                    .iter()
                    .copied()
                    .find(|&token| name == short_name(token) || name == token.as_str())
                    .ok_or(USAGE)?;
                match arm.to_str() {
                    Some("setup") => Ok(Self::Setup(token)),
                    Some("choices") => Ok(Self::Choices(token)),
                    Some("read") => Ok(Self::Read(token)),
                    _ => Err(USAGE),
                }
            }
            _ => Err(USAGE),
        }
    }
}

fn short_name(token: Token) -> &'static str {
    match token {
        Token::Calendar => "calendar",
        Token::Reminders => "reminders",
        Token::Contacts => "contacts",
        Token::Messages => "messages",
        Token::Mail => "mail",
    }
}

struct Driver {
    ability: AbilityPlane,
    browser: BrowserPlane,
    grants: Arc<AbilityGrants>,
    facts: AcceptedBindFacts,
}

impl Driver {
    fn new(ability: AbilityPlane) -> Self {
        Self {
            ability,
            browser: BrowserPlane::default(),
            grants: Arc::new(AbilityGrants::in_memory()),
            facts: AcceptedBindFacts {
                identity: RouteIdentity {
                    conversation_key: PROBE_ID.into(),
                    agent_project_id: PROBE_ID.into(),
                    session_kind: SessionKind::Ephemeral,
                    profile_disposition: ProfileDisposition::None,
                    witness: Default::default(),
                    origin: Default::default(),
                },
                principal: None,
                operator_app: None,
                peer_build: None,
                agent_project_id_attested: false,
                acts_as_agent: false,
                session_kind_attested: false,
                control_operations: vec![],
                effective_capability_scope: Some(vec![]),
                consumer_capabilities: vec![],
                surface: RouteSurface::Tools,
                scope: None,
                call_mode: subc_protocol::call_mode::CallMode::Classic,
                codemode_head: None,
                flow_id: None,
                paired_device: None,
            },
        }
    }

    async fn execute(
        &self,
        arm: Arm,
        input: &mut impl MarkerInput,
        out: &mut impl Write,
        err: &mut impl Write,
        now_ms: i64,
    ) -> Verdict {
        match arm {
            Arm::Status => self.status(false, out).await,
            Arm::CleanupCheck => self.status(true, out).await,
            Arm::Setup(token) => {
                let count = self
                    .choices(token, PickRequest::DesktopChoices)
                    .await?
                    .len();
                line(out, format_args!("choices: {count}"))
            }
            Arm::Choices(token) => {
                let count = self
                    .choices(token, PickRequest::ChoicesWithoutSetup)
                    .await?
                    .len();
                line(out, format_args!("choices: {count}"))
            }
            Arm::Read(token) => self.read(token, now_ms, input, out, err).await,
        }
    }

    async fn status(&self, cleanup: bool, out: &mut impl Write) -> Verdict {
        let helpers = self.ability.helpers.as_ref().ok_or("helper_unverified")?;
        let mut clean = true;
        let mut status_error = false;
        for &unit in UnitKind::for_platform(Platform::MacOs) {
            let tokens: Vec<_> = unit
                .tokens()
                .iter()
                .copied()
                .filter(|&token| !self.ability.os_unsupported(token))
                .collect();
            let replies = raw_status(&helpers.for_unit(unit), &tokens).await;
            for &token in unit.tokens() {
                let state = match &replies {
                    _ if self.ability.os_unsupported(token) => Err("os_unsupported"),
                    Ok(values) => Ok(values.iter().find(|row| row.token == token).unwrap().status),
                    Err(reason) => Err(*reason),
                };
                status_error |= state.is_err();
                let expected = match unit {
                    UnitKind::Pim => PermissionStatus::Undecided,
                    _ => PermissionStatus::PermissionMissing,
                };
                clean &= state == Ok(expected);
                let name = short_name(token);
                match state {
                    Ok(status) => {
                        let status = json!(status);
                        line(out, format_args!("{name}: {}", status.as_str().unwrap()))?;
                    }
                    Err(reason) => line(out, format_args!("{name}: {reason}"))?,
                }
            }
        }
        if cleanup && !clean {
            Err("cleanup check failed")
        } else if status_error {
            Err("status check failed")
        } else if cleanup {
            line(out, format_args!("cleanup check passed"))
        } else {
            Ok(())
        }
    }

    async fn choices(&self, token: Token, request: PickRequest) -> Verdict<Vec<ScopeChoice>> {
        self.ability
            .offer_choices(&self.browser, &self.facts, gate(), token, request)
            .await
            .map_err(|error| match error {
                PickError::StoreUnavailable { reason, .. } => reason,
                _ => error.code().unwrap_or("stopped"),
            })
    }

    fn bind(&self, token: Token, id: &str) -> Verdict<Arc<InvocationGuard>> {
        let reach = Reach {
            apps: vec![],
            sites: vec![],
            stores: vec![token.as_str().into()],
        };
        let version = AbilityVersion {
            ability: PROBE_ID.into(),
            reach_digest: PROBE_ID.into(),
            reach: reach.clone(),
            acts: false,
        };
        let row = GrantRow {
            agent_id: PROBE_ID.into(),
            ability: version.ability.clone(),
            reach,
            reach_digest: version.reach_digest.clone(),
            acts_allowed: false,
            picks: Picks {
                apps: vec![],
                sites: vec![],
                stores: [(token.as_str().into(), vec![id.into()])].into(),
            },
            granted_at_ms: 0,
            machine_uuid: None,
        };
        self.grants
            .compare_and_write(row.clone(), Stamp::default())
            .map_err(|error| error.code())?
            .ok_or("grant changed")?;
        let stamp = self
            .grants
            .snapshot(PROBE_ID, PROBE_ID)
            .map_err(|error| error.code())?
            .stamp;
        InvocationGuard::bind(&self.grants, &row, stamp, version, None, None)
            .map_err(|error| error.code())
    }

    async fn call(
        &self,
        token: Token,
        op: &str,
        args: Value,
        guard: &InvocationGuard,
    ) -> Verdict<Value> {
        let call = StoreCall::prepare(token, op, &args, None).map_err(|(code, _)| code)?;
        self.ability
            .read_guarded(&self.browser, &self.facts, gate(), call, guard, || ())
            .await
            .map_err(|(code, _)| code)?
            .ok_or("stopped")
    }

    async fn read(
        &self,
        token: Token,
        now_ms: i64,
        input: &mut impl MarkerInput,
        out: &mut impl Write,
        err: &mut impl Write,
    ) -> Verdict {
        let container = input
            .marker("Enter the container label (hidden):", err)
            .await?;
        let choices = self
            .choices(token, PickRequest::ChoicesWithoutSetup)
            .await?;
        let mut matches = choices.iter().filter(|choice| choice.label == *container);
        let choice = matches.next().ok_or("no matching container")?;
        if matches.next().is_some() {
            return Err("multiple matching containers");
        }
        drop(container);
        let guard = self.bind(token, &choice.id)?;
        let (list, args, get) = match token {
            Token::Calendar => (
                "events.list",
                json!({"from_ms": now_ms - HALF_WINDOW_MS, "to_ms": now_ms + HALF_WINDOW_MS}),
                Some("events.get"),
            ),
            Token::Reminders => ("reminders.list", json!({}), Some("reminders.get")),
            Token::Contacts => ("contacts.list", json!({}), Some("contacts.get")),
            Token::Messages => ("messages.list", json!({"conversation": choice.id}), None),
            Token::Mail => (
                "messages.list",
                json!({"mailbox": choice.id}),
                Some("messages.get"),
            ),
        };
        let page = self.call(token, list, args, &guard).await?;
        let items = page["items"].as_array().ok_or("invalid list reply")?;
        let first = items.first().ok_or("no items")?;
        line(out, format_args!("items: {}", items.len()))?;
        match token {
            Token::Messages => {
                let marker = input
                    .marker("Enter the message marker (hidden):", err)
                    .await?;
                marker_result(
                    items.iter().any(|item| contains(&item["text"], &marker)),
                    out,
                )
            }
            Token::Mail => {
                let marker = input.marker("Enter the body marker (hidden):", err).await?;
                for listed in items {
                    let item = self
                        .get_matching(token, "messages.get", listed, &guard)
                        .await?;
                    if item["body_state"] == "ok" && contains(&item["body"], &marker) {
                        return marker_result(true, out);
                    }
                }
                marker_result(false, out)
            }
            _ => {
                self.get_matching(token, get.expect("PIM get operation"), first, &guard)
                    .await?;
                line(out, format_args!("get matches"))
            }
        }
    }

    async fn get_matching(
        &self,
        token: Token,
        op: &str,
        listed: &Value,
        guard: &InvocationGuard,
    ) -> Verdict<Value> {
        let mut reply = self
            .call(token, op, json!({"id": listed["id"]}), guard)
            .await?;
        let item = reply.get_mut("item").ok_or("invalid get reply")?.take();
        if !matches_listed(token, listed, &item) {
            return Err("get differs from list");
        }
        Ok(item)
    }
}

fn matches_listed(token: Token, listed: &Value, fetched: &Value) -> bool {
    listed.as_object().is_some_and(|fields| {
        fields.iter().all(|(field, value)| {
            let Some(actual) = fetched.get(field) else {
                return false;
            };
            // The Mail list carries a summary. Full-body truncation cannot change
            // whether that summary agrees with the get.
            if token == Token::Mail && field == "truncated" {
                match (value.as_array(), actual.as_array()) {
                    (Some(expected), Some(actual)) => {
                        expected.iter().eq(actual.iter().filter(|v| *v != "body"))
                    }
                    _ => false,
                }
            } else {
                value == actual
            }
        })
    })
}

fn contains(text: &Value, marker: &str) -> bool {
    text.as_str().is_some_and(|text| text.contains(marker))
}

fn marker_result(found: bool, out: &mut impl Write) -> Verdict {
    if found {
        line(out, format_args!("marker found"))
    } else {
        Err("marker not found")
    }
}

fn gate() -> Arc<TerminalArbiter> {
    Arc::new(TerminalArbiter::new(
        Frame::build(
            FrameType::Request,
            crate::control_flags(),
            1,
            1,
            1,
            b"{}".to_vec(),
        )
        .expect("fixed desk request frame"),
    ))
}

async fn raw_status(manager: &Manager, tokens: &[Token]) -> Verdict<Vec<TokenStatus>> {
    let response = manager
        .request(
            Request::Status {
                tokens: tokens.to_vec(),
            },
            Instant::now() + SOURCE_LIMIT,
            &gate(),
        )
        .await
        .map_err(|failure| match failure {
            Failure::Unverified => "helper_unverified",
            Failure::RevisionMismatch => "helper_revision_mismatch",
            Failure::TimedOut => "ability_source_timeout",
            Failure::Failed => "ability_source_failed",
            Failure::Stopped => "stopped",
        })?;
    let Completion::Reply(Reply::Status { tokens: statuses }) = response else {
        return Err("ability_source_failed");
    };
    if statuses.len() != tokens.len()
        || tokens
            .iter()
            .any(|token| statuses.iter().filter(|row| row.token == *token).count() != 1)
    {
        manager.invalidate().await;
        return Err("ability_source_failed");
    }
    Ok(statuses)
}

fn line(out: &mut impl Write, args: std::fmt::Arguments<'_>) -> Verdict {
    writeln!(out, "{args}").map_err(|_| "output failed")
}

trait MarkerInput {
    async fn marker(
        &mut self,
        prompt: &'static str,
        err: &mut impl Write,
    ) -> Verdict<Zeroizing<String>>;
}

fn read_marker(reader: &mut impl BufRead) -> Verdict<Zeroizing<String>> {
    let mut line = Zeroizing::new(String::new());
    reader
        .read_line(&mut line)
        .map_err(|_| "marker input failed")?;
    if !line.ends_with('\n') {
        return Err("missing marker");
    }
    line.pop();
    if line.ends_with('\r') {
        line.pop();
    }
    if line.trim().is_empty() {
        return Err("blank marker");
    }
    Ok(line)
}

struct TerminalInput {
    terminal: File,
    reader: Arc<Mutex<BufReader<File>>>,
}

impl TerminalInput {
    fn new(terminal: File) -> Verdict<Self> {
        let reader = terminal.try_clone().map_err(|_| "marker input failed")?;
        Ok(Self {
            terminal,
            reader: Arc::new(Mutex::new(BufReader::new(reader))),
        })
    }
}

impl MarkerInput for TerminalInput {
    async fn marker(
        &mut self,
        prompt: &'static str,
        err: &mut impl Write,
    ) -> Verdict<Zeroizing<String>> {
        let mut echo = EchoGuard::hide(&self.terminal)?;
        line(err, format_args!("{prompt}"))?;
        err.flush().map_err(|_| "output failed")?;
        let reader = Arc::clone(&self.reader);
        let result = tokio::task::spawn_blocking(move || {
            read_marker(&mut *reader.lock().map_err(|_| "marker input failed")?)
        })
        .await;
        echo.restore()?;
        result.map_err(|_| "marker input failed")?
    }
}

struct EchoGuard<'a> {
    terminal: &'a File,
    original: Option<Termios>,
}

impl<'a> EchoGuard<'a> {
    fn hide(terminal: &'a File) -> Verdict<Self> {
        let original = match tcgetattr(terminal.as_fd()) {
            Ok(settings) => Some(settings),
            Err(rustix::io::Errno::NOTTY) => None,
            Err(_) => return Err("cannot read terminal settings"),
        };
        if let Some(settings) = &original {
            let mut hidden = settings.clone();
            hidden
                .local_modes
                .remove(LocalModes::ECHO | LocalModes::ECHONL);
            tcsetattr(terminal.as_fd(), OptionalActions::Now, &hidden)
                .map_err(|_| "cannot hide terminal input")?;
        }
        Ok(Self { terminal, original })
    }

    fn restore(&mut self) -> Verdict {
        if let Some(settings) = &self.original {
            tcsetattr(self.terminal.as_fd(), OptionalActions::Now, settings)
                .map_err(|_| "cannot restore terminal echo")?;
            self.original = None;
        }
        Ok(())
    }
}

impl Drop for EchoGuard<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn report(result: Verdict, err: &mut impl Write) -> bool {
    if let Err(reason) = result {
        let _ = line(err, format_args!("{reason}"));
        false
    } else {
        true
    }
}

/// Exercise the signed macOS personal-information and Full Disk Access helpers.
/// Failures never carry input or item data.
#[cfg(target_os = "macos")]
pub fn run() -> std::process::ExitCode {
    use std::{
        io,
        process::ExitCode,
        time::{SystemTime, UNIX_EPOCH},
    };

    let mut err = io::stderr().lock();
    let arm = match Arm::parse(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        Ok(arm) => arm,
        Err(reason) => {
            report(Err(reason), &mut err);
            return ExitCode::from(2);
        }
    };
    if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some(std::ffi::OsStr::new("1")) {
        report(
            Err("set CK_DESK_PROBE_APPROVED=1 only for the owner-approved desk run"),
            &mut err,
        );
        return ExitCode::from(2);
    }
    let result = (|| {
        let mut input = TerminalInput::new(
            rustix::io::dup(io::stdin())
                .map_err(|_| "marker input failed")?
                .into(),
        )?;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock unavailable")?
            .as_millis();
        let now_ms = i64::try_from(now_ms).map_err(|_| "clock unavailable")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "runtime unavailable")?;
        let driver = Driver::new(AbilityPlane::default());
        let mut out = io::stdout().lock();
        let result = runtime.block_on(async {
            let run = driver.execute(arm, &mut input, &mut out, &mut err, now_ms);
            let result = if matches!(arm, Arm::Read(_)) {
                run_read_until_cancelled(run).await
            } else {
                run.await
            };
            if let Some(helpers) = &driver.ability.helpers {
                for &unit in UnitKind::for_platform(Platform::MacOs) {
                    helpers.for_unit(unit).invalidate().await;
                }
            }
            result
        });
        // The echo guard lives in the driver future, not in the blocking stdin
        // read. After cancellation the guard has already been dropped; don't
        // delay process exit waiting for the person to enter another line.
        runtime.shutdown_background();
        result
    })();
    if report(result, &mut err) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "macos")]
async fn run_read_until_cancelled(run: impl std::future::Future<Output = Verdict>) -> Verdict {
    use tokio::signal::unix::{signal, SignalKind};

    let listen = |kind| signal(kind).map_err(|_| "cannot watch for terminal cancellation");
    let mut interrupt = listen(SignalKind::interrupt())?;
    let mut hangup = listen(SignalKind::hangup())?;
    let mut terminate = listen(SignalKind::terminate())?;
    let mut quit = listen(SignalKind::quit())?;
    let mut suspend = listen(SignalKind::from_raw(rustix::process::Signal::TSTP.as_raw()))?;
    tokio::select! {
        biased;
        _ = interrupt.recv() => Err("cancelled"),
        _ = hangup.recv() => Err("cancelled"),
        _ = terminate.recv() => Err("cancelled"),
        _ = quit.recv() => Err("cancelled"),
        _ = suspend.recv() => Err("cancelled"),
        result = run => result,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::VecDeque,
        io::{self, Cursor, Read},
        path::Path,
    };

    use cerebellum_ability::items::{
        BodyState, Contact, Event, MailMessage, MailSummary, Message, Reminder, TextState,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
        task::JoinHandle,
    };

    use super::*;
    use crate::ability::{helper::Helpers, UnavailableSource};
    use crate::ability_helper::{Channel, ErrorCode, HelperFuture, Launcher, Process};

    const NOW_MS: i64 = 1_800_000_000_000;
    const CONTAINER: &str = "fixture-private-container";
    const MARKER: &str = "fixture-private-marker";
    const BOUND: &str = "picked-id";
    const COMMIT: &str = "desk-fixture-commit";

    type Step = (UnitKind, Value);

    struct Fake {
        replies: [Mutex<VecDeque<Reply>>; 2],
        trace: Mutex<Vec<Step>>,
    }

    fn driver(pim: Vec<Reply>, fda: Vec<Reply>) -> (Driver, Arc<Fake>) {
        let fake = Arc::new(Fake {
            replies: [Mutex::new(pim.into()), Mutex::new(fda.into())],
            trace: Mutex::default(),
        });
        let mut plane = AbilityPlane::new(
            Platform::MacOs,
            Arc::new(UnavailableSource(Platform::MacOs)),
            true,
        );
        plane.helpers = Some(Helpers::new(
            COMMIT.into(),
            Arc::new(FakeLauncher(Arc::clone(&fake))),
        ));
        (Driver::new(plane), fake)
    }

    struct FakeLauncher(Arc<Fake>);

    impl Launcher for FakeLauncher {
        fn start<'a>(
            &'a self,
            unit: UnitKind,
            _: &'a Path,
        ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
            let fake = Arc::clone(&self.0);
            Box::pin(async move {
                let (host, mut helper) = tokio::io::duplex(8192);
                let task = tokio::spawn(async move {
                    send(
                        &mut helper,
                        Reply::Hello {
                            build_commit: COMMIT.into(),
                        },
                    )
                    .await?;
                    while let Ok(len) = helper.read_u32().await {
                        let mut bytes = vec![0; len as usize];
                        helper.read_exact(&mut bytes).await?;
                        let request = serde_json::from_slice(&bytes).unwrap();
                        fake.trace.lock().unwrap().push((unit, request));
                        let reply = fake.replies[usize::from(unit == UnitKind::Fda)]
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or(Reply::Error {
                                code: ErrorCode::AbilitySourceFailed,
                            });
                        send(&mut helper, reply).await?;
                    }
                    Ok(())
                });
                Ok(Box::new(FakeProcess {
                    host: Some(host),
                    task,
                }) as Box<dyn Process>)
            })
        }
    }

    async fn send(stream: &mut DuplexStream, reply: Reply) -> io::Result<()> {
        let bytes = serde_json::to_vec(&reply).unwrap();
        stream.write_u32(bytes.len() as u32).await?;
        stream.write_all(&bytes).await
    }

    struct FakeProcess {
        host: Option<DuplexStream>,
        task: JoinHandle<io::Result<()>>,
    }

    impl Process for FakeProcess {
        fn channel(&mut self) -> &mut dyn Channel {
            self.host.as_mut().unwrap()
        }
        fn has_exited(&mut self) -> io::Result<bool> {
            Ok(self.task.is_finished())
        }
        fn kill(&mut self) -> io::Result<()> {
            self.task.abort();
            Ok(())
        }
        fn close_channel(&mut self) {
            self.host.take();
        }
        fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
            Box::pin(async {
                let _ = (&mut self.task).await;
                Ok(())
            })
        }
    }

    fn assert_trace(fake: &Fake, expected: &[Step]) {
        assert_eq!(*fake.trace.lock().unwrap(), expected);
        assert!(fake
            .replies
            .iter()
            .all(|queue| queue.lock().unwrap().is_empty()));
    }

    fn unit(token: Token) -> UnitKind {
        if matches!(token, Token::Messages | Token::Mail) {
            UnitKind::Fda
        } else {
            UnitKind::Pim
        }
    }

    fn token_driver(token: Token, replies: Vec<Reply>) -> (Driver, Arc<Fake>) {
        if unit(token) == UnitKind::Pim {
            driver(replies, vec![])
        } else {
            driver(vec![], replies)
        }
    }

    fn request_status(unit: UnitKind, tokens: &[Token]) -> Step {
        (unit, json!({"method":"status", "tokens":tokens}))
    }

    fn status_reply(statuses: impl IntoIterator<Item = (Token, PermissionStatus)>) -> Reply {
        Reply::Status {
            tokens: statuses
                .into_iter()
                .map(|(token, status)| TokenStatus { token, status })
                .collect(),
        }
    }

    fn granted(token: Token) -> Reply {
        status_reply([(token, PermissionStatus::Granted)])
    }

    fn response(value: Value) -> Reply {
        Reply::Result { value }
    }

    fn choice_reply(token: Token, labels: &[&str]) -> Reply {
        let choices: Vec<_> = labels
            .iter()
            .enumerate()
            .map(|(index, label)| {
                let id = if index == 0 {
                    BOUND.into()
                } else {
                    format!("picked-id-{index}")
                };
                if token == Token::Contacts {
                    json!({"id":id, "label":label, "kind":"group"})
                } else {
                    json!({"id":id, "label":label})
                }
            })
            .collect();
        response(json!({"choices":choices}))
    }

    fn request_choices(token: Token, key: &str) -> Step {
        (
            unit(token),
            json!({"method":"choices", "token":token, "key":key, "limit":200, "cursor":null}),
        )
    }

    fn request_call(token: Token, op: &str, args: Value, key: &str) -> Step {
        (
            unit(token),
            json!({"method":"call", "token":token, "op":op, "args":args, "scope":{key:[BOUND]}}),
        )
    }

    struct ScriptedInput<'a>(Cursor<&'a [u8]>);

    impl MarkerInput for ScriptedInput<'_> {
        async fn marker(
            &mut self,
            prompt: &'static str,
            err: &mut impl Write,
        ) -> Verdict<Zeroizing<String>> {
            line(err, format_args!("{prompt}"))?;
            read_marker(&mut self.0)
        }
    }

    async fn arm(driver: &Driver, argv: &[&str], input: &str) -> (Verdict, String) {
        let arm = Arm::parse(&argv.iter().map(OsString::from).collect::<Vec<_>>()).unwrap();
        let mut out = vec![];
        let result = driver
            .execute(
                arm,
                &mut ScriptedInput(Cursor::new(input.as_bytes())),
                &mut out,
                &mut vec![],
                NOW_MS,
            )
            .await;
        (result, String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn only_setup_can_send_setup_and_proceed() {
        use PermissionStatus::*;
        let token = Token::Calendar;
        let pim = UnitKind::Pim;
        for name in ["choices", "read"] {
            let (driver, fake) = token_driver(token, vec![status_reply([(token, Undecided)])]);
            assert_eq!(
                arm(&driver, &[name, "calendar"], &format!("{CONTAINER}\n"))
                    .await
                    .0,
                Err("setup_needed")
            );
            assert_trace(&fake, &[request_status(pim, &[token])]);
        }
        let replies = vec![
            status_reply([(token, Undecided)]),
            Reply::Prompting,
            Reply::Setup { status: Granted },
            granted(token),
            choice_reply(token, &[CONTAINER]),
        ];
        let (driver, fake) = token_driver(token, replies);
        assert_eq!(
            arm(&driver, &["setup", "calendar"], "").await,
            (Ok(()), "choices: 1\n".into())
        );
        assert_trace(
            &fake,
            &[
                request_status(pim, &[token]),
                (pim, json!({"method":"setup", "token":token})),
                (pim, json!({"method":"proceed"})),
                request_status(pim, &[token]),
                request_choices(token, "calendar"),
            ],
        );
        for name in ["setup", "choices"] {
            let (driver, fake) = token_driver(
                token,
                vec![granted(token), choice_reply(token, &[CONTAINER])],
            );
            assert_eq!(
                arm(&driver, &[name, "calendar"], "").await,
                (Ok(()), "choices: 1\n".into())
            );
            assert_trace(
                &fake,
                &[
                    request_status(pim, &[token]),
                    request_choices(token, "calendar"),
                ],
            );
        }
    }

    fn status_driver(pim: PermissionStatus, fda: PermissionStatus) -> (Driver, Arc<Fake>) {
        driver(
            vec![status_reply(
                [Token::Calendar, Token::Reminders, Token::Contacts].map(|token| (token, pim)),
            )],
            vec![status_reply(
                [Token::Messages, Token::Mail].map(|token| (token, fda)),
            )],
        )
    }

    fn assert_status_only(fake: &Fake) {
        assert_trace(
            fake,
            &[
                request_status(
                    UnitKind::Pim,
                    &[Token::Calendar, Token::Reminders, Token::Contacts],
                ),
                request_status(UnitKind::Fda, &[Token::Messages, Token::Mail]),
            ],
        );
    }

    #[tokio::test]
    async fn status_and_cleanup_check_use_only_raw_status() {
        use PermissionStatus::*;
        let (driver, fake) = status_driver(Denied, FormatUnrecognized);
        let (result, out) = arm(&driver, &["status"], "").await;
        assert_eq!(result, Ok(()));
        assert_eq!(out, "calendar: denied\nreminders: denied\ncontacts: denied\nmessages: format_unrecognized\nmail: format_unrecognized\n");
        assert_status_only(&fake);

        let cases = [
            Granted,
            Undecided,
            Denied,
            Restricted,
            WriteOnly,
            PermissionMissing,
            SourceMissing,
            FormatUnrecognized,
        ];
        for (pim, fda) in cases
            .map(|pim| (pim, PermissionMissing))
            .into_iter()
            .chain(cases.map(|fda| (Undecided, fda)))
        {
            let (driver, fake) = status_driver(pim, fda);
            let (result, _) = arm(&driver, &["cleanup-check"], "").await;
            assert_eq!(
                result,
                if pim == Undecided && fda == PermissionMissing {
                    Ok(())
                } else {
                    Err("cleanup check failed")
                }
            );
            assert_status_only(&fake);
        }
    }

    fn read_replies(token: Token, items: Vec<Value>) -> Vec<Reply> {
        vec![
            granted(token),
            choice_reply(token, &[CONTAINER]),
            granted(token),
            response(json!({"items":items})),
        ]
    }

    fn read_trace(token: Token, key: &str, list: &str, args: Value) -> Vec<Step> {
        vec![
            request_status(unit(token), &[token]),
            request_choices(token, key),
            request_status(unit(token), &[token]),
            request_call(token, list, args, key),
        ]
    }

    #[tokio::test]
    async fn pim_reads_send_the_exact_scoped_first_page_and_first_get() {
        let cases = [
            (
                Token::Calendar,
                "calendar",
                "events.list",
                "events.get",
                json!({"from_ms":1796025600000_i64, "to_ms":1803974400000_i64, "limit":100}),
                json!(Event {
                    id: "first".into(),
                    calendar: BOUND.into(),
                    ..Event::default()
                }),
            ),
            (
                Token::Reminders,
                "list",
                "reminders.list",
                "reminders.get",
                json!({"include_completed":false, "limit":100}),
                json!(Reminder {
                    id: "first".into(),
                    list: BOUND.into(),
                    ..Reminder::default()
                }),
            ),
            (
                Token::Contacts,
                "group",
                "contacts.list",
                "contacts.get",
                json!({"limit":100}),
                json!(Contact {
                    id: "first".into(),
                    groups: vec![BOUND.into()],
                    ..Contact::default()
                }),
            ),
        ];
        for (token, key, list, get, args, item) in cases {
            let mut other = item.clone();
            other["id"] = json!("second");
            let mut replies = read_replies(token, vec![item.clone(), other]);
            replies.extend([granted(token), response(json!({"item":item}))]);
            let (driver, fake) = token_driver(token, replies);
            assert_eq!(
                arm(
                    &driver,
                    &["read", short_name(token)],
                    &format!("{CONTAINER}\n")
                )
                .await,
                (Ok(()), "items: 2\nget matches\n".into())
            );
            let mut expected = read_trace(token, key, list, args);
            expected.extend([
                request_status(unit(token), &[token]),
                request_call(token, get, json!({"id":"first"}), key),
            ]);
            assert_trace(&fake, &expected);

            assert_eq!(
                driver.browser.retained_journal_store_count_for_test().await,
                0
            );
            let rows = driver.grants.rows_for_agent(PROBE_ID).unwrap();
            assert_eq!(rows.len(), 1);
            assert!(!rows[0].durable());
            assert_eq!(
                rows[0].picks.stores,
                [(token.as_str().into(), vec![BOUND.into()])].into()
            );
            assert!(Driver::new(AbilityPlane::default())
                .grants
                .rows_for_agent(PROBE_ID)
                .unwrap()
                .is_empty());
        }
    }

    fn message() -> Value {
        json!(Message {
            id: "message-id".into(),
            conversation: BOUND.into(),
            text_state: TextState::Ok,
            text: Some(format!("leading {MARKER} trailing")),
            ..Message::default()
        })
    }

    #[tokio::test]
    async fn messages_checks_listed_text_without_a_get() {
        let token = Token::Messages;
        for (marker, expect) in [
            (MARKER, Ok(())),
            ("not-in-the-list", Err("marker not found")),
        ] {
            let (driver, fake) = token_driver(token, read_replies(token, vec![message()]));
            assert_eq!(
                arm(
                    &driver,
                    &["read", "messages"],
                    &format!("{CONTAINER}\n{marker}\n")
                )
                .await
                .0,
                expect
            );
            assert_trace(
                &fake,
                &read_trace(
                    token,
                    "conversation",
                    "messages.list",
                    json!({"conversation":BOUND, "limit":100}),
                ),
            );
        }
    }

    fn summary(id: &str) -> Value {
        json!(MailSummary {
            id: id.into(),
            mailbox: BOUND.into(),
            subject: Some("fixture subject".into()),
            ..MailSummary::default()
        })
    }

    fn mail(id: &str, body: Option<String>) -> Value {
        let body_state = if body.is_some() {
            BodyState::Ok
        } else {
            BodyState::NotDownloaded
        };
        json!(MailMessage {
            id: id.into(),
            mailbox: BOUND.into(),
            subject: Some("fixture subject".into()),
            body,
            body_state,
            ..MailMessage::default()
        })
    }

    #[tokio::test]
    async fn mail_reads_gets_in_order_and_ignores_only_body_truncation() {
        let token = Token::Mail;
        let mut fetched = mail(
            "second",
            Some(format!("{MARKER}{}", "x".repeat(256 * 1024))),
        );
        for (marker, mismatch, expect) in [
            (MARKER, false, Ok(())),
            ("not-in-the-body", false, Err("marker not found")),
            (MARKER, true, Err("get differs from list")),
        ] {
            if mismatch {
                fetched["subject"] = json!("changed despite matching id and marker");
            }
            let mut replies = read_replies(token, vec![summary("first"), summary("second")]);
            replies.extend([
                granted(token),
                response(json!({"item":mail("first", None)})),
                granted(token),
                response(json!({"item":fetched})),
            ]);
            let (driver, fake) = token_driver(token, replies);
            assert_eq!(
                arm(
                    &driver,
                    &["read", "mail"],
                    &format!("{CONTAINER}\n{marker}\n")
                )
                .await
                .0,
                expect
            );
            let mut expected = read_trace(
                token,
                "mailbox",
                "messages.list",
                json!({"mailbox":BOUND, "limit":100}),
            );
            for id in ["first", "second"] {
                expected.extend([
                    request_status(unit(token), &[token]),
                    request_call(token, "messages.get", json!({"id":id}), "mailbox"),
                ]);
            }
            assert_trace(&fake, &expected);
        }
    }

    #[tokio::test]
    async fn read_requires_exactly_one_container_and_a_nonempty_first_page() {
        let token = Token::Messages;
        for (labels, expect) in [
            (vec!["other"], "no matching container"),
            (vec![CONTAINER, CONTAINER], "multiple matching containers"),
        ] {
            let (driver, fake) =
                token_driver(token, vec![granted(token), choice_reply(token, &labels)]);
            assert_eq!(
                arm(&driver, &["read", "messages"], &format!("{CONTAINER}\n"))
                    .await
                    .0,
                Err(expect)
            );
            assert_trace(
                &fake,
                &[
                    request_status(unit(token), &[token]),
                    request_choices(token, "conversation"),
                ],
            );
            assert!(driver.grants.rows_for_agent(PROBE_ID).unwrap().is_empty());
        }
        let (driver, fake) = token_driver(token, read_replies(token, vec![]));
        assert_eq!(
            arm(&driver, &["read", "messages"], &format!("{CONTAINER}\n"))
                .await
                .0,
            Err("no items")
        );
        assert_trace(
            &fake,
            &read_trace(
                token,
                "conversation",
                "messages.list",
                json!({"conversation":BOUND, "limit":100}),
            ),
        );
    }

    #[tokio::test]
    async fn both_marker_steps_reject_blank_whitespace_and_eof() {
        for (input, reason) in [
            ("\n", "blank marker"),
            (" \t\r\n", "blank marker"),
            ("", "missing marker"),
            ("partial", "missing marker"),
        ] {
            for (token, key, item) in [
                (Token::Messages, "conversation", message()),
                (Token::Mail, "mailbox", summary("first")),
            ] {
                let (driver, fake) = token_driver(token, vec![]);
                let argv = ["read", short_name(token)];
                assert_eq!(arm(&driver, &argv, input).await.0, Err(reason));
                assert_trace(&fake, &[]);

                let (driver, fake) = token_driver(token, read_replies(token, vec![item]));
                assert_eq!(
                    arm(&driver, &argv, &format!("{CONTAINER}\n{input}"))
                        .await
                        .0,
                    Err(reason)
                );
                assert_trace(
                    &fake,
                    &read_trace(token, key, "messages.list", json!({key:BOUND, "limit":100})),
                );
            }
        }
    }

    fn pty() -> (File, File, Termios) {
        use rustix::{
            fs::{self, Mode, OFlags},
            pty::{self, OpenptFlags},
        };

        let master = pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
        pty::grantpt(&master).unwrap();
        pty::unlockpt(&master).unwrap();
        let name = pty::ptsname(&master, Vec::new()).unwrap();
        let slave = fs::open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap();
        let mut settings = tcgetattr(&slave).unwrap();
        settings
            .local_modes
            .insert(LocalModes::ECHO | LocalModes::ICANON);
        tcsetattr(&slave, OptionalActions::Now, &settings).unwrap();
        fs::fcntl_setfl(
            &master,
            fs::fcntl_getfl(&master).unwrap() | OFlags::NONBLOCK,
        )
        .unwrap();
        (master.into(), slave.into(), settings)
    }

    struct Transcript<'a> {
        terminal: &'a File,
        master: File,
        inputs: VecDeque<Vec<u8>>,
        stderr: Vec<u8>,
    }

    impl Write for Transcript<'_> {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            Write::write(&mut self.stderr, data)
        }
        fn flush(&mut self) -> io::Result<()> {
            let settings = tcgetattr(self.terminal).unwrap();
            assert!(!settings
                .local_modes
                .intersects(LocalModes::ECHO | LocalModes::ECHONL));
            self.master.write_all(&self.inputs.pop_front().unwrap())
        }
    }

    #[tokio::test]
    async fn successful_and_failed_reads_do_not_echo_markers_and_restore_terminal() {
        let token = Token::Messages;
        for success in [true, false] {
            let (master, slave, settings) = pty();
            let (driver, fake) = token_driver(token, read_replies(token, vec![message()]));
            let argv = ["read", "messages"].map(OsString::from);
            let mut input = TerminalInput::new(slave.try_clone().unwrap()).unwrap();
            let mut marker_line = MARKER.as_bytes().to_vec();
            if !success {
                marker_line.push(0xff);
            }
            marker_line.push(b'\n');
            let mut stderr = Transcript {
                terminal: &slave,
                master,
                inputs: [format!("{CONTAINER}\n").into_bytes(), marker_line].into(),
                stderr: vec![],
            };
            let mut stdout = vec![];
            let result = driver
                .execute(
                    Arm::parse(&argv).unwrap(),
                    &mut input,
                    &mut stdout,
                    &mut stderr,
                    NOW_MS,
                )
                .await;
            assert_eq!(
                result,
                if success {
                    Ok(())
                } else {
                    Err("marker input failed")
                }
            );
            assert_eq!(report(result, &mut stderr), success);
            assert_trace(
                &fake,
                &read_trace(
                    token,
                    "conversation",
                    "messages.list",
                    json!({"conversation":BOUND, "limit":100}),
                ),
            );
            assert!(stderr.inputs.is_empty());
            assert_eq!(tcgetattr(&slave).unwrap().local_modes, settings.local_modes);
            let streams = [
                String::from_utf8(stdout).unwrap(),
                String::from_utf8(stderr.stderr).unwrap(),
                format!("{argv:?}"),
            ];
            for secret in [CONTAINER, MARKER] {
                assert!(!streams.iter().any(|stream| stream.contains(secret)));
                assert!(matches!(
                    Arm::parse(&[argv[0].clone(), argv[1].clone(), secret.into()]),
                    Err(USAGE)
                ));
            }
            assert_eq!(
                stderr.master.read(&mut [0; 128]).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
        }
    }

    #[tokio::test]
    async fn cancelling_a_pending_marker_read_restores_terminal_echo() {
        let (mut master, slave, settings) = pty();
        let mut input = TerminalInput::new(slave.try_clone().unwrap()).unwrap();
        {
            let mut err = vec![];
            let pending = input.marker("Enter marker:", &mut err);
            tokio::pin!(pending);
            tokio::select! {
                biased;
                _ = &mut pending => panic!("the terminal has not supplied a line"),
                _ = std::future::ready(()) => {}
            }
            assert!(!tcgetattr(&slave)
                .unwrap()
                .local_modes
                .contains(LocalModes::ECHO));
        }
        assert_eq!(tcgetattr(&slave).unwrap().local_modes, settings.local_modes);
        // Release the blocking reader before the test runtime shuts down.
        master.write_all(b"\n").unwrap();
    }
}
