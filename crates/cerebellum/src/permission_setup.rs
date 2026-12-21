//! Best-effort permission guidance, separate from the operation's reply and grants.

use std::{
    collections::VecDeque, future::Future, pin::Pin, sync::Arc, sync::Mutex, time::Duration,
};

use serde_json::Value;
use subc_protocol::call_mode::CallMode;
use tokio::time::Instant;

use crate::{AcceptedBindFacts, RouteSurface};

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
    #[cfg(test)]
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

// Daemon permission setup errors stay on the backend, never in tool replies.
// The linked SDK does not expose setup_show or setup_withdraw yet.
#[allow(dead_code)]
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Error {
    Unsupported,
    InvalidParams,
    NotSent,
    OutcomeUnknown,
    Protocol,
    Refused { code: String },
}

pub(crate) type Reply<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

pub(crate) trait Backend: Send + Sync {
    fn setup_show(
        &self,
        feature: Feature,
        permissions: Vec<Permission>,
    ) -> Reply<'_, (RequestId, u64)>;
    fn setup_withdraw(&self, request_id: RequestId) -> Reply<'_, ()>;
}

const JOB_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_LIFETIME_MS: u64 = 5 * 60 * 1000;
const PENDING_PER_FEATURE: usize = 4;

struct Live {
    id: RequestId,
    permission: Permission,
    expires: Instant,
}

#[derive(Default)]
struct Slot {
    running: bool,
    pending: VecDeque<Observation>,
    live: Option<Live>,
}

pub(crate) struct Signals {
    backend: Option<Arc<dyn Backend>>,
    slots: [Mutex<Slot>; Feature::ALL.len()],
}

impl Signals {
    pub(crate) fn new(backend: Option<Arc<dyn Backend>>) -> Self {
        Self {
            backend,
            slots: Default::default(),
        }
    }

    pub(crate) fn observe(
        self: &Arc<Self>,
        facts: &AcceptedBindFacts,
        feature: Feature,
        event: impl FnOnce() -> Option<Observation>,
    ) {
        let Some(backend) = &self.backend else { return };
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
        let mut live = slot.lock().unwrap().live.take();
        loop {
            let event = {
                let mut state = slot.lock().unwrap();
                match state.pending.pop_front() {
                    Some(event) => event,
                    None => {
                        state.live = live;
                        state.running = false;
                        return;
                    }
                }
            };
            if live
                .as_ref()
                .is_some_and(|request| request.expires <= Instant::now())
            {
                live = None;
            }
            match event {
                Observation::Missing(permission) => {
                    if let Ok(Ok((id, remaining_ms))) = tokio::time::timeout(
                        JOB_TIMEOUT,
                        backend.setup_show(feature, vec![permission]),
                    )
                    .await
                    {
                        live = Some(Live {
                            id,
                            permission,
                            expires: Instant::now()
                                + Duration::from_millis(remaining_ms.min(MAX_LIFETIME_MS)),
                        });
                    }
                }
                Observation::Succeeded(permissions) => {
                    if let Some(request) = live
                        .as_ref()
                        .filter(|r| permissions.contains(&r.permission))
                    {
                        if let Ok(Ok(())) = tokio::time::timeout(
                            JOB_TIMEOUT,
                            backend.setup_withdraw(request.id.clone()),
                        )
                        .await
                        {
                            live = None;
                        }
                    }
                }
            }
        }
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
pub(super) fn historical_provides(manifest: &mut Value) -> &mut Vec<Value> {
    let provides = manifest["capabilities"]["provides"].as_array_mut().unwrap();
    let setup = self::provides(true, true, true);
    provides.retain(|tag| !setup.iter().any(|added| tag == added.as_str()));
    provides
}

#[cfg(test)]
mod tests;
