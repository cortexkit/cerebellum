//! `config.gate` over the module's existing channel-0 connection. The SDK's
//! session driver is private to its own transport; the wire bodies are shared.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{de::DeserializeOwned, Deserialize, Serialize};
use subc_client_rs::config::*;
use subc_protocol::{ErrorBody, Frame, FrameType};
use tokio::sync::{mpsc, Notify, Semaphore};
use tokio::time::Instant;

use super::{config_apply, config_review, has_unknown_source, LiveSettings, StartupSettings};
use crate::health_sentences::{Report, Sentence};
use crate::scope_watch::{ControlAnswer, ControlRequests, CorrelationRange};
use crate::{control_flags, ModuleError};

const CONTROL_DEADLINE: Duration = Duration::from_secs(5);
/// The first wait before repeating a settings exchange that got no usable
/// reply, doubling up to `RETRY_MAX`, so a lost reply delays a refresh rather
/// than leaving the module on an older view until the daemon hints again.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);
// The daemon starts this window when it delivers the pending view; on expiry
// the daemon records a negative acknowledgment (subc-daemon, config_gate/delivery.rs).
const APPLY_WINDOW: Duration = Duration::from_secs(30);
const APPLY_REFRESH_DELAYS: [u64; 4] = [1, 2, 4, 8];
/// How long a startup exchange may wait for its reply. Generous, since a slow
/// daemon is not refusing, but bounded, so one lost reply cannot leave the
/// module answering `not_ready` for good.
const STARTUP_DEADLINE: Duration = Duration::from_secs(30);

/// After this long, a person who waits for a Fonso notices the start.
const LONG_START: Duration = Duration::from_secs(30);

/// The wait before the next attempt after `previous`.
fn next_retry(previous: Option<Duration>) -> Duration {
    previous.map_or(RETRY_FIRST, |delay| (delay * 2).min(RETRY_MAX))
}

pub(crate) struct Session {
    requests: ControlRequests,
    changed: Notify,
    version: u8,
    health: Mutex<SettingsHealth>,
    /// When this start began.
    since: Instant,
    reviews: Arc<Semaphore>,
}

struct FetchedView {
    reply: ConfigGetReply,
    received_at: Instant,
}

pub(crate) struct ApplyReport {
    pub(crate) request: ConfigAppliedRequest,
    end: Instant,
    needs_refresh: bool,
}

impl ApplyReport {
    fn exchange_time(&self) -> Option<Duration> {
        let remaining = self.end.saturating_duration_since(Instant::now());
        (!remaining.is_zero()).then(|| remaining.min(CONTROL_DEADLINE))
    }

    fn matches_pending(&self, reply: &ConfigGetReply) -> bool {
        reply.pending.as_ref().is_some_and(|view| {
            view.generation == self.request.generation
                && view.attempt == Some(self.request.attempt)
                && view.project_id == self.request.project_id
        })
    }
}

enum SettingsHealth {
    Waiting(Option<String>),
    Refused(String),
    Applied,
}

impl Session {
    pub(crate) fn new(version: u8) -> Self {
        Self {
            requests: ControlRequests::new(CorrelationRange::Config),
            changed: Notify::new(),
            version,
            health: Mutex::new(SettingsHealth::Waiting(None)),
            since: Instant::now(),
            reviews: Arc::new(Semaphore::new(crate::DISPATCH_LOOKAHEAD_FRAMES)),
        }
    }

    fn set_health(&self, health: SettingsHealth) {
        *self
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = health;
    }

    fn set_waiting_health(&self, code: Option<String>) {
        let mut health = self
            .health
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // An unsuccessful retry must not hide the original refusal.
        if matches!(*health, SettingsHealth::Waiting(_)) {
            *health = SettingsHealth::Waiting(code);
        }
    }

    pub(crate) fn mark_applied(&self) {
        self.set_health(SettingsHealth::Applied);
    }

