//! The primary registration transport owns the authority for outbound sockets.
//! A channel-launched process must bind each consumer with a fresh self claim;
//! failure to obtain or present one never permits a direct/nonce fallback.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use subc_protocol::claim::{
    Claim, ClaimMintReply, ClaimMintRequest, ClaimPresentReply, ClaimPresentRequest, ClaimPurpose,
    ClaimRateLimitedDetail,
};
use subc_protocol::{Frame, FrameType};
use subc_transport::{authenticate_client, connection_file, read_frame, write_frame};
#[cfg(unix)]
use tokio::io::WriteHalf;
use tokio::io::{AsyncRead, AsyncWrite, ReadHalf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::scope_watch::{ControlAnswer, ControlRequests, CorrelationRange};
use crate::{configure_tcp_keepalive, ModuleError};
#[cfg(windows)]
use cerebellum_windows::{LaunchReplies, RegistrationHandoff, RegistrationReader};

#[cfg(windows)]
const _: () = {
    assert!(LaunchReplies::CORRELATIONS.start == CorrelationRange::Launch as u64);
    assert!(LaunchReplies::CORRELATIONS.end == CorrelationRange::Config as u64);
};

/// A typed reply source paired with the egress queue of the same connection.
#[cfg(windows)]
#[derive(Clone)]
pub(crate) struct LaunchConnection {
    replies: LaunchReplies,
    writer: mpsc::Sender<Frame>,
}

#[cfg(windows)]
#[derive(Clone, Default)]
pub(crate) enum LaunchRoute {
    #[default]
    InJob,
    Refused,
    Daemon(LaunchConnection),
}

#[cfg(windows)]
impl LaunchRoute {
    pub(super) fn negotiate(
        eligible_registration: bool,
        capabilities: &[String],
        operations: &[String],
        replies: Option<LaunchReplies>,
        writer: mpsc::Sender<Frame>,
    ) -> Self {
        match launch_selection(eligible_registration, capabilities, operations) {
            LaunchSelection::InJob => Self::InJob,
            LaunchSelection::Refused => Self::Refused,
            LaunchSelection::Daemon => match replies {
                Some(replies) if replies.support() == cerebellum_windows::LaunchSupport::Ready => {
                    Self::Daemon(LaunchConnection { replies, writer })
                }
                _ => Self::Refused,
            },
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
enum LaunchSelection {
    InJob,
    Refused,
    Daemon,
}

#[cfg(any(windows, test))]
fn launch_selection(
    eligible: bool,
    capabilities: &[String],
    operations: &[String],
) -> LaunchSelection {
    use subc_protocol::session::{
        APP_LAUNCH_SETTLED_OP, APP_LAUNCH_SUSPENDED_CAPABILITY, APP_LAUNCH_SUSPENDED_OP,
    };
    if !eligible
        || !capabilities
            .iter()
            .any(|cap| cap == APP_LAUNCH_SUSPENDED_CAPABILITY)
    {
        LaunchSelection::InJob
    } else if [APP_LAUNCH_SUSPENDED_OP, APP_LAUNCH_SETTLED_OP]
        .into_iter()
        .all(|op| operations.iter().any(|present| present == op))
    {
        LaunchSelection::Daemon
    } else {
        LaunchSelection::Refused
    }
}

#[cfg(test)]
#[test]
fn launch_selection_requires_trusted_registration_capability_and_both_operations() {
    use subc_protocol::session::{
        APP_LAUNCH_SETTLED_OP, APP_LAUNCH_SUSPENDED_CAPABILITY, APP_LAUNCH_SUSPENDED_OP,
    };
    let ops = [APP_LAUNCH_SUSPENDED_OP.into(), APP_LAUNCH_SETTLED_OP.into()];
    let cap = [APP_LAUNCH_SUSPENDED_CAPABILITY.into()];
    assert_eq!(launch_selection(false, &cap, &ops), LaunchSelection::InJob);
    assert_eq!(launch_selection(true, &[], &ops), LaunchSelection::InJob);
    assert_eq!(
        launch_selection(true, &["app-launch-suspended".into()], &ops),
        LaunchSelection::InJob
    );
    assert_eq!(launch_selection(true, &cap, &ops), LaunchSelection::Daemon);
    for incomplete in [&ops[..1], &ops[1..], &[]] {
        assert_eq!(
            launch_selection(true, &cap, incomplete),
            LaunchSelection::Refused
        );
    }
}

#[cfg(windows)]
impl LaunchConnection {
    pub(crate) fn reserve_create(
        &self,
        request: subc_protocol::session::AppLaunchSuspended,
    ) -> Option<cerebellum_windows::PreparedCreate> {
        self.replies.reserve_create(&self.writer, request)
    }
}

pub(crate) trait ModuleStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> ModuleStream for T {}
pub(crate) type Stream = Box<dyn ModuleStream>;

pub(super) enum Handoff {
    #[cfg(windows)]
    Inherited(RegistrationHandoff),
    #[cfg(unix)]
    Inherited(Stream),
    #[cfg(all(windows, test))]
    Fixture(Stream),
}

/// The authentication handshake does not turn a TCP connection into an
/// inherited registration. Keep the connection's origin past the handshake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Origin {
    Inherited,
    #[default]
    Tcp,
}

pub(super) enum Authenticated {
    Plain(Stream, Origin),
    #[cfg(windows)]
    Inherited(RegistrationReader, Writer),
}

#[cfg(unix)]
type Writer = WriteHalf<Stream>;
#[cfg(windows)]
type Writer = Box<dyn AsyncWrite + Unpin + Send>;

pub(super) enum Reader {
    Plain(ReadHalf<Stream>),
    #[cfg(windows)]
    Inherited(RegistrationReader),
}

impl Reader {
    pub(super) async fn read_one(self) -> (Result<Option<Frame>, String>, Self) {
        match self {
            Self::Plain(mut reader) => {
                let (frame, _) = crate::read_one(&mut reader).await;
                (frame, Self::Plain(reader))
            }
            #[cfg(windows)]
            Self::Inherited(reader) => {
                let (frame, reader) = reader.read_one().await;
                (frame, Self::Inherited(reader))
            }
        }
    }

    #[cfg(windows)]
    pub(super) fn launch_replies(&self) -> Option<LaunchReplies> {
        match self {
            Self::Plain(_) => None,
            Self::Inherited(reader) => Some(reader.launch_replies()),
        }
    }
}

impl Authenticated {
    pub(super) async fn connect(
        path: &Path,
        handoff: Option<Handoff>,
    ) -> Result<Self, ModuleError> {
        let conn = connection_file::read(path)
            .map_err(|e| ModuleError::Message(format!("reading connection file: {e}")))?;
        let (mut stream, origin) = match handoff {
            #[cfg(windows)]
            Some(Handoff::Inherited(handoff)) => {
                let (reader, writer) = handoff
                    .authenticate(&conn, Duration::from_secs(5), crate::HELLO_CORR)
                    .await
                    .map_err(|e| ModuleError::Message(format!("authenticate: {e}")))?;
                return Ok(Self::Inherited(reader, Box::new(writer)));
            }
            #[cfg(unix)]
            Some(Handoff::Inherited(stream)) => (stream, Origin::Inherited),
            #[cfg(all(windows, test))]
            Some(Handoff::Fixture(stream)) => (stream, Origin::Inherited),
            None => {
                let endpoint = conn.endpoints.first().ok_or_else(|| {
                    ModuleError::Message("connection file has no endpoints".into())
                })?;
                let addr = format!("{}:{}", endpoint.host, endpoint.port);
                let stream = TcpStream::connect(&addr)
                    .await
                    .map_err(|e| ModuleError::Message(format!("connect {addr}: {e}")))?;
                configure_tcp_keepalive(&stream)?;
                (Box::new(stream) as Stream, Origin::Tcp)
            }
        };
        authenticate_client(&mut stream, &conn, Duration::from_secs(5))
            .await
            .map_err(|e| ModuleError::Message(format!("authenticate: {e}")))?;
        Ok(Self::Plain(stream, origin))
    }

    pub(super) fn split(self) -> (Origin, Reader, Writer) {
        match self {
            Self::Plain(stream, origin) => {
                let (reader, writer) = tokio::io::split(stream);
                #[cfg(windows)]
                let writer = Box::new(writer);
                (origin, Reader::Plain(reader), writer)
            }
            #[cfg(windows)]
            Self::Inherited(reader, writer) => {
                (Origin::Inherited, Reader::Inherited(reader), writer)
            }
        }
    }
}

static OWNER: OnceLock<ControlRequests> = OnceLock::new();
static LIVE: AtomicBool = AtomicBool::new(false);

pub(crate) struct RegistrationLease;
impl Drop for RegistrationLease {
    fn drop(&mut self) {
        LIVE.store(false, Ordering::Release);
    }
}

/// Take the SDK's one handoff inside the runtime, before config probes or helpers.
/// On Windows the SDK consumes the decision pinned by main; on Unix adoption
/// sets close-on-exec before returning the channel.
pub(super) fn take_before_any_spawn() -> Result<Option<Handoff>, ModuleError> {
    #[cfg(windows)]
    let channel = RegistrationHandoff::take_before_any_spawn();
    #[cfg(unix)]
    let channel = subc_client_rs::registration::adopt_channel()
        .map(|channel| channel.map(|stream| Box::new(stream) as Stream));
    let channel =
        channel.map_err(|error| ModuleError::Message(format!("registration channel: {error}")))?;
    let Some(channel) = channel else {
        return Ok(None);
    };
    OWNER
        .set(ControlRequests::new(CorrelationRange::Claim))
        .map_err(|_| ModuleError::Message("registration owner already installed".into()))?;
    Ok(Some(Handoff::Inherited(channel)))
}

pub(super) fn connect(
    origin: Origin,
    writer: &mpsc::Sender<Frame>,
) -> Result<Option<RegistrationLease>, ModuleError> {
    if origin == Origin::Tcp {
        return Ok(None);
    }
    let owner = OWNER
        .get()
        .ok_or_else(|| ModuleError::Message("registration owner is missing".into()))?;
    owner.connect(writer);
    subc_client_rs::registration::install_claim_minter(Arc::new(Minter))
        .map_err(|error| ModuleError::Message(format!("claim minter: {error}")))?;
    LIVE.store(true, Ordering::Release);
    Ok(Some(RegistrationLease))
}

struct Minter;

#[subc_client_rs::async_trait]
impl subc_client_rs::registration::ClaimMinter for Minter {
    async fn mint(
        &self,
        request: ClaimMintRequest,
    ) -> Result<ClaimMintReply, subc_client_rs::registration::ClaimError> {
        use subc_client_rs::registration::ClaimError as SdkError;
        if !LIVE.load(Ordering::Acquire) {
            return Err(SdkError::Unavailable);
        }
        mint_reply(
            OWNER.get().ok_or(SdkError::Unavailable)?,
            request,
            Duration::from_secs(3),
        )
        .await
    }
}

pub(crate) fn deliver(corr: u64, answer: &ControlAnswer) -> bool {
    OWNER
        .get()
        .is_some_and(|owner| owner.deliver(corr, answer.clone()))
}

/// Errors name the failed step, never a bearer value or a daemon reply body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimError {
    MintUnavailable,
    MintRefused,
    MintMalformed,
    PresentFailed,
}

/// Authenticate an outbound socket only when the process owns a channel.
pub(crate) async fn bind_consumer<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    deadline: Duration,
) -> Result<(), ClaimError> {
    if !subc_os::registration_channel::supervised() {
        return Ok(());
    }
    if !LIVE.load(Ordering::Acquire) {
        return Err(ClaimError::MintUnavailable);
    }
    bind_with_owner(
        stream,
        OWNER.get().ok_or(ClaimError::MintUnavailable)?,
        deadline,
    )
    .await
}

async fn bind_with_owner<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    owner: &ControlRequests,
    deadline: Duration,
) -> Result<(), ClaimError> {
    let claim = mint(owner, deadline).await?;
    let request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        0,
        0,
        1,
        serde_json::to_vec(&ClaimPresentRequest::new(claim))
            .map_err(|_| ClaimError::PresentFailed)?,
    )
    .map_err(|_| ClaimError::PresentFailed)?;
    tokio::time::timeout(deadline, async {
        write_frame(stream, &request)
            .await
            .map_err(|_| ClaimError::PresentFailed)?;
        let reply = read_frame(stream)
            .await
            .map_err(|_| ClaimError::PresentFailed)?
            .ok_or(ClaimError::PresentFailed)?;
        if (
            reply.header.ty,
            reply.header.channel,
            reply.header.epoch,
            reply.header.corr,
        ) != (FrameType::Response, 0, 0, 1)
        {
            return Err(ClaimError::PresentFailed);
        }
        serde_json::from_slice::<ClaimPresentReply>(&reply.body)
            .map_err(|_| ClaimError::PresentFailed)?;
        Ok(())
    })
    .await
    .map_err(|_| ClaimError::PresentFailed)?
}

