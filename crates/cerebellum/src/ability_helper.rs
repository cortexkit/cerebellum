//! Host-neutral helper transport. Platform launchers own suspended spawn,
//! running-image verification and release; the manager owns the framed session.

use std::{
    future::Future,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::Mutex,
    time::Instant,
};

use crate::{ability_source::UnitKind, terminal_arbiter::TerminalArbiter};

pub use cerebellum_ability::helper_server::{
    ErrorCode, PermissionStatus, Reply, Request, TokenStatus, IDLE_LIMIT, REPLY_MAX, REQUEST_MAX,
};

const STOP_POLL: Duration = Duration::from_millis(250);

pub type HelperFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait Channel: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Channel for T {}

/// `start` must use the supplied absolute sibling path, never PATH or an
/// inherited environment. It returns only after verifying the suspended child's
/// running image and releasing it. Failure (including cancellation of the start
/// future) must kill and reap any child, without releasing an unverified image.
pub trait Launcher: Send + Sync + 'static {
    fn start<'a>(
        &'a self,
        kind: UnitKind,
        path: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>>;

    #[cfg(all(test, target_os = "macos"))]
    fn launcher_type(&self) -> std::any::TypeId {
        std::any::TypeId::of::<Self>()
    }
}

/// Dropping a process must close its channel and arrange child cleanup even if
/// its async owner is dropped. `reap` observes exit, and must not block a thread.
pub trait Process: Send {
    fn channel(&mut self) -> &mut dyn Channel;
    fn has_exited(&mut self) -> io::Result<bool>;
    fn kill(&mut self) -> io::Result<()>;
    fn close_channel(&mut self);
    fn reap(&mut self) -> HelperFuture<'_, io::Result<()>>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Unverified,
    RevisionMismatch,
    TimedOut,
    Failed,
    Stopped,
}

pub(crate) enum Completion {
    Reply(Reply),
    Unanswered,
}

struct Session {
    process: Option<Box<dyn Process>>,
    last_reply: Option<Instant>,
}

struct ExchangeGuard<'a> {
    session: &'a mut Session,
    armed: bool,
}

impl Drop for ExchangeGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            // Cancellation can leave a partial frame or a pending reply. The
            // process owns cleanup; no future request may use its channel.
            drop(self.session.process.take());
            self.session.last_reply = None;
        }
    }
}

pub(crate) struct Manager {
    kind: UnitKind,
    commit: String,
    launcher: Arc<dyn Launcher>,
    directory: Option<PathBuf>,
    session: Arc<Mutex<Session>>,
}

impl Manager {
    #[cfg(all(test, target_os = "macos"))]
    pub(crate) fn uses_launcher<L: Launcher>(&self) -> bool {
        self.launcher.launcher_type() == std::any::TypeId::of::<L>()
    }

