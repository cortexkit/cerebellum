//! Own the inherited registration read half and any handle transfers on it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use subc_client_rs::app_launch::{suspended_body, SuspendedApp};
use subc_client_rs::registration::{adopt_channel, RegistrationError};
use subc_client_rs::ModuleStream;
use subc_protocol::session::{
    AppLaunchOutcome, AppLaunchSuspended, AppLaunchSuspendedReply, APP_LAUNCH_SETTLED_OP,
    APP_LAUNCH_SUSPENDED_CAPABILITY, APP_LAUNCH_SUSPENDED_OP,
};
use subc_protocol::{ErrorBody, Flags, Frame, FrameType, ModuleHelloAckBody, Priority};
use subc_transport::{authenticate_client, read_frame, ConnectionInfo};
use tokio::io::{ReadHalf, WriteHalf};
use tokio::sync::mpsc::{OwnedPermit, Sender};

use crate::launch_reply_slots::{
    self as slots, CreateAnswer, Expected, Reservation, Slots, Support,
};

type Stream = Box<dyn ModuleStream>;
const MALFORMED_REPLY: &str = "malformed registration launch reply";

/// A handoff can only come from the SDK's single startup adoption.
pub struct RegistrationHandoff(Stream);

impl RegistrationHandoff {
    pub fn take_before_any_spawn() -> Result<Option<Self>, RegistrationError> {
        adopt_channel().map(|stream| stream.map(Self))
    }

    pub async fn authenticate(
        self,
        info: &ConnectionInfo,
        deadline: Duration,
        hello_corr: u64,
    ) -> Result<(RegistrationReader, WriteHalf<Stream>), subc_transport::AuthError> {
        let Self(mut stream) = self;
        authenticate_client(&mut stream, info, deadline).await?;
        let (reader, writer) = tokio::io::split(stream);
        Ok((
            RegistrationReader {
                reader: Some(reader),
                hello_corr: Some(hello_corr),
                replies: LaunchReplies(Arc::new(Mutex::new(Slots::default()))),
            },
            writer,
        ))
    }
}

