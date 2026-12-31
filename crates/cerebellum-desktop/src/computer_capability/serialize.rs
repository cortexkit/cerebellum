//! Message-ordered entry, then FIFO execution on one application.
//!
//! A reservation is polled once when it is issued, not first polled by the
//! spawned request. Tokio's mutex queues on that first poll. The frame loop
//! registers a message index and reserves a conversation position if ready.
//! It asks the platform nothing, so a desktop that does not answer cannot hold
//! up the next frame, which may be the stop of a running call.
//! On Linux the spawned task first checks the desktop session. A call that
//! cannot run gives up its position there, so it is answered without waiting
//! for its turn and later calls do not wait for it.
//! The spawned task waits for its predecessor, resolves the app, reserves its
//! app position, then releases the conversation lane before waiting for the
//! app.

use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use cerebellum_computer::app_state::session::ElementResolution;
use cerebellum_computer::app_state::source::HitScope;
use cerebellum_computer::capture::CaptureBackend;
use cerebellum_computer::platform::{PlatformDriver, SyntheticPoint};
use cerebellum_core::call_queue::{ConversationPosition, ConversationQueue, LaneGuard, Registry};
use cerebellum_core::clock::MonotonicClock;
use serde_json::Value;

use super::{ComputerPlane, Servable, ServeContext, Served};
use cerebellum_permissions::computer_grants::ConsentRefusal;

const RESOLUTION_LIMIT: Duration = Duration::from_secs(2);

// A predecessor may park for consent for 120s, then spend the signer's learned
// launch budget (at most 120s) opening an app. Include the 2s target-resolution
// window. One arrival-based deadline covers both queues so moving from the
// conversation lane to the app FIFO cannot restart the wait budget.
const QUEUE_WAIT_LIMIT: Duration = cerebellum_permissions::computer_grants::CONSENT_PARK_LIMIT
    .saturating_add(Duration::from_millis(crate::open_app_history::CEILING_MS))
    .saturating_add(RESOLUTION_LIMIT);

pub struct Serializer {
    conversations: ConversationQueue,
    registry: Arc<Registry>,
    /// The plane's blocking-worker capacity.
    pub(super) permits: cerebellum_core::blocking_permits::PermitPool,
    /// Workers still running after their call was answered, by application.
    pub(super) quarantine: Arc<super::quarantine::ExecutionQuarantine>,
    #[cfg(any(test, desktop_fixtures))]
    entered: std::sync::Mutex<Vec<cerebellum_core::journal::ComputerOrderRecord>>,
}

impl Default for Serializer {
    fn default() -> Self {
        Self {
            conversations: ConversationQueue::default(),
            registry: Arc::default(),
            permits: cerebellum_core::blocking_permits::PermitPool::new(
                crate::computer_capability::budgets::MAX_BLOCKING_WORKERS_COMPUTER,
            ),
            quarantine: Arc::default(),
            #[cfg(any(test, desktop_fixtures))]
            entered: std::sync::Mutex::default(),
        }
    }
}

impl Serializer {
    fn arrive(
        &self,
        conversation: String,
        position: Option<subc_protocol::tool_call::MessagePosition>,
    ) -> ConversationPosition {
        self.conversations.arrive(conversation, position)
    }
}

#[cfg(all(
    any(test, desktop_fixtures),
    any(target_os = "macos", target_os = "linux")
))]
impl Serializer {
    /// Whether exactly `count` calls of one conversation hold a position,
    /// counting a call that already runs in the conversation lane.
    pub(super) fn has_positions(&self, count: usize) -> bool {
        self.conversations.has_users(count)
    }

    /// The calls that entered their conversation lane, in that order.
    pub(super) fn entries(&self) -> Vec<cerebellum_core::journal::ComputerOrderRecord> {
        self.entered.lock().unwrap().clone()
    }
}

#[cfg(all(any(test, desktop_fixtures), target_os = "macos"))]
pub(crate) mod fixtures {
    use super::*;

    pub fn clear_entered_positions(serializer: &Serializer) {
        serializer.entered.lock().unwrap().clear();
    }