    #[cfg(test)]
    pub(crate) fn new(kind: UnitKind, commit: String, launcher: Arc<dyn Launcher>) -> Self {
        let directory = std::env::current_exe()
            .ok()
            .and_then(|path| executable_directory(&path));
        Self::with_directory(kind, commit, launcher, directory)
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn with_directory(
        kind: UnitKind,
        commit: String,
        launcher: Arc<dyn Launcher>,
        directory: Option<PathBuf>,
    ) -> Self {
        assert!(matches!(kind, UnitKind::Pim | UnitKind::Fda));
        Self {
            kind,
            commit,
            launcher,
            directory,
            session: Arc::new(Mutex::new(Session {
                process: None,
                last_reply: None,
            })),
        }
    }

    pub(crate) fn executable_path(&self) -> io::Result<PathBuf> {
        let directory = self
            .directory
            .as_ref()
            .ok_or_else(|| io::Error::other("installed executable directory unavailable"))?;
        Ok(directory.join(helper_identifier(self.kind)))
    }

    pub(crate) async fn request(
        &self,
        request: Request,
        deadline: Instant,
        gate: &TerminalArbiter,
    ) -> Result<Completion, Failure> {
        let mut session = self.session.lock().await;
        let result = {
            let mut guard = ExchangeGuard {
                session: &mut session,
                armed: true,
            };
            let result = self.exchange(guard.session, request, deadline, gate).await;
            guard.armed = false;
            result
        };
        if result.is_err()
            || matches!(
                result,
                Ok(Completion::Unanswered
                    | Completion::Reply(Reply::Error {
                        code: ErrorCode::AbilitySourceTimeout
                            | ErrorCode::AbilitySourceFailed
                            | ErrorCode::HelperUnverified,
                    }))
            )
        {
            terminate(&mut session, true).await;
        } else {
            session.last_reply = Some(Instant::now());
            self.expire_idle();
        }
        result
    }

    pub(crate) async fn invalidate(&self) {
        let mut session = self.session.lock().await;
        terminate(&mut session, true).await;
    }

    async fn exchange(
        &self,
        session: &mut Session,
        request: Request,
        deadline: Instant,
        gate: &TerminalArbiter,
    ) -> Result<Completion, Failure> {
        if gate.gate.stopped() {
            return Err(Failure::Stopped);
        }
        if let Some(process) = session.process.as_mut() {
            if process.has_exited().map_err(|_| Failure::Failed)? {
                // A privacy change can end an idle helper. Reap it before
                // launching a replacement, without refusing the new request.
                terminate(session, false).await;
            }
        }
        if session.process.is_none() {
            let path = self.executable_path().map_err(|_| Failure::Unverified)?;
            let process = until(self.launcher.start(self.kind, &path), deadline, gate, true)
                .await?
                .map_err(|_| Failure::Unverified)?;
            session.process = Some(process);
            let hello = receive(session, deadline, gate, true).await?;
            match hello {
                Reply::Hello { build_commit }
                    if self.commit != "unknown" && build_commit == self.commit => {}
                Reply::Hello { .. } => return Err(Failure::RevisionMismatch),
                _ => return Err(Failure::Failed),
            }
        }
        send(session, &request, deadline, gate).await?;
        let setup = matches!(request, Request::Setup { .. });
        let reply = receive(session, deadline, gate, setup).await?;
        if matches!(reply, Reply::Prompting) {
            if !setup || self.kind != UnitKind::Pim {
                return Err(Failure::Failed);
            }
            // Recheck after prompting, immediately before the sole frame that
            // authorizes the helper to enter a system permission request API.
            send(session, &Request::Proceed, deadline, gate).await?;
            let park_deadline =
                Instant::now() + Duration::from_millis(crate::budgets::CONSENT_PARK_LIMIT_MS);
            return match receive(session, park_deadline, gate, true).await {
                Err(Failure::TimedOut) => Ok(Completion::Unanswered),
                Ok(
                    reply @ (Reply::Setup { .. }
                    | Reply::Error {
                        code:
                            ErrorCode::AbilitySourceTimeout
                            | ErrorCode::AbilitySourceFailed
                            | ErrorCode::HelperUnverified,
                    }),
                ) => Ok(Completion::Reply(reply)),
                Ok(_) => Err(Failure::Failed),
                Err(error) => Err(error),
            };
        }
        if matches!(
            (&request, &reply),
            (
                _,
                Reply::Error {
                    code: ErrorCode::AbilitySourceTimeout
                        | ErrorCode::AbilitySourceFailed
                        | ErrorCode::HelperUnverified,
                }
            ) | (Request::Call { .. }, Reply::Error { .. })
                | (Request::Status { .. }, Reply::Status { .. })
                | (Request::Setup { .. }, Reply::Setup { .. })
                | (
                    Request::Choices { .. } | Request::Call { .. },
                    Reply::Result { .. }
                )
        ) {
            Ok(Completion::Reply(reply))
        } else {
            Err(Failure::Failed)
        }
    }

    fn expire_idle(&self) {
        let weak = Arc::downgrade(&self.session);
        let deadline = Instant::now() + IDLE_LIMIT;
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline).await;
            let Some(session) = weak.upgrade() else {
                return;
            };
            let mut session = session.lock().await;
            if session
                .last_reply
                .is_some_and(|last| Instant::now() >= last + IDLE_LIMIT)
            {
                terminate(&mut session, false).await;
            }
        });
    }
}

