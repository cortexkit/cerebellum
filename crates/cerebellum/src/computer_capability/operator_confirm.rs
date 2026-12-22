//! The daemon's channel-zero operator confirmation seam.
//!
//! The module speaks the wire directly. Only a typed confirmed reply grants
//! authority; a missing connection or any other reply fails closed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use subc_protocol::session::{OperatorConfirmKind, OperatorConfirmReply, OperatorConfirmRequest};
use subc_protocol::{ErrorBody, Frame, FrameType};
use tokio::sync::{mpsc, oneshot};

pub(crate) const CONFIRM_LIMIT: Duration = Duration::from_secs(290);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    Declined,
    Backoff { retry_after_ms: u64 },
    PresenceUnavailable,
    SummaryInvalid,
    NotPermitted,
    Unsupported,
    NotConfirmed,
    Timeout,
    RouteClosed,
    NoChannel,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Declined,
    Backoff { retry_after_ms: u64 },
    PresenceUnavailable,
    SummaryInvalid,
    NotPermitted,
    Unsupported,
    TimeLimit { remaining_ms: u64 },
    SettingChanged,
    Cancelled,
}

impl Failure {
    pub(super) fn line(&self) -> String {
        match self {
            Self::Declined => "operator confirmation declined".into(),
            Self::Backoff { retry_after_ms } => format!("operator confirmation is on hold; retry after {retry_after_ms} ms"),
            Self::PresenceUnavailable => "operator presence is unavailable (including while the screen is locked)".into(),
            Self::SummaryInvalid => "the operator confirmation summary was invalid".into(),
            Self::NotPermitted => "operator confirmation is not permitted on this route".into(),
            Self::Unsupported => "operator confirmation is unsupported on this connection".into(),
            Self::TimeLimit { remaining_ms } => format!("the call's time limit has {remaining_ms} ms remaining, less than the 290000 ms operator confirmation allowance"),
            Self::SettingChanged => "the app-use setting changed while confirmation was waiting".into(),
            Self::Cancelled => "the call requesting operator confirmation was cancelled".into(),
        }
    }
}

pub(crate) struct Wire {
    next_corr: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Frame>>>,
}

impl Default for Wire {
    fn default() -> Self {
        Self {
            // Scope-description requests use IDs starting at 1 << 40.
            next_corr: AtomicU64::new(1 << 63),
            pending: Mutex::new(HashMap::new()),
        }
    }
}

impl Wire {
    pub(crate) fn deliver(&self, frame: &Frame) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&frame.header.corr)
            .is_some_and(|sender| sender.send(frame.clone()).is_ok())
    }

    async fn request(
        self: &Arc<Self>,
        writer: &mpsc::Sender<Frame>,
        route: (u16, u32),
        summary: &str,
        operation: Option<&str>,
    ) -> Result<(), Cause> {
        // Without an operation the request keeps its older bytes: no kind and
        // no operation, which the daemon never confirms without a prompt.
        let request = OperatorConfirmRequest::new(summary, route.0, route.1)
            .with_kind(operation.map(|_| OperatorConfirmKind::Operation))
            .with_operation(operation.map(str::to_owned));
        let body = serde_json::to_vec(&request).map_err(|_| Cause::SummaryInvalid)?;
        let corr = self.next_corr.fetch_add(1, Ordering::Relaxed);
        let request = Frame::build(FrameType::Request, crate::control_flags(), 0, 0, corr, body)
            .map_err(|_| Cause::RouteClosed)?;
        let cancel = Frame::build(
            FrameType::Cancel,
            crate::control_flags(),
            0,
            0,
            corr,
            Vec::new(),
        )
        .map_err(|_| Cause::RouteClosed)?;
        // Reserve withdrawal capacity before sending: Drop must not lose a
        // cancellation just because the call's egress queue has filled up.
        let withdrawal = writer
            .clone()
            .reserve_owned()
            .await
            .map_err(|_| Cause::RouteClosed)?;
        let (sender, receiver) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(corr, sender);
        let mut guard = Withdraw {
            wire: Arc::clone(self),
            corr,
            withdrawal: Some((withdrawal, cancel)),
            sent: false,
        };
        writer.send(request).await.map_err(|_| Cause::RouteClosed)?;
        guard.sent = true;
        let frame = receiver.await.map_err(|_| Cause::RouteClosed)?;
        guard.withdrawal = None;
        decode(&frame)
    }
}