    pub fn queues_idle(serializer: &Serializer) -> bool {
        serializer.registry.is_empty() && serializer.conversations.is_empty()
    }

    pub fn queued_for_app(serializer: &Serializer, count: usize) -> bool {
        serializer.registry.has_users(count)
    }
}

tokio::task_local! {
    static ARRIVAL: RefCell<Option<ConversationPosition>>;
}

/// How often a call waiting for its application's lane checks whether a
/// stuck worker now holds that application, so it is refused promptly rather
/// than queued behind a worker that may never return.
const QUARANTINE_POLL: Duration = Duration::from_millis(50);

/// A call that has reached its execution lane: the lane, when the call is
/// serialized, and the application it resolved to, when resolution finished.
pub(super) struct Admitted {
    pub(super) lane: Option<LaneGuard>,
    pub(super) app: Option<String>,
    #[cfg(notes_reviewed)]
    pub(super) notes_turn: Option<tokio::sync::MutexGuard<'static, ()>>,
}

impl Admitted {
    fn unserialized() -> Self {
        Self {
            lane: None,
            app: None,
            #[cfg(notes_reviewed)]
            notes_turn: None,
        }
    }
}

/// Why a call was refused before reaching its execution lane.
pub(super) enum QueueRefusal {
    Consent(ConsentRefusal),
    #[cfg(target_os = "linux")]
    Platform(Value),
    /// A worker still running past its call's answer holds the application.
    Busy(&'static str),
    /// No blocking-worker permit was free for the target-resolution query.
    CapacityExhausted,
}

impl From<ConsentRefusal> for QueueRefusal {
    fn from(refusal: ConsentRefusal) -> Self {
        Self::Consent(refusal)
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
pub async fn scope<T>(arrival: Option<ConversationPosition>, future: impl Future<Output = T>) -> T {
    ARRIVAL.scope(RefCell::new(arrival), future).await
}

/// When the wait for the position this call holds ends, or `None` if it holds
/// no position.
#[cfg(target_os = "linux")]
pub fn position_deadline() -> Option<tokio::time::Instant> {
    ARRIVAL
        .try_with(|arrival| {
            let arrival = arrival.borrow();
            Some(arrival.as_ref()?.wait_deadline(QUEUE_WAIT_LIMIT))
        })
        .ok()
        .flatten()
}

/// Take the position the frame loop reserved for this call. Dropping it lets
/// the calls behind it go on.
pub fn take_position() -> Option<ConversationPosition> {
    ARRIVAL.try_with(RefCell::take).ok().flatten()
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
impl super::RunningComputerPlane {
    pub fn reserve_arrival(
        &self,
        capability: Servable,
        conversation: String,
        position: Option<subc_protocol::tool_call::MessagePosition>,
    ) -> Option<ConversationPosition> {
        #[cfg(windows)]
        if super::permissions::refusal(capability.capability(), self.permissions.startup_report())
            .is_some()
        {
            return None;
        }
        // Only a plane with a desktop session checks it in the call's own task.
        #[cfg(target_os = "linux")]
        self.linux_session.as_ref()?;
        // On macOS a negative startup reading can recover, and on Linux the session
        // is only read in the call's own task. Reserve the position now so the call
        // keeps its message order if its check passes there.
        #[cfg(not(windows))]
        let _ = capability;
        let serializer = &self.serializer;
        Some(serializer.arrive(conversation, position))
    }
}

#[cfg(all(any(test, desktop_fixtures), target_os = "macos"))]
pub fn reserve_arrival_on_script(
    plane: &super::ScriptedComputerPlane,
    conversation: String,
    position: Option<subc_protocol::tool_call::MessagePosition>,
) -> ConversationPosition {
    plane.serializer.arrive(conversation, position)
}

impl<B, D> ComputerPlane<B, D>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    pub(super) async fn serialize<C: MonotonicClock>(
        &self,
        capability: Servable,
        arguments: &Value,
        context: &ServeContext<'_, C>,
    ) -> Result<Admitted, QueueRefusal> {
        if valid_request(capability, arguments).is_err() {
            return Ok(Admitted::unserialized());
        }
        let ticket = take_position();
        #[cfg(target_os = "linux")]
        let precheck_in_turn = ticket.is_some();
        // An indexed inventory call still enters its message window, otherwise
        // its successor would wait for an index we intentionally discarded.
        // Legacy inventory calls retain their existing unserialized behavior.
        if matches!(capability.served(), Served::ListApps) && ticket.is_none() {
            return Ok(Admitted::unserialized());
        }
        let cancel = context.cancel.clone();
        let drain = context.consent.drain.clone();
        let ticket = ticket.unwrap_or_else(|| {
            self.serializer
                .arrive(context.identity.conversation_key.clone(), None)
        });
        let deadline = ticket.wait_deadline(QUEUE_WAIT_LIMIT);
        let enter = async {
            let (conversation, _order) = ticket.acquire().await;
            #[cfg(any(test, desktop_fixtures))]
            self.serializer.entered.lock().unwrap().push(_order);
            // A Linux endpoint can need its proof again even if it was ready
            // at this call's first check. Resolve the session in the same order
            // as target resolution, and before either target queries or consent.
            #[cfg(target_os = "linux")]
            if precheck_in_turn {
                if let Some(reply) = self.platform_precheck(capability, arguments).await {
                    return Err(QueueRefusal::Platform(reply));
                }
            }
            // A resolution that may query the platform takes a work permit of
            // its own, held by the query until it really ends. With none free
            // nothing is spawned and the call is refused before dispatch.
            let hold = if resolution_may_block(capability) {
                match self.serializer.permits.try_resolution() {
                    Some(permit) => Some(permit),
                    None => return Err(QueueRefusal::CapacityExhausted),
                }
            } else {
                None
            };
            // Ordering is best-effort when resolution exceeds two seconds:
            // run this call unserialized rather than letting a wedged platform
            // query stall every other app in the conversation. Dropping the
            // await cannot stop a running blocking query, but that query holds
            // neither the conversation lane nor an app lane, keeps its own permit, and cannot reserve an app
            // lock after the timeout.
            let app = tokio::time::timeout(
                RESOLUTION_LIMIT,
                self.serialization_app(
                    capability,
                    arguments,
                    &context.identity.conversation_key,
                    context.apps,
                    hold,
                ),
            )
            .await
            .ok()
            .flatten();
            drop(conversation);
            let Some(app) = app else {
                return Ok(Admitted::unserialized());
            };
            let busy = || self.serializer.quarantine.busy(None, None, Some(&app));
            if let Some(stuck) = busy() {
                return Err(QueueRefusal::Busy(stuck));
            }
            let ticket = self.serializer.registry.reserve((
                context.identity.conversation_key.clone(),
                app.to_lowercase(),
            ));
            let acquire = ticket.acquire();
            tokio::pin!(acquire);
            let lane = loop {
                tokio::select! {
                    lane = &mut acquire => break lane,
                    _ = tokio::time::sleep(QUARANTINE_POLL) => {
                        if let Some(stuck) = busy() {
                            return Err(QueueRefusal::Busy(stuck));
                        }
                    }
                }
            };
            Ok(Admitted {
                lane: Some(lane),
                #[cfg(notes_reviewed)]
                notes_turn: super::notes_lane::turn_for_action(capability, &app).await,
                app: Some(app),
            })
        };
        wait_for_lane(deadline, enter, cancel, drain).await?
    }

    async fn serialization_app(
        &self,
        capability: Servable,
        arguments: &Value,
        conversation: &str,
        app_services: &Arc<crate::computer_capability::apps::Apps>,
        hold: Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
    ) -> Option<String> {
        let sessions = app_services.app_state_sessions();
        match capability.served() {
            Served::ListApps => None,
            Served::PressElement | Served::WriteText => {
                let id = arguments
                    .get("element_id")
                    .or_else(|| arguments.get("element_ids")?.as_array()?.first())?
                    .as_str()?;
                match sessions.resolve(conversation, id) {
                    ElementResolution::Live {
                        bundle_identity, ..
                    } => Some(bundle_identity),
                    _ => None,
                }
            }
            Served::PressPoint => sessions
                .resolve_image(conversation, arguments.get("image_id")?.as_str()?)
                .map(|image| image.bundle_identity),
            Served::TakeoverMove | Served::TakeoverClick | Served::TakeoverDrag => {
                let request =
                    super::takeover::parse_request(capability.capability(), arguments).ok()?;
                let (image_id, points) = match request {
                    super::takeover::TakeoverRequest::Move { image_id, to } => (image_id, vec![to]),
                    super::takeover::TakeoverRequest::Drag { image_id, from, to } => {
                        (image_id, vec![from, to])
                    }
                    _ => return None,
                };
                let image = sessions.resolve_image(conversation, &image_id)?;
                // Reject every out-of-bounds point and an obsolete process
                // before hit-testing, just as the dispatch's placement does.
                if points.iter().any(|(x, y)| {
                    *x >= u64::from(image.width_px) || *y >= u64::from(image.height_px)
                }) {
                    return None;
                }
                let (x, y) = points[0];
                let (x, y) = image.mapping.pixel_to_desktop(x as f64, y as f64);
                let point = SyntheticPoint { x, y };
                let source = self.app_state_source.clone();
                let app_services = app_services.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = hold;
                    let current = app_services.resolve_process(&image.bundle_identity).ok()?;
                    if current.pid != image.pid
                        || current.process_generation_evidence != image.process_generation
                    {
                        return None;
                    }
                    let at = (point.x, point.y);
                    if let Ok(Some((_, owner))) =
                        source.element_at(HitScope::Application { pid: image.pid }, at)
                    {
                        if owner.is_none_or(|pid| pid == image.pid) {
                            return Some(image.bundle_identity);
                        }
                    }
                    let (_, owner) = source.element_at(HitScope::SystemWide, at).ok()??;
                    let owner = owner?;
                    if owner == image.pid {
                        Some(image.bundle_identity)
                    } else {
                        app_services
                            .process_for_pid(owner)
                            .map(|grant| grant.bundle_identity)
                    }
                })
                .await
                .ok()
                .flatten()
            }
            Served::Wait => {
                self.resolve_target_name_or_installed(arguments.get("app")?.as_str()?, hold)
                    .await
            }
            Served::ReadState | Served::Type | Served::Keys | Served::TakeoverScroll => {
                self.resolve_target_name_or_installed(arguments.get("target")?.as_str()?, hold)
                    .await
            }
            // The app has no process yet, so resolve it from the installed
            // inventory. Its lane is the bundle identity that later calls on
            // the running app resolve to, so they queue behind the launch.
            Served::OpenApp => {
                let target = super::open_app::parse_request(arguments).ok()?;
                let source = self.app_state_source.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = hold;
                    let listed = source.installed_apps(std::time::Duration::from_secs(1));
                    super::open_app::resolve_installed(&target.target, &listed, &*source)
                        .ok()
                        .map(|resolved| resolved.app.bundle_identity)
                })
                .await
                .ok()
                .flatten()
            }
        }
    }

    async fn resolve_target_name_or_installed(
        &self,
        target: &str,
        hold: Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
    ) -> Option<String> {
        if let Ok(bundle_identity) = self.resolve_target_name_holding(target, hold.clone()).await {
            return Some(bundle_identity);
        }

        let source = self.app_state_source.clone();
        let target = target.to_owned();
        tokio::task::spawn_blocking(move || {
            let _permit = hold;
            let listed = source.installed_apps(std::time::Duration::from_secs(1));
            super::open_app::resolve_installed(&target, &listed, &*source)
                .ok()
                .map(|resolved| resolved.app.bundle_identity)
        })
        .await
        .ok()
        .flatten()
    }
}