#[cfg(any(target_os = "macos", test))]
fn executable_directory(executable: &Path) -> Option<PathBuf> {
    executable
        .parent()
        .filter(|directory| directory.is_absolute())
        .map(Path::to_path_buf)
}

fn helper_identifier(kind: UnitKind) -> &'static str {
    match kind {
        UnitKind::Pim => "ck-cerebellum-pim",
        UnitKind::Fda => "ck-cerebellum-fda",
        _ => unreachable!("in-process sources have no helper"),
    }
}

async fn terminate(session: &mut Session, kill: bool) {
    session.last_reply = None;
    if let Some(mut process) = session.process.take() {
        if kill {
            let _ = process.kill();
        }
        process.close_channel();
        if tokio::time::timeout(
            Duration::from_millis(crate::budgets::EXIT_OBSERVATION_MS),
            process.reap(),
        )
        .await
        .is_err()
        {
            let _ = process.kill();
        }
    }
}

async fn until<T>(
    future: impl Future<Output = T>,
    deadline: Instant,
    gate: &TerminalArbiter,
    stop: bool,
) -> Result<T, Failure> {
    tokio::pin!(future);
    loop {
        if stop && gate.gate.stopped() {
            return Err(Failure::Stopped);
        }
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => return Err(Failure::TimedOut),
            result = &mut future => return Ok(result),
            _ = tokio::time::sleep(STOP_POLL), if stop => {},
        }
    }
}

async fn send(
    session: &mut Session,
    request: &Request,
    deadline: Instant,
    gate: &TerminalArbiter,
) -> Result<(), Failure> {
    if gate.gate.stopped() {
        return Err(Failure::Stopped);
    }
    until(
        write_frame(
            session.process.as_mut().expect("started helper").channel(),
            request,
            REQUEST_MAX,
        ),
        deadline,
        gate,
        true,
    )
    .await?
    .map_err(|_| Failure::Failed)
}

async fn receive(
    session: &mut Session,
    deadline: Instant,
    gate: &TerminalArbiter,
    stop: bool,
) -> Result<Reply, Failure> {
    until(
        read_frame(
            session.process.as_mut().expect("started helper").channel(),
            REPLY_MAX,
        ),
        deadline,
        gate,
        stop,
    )
    .await?
    .map_err(|_| Failure::Failed)
}

/// Check the announced size before allocating or reading a body.
pub async fn read_frame<T: serde::de::DeserializeOwned>(
    channel: &mut dyn Channel,
    max: usize,
) -> io::Result<T> {
    let len = channel.read_u32().await? as usize;
    if len == 0 || len > max {
        return Err(io::Error::other("invalid helper frame size"));
    }
    let mut body = vec![0; len];
    channel.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(io::Error::other)
}

pub async fn write_frame<T: Serialize>(
    channel: &mut dyn Channel,
    value: &T,
    max: usize,
) -> io::Result<()> {
    let body = serde_json::to_vec(value)?;
    if body.len() > max || body.len() > u32::MAX as usize {
        return Err(io::Error::other("helper frame too large"));
    }
    channel.write_u32(body.len() as u32).await?;
    channel.write_all(&body).await?;
    channel.flush().await
}

