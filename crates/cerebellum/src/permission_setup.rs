//! Best-effort permission guidance, separate from the operation's reply and grants.

use std::{
    collections::VecDeque,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use cerebellum_core::format_floor::DurableFormat;
use serde_json::Value;
use subc_protocol::{call_mode::CallMode, Frame, ModuleHelloAckBody};
use tokio::{sync::mpsc, time::Instant};

use crate::{AcceptedBindFacts, RouteSurface};

mod daemon;
#[cfg(any(test, target_os = "macos"))]
pub(crate) mod planned_restart;
#[cfg(target_os = "macos")]
pub(crate) mod restart;

/// Of the file that says for which permissions we asked for a restart.
pub(crate) const RESTART_FORMAT: DurableFormat = DurableFormat::new("permission-restart", 1);

/// Switches both the advertisement and the requests to the daemon.
pub(crate) const SETUP_BACKEND_AVAILABLE: bool = true;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Feature {
    ComputerUse,
    Calendar,
    Reminders,
    Contacts,
    Mail,
    Messages,
}

impl Feature {
    const ALL: [Self; 6] = [
        Self::ComputerUse,
        Self::Calendar,
        Self::Reminders,
        Self::Contacts,
        Self::Mail,
        Self::Messages,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::ComputerUse => "computer-use",
            Self::Calendar => "calendar",
            Self::Reminders => "reminders",
            Self::Contacts => "contacts",
            Self::Mail => "mail",
            Self::Messages => "messages",
        }
    }

    fn permissions(self) -> &'static [Permission] {
        use Permission::*;
        match self {
            Self::ComputerUse => &[Accessibility, ScreenRecording, InputMonitoring],
            Self::Calendar => &[Calendars],
            Self::Reminders => &[Reminders],
            Self::Contacts => &[Contacts],
            Self::Mail | Self::Messages => &[FullDiskAccess],
        }
    }

    pub(crate) fn reader(token: cerebellum_ability::Token) -> Self {
        use cerebellum_ability::Token;
        match token {
            Token::Calendar => Self::Calendar,
            Token::Reminders => Self::Reminders,
            Token::Contacts => Self::Contacts,
            Token::Mail => Self::Mail,
            Token::Messages => Self::Messages,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Permission {
    Accessibility,
    ScreenRecording,
    InputMonitoring,
    Calendars,
    Reminders,
    Contacts,
    FullDiskAccess,
}

impl Permission {
    fn name(self) -> &'static str {
        match self {
            Self::Accessibility => "accessibility",
            Self::ScreenRecording => "screen-recording",
            Self::InputMonitoring => "input-monitoring",
            Self::Calendars => "calendars",
            Self::Reminders => "reminders",
            Self::Contacts => "contacts",
            Self::FullDiskAccess => "full-disk-access",
        }
    }
}

pub(crate) fn provides(macos: bool, computer: bool, readers_reviewed: bool) -> Vec<String> {
    let features = Feature::ALL.into_iter().filter(|feature| {
        macos
            && if *feature == Feature::ComputerUse {
                computer
            } else {
                readers_reviewed
            }
    });
    let mut provides: Vec<_> = features
        .map(|feature| format!("permission-feature-{}/v1", feature.name()))
        .collect();
    if !provides.is_empty() {
        provides.insert(0, "permission-setup/v1".into());
    }
    provides
}

fn attended(facts: &AcceptedBindFacts) -> bool {
    // A daemon-attested local head is the person's conversation, not proof
    // they are at the screen. A standing grant need not raise a new card.
    facts.surface == RouteSurface::Tools
        && facts.paired_device.is_none()
        && facts.flow_id.is_none()
        && facts.call_mode == CallMode::Classic
        && crate::codemode::admitted_head_scope(facts).is_some()
}

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Observation {
    Missing(Permission),
    Succeeded(Vec<Permission>),
}

pub(crate) fn reader_observation(feature: Feature, reply: &Value) -> Option<Observation> {
    if feature == Feature::ComputerUse {
        return None;
    }
    match reply.get("outcome") {
        Some(code) if code == "permission_missing" => {
            Some(Observation::Missing(feature.permissions()[0]))
        }
        None if reply.get("result").is_some() => {
            Some(Observation::Succeeded(feature.permissions().to_vec()))
        }
        _ => None,
    }
}

/// An opaque request id issued by the daemon, valid only for its registration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RequestId(pub(crate) String);

/// Why a request to the service failed. This never reaches a tool reply.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Error {
    /// This connection's daemon didn't advertise the operation. Nothing was sent.
    Unsupported,
    InvalidParams,
    NotSent,
    /// The request was sent and no answer came. The service may have done it.
    OutcomeUnknown,
    Protocol,
    Refused {
        #[cfg_attr(
            not(any(test, target_os = "macos")),
            allow(dead_code, reason = "only a restart for a macOS permission reads it")
        )]
        code: String,
    },
}