/// Wait for `enter`, unless the call is stopped, the module drains or
/// `deadline` passes first. A call that is already stopped never starts it.
pub(super) async fn wait_for_lane<T>(
    deadline: tokio::time::Instant,
    enter: impl Future<Output = T>,
    cancel: cerebellum_permissions::cancel_handle::CancelHandle,
    mut drain: tokio::sync::watch::Receiver<bool>,
) -> Result<T, ConsentRefusal> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(ConsentRefusal::Cancelled),
        _ = async {
            if drain.wait_for(|draining| *draining).await.is_err() {
                std::future::pending::<()>().await;
            }
        } => Err(ConsentRefusal::Draining),
        _ = tokio::time::sleep_until(deadline) => Err(ConsentRefusal::QueueWaitExpired),
        guard = enter => Ok(guard),
    }
}

/// Whether resolving this capability's target may query the platform, and so
/// needs a blocking-worker permit of its own.
fn resolution_may_block(capability: Servable) -> bool {
    !matches!(
        capability.served(),
        Served::ListApps | Served::PressElement | Served::WriteText | Served::PressPoint
    )
}

/// A refusal decided before the call's action could start, in the reply
/// envelope its capability's vocabulary row requires (the keystroke rows
/// require effect and containment fields).
pub fn refused_in_queue(capability: Servable, reply: Value) -> Value {
    if matches!(capability.served(), Served::Type | Served::Keys) {
        super::synthetic_wire_envelope(super::keystrokes::refused_before_posting(reply))
    } else {
        reply
    }
}