#[cfg(target_os = "macos")]
pub(crate) mod macos {
    use super::{
        executable_directory, helper_identifier, Channel, HelperFuture, Launcher, Process,
    };
    use crate::ability_source::UnitKind;
    use cerebellum_macos::{
        code_satisfies_requirement, current_process_leaf_sha1, process_executable_path,
        process_start_time_micros, spawn_barred_socket, terminate_exact_generation,
        ProcessGeneration, ReleasedChild, RequirementCheck,
    };
    use std::{
        fmt::{Debug, Write},
        io,
        path::{Path, PathBuf},
        time::Duration,
    };
    use tokio::{net::UnixStream, runtime::Handle, sync::oneshot, task::JoinHandle};

    #[cfg(not(test))]
    const SIGNING_LIMIT: Duration = Duration::from_secs(2);
    // Unit tests verify a freshly signed test image while the whole suite runs
    // in parallel, and the dynamic signature check alone has taken over 2 s on
    // a loaded test Mac. No test depends on this limit expiring.
    #[cfg(test)]
    const SIGNING_LIMIT: Duration = Duration::from_secs(8);

    pub(crate) fn installed_directory() -> Option<PathBuf> {
        let executable = process_executable_path(std::process::id()).ok()??;
        executable_directory(&executable)
    }

    fn launch_error(error: impl Debug) -> io::Error {
        io::Error::other(format!("ability helper: {error:?}"))
    }

    #[derive(Clone, Default)]
    pub(crate) struct AbilityHelperLauncher {
        #[cfg(test)]
        pub(super) fixture: super::macos_tests::Fixture,
    }

    impl AbilityHelperLauncher {
        fn expected_requirement(&self, kind: UnitKind) -> io::Result<String> {
            #[cfg(test)]
            if let Some(result) = &self.fixture.requirement {
                return result.clone().map_err(launch_error);
            }
            let leaf = current_process_leaf_sha1(SIGNING_LIMIT).map_err(launch_error)?;
            let mut requirement = format!(
                "identifier \"{}\" and anchor apple generic and certificate leaf = H\"",
                helper_identifier(kind)
            );
            for byte in leaf {
                write!(requirement, "{byte:02x}").expect("writing to String cannot fail");
            }
            requirement.push('"');
            Ok(requirement)
        }

        fn spawn(
            &self,
            kind: UnitKind,
            path: &Path,
            result: &oneshot::Sender<io::Result<SocketProcess>>,
        ) -> io::Result<SocketProcess> {
            if result.is_closed() {
                return Err(launch_error("launch cancelled"));
            }
            if !path.is_absolute() {
                return Err(launch_error("helper path is not absolute"));
            }
            #[cfg(test)]
            let arguments = self.fixture.arguments.as_slice();
            #[cfg(not(test))]
            let arguments = &[];
            let (child, channel) = spawn_barred_socket(path, arguments).map_err(launch_error)?;
            let generation = child.generation();
            #[cfg(test)]
            self.fixture.suspended(path, &child);
            let verify = || {
                if result.is_closed() {
                    return Err(launch_error("launch cancelled"));
                }
                let expected = self.expected_requirement(kind)?;
                match code_satisfies_requirement(generation.pid, &expected, SIGNING_LIMIT) {
                    Ok(RequirementCheck::Satisfied) => {}
                    other => return Err(launch_error(other)),
                }
                #[cfg(test)]
                let read_start_time = self.fixture.start_time.unwrap_or(process_start_time_micros);
                #[cfg(not(test))]
                let read_start_time = process_start_time_micros;
                if read_start_time(generation.pid) != Some(generation.start_time_micros) {
                    return Err(launch_error(
                        "helper generation changed during verification",
                    ));
                }
                channel.set_nonblocking(true)?;
                UnixStream::from_std(channel)
            };
            let channel = match verify() {
                Ok(channel) if !result.is_closed() => channel,
                rejected => {
                    let error = rejected
                        .err()
                        .unwrap_or_else(|| launch_error("launch cancelled"));
                    child.terminate_and_reap().map_err(launch_error)?;
                    return Err(error);
                }
            };
            let child = child.release().map_err(launch_error)?;
            #[cfg(test)]
            self.fixture.releasing(generation);
            Ok(SocketProcess {
                generation,
                channel: Some(channel),
                child: Some(child),
                exited: false,
                reaping: None,
            })
        }
    }