pub(crate) type Reply<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// Each call must end within a deadline of its own.
pub(crate) trait Backend: Send + Sync {
    fn setup_show(
        &self,
        feature: Feature,
        permissions: Vec<Permission>,
    ) -> Reply<'_, (RequestId, u64)>;
    fn setup_withdraw(&self, request_id: RequestId) -> Reply<'_, ()>;
    /// Take a channel-0 answer if one of these calls is waiting for it.
    fn deliver(&self, _frame: &Frame) -> bool {
        false
    }
}

const MAX_LIFETIME_MS: u64 = 5 * 60 * 1000;
/// How long a feature's guide stays away after one ended without success. An
/// agent can repeat a refused action as often as it likes, and the person must
/// not be asked again each time.
const REST: Duration = Duration::from_secs(60 * 60);
const PENDING_PER_FEATURE: usize = 4;

struct Live {
    id: RequestId,
    /// What the guide lists. The daemon keeps one guide per feature and opens a
    /// new one when this set changes, so it only ever grows.
    shown: Vec<Permission>,
    /// The listed permissions no later action has used successfully.
    missing: Vec<Permission>,
    expires: Instant,
}

/// A guide that ended while a permission it listed was still missing. The
/// person let it expire or closed it. The daemon doesn't report closing, and
/// keeps the request until it expires, so the rest starts at the expiry.
struct Ended {
    missing: Vec<Permission>,
    rest_until: Instant,
}

/// What a feature's guide did last. Kept in memory only: a restart forgets it.
#[derive(Default)]
struct Guide {
    live: Option<Live>,
    ended: Option<Ended>,
}

impl Guide {
    /// Bring the state up to `now`.
    fn advance(&mut self, now: Instant) {
        if let Some(live) = self.live.take_if(|live| live.expires <= now) {
            // Nothing is missing when the guide succeeded but its withdrawal
            // did not reach the daemon.
            self.ended = (!live.missing.is_empty()).then(|| Ended {
                missing: live.missing,
                rest_until: live.expires + REST,
            });
        }
        self.ended.take_if(|ended| ended.rest_until <= now);
    }

    /// These permissions work, so the person did what an ended guide asked.
    fn end_rest(&mut self, working: &[Permission]) {
        self.ended.take_if(|ended| {
            ended.missing.retain(|p| !working.contains(p));
            ended.missing.is_empty()
        });
    }
}

#[derive(Default)]
struct Slot {
    running: bool,
    pending: VecDeque<Observation>,
    guide: Guide,
}

#[derive(Default)]
pub(crate) struct Signals {
    /// Set once: this process serves a single daemon connection, so a request
    /// can never move to another one.
    backend: OnceLock<Arc<dyn Backend>>,
    slots: [Mutex<Slot>; Feature::ALL.len()],
    #[cfg(any(test, target_os = "macos"))]
    pub(crate) restart: Arc<planned_restart::PlannedRestart>,
}

impl Signals {
    #[cfg(test)]
    fn new(backend: Arc<dyn Backend>) -> Self {
        Self {
            backend: OnceLock::from(backend),
            ..Self::default()
        }
    }

    /// `durable` planes keep on disk what has to outlive this process.
    pub(crate) fn for_planes(durable: bool) -> Self {
        #[cfg(target_os = "macos")]
        if durable {
            return Self {
                restart: Arc::new(planned_restart::PlannedRestart::production()),
                ..Self::default()
            };
        }
        let _ = durable;
        Self::default()
    }

    /// Start asking for guides and restarts on a connection whose daemon accepted this
    /// module's HELLO. Nothing is ever sent outside macOS, or to a daemon that
    /// doesn't advertise the operation.
    pub(crate) fn connect(&self, writer: &mpsc::Sender<Frame>, ack: &ModuleHelloAckBody) {
        let supervised = crate::launch_nonce::started_by_the_service();
        self.connect_on(cfg!(target_os = "macos"), supervised, writer, ack);
    }