    /// Wait for a change hint, or, when the last exchange failed, for at most
    /// `retry` before trying it again. A hint that arrived meanwhile is kept
    /// by `Notify` and ends the wait at once.
    async fn changed_or_retry(&self, retry: Option<Duration>) {
        match retry {
            None => self.changed.notified().await,
            Some(delay) => {
                tokio::select! {
                    () = self.changed.notified() => {}
                    () = tokio::time::sleep(delay) => {}
                }
            }
        }
    }

    /// Without settings nothing starts, and every call is refused with `not_ready`.
    pub(crate) fn annotate_health(&self, response: &mut Report) {
        let health = self.health.try_lock().ok();
        let (reason, code, sentence) = match health.as_deref() {
            Some(SettingsHealth::Applied) => return,
            Some(SettingsHealth::Refused(code)) => (
                "settings_declaration_refused",
                Some(code),
                Some(Sentence::SettingsRefused),
            ),
            Some(SettingsHealth::Waiting(Some(code))) => (
                "settings_view_missing",
                Some(code),
                Some(Sentence::SettingsMissing),
            ),
            // The settings are on their way, or they are here and what an earlier start left
            // is being read. Every start has this for a moment, and nobody notices it.
            Some(SettingsHealth::Waiting(None)) | None => (
                "settings_view_missing",
                None,
                (self.since.elapsed() >= LONG_START).then_some(Sentence::StillStarting),
            ),
        };
        let reason = match code {
            Some(code) => format!("{reason}: {code}"),
            None => reason.to_owned(),
        };
        let reason = format!("{reason}; check `ck config status`.");
        crate::control::degrade_health(response, &reason, sentence);
    }

    /// Responses and change hints may be handled while an unrelated route
    /// handler is awaiting its own control response.
    pub(crate) fn take(&self, frame: &Frame) -> bool {
        if frame.header.channel != 0 || frame.header.epoch != 0 || frame.header.ver != self.version
        {
            return false;
        }
        match frame.header.ty {
            FrameType::Response | FrameType::Error
                if CorrelationRange::Config.contains(frame.header.corr) =>
            {
                if let Ok(body) = serde_json::from_slice(&frame.body) {
                    let answer = if frame.header.ty == FrameType::Response {
                        ControlAnswer::Response(body)
                    } else {
                        ControlAnswer::Error(body)
                    };
                    self.requests.deliver(frame.header.corr, answer);
                }
                true
            }
            FrameType::Push if is_op(frame, CONFIG_CHANGED_OP) => {
                if serde_json::from_slice::<ConfigChanged>(&frame.body)
                    .is_ok_and(|hint| hint.project_id.is_none())
                {
                    self.changed.notify_one();
                }
                true
            }
            _ => false,
        }
    }

    pub(crate) fn is_review(&self, frame: &Frame) -> bool {
        frame.header.channel == 0
            && frame.header.epoch == 0
            && frame.header.ver == self.version
            && frame.header.ty == FrameType::Request
            && is_op(frame, CONFIG_REVIEW_OP)
    }