pub(super) fn queued_refusal(
    capability: Servable,
    arguments: &Value,
    refusal: impl Into<QueueRefusal>,
) -> Value {
    let refusal = match refusal.into() {
        QueueRefusal::Consent(refusal) => refusal,
        #[cfg(target_os = "linux")]
        QueueRefusal::Platform(reply) => return reply,
        QueueRefusal::Busy(stuck) => {
            return refused_in_queue(
                capability,
                super::quarantine::target_busy_reply(stuck, "queue"),
            )
        }
        QueueRefusal::CapacityExhausted => {
            return refused_in_queue(
                capability,
                super::quarantine::capacity_exhausted_reply("queue", "target resolution"),
            )
        }
    };
    let reply = if refusal == ConsentRefusal::Cancelled {
        match capability.served() {
            Served::Wait => super::cancelled_before_polling_reply(
                super::parse_wait_request(arguments)
                    .expect("validated wait request")
                    .predicate,
            ),
            Served::OpenApp => {
                let mut reply = super::open_app::cancelled_before_dispatch();
                reply["remedy"] =
                    serde_json::json!("the call was cancelled before it ran; nothing was done");
                reply
            }
            Served::Type
            | Served::Keys
            | Served::TakeoverMove
            | Served::TakeoverClick
            | Served::TakeoverDrag
            | Served::TakeoverScroll => super::synthetic_dispatch_refusal(
                &cerebellum_computer::dispatch::DispatchError::Cancelled {
                    posts_returned: 0,
                    held_state: cerebellum_computer::platform::HeldStateDisposition::NoneHeld,
                },
            ),
            _ => {
                serde_json::json!({"outcome": "cancelled", "remedy": "the call was cancelled before it ran; nothing was done"})
            }
        }
    } else {
        refusal.reply(None)
    };
    refused_in_queue(capability, reply)
}

