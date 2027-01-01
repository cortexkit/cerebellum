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
    sync::{Mutex, OwnedMutexGuard},
    time::Instant,
};

use crate::{ability::call::AbilityCall, ability_source::UnitKind};

pub use cerebellum_ability::helper_server::{
    ErrorCode, PermissionStatus, Reply, Request, TokenStatus, IDLE_LIMIT, REPLY_MAX, REQUEST_MAX,
};

#[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
pub(crate) mod change_turn;

// The macOS launcher module is also compiled into a standalone signing test
// binary, which mounts these path functions beside it the same way.
mod paths;
#[cfg(any(target_os = "macos", test, ability_fixtures))]
use paths::helper_directory;
use paths::helper_identifier;
#[cfg(target_os = "macos")]
use paths::helper_requirement;

/// Where one helper's executable belongs, given the module's own.
#[cfg(any(
    all(target_os = "macos", macos_ability_readers_reviewed),
    all(any(test, ability_fixtures), unix)
))]
pub fn helper_executable(module: &std::path::Path, kind: UnitKind) -> Option<PathBuf> {
    Some(helper_directory(module, kind)?.join(helper_identifier(kind)))
}

pub(crate) const STOP_POLL: Duration = Duration::from_millis(250);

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
pub enum Failure {
    Unverified,
    RevisionMismatch,
    TimedOut,
    Failed,
    Stopped,
}

pub enum Completion {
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

pub struct Manager {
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

    #[cfg(any(test, ability_fixtures))]
    pub fn new(kind: UnitKind, commit: String, launcher: Arc<dyn Launcher>) -> Self {
        let directory = std::env::current_exe()
            .ok()
            .and_then(|path| helper_directory(&path, kind));
        Self::with_directory(kind, commit, launcher, directory)
    }

    #[cfg(any(target_os = "macos", test, ability_fixtures))]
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

    pub async fn request(
        &self,
        request: Request,
        deadline: Instant,
        gate: &dyn AbilityCall,
    ) -> Result<Completion, Failure> {
        let mut session = self.lock_session(deadline, gate).await?;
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

    /// An organizer change can hold the session for longer than a read may
    /// take. A read that gives up here never owned the session, so it leaves
    /// the helper alone.
    async fn lock_session(
        &self,
        deadline: Instant,
        gate: &dyn AbilityCall,
    ) -> Result<OwnedMutexGuard<Session>, Failure> {
        match self.session.clone().try_lock_owned() {
            Ok(session) => Ok(session),
            Err(_) => {
                let stopped = || gate.stopped();
                until(self.session.clone().lock_owned(), deadline, &stopped, true).await
            }
        }
    }

    pub(crate) async fn invalidate(&self) {
        let mut session = self.session.lock().await;
        terminate(&mut session, true).await;
    }

    /// Return only with a running helper whose image and build were verified.
    async fn ensure_started(
        &self,
        session: &mut Session,
        deadline: Instant,
        gate: &dyn AbilityCall,
    ) -> Result<(), Failure> {
        if gate.stopped() {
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
            launch_verified(
                session,
                self.kind,
                &self.commit,
                self.launcher.as_ref(),
                &path,
                deadline,
                &|| gate.stopped(),
            )
            .await?;
        }
        Ok(())
    }

    async fn exchange(
        &self,
        session: &mut Session,
        request: Request,
        deadline: Instant,
        gate: &dyn AbilityCall,
    ) -> Result<Completion, Failure> {
        self.ensure_started(session, deadline, gate).await?;
        let stopped = || gate.stopped();
        send(session, &request, deadline, &stopped).await?;
        let setup = matches!(request, Request::Setup { .. });
        let reply = receive(session, deadline, &stopped, setup).await?;
        if matches!(reply, Reply::Prompting) {
            if !setup || self.kind != UnitKind::Pim {
                return Err(Failure::Failed);
            }
            // Recheck after prompting, immediately before the sole frame that
            // authorizes the helper to enter a system permission request API.
            send(session, &Request::Proceed, deadline, &stopped).await?;
            return match receive(session, prompt_deadline(), &stopped, true).await {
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

async fn launch_verified(
    session: &mut Session,
    kind: UnitKind,
    commit: &str,
    launcher: &dyn Launcher,
    path: &Path,
    deadline: Instant,
    stopped: &(dyn Fn() -> bool + Sync),
) -> Result<(), Failure> {
    let process = until(launcher.start(kind, path), deadline, stopped, true)
        .await?
        .map_err(|_| Failure::Unverified)?;
    session.process = Some(process);
    match receive(session, deadline, stopped, true).await? {
        Reply::Hello { build_commit } if commit != "unknown" && build_commit == commit => Ok(()),
        Reply::Hello { .. } => Err(Failure::RevisionMismatch),
        _ => Err(Failure::Failed),
    }
}

fn prompt_deadline() -> Instant {
    Instant::now() + cerebellum_permissions::computer_grants::CONSENT_PARK_LIMIT
}

async fn terminate(session: &mut Session, kill: bool) {
    session.last_reply = None;
    if let Some(process) = session.process.take() {
        // This helper isn't saving anything, so if it is still running,
        // dropping it is enough: that arranges the rest of its cleanup.
        drop(stop_process(process, kill).await);
    }
}

/// Returns the process if its exit wasn't observed in time.
async fn stop_process(mut process: Box<dyn Process>, kill: bool) -> Option<Box<dyn Process>> {
    if kill {
        let _ = process.kill();
    }
    process.close_channel();
    match tokio::time::timeout(
        Duration::from_millis(cerebellum_browser::browser::budgets::EXIT_OBSERVATION_MS),
        process.reap(),
    )
    .await
    {
        Ok(Ok(())) => return None,
        Ok(Err(_)) => {}
        Err(_) => {
            let _ = process.kill();
        }
    }
    Some(process)
}

async fn until<T>(
    future: impl Future<Output = T>,
    deadline: Instant,
    stopped: &(dyn Fn() -> bool + Sync),
    stop: bool,
) -> Result<T, Failure> {
    tokio::pin!(future);
    loop {
        if stop && stopped() {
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
    stopped: &(dyn Fn() -> bool + Sync),
) -> Result<(), Failure> {
    if stopped() {
        return Err(Failure::Stopped);
    }
    until(
        write_frame(
            session.process.as_mut().expect("started helper").channel(),
            request,
            REQUEST_MAX,
        ),
        deadline,
        stopped,
        true,
    )
    .await?
    .map_err(|_| Failure::Failed)
}

async fn receive(
    session: &mut Session,
    deadline: Instant,
    stopped: &(dyn Fn() -> bool + Sync),
    stop: bool,
) -> Result<Reply, Failure> {
    until(
        read_frame(
            session.process.as_mut().expect("started helper").channel(),
            REPLY_MAX,
        ),
        deadline,
        stopped,
        stop,
    )
    .await?
    .map_err(|_| Failure::Failed)
}

#[cfg(any(target_os = "macos", test, ability_fixtures))]
pub mod permission_prompt;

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
pub(crate) mod macos;

#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;
#[cfg(all(target_os = "macos", test))]
mod macos_tests;
#[cfg(test)]
mod test_server;
#[cfg(test)]
mod test_wire;