struct Withdraw {
    wire: Arc<Wire>,
    corr: u64,
    withdrawal: Option<(mpsc::OwnedPermit<Frame>, Frame)>,
    sent: bool,
}

impl Drop for Withdraw {
    fn drop(&mut self) {
        self.wire
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.corr);
        if self.sent {
            if let Some((permit, cancel)) = self.withdrawal.take() {
                permit.send(cancel);
            }
        }
    }
}

fn decode(frame: &Frame) -> Result<(), Cause> {
    if frame.header.ty == FrameType::Response {
        return match serde_json::from_slice::<OperatorConfirmReply>(&frame.body) {
            Ok(reply) if reply.outcome == "confirmed" => Ok(()),
            _ => Err(Cause::NotConfirmed),
        };
    }
    let error =
        serde_json::from_slice::<ErrorBody>(&frame.body).map_err(|_| Cause::PresenceUnavailable)?;
    Err(match error.code.as_str() {
        "operator_declined" => {
            let detail = error.detail.unwrap_or_default();
            if detail["reason"] == "backoff" {
                Cause::Backoff {
                    retry_after_ms: detail["retry_after_ms"].as_u64().unwrap_or(30_000),
                }
            } else if detail["reason"] == "caller_cancelled" {
                Cause::Cancelled
            } else {
                Cause::Declined
            }
        }
        "operator_summary_invalid" => Cause::SummaryInvalid,
        "operator_request_not_permitted" | "not_registered" => Cause::NotPermitted,
        "unsupported_control_frame" => Cause::Unsupported,
        _ => Cause::PresenceUnavailable,
    })
}

#[derive(Clone)]
pub(crate) struct Call {
    pub(crate) wire: Arc<Wire>,
    pub(crate) writer: mpsc::Sender<Frame>,
    pub(crate) route: (u16, u32),
}

tokio::task_local! {
    pub(crate) static CALL: Call;
}

pub(crate) async fn confirm(call: Option<&Call>, summary: &str) -> Result<(), Cause> {
    confirm_operation(call, summary, None).await
}

/// Whether the daemon will show `summary` in its prompt. This copies the
/// daemon's rule (`valid_summary` in subc-daemon's `operator_confirm`, with the
/// character set of `is_display_safe_char` in subc-protocol 0.40.6), checked
/// here so a summary the daemon would refuse is refused before anything is
/// sent: one line of 1 to 200 characters, counted as Unicode scalar values
/// (Rust `char`s), not bytes; no leading or trailing whitespace; no control
/// character, which covers line breaks and tabs; and none of the invisible
/// characters that could disguise the text (zero-width and formatting marks,
/// bidirectional marks, overrides and isolates, the line and paragraph
/// separators, interlinear annotation marks, the byte order mark). An older
/// daemon accepts a few of these; refusing them anyway only fails closed.
/// When the subc-protocol pin reaches 0.40.6, call `is_display_safe_char`
/// instead of keeping this copy.
fn summary_is_valid(summary: &str) -> bool {
    (1..=200).contains(&summary.chars().count())
        && !summary.starts_with(char::is_whitespace)
        && !summary.ends_with(char::is_whitespace)
        && !summary.chars().any(|c| {
            c.is_control()
                || matches!(
                    c,
                    '\u{061c}'
                        | '\u{180e}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2028}'
                        | '\u{2029}'
                        | '\u{2060}'..='\u{206f}'
                        | '\u{feff}'
                        | '\u{fff9}'..='\u{fffb}'
                )
        })
}

/// Like [`confirm`], but names `operation` with kind `operation` in the
/// request. The daemon skips its prompt only for operations the manifest lists
/// in `confirm_operations`.
pub(crate) async fn confirm_operation(
    call: Option<&Call>,
    summary: &str,
    operation: Option<&str>,
) -> Result<(), Cause> {
    if !summary_is_valid(summary) {
        return Err(Cause::SummaryInvalid);
    }
    let call = call.ok_or(Cause::NoChannel)?;
    tokio::time::timeout(
        CONFIRM_LIMIT,
        call.wire
            .request(&call.writer, call.route, summary, operation),
    )
    .await
    .unwrap_or(Err(Cause::Timeout))
}

#[cfg(test)]
#[path = "operator_confirm_tests.rs"]
mod tests;