pub fn valid_request(capability: Servable, arguments: &Value) -> Result<(), Value> {
    match capability.served() {
        Served::ReadState => super::parse_read_state_request(arguments).map(|_| ()),
        Served::ListApps => super::parse_list_apps_request(arguments).map(|_| ()),
        Served::Wait => super::parse_wait_request(arguments).map(|_| ()),
        Served::PressElement => super::element_actions::parse_press_element(arguments).map(|_| ()),
        Served::PressPoint => super::element_actions::parse_press_point(arguments).map(|_| ()),
        Served::WriteText => super::element_actions::parse_write_text(arguments).map(|_| ()),
        Served::TakeoverMove
        | Served::TakeoverClick
        | Served::TakeoverDrag
        | Served::TakeoverScroll => {
            super::takeover::parse_request(capability.capability(), arguments).map(|_| ())
        }
        Served::OpenApp => super::open_app::parse_request(arguments).map(|_| ()),
        _ => super::parse_synthetic_request(capability.capability(), arguments).map(|_| ()),
    }
}

#[cfg(test)]
mod deadline_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn stuck_computer_holder_expires_both_queue_waits_without_dispatch() {
        assert_eq!(QUEUE_WAIT_LIMIT, Duration::from_secs(242));
        for stuck_app in [false, true] {
            let queue = ConversationQueue::default();
            let registry = Arc::new(Registry::default());
            let (conversation, _) = queue.arrive("conversation".into(), None).acquire().await;
            let mut conversation = Some(conversation);
            let mut app_holder = Some(
                registry
                    .reserve(("conversation".into(), "app".into()))
                    .acquire()
                    .await,
            );
            let ticket = queue.arrive("conversation".into(), None);
            let deadline = ticket.wait_deadline(QUEUE_WAIT_LIMIT);
            let app = registry.reserve(("conversation".into(), "app".into()));
            let (drain_tx, drain) = tokio::sync::watch::channel(false);
            let enter = async move {
                let (guard, _) = ticket.acquire().await;
                drop(guard);
                Some(app.acquire().await)
            };
            let queued = tokio::spawn(wait_for_lane(
                deadline,
                enter,
                cerebellum_permissions::cancel_handle::CancelHandle::pending(),
                drain,
            ));
            tokio::task::yield_now().await;
            tokio::time::advance(RESOLUTION_LIMIT).await;
            if stuck_app {
                drop(conversation.take());
            } else {
                drop(app_holder.take());
            }
            tokio::task::yield_now().await;
            tokio::time::advance(QUEUE_WAIT_LIMIT - RESOLUTION_LIMIT - Duration::from_millis(1))
                .await;
            assert!(!queued.is_finished());
            tokio::time::advance(Duration::from_millis(1)).await;
            tokio::task::yield_now().await;
            assert!(
                queued.is_finished(),
                "queue deadline did not end the call (app={stuck_app})"
            );
            assert_eq!(
                queued.await.unwrap().err(),
                Some(ConsentRefusal::QueueWaitExpired)
            );
            drop(conversation);
            drop(app_holder);
            assert!(queue.is_empty());
            assert!(registry.is_empty());
            drop(drain_tx);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn computer_queue_preserves_a_normal_consent_park() {
        let registry = Arc::new(Registry::default());
        let holder = registry
            .reserve(("conversation".into(), "app".into()))
            .acquire()
            .await;
        let ticket = registry.reserve(("conversation".into(), "app".into()));
        let (drain_tx, drain) = tokio::sync::watch::channel(false);
        let queued = tokio::spawn(wait_for_lane(
            tokio::time::Instant::now() + QUEUE_WAIT_LIMIT,
            async move { Some(ticket.acquire().await) },
            cerebellum_permissions::cancel_handle::CancelHandle::pending(),
            drain,
        ));
        tokio::task::yield_now().await;
        tokio::time::advance(cerebellum_permissions::computer_grants::CONSENT_PARK_LIMIT).await;
        assert!(
            !queued.is_finished(),
            "normal consent must not expire the successor"
        );
        drop(holder);
        drop(queued.await.unwrap().unwrap());
        assert!(registry.is_empty());
        drop(drain_tx);
    }

    #[test]
    fn queue_expiry_replies_validate_for_every_computer_row() {
        for id in cerebellum_computer::platform::COMPUTER_CAPABILITY_ROW_IDS {
            let capability = super::super::servable(id).unwrap();
            let reply = queued_refusal(
                capability,
                &serde_json::json!({}),
                ConsentRefusal::QueueWaitExpired,
            );
            assert_eq!(reply["outcome"], "queue_wait_expired", "{id}: {reply}");
            assert!(reply["remedy"]
                .as_str()
                .unwrap()
                .contains("this call wasn't started"));
            cerebellum_computer::platform::vocabulary::validate_capability_result(id, &reply)
                .unwrap();
        }
    }
}