async fn mint(owner: &ControlRequests, deadline: Duration) -> Result<Claim, ClaimError> {
    mint_reply(
        owner,
        ClaimMintRequest::new(ClaimPurpose::SelfConnection),
        deadline,
    )
    .await
    .map(|reply| reply.claim)
    .map_err(|error| match error {
        subc_client_rs::registration::ClaimError::Unavailable
        | subc_client_rs::registration::ClaimError::Timeout => ClaimError::MintUnavailable,
        subc_client_rs::registration::ClaimError::Refused { .. } => ClaimError::MintRefused,
        _ => ClaimError::MintMalformed,
    })
}

async fn mint_reply(
    owner: &ControlRequests,
    request: ClaimMintRequest,
    deadline: Duration,
) -> Result<ClaimMintReply, subc_client_rs::registration::ClaimError> {
    use subc_client_rs::registration::ClaimError as SdkError;
    let end = tokio::time::Instant::now() + deadline;
    loop {
        let remaining = end.saturating_duration_since(tokio::time::Instant::now());
        let answer = owner
            .request_connected(&request, remaining)
            .await
            .ok_or(SdkError::Unavailable)?;
        match answer {
            ControlAnswer::Response(body) => {
                return serde_json::from_value::<ClaimMintReply>(body)
                    .map_err(|_| SdkError::Protocol)
            }
            ControlAnswer::Error(body)
                if body["code"] == subc_protocol::error_codes::CLAIM_RATE_LIMITED =>
            {
                let delay: ClaimRateLimitedDetail = serde_json::from_value(body["detail"].clone())
                    .map_err(|_| SdkError::Protocol)?;
                let retry = Duration::from_millis(delay.retry_after_ms);
                if retry >= end.saturating_duration_since(tokio::time::Instant::now()) {
                    return Err(SdkError::Timeout);
                }
                tokio::time::sleep(retry).await;
            }
            ControlAnswer::Error(body) => {
                return Err(SdkError::Refused {
                    code: body["code"].as_str().ok_or(SdkError::Protocol)?.to_owned(),
                })
            }
        }
    }
}

#[cfg(test)]
mod tests;