/// Typed launch replies from this registration. No raw reply or handle can be
/// supplied by a caller.
#[derive(Clone)]
pub struct LaunchReplies(Arc<Mutex<Slots<SuspendedApp>>>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchSupport {
    InJob,
    Incomplete,
    Ready,
    LostReader,
}

impl LaunchReplies {
    pub const CORRELATIONS: std::ops::Range<u64> = slots::FIRST..slots::END;

    pub fn support(&self) -> LaunchSupport {
        match Slots::lock(&self.0).support() {
            Support::InJob => LaunchSupport::InJob,
            Support::Incomplete => LaunchSupport::Incomplete,
            Support::Ready => LaunchSupport::Ready,
            Support::LostReader => LaunchSupport::LostReader,
        }
    }

    /// `writer` must be the bounded egress writer for this registration.
    pub fn reserve_create(
        &self,
        writer: &Sender<Frame>,
        request: AppLaunchSuspended,
    ) -> Option<PreparedCreate> {
        let slots = Slots::reserve(&self.0)?;
        let create = writer.clone().try_reserve_owned().ok()?;
        let settle = writer.clone().try_reserve_owned().ok()?;
        let frame = launch_frame(slots.create_corr(), suspended_body(request).ok()?)?;
        Some(PreparedCreate {
            slots,
            writer: writer.clone(),
            create,
            settle,
            frame,
        })
    }
}

pub struct PreparedCreate {
    slots: Reservation<SuspendedApp>,
    writer: Sender<Frame>,
    create: OwnedPermit<Frame>,
    settle: OwnedPermit<Frame>,
    frame: Frame,
}

impl PreparedCreate {
    /// The callback runs under the reply-slot lock. It must only make the
    /// final nonblocking admission checks and commit, not read grant stores.
    pub fn handoff<E>(
        self,
        commit: impl FnOnce() -> Result<(), E>,
    ) -> Option<Result<SentCreate, E>> {
        let Self {
            slots,
            writer,
            create,
            settle,
            frame,
        } = self;
        let admitted = slots.handoff_create(
            || {
                if writer.is_closed() {
                    return Err(None);
                }
                commit().map_err(Some)
            },
            || {
                drop(create.send(frame));
            },
        );
        match admitted? {
            Ok(()) => Some(Ok(SentCreate { slots, settle })),
            Err(Some(error)) => Some(Err(error)),
            Err(None) => None,
        }
    }
}

pub struct SentCreate {
    slots: Reservation<SuspendedApp>,
    settle: OwnedPermit<Frame>,
}

pub struct SettlementFrame(Frame);

impl SentCreate {
    /// `Ok(None)` is a matching negative acknowledgment, not a lost response.
    pub fn receive(
        &self,
        wait: Duration,
    ) -> Result<Option<SuspendedApp>, std::sync::mpsc::RecvTimeoutError> {
        self.slots.receive(wait).map(|answer| match answer {
            CreateAnswer::Created(app) => Some(app),
            CreateAnswer::Rejected => None,
        })
    }

    pub fn prepare_settlement(
        &self,
        app: &SuspendedApp,
        outcome: AppLaunchOutcome,
    ) -> Option<SettlementFrame> {
        launch_frame(
            self.slots.create_corr() + 1,
            app.settled_body(outcome).ok()?,
        )
        .map(SettlementFrame)
    }

    /// Settlement consumes the attempt and never waits on the reply.
    pub fn settle(self, frame: SettlementFrame) {
        let Self { slots, settle } = self;
        if frame.0.header.corr == slots.create_corr() + 1 {
            slots.handoff_settle(|| {
                drop(settle.send(frame.0));
            });
        }
    }
}

fn launch_frame(corr: u64, body: Vec<u8>) -> Option<Frame> {
    Frame::build(
        FrameType::Request,
        Flags::new(false, Priority::Passive, false),
        0,
        0,
        corr,
        body,
    )
    .ok()
}

/// An authenticated, inherited reader. There is no constructor from a stream
/// or frame and no borrowing access to the underlying pipe.
pub struct RegistrationReader {
    reader: Option<ReadHalf<Stream>>,
    hello_corr: Option<u64>,
    replies: LaunchReplies,
}

impl RegistrationReader {
    pub fn launch_replies(&self) -> LaunchReplies {
        self.replies.clone()
    }

    /// Drive this owned step with the caller's pending read future, including
    /// during HELLO and settings. Cancelling the step drops the reader, rather
    /// than returning a pipe positioned somewhere in the middle of a frame.
    pub async fn read_one(mut self) -> (Result<Option<Frame>, String>, Self) {
        let result = self.read().await;
        if !matches!(result, Ok(Some(_))) {
            self.close();
        }
        (result, self)
    }

    async fn read(&mut self) -> Result<Option<Frame>, String> {
        while let Some(reader) = self.reader.as_mut() {
            let Some(frame) = read_frame(reader)
                .await
                .map_err(|error| error.to_string())?
            else {
                break;
            };
            if let Some(corr) = self.hello_corr.take() {
                if frame.header.ty == FrameType::HelloAck {
                    if (frame.header.channel, frame.header.epoch, frame.header.corr) != (0, 0, corr)
                    {
                        return Err("unexpected registration HELLO_ACK envelope".into());
                    }
                    if let Ok(ack) = serde_json::from_slice::<ModuleHelloAckBody>(&frame.body) {
                        let op = |name| ack.subc_ops.iter().any(|op| op == name);
                        Slots::lock(&self.replies.0).set_support(Support::advertised(
                            ack.subc_capabilities
                                .iter()
                                .any(|cap| cap == APP_LAUNCH_SUSPENDED_CAPABILITY),
                            op(APP_LAUNCH_SUSPENDED_OP),
                            op(APP_LAUNCH_SETTLED_OP),
                        ));
                    }
                }
                return Ok(Some(frame));
            }
            if !self.take_launch_reply(&frame)? {
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }

    fn take_launch_reply(&self, frame: &Frame) -> Result<bool, String> {
        let corr = frame.header.corr;
        if !slots::contains(corr) {
            return Ok(false);
        }
        let expected = Slots::lock(&self.replies.0).expected(corr);
        if !matches!(frame.header.ty, FrameType::Response | FrameType::Error) {
            // The daemon numbers its own requests, so one may share this
            // correlation and still belongs to general dispatch. A body that
            // names transferred handles does not: dispatch would leave their
            // copies in this process with no owner. Never adopt from it.
            if (frame.header.channel, frame.header.epoch) == (0, 0)
                && expected == Some(Expected::Create)
                && serde_json::from_slice(&frame.body).is_ok_and(|body| names_handles(&body))
            {
                return Err(MALFORMED_REPLY.into());
            }
            return Ok(false);
        }

        let answer = Reply::parse(frame, expected)?;
        match answer {
            Reply::OtherTraffic => return Ok(false),
            Reply::Unsolicited => (),
            Reply::Settled => Slots::lock(&self.replies.0).take_settle(corr),
            Reply::Rejected => {
                let waiter = Slots::lock(&self.replies.0)
                    .take_create(corr, true)
                    .flatten();
                if let Some(waiter) = waiter {
                    let _ = waiter.send(CreateAnswer::Rejected);
                }
            }
            Reply::Created(reply) => {
                let waiter = Slots::lock(&self.replies.0).take_create(corr, false);
                if let Some(waiter) = waiter {
                    // SAFETY: Only the SDK's inherited channel can construct this
                    // reader, after transport authentication. Deployment gives
                    // the module the supervisor's pipe name and PID; the OS
                    // validates the pipe server against that PID. An arbitrary
                    // launcher is not authenticated as the supervisor by this.
                    // This is a typed channel-0, epoch-0 success for the active
                    // create on this registration. The daemon duplicated the
                    // pair into this process for this request. The slot is now
                    // removed and its correlation never reused. Neither another
                    // reader nor any caller can own or close the transferred
                    // handles before this single SDK conversion.
                    let app = unsafe { SuspendedApp::from_reply(reply) }
                        .map_err(|_| MALFORMED_REPLY.to_owned())?;
                    if let Some(waiter) = waiter {
                        let _ = waiter.send(CreateAnswer::Created(app));
                    }
                    // Without a live receiver, dropping the SDK token closes
                    // both local handles. It does not resume or settle the app.
                }
            }
        }
        Ok(true)
    }

    fn close(&mut self) {
        Slots::lock(&self.replies.0).close();
        self.reader.take();
    }
}

impl Drop for RegistrationReader {
    fn drop(&mut self) {
        self.close();
    }
}

fn names_handles(body: &serde_json::Value) -> bool {
    body.get("process_handle").is_some() || body.get("thread_handle").is_some()
}

enum Reply {
    OtherTraffic,
    Unsolicited,
    Rejected,
    Created(AppLaunchSuspendedReply),
    Settled,
}

impl Reply {
    fn parse(frame: &Frame, expected: Option<Expected>) -> Result<Self, String> {
        use serde_json::Value;

        let body = serde_json::from_slice::<Value>(&frame.body);
        if frame.header.channel != 0 || frame.header.epoch != 0 {
            // A routed frame may use a correlation from this numeric range.
            // Only a possible transfer on a wrong envelope is a wire error.
            if body.as_ref().is_ok_and(names_handles)
                || (frame.header.channel == 0 && expected.is_some())
            {
                return Err(MALFORMED_REPLY.into());
            }
            return Ok(Self::OtherTraffic);
        }
        if frame.header.flags.is_binary() {
            return Err(MALFORMED_REPLY.into());
        }

        let malformed = || MALFORMED_REPLY.to_owned();
        let body = body.map_err(|_| malformed())?;
        let object = body.as_object().ok_or_else(malformed)?;
        match frame.header.ty {
            FrameType::Error => {
                if !object
                    .keys()
                    .all(|key| matches!(key.as_str(), "code" | "message" | "detail"))
                {
                    return Err(malformed());
                }
                serde_json::from_slice::<ErrorBody>(&frame.body).map_err(|_| malformed())?;
                Ok(match expected {
                    Some(Expected::Create) => Self::Rejected,
                    Some(Expected::Settle) => Self::Settled,
                    None => Self::Unsolicited,
                })
            }
            FrameType::Response if object.is_empty() => match expected {
                Some(Expected::Create) => Err(malformed()),
                Some(Expected::Settle) => Ok(Self::Settled),
                None => Ok(Self::Unsolicited),
            },
            FrameType::Response => {
                // Require the SDK's reply object itself, not a tagged or
                // wrapped control reply. Decode the original bytes so duplicate
                // keys cannot be lost in the intermediate object above.
                if object.len() != 5 {
                    return Err(malformed());
                }
                let reply = serde_json::from_slice(&frame.body).map_err(|_| malformed())?;
                match expected {
                    Some(Expected::Create) => Ok(Self::Created(reply)),
                    Some(Expected::Settle) => Err(malformed()),
                    None => Ok(Self::Unsolicited),
                }
            }
            _ => Ok(Self::OtherTraffic),
        }
    }
}

#[cfg(test)]
mod tests;