    pub(crate) async fn review(
        &self,
        writer: &mpsc::Sender<Frame>,
        frame: &Frame,
        module_id: &str,
    ) -> Result<(), ModuleError> {
        let Ok(permit) = self.reviews.clone().try_acquire_owned() else {
            return crate::send_route_error(
                writer,
                self.version,
                0,
                0,
                frame.header.corr,
                "not_ready",
                "Cerebellum is already reviewing settings; retry later.",
            )
            .await;
        };
        // A schema review must not hold up health or delivery replies. The
        // worker uses a weak writer so reviews do not keep a closing connection alive.
        let writer = writer.downgrade();
        let version = self.version;
        let module_id = module_id.to_owned();
        let corr = frame.header.corr;
        let body = frame.body.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let (ty, body) = match serde_json::from_slice::<ConfigReviewRequest>(&body) {
                Ok(request) if !request.base.as_ref().is_some_and(has_unknown_source) => (
                    FrameType::Response,
                    serde_json::to_vec(&config_review(&module_id, request)),
                ),
                _ => (
                    FrameType::Error,
                    serde_json::to_vec(&ErrorBody::new(
                        "invalid_request",
                        "invalid config.review snapshots",
                    )),
                ),
            };
            if let (Some(writer), Ok(body)) = (writer.upgrade(), body) {
                if let Ok(reply) =
                    Frame::build_with_version(version, ty, control_flags(), 0, 0, corr, body)
                {
                    let _ = writer.blocking_send(reply);
                }
            }
        });
        Ok(())
    }

    pub(crate) async fn initial(
        &self,
        writer: &mpsc::Sender<Frame>,
        declaration: ConfigDeclareRequest,
    ) -> (StartupSettings, Option<ApplyReport>) {
        // A slow or missing reply is not a refusal: go on to read the view,
        // which says whether the declaration took effect.
        match self
            .call::<serde_json::Value>(writer, &declaration, Some(STARTUP_DEADLINE))
            .await
        {
            Ok(_) => {}
            Err(Some(code)) => {
                self.set_health(SettingsHealth::Refused(code));
                self.changed_or_retry(None).await;
            }
            Err(None) => self.changed_or_retry(Some(RETRY_FIRST)).await,
        }
        // Set after a GET that failed or went unanswered, so the next one is
        // tried without waiting for a hint the daemon may never send.
        let mut retry = None;
        let mut refreshed = None;
        loop {
            let fetched = match refreshed.take() {
                Some(view) => Ok(view),
                None => self.get(writer, Some(STARTUP_DEADLINE)).await,
            };
            match fetched {
                Ok(FetchedView { reply, received_at }) => {
                    retry = None;
                    self.set_waiting_health(None);
                    if let Some(candidate) = reply.pending.or_else(|| reply.active.clone()) {
                        let startup = StartupSettings::from_view(&candidate);
                        let report = report(
                            &candidate,
                            startup.as_ref().map(|_| ()).map_err(Clone::clone),
                            received_at,
                        );
                        if let Ok(startup) = startup {
                            return (startup, report);
                        }
                        if let Some(report) = report {
                            let unanswered = self.first_report(writer, report).await;
                            // The first valid view freezes the restart-only settings.
                            // If this replacement was unusable, recover the last approved view.
                            if let Some(startup) = reply
                                .active
                                .as_ref()
                                .filter(|active| active.status == ConfigStatus::Active)
                                .and_then(|active| StartupSettings::from_view(active).ok())
                            {
                                return (startup, unanswered);
                            }
                            if let Some(report) = unanswered {
                                refreshed = Some(self.refresh_after_report(writer, &report).await);
                                continue;
                            }
                        }
                    }
                }
                // A daemon can acknowledge config.declare before hashing the
                // declaration to build the config.get view. Gate decisions
                // such as config_gated do not permit bypassing managed settings.
                Err(Some(code)) if code == "value_invalid" => {
                    self.set_health(SettingsHealth::Refused(code));
                    retry = None;
                }
                Err(code) => {
                    retry = Some(next_retry(retry));
                    self.set_waiting_health(code);
                }
            }
            self.changed_or_retry(retry).await;
        }
    }

    /// `unreadable` is called when the settings may have changed and nobody can say
    /// what they are now. The next ones that can be read are applied as usual.
    pub(crate) async fn live(
        &self,
        writer: &mpsc::Sender<Frame>,
        mut pending_report: Option<ApplyReport>,
        apply: impl Fn(LiveSettings),
        unreadable: impl Fn(),
    ) {
        // Set while a refresh is owed: the hint that asked for it was consumed
        // by a GET that timed out or failed, so the next attempt must not wait
        // for another hint.
        let mut retry = None;
        loop {
            let unanswered = match pending_report.take() {
                Some(report) if report.needs_refresh => Some(report),
                Some(report) => self.first_report(writer, report).await,
                None => None,
            };
            let fetched = if let Some(report) = unanswered {
                Ok(self.refresh_after_report(writer, &report).await)
            } else {
                self.changed_or_retry(retry).await;
                self.get(writer, Some(CONTROL_DEADLINE)).await
            };
            let FetchedView { reply, received_at } = match fetched {
                Ok(reply) => reply,
                // No usable reply (timed out, lost, or malformed): retry. A
                // refusal is an answer; the daemon hints when that changes.
                Err(code) => {
                    unreadable();
                    retry = code.is_none().then(|| next_retry(retry));
                    continue;
                }
            };
            retry = None;
            let Some(view) = reply.pending.or(reply.active) else {
                unreadable();
                continue;
            };
            let result = config_apply(&view).map(&apply);
            if result.is_ok() {
                self.mark_applied();
            } else if view.status != ConfigStatus::Pending {
                // The daemon doesn't put a pending view in force that is refused
                // here, so the earlier settings still stand then.
                unreadable();
            }
            pending_report = report(&view, result, received_at);
        }
    }

    async fn first_report(
        &self,
        writer: &mpsc::Sender<Frame>,
        mut report: ApplyReport,
    ) -> Option<ApplyReport> {
        if let Some(wait) = report.exchange_time() {
            match self
                .call::<ConfigAppliedReply>(writer, &report.request, Some(wait))
                .await
            {
                Ok(_) => return None,
                Err(Some(code)) if code != "anchor_pending" => return None,
                Err(_) => {}
            }
        }
        report.needs_refresh = true;
        Some(report)
    }

    async fn refresh_after_report(
        &self,
        writer: &mpsc::Sender<Frame>,
        report: &ApplyReport,
    ) -> FetchedView {
        for seconds in APPLY_REFRESH_DELAYS {
            let refresh_at = Instant::now() + Duration::from_secs(seconds);
            if refresh_at >= report.end {
                break;
            }
            tokio::time::sleep_until(refresh_at).await;
            let Some(wait) = report.exchange_time() else {
                break;
            };
            if let Ok(view) = self.get(writer, Some(wait)).await {
                if !report.matches_pending(&view.reply) {
                    return view;
                }
                if let Some(wait) = report.exchange_time() {
                    // Duplicate/stale outcomes cannot move active pointers
                    // (subc-protocol, config.rs:429–432). Only a new view says
                    // whether the attempt settled; the resend receipt does not.
                    let _ = self
                        .call::<ConfigAppliedReply>(writer, &report.request, Some(wait))
                        .await;
                }
            }
        }

        // After the delivery window, follow the daemon's view without ever
        // turning the expired attempt into a new locally timed report.
        tokio::time::sleep_until(report.end).await;
        let mut retry = None;
        loop {
            match self.get(writer, Some(CONTROL_DEADLINE)).await {
                Ok(mut view) => {
                    if report.matches_pending(&view.reply) {
                        view.reply.pending = None;
                    }
                    return view;
                }
                Err(_) => {
                    retry = Some(next_retry(retry));
                    self.changed_or_retry(retry).await;
                }
            }
        }
    }

    async fn get(
        &self,
        writer: &mpsc::Sender<Frame>,
        deadline: Option<Duration>,
    ) -> Result<FetchedView, Option<String>> {
        let reply = self
            .call::<ConfigGetReply>(writer, &ConfigGetRequest::new(), deadline)
            .await?;
        if reply.pending.as_ref().is_some_and(|view| {
            view.status != ConfigStatus::Pending
                || view.attempt.is_none()
                || view.project_id.is_some()
                || has_unknown_source(view)
        }) || reply.active.as_ref().is_some_and(|view| {
            !matches!(view.status, ConfigStatus::Active | ConfigStatus::Unstamped)
                || view.project_id.is_some()
                || has_unknown_source(view)
        }) {
            return Err(None);
        }
        Ok(FetchedView {
            reply,
            received_at: Instant::now(),
        })
    }

    async fn call<T: DeserializeOwned>(
        &self,
        writer: &mpsc::Sender<Frame>,
        request: &impl Serialize,
        deadline: Option<Duration>,
    ) -> Result<T, Option<String>> {
        match self
            .requests
            .request_with_version(writer, request, deadline, self.version)
            .await
        {
            Some(ControlAnswer::Response(body)) => serde_json::from_value(body).map_err(|_| None),
            Some(ControlAnswer::Error(body)) => Err(body
                .get("code")
                .and_then(|code| code.as_str())
                .map(str::to_owned)),
            None => Err(None),
        }
    }
}