    impl Launcher for AbilityHelperLauncher {
        fn start<'a>(
            &'a self,
            kind: UnitKind,
            path: &'a Path,
        ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
            Box::pin(async move {
                let (send, receive) = oneshot::channel();
                let launcher = self.clone();
                let path = path.to_owned();
                tokio::task::spawn_blocking(move || {
                    let result = launcher.spawn(kind, &path, &send);
                    if let Err(Ok(process)) = send.send(result) {
                        process.cancel_launch();
                    }
                    #[cfg(test)]
                    launcher.fixture.sent();
                });
                Ok(Box::new(receive.await.map_err(launch_error)??) as Box<dyn Process>)
            })
        }
    }

    struct SocketProcess {
        generation: ProcessGeneration,
        channel: Option<UnixStream>,
        child: Option<ReleasedChild>,
        exited: bool,
        reaping: Option<JoinHandle<io::Result<()>>>,
    }

    // A runtime can reject a blocking task during shutdown. Even in that case
    // the queued closure must not drop a bare child on the calling thread.
    struct ChildWait(Option<ReleasedChild>);

    impl ChildWait {
        fn wait(mut self) -> io::Result<()> {
            self.0
                .take()
                .expect("wait owns the child")
                .wait()
                .map_err(launch_error)
        }
    }

    impl Drop for ChildWait {
        fn drop(&mut self) {
            if let Some(child) = self.0.take() {
                std::thread::spawn(move || child.wait());
            }
        }
    }

    impl SocketProcess {
        // The blocking launch task still owns a result that could not be sent.
        fn cancel_launch(mut self) {
            self.close_channel();
            let _ = self.kill();
            if let Some(child) = self.child.take() {
                self.exited = child.wait().is_ok();
            }
        }
    }

    impl Process for SocketProcess {
        fn channel(&mut self) -> &mut dyn Channel {
            self.channel.as_mut().expect("helper channel closed")
        }

        fn has_exited(&mut self) -> io::Result<bool> {
            if !self.exited {
                self.exited = if let Some(reaping) = &self.reaping {
                    reaping.is_finished()
                } else {
                    self.child
                        .as_mut()
                        .is_some_and(|child| child.try_wait_status().is_some())
                };
                if self.exited {
                    // A successful try_wait already reaped the child. Never
                    // schedule another wait on its now-reusable pid.
                    drop(self.child.take());
                }
            }
            Ok(self.exited)
        }

        fn kill(&mut self) -> io::Result<()> {
            if !self.exited {
                terminate_exact_generation(self.generation).map_err(launch_error)?;
            }
            Ok(())
        }

        fn close_channel(&mut self) {
            drop(self.channel.take());
        }

        fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
            Box::pin(async move {
                if self.exited {
                    return Ok(());
                }
                if let Some(child) = self.child.take() {
                    let wait = ChildWait(Some(child));
                    self.reaping = Some(tokio::task::spawn_blocking(move || wait.wait()));
                }
                // Await by reference so cancellation leaves the running wait in
                // the process, where a later reap or exit check can find it.
                let result = self.reaping.as_mut().expect("reap task started").await;
                self.reaping = None;
                self.exited = true;
                result.map_err(launch_error)?
            })
        }
    }

    impl Drop for SocketProcess {
        fn drop(&mut self) {
            self.close_channel();
            let _ = self.kill();
            if let Some(child) = self.child.take() {
                let wait = ChildWait(Some(child));
                if let Ok(runtime) = Handle::try_current() {
                    runtime.spawn_blocking(move || wait.wait());
                }
            }
            // Dropping a join handle does not stop its wait for the child.
        }
    }
}

#[cfg(all(target_os = "macos", test))]
mod macos_tests;