    /// `supervised`: whether the service started this process. It restarts no other.
    fn connect_on(
        &self,
        macos: bool,
        supervised: bool,
        writer: &mpsc::Sender<Frame>,
        ack: &ModuleHelloAckBody,
    ) {
        if !macos {
            return;
        }
        let service = Arc::new(daemon::DaemonBackend::new(writer, ack));
        #[cfg(any(test, target_os = "macos"))]
        if supervised && service.restarts_modules() {
            self.restart.connect(Arc::clone(&service));
        }
        let _ = supervised;
        if SETUP_BACKEND_AVAILABLE && service.shows_guides() {
            let _ = self.backend.set(service);
        }
    }

    pub(crate) fn deliver(&self, frame: &Frame) -> bool {
        #[cfg(any(test, target_os = "macos"))]
        if self.restart.deliver(frame) {
            return true;
        }
        self.backend
            .get()
            .is_some_and(|backend| backend.deliver(frame))
    }

    pub(crate) fn observe(
        self: &Arc<Self>,
        facts: &AcceptedBindFacts,
        feature: Feature,
        event: impl FnOnce() -> Option<Observation>,
    ) {
        let Some(backend) = self.backend.get() else {
            return;
        };
        if !attended(facts) {
            return;
        }
        let Some(event) = event() else { return };
        match &event {
            Observation::Missing(permission) if !feature.permissions().contains(permission) => {
                return
            }
            Observation::Succeeded(permissions) if permissions.is_empty() => return,
            _ => {}
        }
        let mut slot = self.slots[feature as usize].lock().unwrap();
        if slot.pending.len() == PENDING_PER_FEATURE {
            slot.pending.pop_front();
        }
        slot.pending.push_back(event);
        if !slot.running {
            slot.running = true;
            let signals = Arc::clone(self);
            let backend = Arc::clone(backend);
            tokio::spawn(async move { signals.run(feature, backend.as_ref()).await });
        }
    }

    async fn run(&self, feature: Feature, backend: &dyn Backend) {
        // Serialize one feature's show/withdraw calls so a success that arrives
        // while a show is in flight can use the id the daemon returns.
        let slot = &self.slots[feature as usize];
        let mut guide = std::mem::take(&mut slot.lock().unwrap().guide);
        loop {
            let event = {
                let mut state = slot.lock().unwrap();
                match state.pending.pop_front() {
                    Some(event) => event,
                    None => {
                        state.guide = guide;
                        state.running = false;
                        return;
                    }
                }
            };
            guide.advance(Instant::now());
            match event {
                Observation::Missing(permission) => {
                    let mut missing = Vec::new();
                    let mut already = &[][..];
                    if guide.ended.is_some() {
                        continue;
                    }
                    if let Some(request) = &mut guide.live {
                        if request.shown.contains(&permission) {
                            // The open guide already lists it. Asking again
                            // would reopen a guide that expired while the
                            // computer slept, which only the daemon notices.
                            if !request.missing.contains(&permission) {
                                request.missing.push(permission);
                            }
                            continue;
                        }
                        missing.clone_from(&request.missing);
                        already = &request.shown;
                    }
                    missing.push(permission);
                    let shown: Vec<_> = feature
                        .permissions()
                        .iter()
                        .copied()
                        .filter(|p| *p == permission || already.contains(p))
                        .collect();
                    if let Ok((id, remaining_ms)) = backend.setup_show(feature, shown.clone()).await
                    {
                        guide.live = Some(Live {
                            id,
                            shown,
                            missing,
                            expires: Instant::now()
                                + Duration::from_millis(remaining_ms.min(MAX_LIFETIME_MS)),
                        });
                    }
                }
                Observation::Succeeded(permissions) => {
                    guide.end_rest(&permissions);
                    if let Some(request) = &mut guide.live {
                        request.missing.retain(|p| !permissions.contains(p));
                        if request.missing.is_empty()
                            && backend.setup_withdraw(request.id.clone()).await.is_ok()
                        {
                            guide.live = None;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) use tests::{scripted_signals, SetupCall};
#[cfg(test)]
mod tests;