fn report(
    view: &ConfigView,
    result: Result<(), String>,
    received_at: Instant,
) -> Option<ApplyReport> {
    if view.status != ConfigStatus::Pending {
        return None;
    }
    let (result, reasons) = match result {
        Ok(()) => (ConfigApplyResult::Ack, vec![]),
        Err(reason) => (ConfigApplyResult::Nack, vec![reason]),
    };
    Some(ApplyReport {
        request: ConfigAppliedRequest::new(view.generation, view.attempt?, result, reasons),
        end: received_at + APPLY_WINDOW,
        needs_refresh: false,
    })
}

fn is_op(frame: &Frame, expected: &str) -> bool {
    #[derive(Deserialize)]
    struct Op<'a> {
        op: &'a str,
    }
    serde_json::from_slice::<Op<'_>>(&frame.body).is_ok_and(|body| body.op == expected)
}

#[cfg(test)]
mod tests {
    use subc_protocol::session::ModuleControlResponse;

    use super::*;

    /// What the person reads. In the first seconds of a start that is nothing.
    #[tokio::test(start_paused = true)]
    async fn a_person_reads_that_the_settings_are_missing_once_that_can_be_noticed() {
        let session = Session::new(subc_protocol::PROTOCOL_VERSION);
        let summary = || {
            let mut report = Report::of(&crate::HealthState::new());
            session.annotate_health(&mut report);
            let ModuleControlResponse::HealthCheck { summary, .. } = report.response else {
                panic!("not a health report");
            };
            summary
        };
        assert_eq!(summary(), None);
        tokio::time::advance(LONG_START).await;
        let said = |sentence: Sentence| Some(sentence.text().to_owned());
        assert_eq!(summary(), said(Sentence::StillStarting));
        session.set_waiting_health(Some("config_gated".into()));
        assert_eq!(summary(), said(Sentence::SettingsMissing));
        session.set_health(SettingsHealth::Refused("value_invalid".into()));
        assert_eq!(summary(), said(Sentence::SettingsRefused));
        session.mark_applied();
        assert_eq!(summary(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn config_correlation_boundary_refuses_without_sending() {
        let last = (1 << 63) - 1;
        let mut session = Session::new(subc_protocol::PROTOCOL_VERSION);
        session.requests.seed_last_allocated(last - 1);
        let (writer, mut outgoing) = mpsc::channel(4);

        let waiting = session.get(&writer, Some(CONTROL_DEADLINE));
        tokio::pin!(waiting);
        let request = tokio::select! {
            _ = &mut waiting => panic!("the last available correlation should be sent"),
            frame = outgoing.recv() => frame.unwrap(),
        };
        assert_eq!(request.header.corr, last);
        assert!(is_op(&request, "config.get"));
        for _ in 0..2 {
            assert!(matches!(
                session.get(&writer, Some(CONTROL_DEADLINE)).await,
                Err(None)
            ));
            assert!(matches!(
                outgoing.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
        let response = |corr| {
            Frame::build(
                FrameType::Response,
                control_flags(),
                0,
                0,
                corr,
                serde_json::to_vec(&ConfigGetReply::new(None, None)).unwrap(),
            )
            .unwrap()
        };
        assert!(!session.take(&response(last + 1)));
        assert!(session.take(&response(last)));
        assert!(waiting.await.is_ok());
        assert_eq!(session.requests.outstanding(), 0);
    }
}
