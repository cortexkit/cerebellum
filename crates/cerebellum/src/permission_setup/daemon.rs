//! Sends permission guide requests to the daemon on channel 0 of this module's
//! own registration connection.
//!
//! The rules are those of `ModuleHandle::setup_show` and `setup_withdraw` in
//! `subc-client-rs`, which this module can't call because it drives its own
//! connection: send only what this connection's daemon advertised, never move a
//! request to another connection, and report an unanswered one as unknown.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};

use serde::{de::DeserializeOwned, Serialize};
use subc_control::{
    PermissionSetupInvalidParams, PermissionSetupRequestId, PermissionSetupShowReply,
    PermissionSetupShowRequest, PermissionSetupWithdrawReply, PermissionSetupWithdrawRequest,
};
use subc_protocol::{ErrorBody, Frame, FrameType, ModuleHelloAckBody};
use tokio::{
    sync::{mpsc, oneshot},
    time::{timeout_at, Instant},
};

use super::{Backend, Error, Feature, Permission, Reply, RequestId};

/// The daemon answers from memory. Tool replies never wait for this.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

/// Correlation ids decide who gets a channel-0 answer. Claims count up from
/// 1 << 48 and the settings session takes everything from 1 << 56 to 1 << 63.
const FIRST_SETUP_CORR: u64 = 1 << 52;

pub(super) struct DaemonBackend {
    /// Weak, so that a guide request can't keep a closing connection open.
    writer: mpsc::WeakSender<Frame>,
    version: u8,
    advertised: Vec<String>,
    next_corr: AtomicU64,
    /// Answers are kept as frames, not parsed values, because the strict
    /// decoders must see a repeated key to refuse it.
    pending: Mutex<HashMap<u64, oneshot::Sender<Frame>>>,
}

struct Forget<'a>(&'a DaemonBackend, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        // Forgets the answer only. A guide the daemon already opened stays.
        self.0.pending().remove(&self.1);
    }
}

impl DaemonBackend {
    /// `None` when this connection's daemon can't show a guide.
    pub(super) fn advertised(
        writer: &mpsc::Sender<Frame>,
        ack: &ModuleHelloAckBody,
    ) -> Option<Self> {
        let backend = Self {
            writer: writer.downgrade(),
            version: ack.negotiated_ver,
            advertised: ack.subc_ops.clone(),
            next_corr: AtomicU64::new(FIRST_SETUP_CORR),
            pending: Mutex::default(),
        };
        backend
            .advertises(PermissionSetupShowRequest::OP)
            .then_some(backend)
    }

    fn advertises(&self, op: &str) -> bool {
        self.advertised.iter().any(|advertised| advertised == op)
    }

    fn pending(&self) -> MutexGuard<'_, HashMap<u64, oneshot::Sender<Frame>>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn call<T: DeserializeOwned>(
        &self,
        op: &str,
        request: impl Serialize,
    ) -> Result<T, Error> {
        if !self.advertises(op) {
            return Err(Error::Unsupported);
        }
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let body = serde_json::to_vec(&request).map_err(|_| Error::NotSent)?;
        let corr = self.next_corr.fetch_add(1, Ordering::Relaxed);
        let frame = Frame::build_with_version(
            self.version,
            FrameType::Request,
            crate::control_flags(),
            0,
            0,
            corr,
            body,
        )
        .map_err(|_| Error::NotSent)?;
        let writer = self.writer.upgrade().ok_or(Error::NotSent)?;
        let permit = timeout_at(deadline, writer.reserve_owned())
            .await
            .map_err(|_| Error::NotSent)?
            .map_err(|_| Error::NotSent)?;
        let (answered, answer) = oneshot::channel();
        self.pending().insert(corr, answered);
        let _forget = Forget(self, corr);
        // Sending returns the strong writer. Drop it before waiting.
        drop(permit.send(frame));
        let reply = timeout_at(deadline, answer)
            .await
            .map_err(|_| Error::OutcomeUnknown)?
            .map_err(|_| Error::OutcomeUnknown)?;
        match reply.header.ty {
            FrameType::Response => decode(&reply.body),
            FrameType::Error => Err(refused(decode(&reply.body)?)),
            _ => Err(Error::Protocol),
        }
    }
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, Error> {
    serde_json::from_slice(body).map_err(|_| Error::Protocol)
}

/// Keep only the code. The daemon's message and detail go no further.
fn refused(body: ErrorBody) -> Error {
    let code = body.code;
    let known_form = (1..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-".contains(&b));
    if known_form {
        Error::Refused { code }
    } else {
        Error::Protocol
    }
}

fn show_request(
    feature: Feature,
    permissions: &[Permission],
) -> Result<PermissionSetupShowRequest, PermissionSetupInvalidParams> {
    let permissions = permissions
        .iter()
        .map(|permission| permission.name().parse())
        .collect::<Result<_, _>>()?;
    PermissionSetupShowRequest::new(feature.name().parse()?, permissions)
}

impl Backend for DaemonBackend {
    fn setup_show(
        &self,
        feature: Feature,
        permissions: Vec<Permission>,
    ) -> Reply<'_, (RequestId, u64)> {
        Box::pin(async move {
            let request = show_request(feature, &permissions).map_err(|_| Error::InvalidParams)?;
            let reply: PermissionSetupShowReply =
                self.call(PermissionSetupShowRequest::OP, request).await?;
            Ok((
                RequestId(reply.request_id.as_str().to_owned()),
                reply.remaining_ms,
            ))
        })
    }

    fn setup_withdraw(&self, request_id: RequestId) -> Reply<'_, ()> {
        Box::pin(async move {
            let id =
                PermissionSetupRequestId::new(request_id.0).map_err(|_| Error::InvalidParams)?;
            let _: PermissionSetupWithdrawReply = self
                .call(
                    PermissionSetupWithdrawRequest::OP,
                    PermissionSetupWithdrawRequest::new(id),
                )
                .await?;
            Ok(())
        })
    }

    fn deliver(&self, frame: &Frame) -> bool {
        self.pending()
            .remove(&frame.header.corr)
            .is_some_and(|answered| answered.send(frame.clone()).is_ok())
    }
}
