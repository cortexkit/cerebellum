//! Platform-neutral routing for one synthesized event to one process.
//!
//! This module decides whether the selected per-process transport may be called.
//! It does not expose a global transport, and the event is moved into the
//! selected transport even when that transport reports failure. That ownership
//! boundary makes retrying the same event through another transport impossible.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::open_menu::{menu_open_refusal, OpenMenus};
use crate::app_state::menu::MenuShortcut;

#[cfg(all(target_os = "macos", feature = "desk-probe"))]
use cerebellum_macos::keyboard_probe_timing::{self, Phase};

/// The process generation an event was authorized for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessEventTarget {
    pub pid: u32,
    pub start_time_micros: u64,
}

/// A fresh kernel reading of the process currently holding a pid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessGenerationReading {
    Started(u64),
    Gone,
    NotInspectable,
}

/// Whether the window server currently describes the target process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowServerVisibility {
    Visible,
    NotVisible,
    Unreadable(String),
}

/// The one per-process transport this routing slice selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PerProcessTransport {
    PublicCoreGraphics,
    PrivateSkyLight,
}

impl PerProcessTransport {
    pub fn journal_name(self) -> &'static str {
        match self {
            Self::PublicCoreGraphics => "public_core_graphics",
            Self::PrivateSkyLight => "private_skylight",
        }
    }
}

/// Private keyboard posting wakes background renderers. Public posting is a
/// fallback only when the private entry point is unavailable, never a retry
/// after a post whose delivery is uncertain.
pub fn keyboard_transport(skylight_available: bool) -> PerProcessTransport {
    if skylight_available {
        PerProcessTransport::PrivateSkyLight
    } else {
        PerProcessTransport::PublicCoreGraphics
    }
}

pub fn post_on_selected_route<E, R>(
    route: PerProcessTransport,
    event: E,
    private: impl FnOnce(E) -> R,
    public: impl FnOnce(E) -> R,
) -> R {
    match route {
        PerProcessTransport::PrivateSkyLight => private(event),
        PerProcessTransport::PublicCoreGraphics => public(event),
    }
}

/// Evidence that the selected transport's post call returned.
///
/// This is deliberately not named `Delivered`: CoreGraphics does not report
/// whether the target received the event or acted on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "a returned post call is not evidence that the event was delivered"]
pub struct PostCallMade {
    pub transport: PerProcessTransport,
}

impl PostCallMade {
    pub fn public_core_graphics() -> Self {
        Self {
            transport: PerProcessTransport::PublicCoreGraphics,
        }
    }
}

/// Why the selected transport could not complete its post call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostCallFailure {
    pub reason: String,
}

impl PostCallFailure {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

/// A refusal to call, or a failure reported by, the per-process transport.
///
/// Serialized into dispatch refusals, which are audit material: a failure that
/// stopped a sequence mid-flight is recorded with the same fidelity it is
/// answered with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "refusal", rename_all = "snake_case")]
pub enum ProcessEventRefusal {
    Cancelled,
    ProcessGone,
    ProcessReplaced {
        expected_start_time_micros: u64,
        observed_start_time_micros: u64,
    },
    ProcessNotInspectable,
    NotVisibleToWindowServer,
    WindowServerUnreadable {
        reason: String,
    },
    PostCallFailed(PostCallFailure),
}

/// How long reading an application's Apple menu may hold a shortcut up.
pub const APPLE_MENU_READ_TIMEOUT: Duration = Duration::from_millis(150);

/// Raw readings and the single effectful call needed by the routing decision.
///
/// `event` is consumed by `post_to_pid`, including on failure. An uncertain
/// failed call therefore cannot return the event for a second transport to post.
pub trait PerProcessEventTransport {
    type Event;

    fn set_recovery(&mut self, _recovery: bool) {}
    /// Wait between complete character pairs, never before a held-key release.
    fn wait_between_characters(&mut self, interval: Duration) {
        std::thread::sleep(interval);
    }
    fn process_generation(&mut self, pid: u32) -> ProcessGenerationReading;
    fn window_server_visibility(&mut self, pid: u32) -> WindowServerVisibility;
    /// Whether the application shows an open menu now; an unreadable state
    /// answers `true`. The default is for transports whose platform has no
    /// session-ending commands in an application's menus.
    fn menu_is_open(&mut self, _pid: u32) -> bool {
        false
    }
    /// The keyboard shortcuts of the items in the application's Apple menu, as
    /// far as they can be read in [`APPLE_MENU_READ_TIMEOUT`]. The default is
    /// for transports whose platform has no such menu.
    fn apple_menu_shortcuts(&mut self, _pid: u32) -> Vec<MenuShortcut> {
        Vec::new()
    }
    fn post_to_pid(
        &mut self,
        pid: u32,
        event: Self::Event,
    ) -> Result<PostCallMade, PostCallFailure>;
    /// [`Self::post_to_pid`], with every preparation the transport makes
    /// for the post (an authentication object built and attached to the
    /// event, say) done first, and `last_check` asked immediately before the
    /// OS post call, with nothing between its answer and that call. A refusal
    /// from it posts nothing and is returned as it is. The default has no
    /// preparation, so it asks just before [`Self::post_to_pid`].
    fn post_to_pid_after(
        &mut self,
        pid: u32,
        event: Self::Event,
        last_check: &mut FinalPostCheck<'_>,
    ) -> Result<PostCallMade, ProcessEventRefusal> {
        last_check(&mut || self.process_generation(pid))?;
        self.post_to_pid(pid, event)
            .map_err(ProcessEventRefusal::PostCallFailed)
    }
}

/// Final post guard with a fresh generation reader supplied by the transport.
pub type FinalPostCheck<'a> =
    dyn FnMut(&mut dyn FnMut() -> ProcessGenerationReading) -> Result<(), ProcessEventRefusal> + 'a;

/// Route one event to the exact process generation named by `target`.
///
/// Generation is checked once before the window-server read so a departed
/// process is not mistaken for an invisible one, then checked again immediately
/// before posting to close pid reuse during that read.
pub fn route_event_to_process<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    event: T::Event,
    transport: &mut T,
) -> Result<(PostCallMade, u64), ProcessEventRefusal> {
    route_event_with_visibility(
        target,
        event,
        transport,
        &mut VisibilityMemo::uncached(),
        OpenMenus::Allow,
    )
}

/// How long one input sequence may rely on an earlier reading that the window
/// server lists the target. Reading the window list is a full window-server
/// query (about 150 ms on a busy desktop) and typing posts two events per
/// character, so reading it before every post made typing take roughly 300 ms
/// per character. The process-generation checks, which are what tie each post
/// to the granted process, still run before every post.
pub const VISIBLE_READING_MAX_AGE: Duration = Duration::from_secs(1);

/// The last time this sequence read the target as listed by the window
/// server. Only a `Visible` reading is remembered: a target that was not
/// listed, or a list that could not be read, is read again at the next post.
pub struct VisibilityMemo {
    max_age: Duration,
    visible_at: Option<Instant>,
}

impl VisibilityMemo {
    /// Remember a `Visible` reading for at most `max_age`.
    pub fn new(max_age: Duration) -> Self {
        Self {
            max_age,
            visible_at: None,
        }
    }

    /// Read the window list before every post.
    pub fn uncached() -> Self {
        Self::new(Duration::ZERO)
    }

    fn read<T: PerProcessEventTransport>(
        &mut self,
        transport: &mut T,
        pid: u32,
    ) -> WindowServerVisibility {
        self.read_at(Instant::now(), || transport.window_server_visibility(pid))
    }

    fn read_at(
        &mut self,
        now: Instant,
        read: impl FnOnce() -> WindowServerVisibility,
    ) -> WindowServerVisibility {
        if self
            .visible_at
            .is_some_and(|at| now.saturating_duration_since(at) < self.max_age)
        {
            return WindowServerVisibility::Visible;
        }
        let reading = read();
        self.visible_at = (reading == WindowServerVisibility::Visible).then_some(now);
        reading
    }
}

/// The generation check, then the window-server listing through `visibility`.
/// The generation is read first so a departed process is not mistaken for an
/// invisible one.
fn require_listed_generation<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    transport: &mut T,
    visibility: &mut VisibilityMemo,
) -> Result<(), ProcessEventRefusal> {
    require_exact_generation(target, transport.process_generation(target.pid))?;
    match visibility.read(transport, target.pid) {
        WindowServerVisibility::Visible => Ok(()),
        WindowServerVisibility::NotVisible => Err(ProcessEventRefusal::NotVisibleToWindowServer),
        WindowServerVisibility::Unreadable(reason) => {
            Err(ProcessEventRefusal::WindowServerUnreadable { reason })
        }
    }
}

/// Read the window-server listing for `target` before the fronting bracket
/// brings it forward, into the memo the bracket's posts then use.
///
/// It is the same generation check and listing read every post makes, run
/// early: the listing is a full window-server query (about 150 ms on a busy
/// desktop) and the bracket bounds how long the target stays in front, so
/// reading it after the front spends most of that bound on the query. A
/// `Visible` answer is remembered for the memo's age as usual, and a post
/// after it expires reads the listing again. A refusal here means nothing may
/// be fronted or posted.
pub fn check_listed_before_front<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    transport: &mut T,
    visibility: &mut VisibilityMemo,
) -> Result<(), ProcessEventRefusal> {
    require_listed_generation(target, transport, visibility)
}

fn route_event_with_visibility<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    event: T::Event,
    transport: &mut T,
    visibility: &mut VisibilityMemo,
    menus: OpenMenus,
) -> Result<(PostCallMade, u64), ProcessEventRefusal> {
    require_listed_generation(target, transport, visibility)?;
    require_no_menu(target, transport, menus)?;
    post_listed_target(target, event, transport, 1)
}

/// Read whether a menu is open, never from memory: one can open between two
/// characters of a text. It follows the listing read, which may be slow.
fn require_no_menu<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    transport: &mut T,
    menus: OpenMenus,
) -> Result<(), ProcessEventRefusal> {
    if menus == OpenMenus::Refuse && transport.menu_is_open(target.pid) {
        return Err(menu_open_refusal());
    }
    Ok(())
}

/// The post that follows a listing read: the post-time generation check, then
/// the post call. `verifications` counts the checks already made for it.
fn post_listed_target<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    event: T::Event,
    transport: &mut T,
    verifications: u64,
) -> Result<(PostCallMade, u64), ProcessEventRefusal> {
    // This is the post-time identity check. Nothing that can block or inspect
    // another subsystem occurs between this reading and the selected post call.
    require_exact_generation(target, transport.process_generation(target.pid))?;
    transport
        .post_to_pid(target.pid, event)
        .map(|made| (made, verifications + 1))
        .map_err(ProcessEventRefusal::PostCallFailed)
}

/// Post a sequence of events to one process generation.
///
/// Every event goes through `route_event_to_process` on its own, so the
/// generation is re-verified immediately before EVERY post. A check at the
/// top of a five-event drag would not cover the fifth event: the process can
/// be replaced while the sequence is in flight, and only a post-time reading
/// separates the granted process from whoever inherited its pid. The
/// window-server listing, by contrast, is a slow query that says nothing about
/// which process holds the pid, so one sequence reuses a `Visible` reading
/// for up to [`VISIBLE_READING_MAX_AGE`].
///
/// On a mid-sequence failure the sequence does not silently stop. Posted
/// presses whose paired release is still in hand are released best-effort
/// through the same routing (a replaced target refuses the release rather
/// than receiving it), and the outcome is reported as `Released` or
/// `Unknown`. The release paired with a press is never substituted: posting
/// a later release for an earlier press would inject an event the action did
/// not mean. A failed step's own event is consumed by the routing even on a
/// refusal, so when the failed step IS the release, the held state can only
/// be reported as unknown.
pub fn post_event_sequence<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    steps: Vec<SyntheticStep<T::Event>>,
    transport: &mut T,
    cancelled: &dyn Fn() -> bool,
) -> Result<SequencePostReport, SequencePostFailure> {
    post_event_sequence_paced(target, steps, Duration::ZERO, transport, cancelled)
}

/// [`post_event_sequence`] with the caller's listing memo instead of a fresh
/// one, so a reading taken before the fronting bracket's front (see
/// [`check_listed_before_front`]) serves the posts made while the target is
/// in front. Every other check runs exactly as in [`post_event_sequence`].
pub fn post_event_sequence_with_visibility<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    steps: Vec<SyntheticStep<T::Event>>,
    transport: &mut T,
    visibility: &mut VisibilityMemo,
    cancelled: &dyn Fn() -> bool,
) -> Result<SequencePostReport, SequencePostFailure> {
    post_paced_with_visibility(
        target,
        steps,
        Duration::ZERO.into(),
        transport,
        visibility,
        OpenMenus::Allow,
        cancelled,
    )
}

/// Post character pairs with a minimum gap after each completed pair. The
/// caller supplies a nonzero interval only for text, not chords or pointers.
/// Waiting happens before cancellation and identity checks, and recovery
/// releases bypass the wait entirely.
pub fn post_event_sequence_paced<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    steps: Vec<SyntheticStep<T::Event>>,
    character_interval: Duration,
    transport: &mut T,
    cancelled: &dyn Fn() -> bool,
) -> Result<SequencePostReport, SequencePostFailure> {
    post_action_sequence(
        target,
        steps,
        character_interval,
        OpenMenus::Allow,
        transport,
        cancelled,
    )
}

/// [`post_event_sequence_paced`] that also says what an open menu means for
/// the action. The menu is read before every press, so a text stops at the
/// character before which a menu opened. Releases are never held back.
pub fn post_action_sequence<'a, T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    steps: Vec<SyntheticStep<T::Event>>,
    pacing: impl Into<TextPacing<'a>>,
    menus: OpenMenus,
    transport: &mut T,
    cancelled: &dyn Fn() -> bool,
) -> Result<SequencePostReport, SequencePostFailure> {
    post_paced_with_visibility(
        target,
        steps,
        pacing.into(),
        transport,
        &mut VisibilityMemo::new(VISIBLE_READING_MAX_AGE),
        menus,
        cancelled,
    )
}

/// Says whether typed text may go on after a character that can move the focus.
pub trait TypedTextGuard: Send {
    /// `typed` characters were posted so far, the last of them `previous`, and
    /// `next` follows. Nothing is held down now, so this may wait. It
    /// returns early, with any answer, once `cancelled` says so. The error is
    /// the reason why the rest of the text is not posted.
    fn before_next(
        &mut self,
        previous: Option<char>,
        next: char,
        typed: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), &'static str>;
}

/// What happens between two characters of typed text.
pub struct TextPacing<'a> {
    pub interval: Duration,
    /// The characters of the text and who is asked between them.
    pub guard: Option<(Vec<char>, &'a mut dyn TypedTextGuard)>,
}

impl From<Duration> for TextPacing<'_> {
    fn from(interval: Duration) -> Self {
        Self {
            interval,
            guard: None,
        }
    }
}

fn post_paced_with_visibility<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    steps: Vec<SyntheticStep<T::Event>>,
    mut pacing: TextPacing<'_>,
    transport: &mut T,
    visibility: &mut VisibilityMemo,
    menus: OpenMenus,
    cancelled: &dyn Fn() -> bool,
) -> Result<SequencePostReport, SequencePostFailure> {
    let roles: Vec<SyntheticStepRole> = steps.iter().map(|step| step.role).collect();
    post_guarded_event_sequence(steps, cancelled, |index, event, recovery| {
        transport.set_recovery(recovery);
        match event {
            Some(event) => {
                let menus = if recovery || roles[index] == SyntheticStepRole::Release {
                    OpenMenus::Allow
                } else {
                    menus
                };
                let route =
                    || route_event_with_visibility(target, event, transport, visibility, menus);
                #[cfg(all(target_os = "macos", feature = "desk-probe"))]
                let routed = keyboard_probe_timing::attempt(target.pid, recovery, route);
                #[cfg(not(all(target_os = "macos", feature = "desk-probe")))]
                let routed = route();
                routed.map(|(_, checks)| checks)
            }
            None => {
                if recovery || roles[index] != SyntheticStepRole::Press {
                    return Ok(0);
                }
                if index > 0 && !pacing.interval.is_zero() {
                    transport.wait_between_characters(pacing.interval);
                }
                if let Some((characters, guard)) = &mut pacing.guard {
                    // Each character is a press and a release.
                    let typed = index / 2;
                    let previous = typed.checked_sub(1).map(|last| characters[last]);
                    guard
                        .before_next(previous, characters[typed], typed, cancelled)
                        .map_err(|reason| ProcessEventRefusal::WindowServerUnreadable {
                            reason: reason.into(),
                        })?;
                }
                Ok(0)
            }
        }
    })
    .map_err(|failure| SequencePostFailure {
        posts_returned: failure.posts_returned,
        refusal: failure.refusal.unwrap_or(ProcessEventRefusal::Cancelled),
        held_state: failure.held_state,
    })
}

/// The checks a keystroke unit makes before each of its own posts while its
/// target is temporarily in front.
pub trait FrontedKeyGuard {
    /// Whether the temporary front is closed to new posts, for example when
    /// its restore reserve starts. Check before preparing the transport;
    /// this does not commit a post.
    fn closed(&self) -> bool {
        false
    }
    /// Runs before a press or self-contained post, never before a release
    /// or a recovery release. It runs after every preparation for the post
    /// (the window-server listing read and whatever the transport prepares, such as an authentication
    /// object attached to the event), immediately before the OS post call:
    /// nothing runs between its answer and that call. It reads focus, calls
    /// `revalidate` to verify the focused pid's process generation, reads
    /// `cancelled`, then the absolute deadline, and last commits the post,
    /// with no further focus or process-generation read after `revalidate`. `press` says the
    /// post may leave a key held until its paired release. An error stops
    /// the unit before this post, and the presses already posted are
    /// released as on any other stop.
    ///
    /// One race is left, inside the OS call itself: the call is made after
    /// the commit, and the system delivers the event after it returns, so
    /// focus, the deadline or the process can still change between the last
    /// check and delivery.
    fn before_post(
        &mut self,
        press: bool,
        cancelled: &dyn Fn() -> bool,
        revalidate: &mut dyn FnMut() -> Result<(), ProcessEventRefusal>,
    ) -> Result<(), ProcessEventRefusal>;
    /// No post is in flight and every press posted so far has been released.
    fn all_released(&mut self) {}
}

/// [`post_event_sequence_with_visibility`] for a unit posted while its
/// target is temporarily in front. Before every press and self-contained
/// post, all preparation comes first: the blocking listing read, the open-menu
/// read that `menus` asks for and the transport's own preparation. Then `guard` reads focus, revalidates the
/// process generation, checks cancellation and the bracket's absolute deadline
/// and commits the post, immediately before the OS post call (see
/// [`PerProcessEventTransport::post_to_pid_after`]). Releases are not held
/// back by it: like every post here they go to the target process, and
/// leaving a key down is worse than releasing it after the target lost focus.
pub fn post_event_sequence_fronted<T: PerProcessEventTransport>(
    target: ProcessEventTarget,
    steps: Vec<SyntheticStep<T::Event>>,
    transport: &mut T,
    visibility: &mut VisibilityMemo,
    menus: OpenMenus,
    cancelled: &dyn Fn() -> bool,
    guard: &mut dyn FrontedKeyGuard,
) -> Result<SequencePostReport, SequencePostFailure> {
    let roles: Vec<SyntheticStepRole> = steps.iter().map(|step| step.role).collect();
    let mut presses_down = 0_usize;
    post_guarded_event_sequence(steps, cancelled, |index, event, recovery| {
        transport.set_recovery(recovery);
        let Some(event) = event else {
            return Ok(0);
        };
        let role = roles[index];
        let routed = if !recovery && role != SyntheticStepRole::Release {
            if guard.closed() {
                return Err(ProcessEventRefusal::Cancelled);
            }
            let press = role == SyntheticStepRole::Press;
            require_listed_generation(target, transport, visibility)
                .and_then(|()| require_no_menu(target, transport, menus))
                .and_then(|()| {
                    transport.post_to_pid_after(target.pid, event, &mut |generation| {
                        guard.before_post(press, cancelled, &mut || {
                            require_exact_generation(target, generation()).map(|_| ())
                        })
                    })
                })
                .map(|made| (made, 2))
        } else {
            route_event_with_visibility(target, event, transport, visibility, OpenMenus::Allow)
        }
        .map(|(_, checks)| checks);
        if routed.is_ok() {
            match role {
                SyntheticStepRole::Press => presses_down += 1,
                SyntheticStepRole::Release => {
                    presses_down = presses_down.saturating_sub(1);
                    if presses_down == 0 {
                        guard.all_released();
                    }
                }
                SyntheticStepRole::SelfContained => {}
            }
        }
        // A guarded post holds the cutoff while it is in flight. Once it has
        // returned, made or not, with nothing pressed, nothing is held.
        if !recovery && role != SyntheticStepRole::Release && presses_down == 0 {
            guard.all_released();
        }
        routed
    })
    .map_err(|failure| SequencePostFailure {
        posts_returned: failure.posts_returned,
        refusal: failure.refusal.unwrap_or(ProcessEventRefusal::Cancelled),
        held_state: failure.held_state,
    })
}

/// An explicit observer for probes and callers with no interrupt source.
pub fn never_cancelled() -> bool {
    false
}

/// A sequence stop retains both the main post count and paired-release recovery.
/// A missing refusal means the caller cancelled, not a transport error or timeout.
pub struct GuardedSequenceFailure<F> {
    pub posts_returned: u64,
    pub refusal: Option<F>,
    pub held_state: HeldStateDisposition,
}

/// Shared by per-process and global sequences. Cancellation precedes the
/// callback's generation check; recovery bypasses cancellation so a held input
/// can be released. A `None` event lets the callback wait between posts before
/// cancellation is checked; `Some` must check generation then post without a
/// blocking preparation step. Recovery must still enforce identity.
pub fn post_guarded_event_sequence<E, F>(
    steps: Vec<SyntheticStep<E>>,
    cancelled: &dyn Fn() -> bool,
    mut post: impl FnMut(usize, Option<E>, bool) -> Result<u64, F>,
) -> Result<SequencePostReport, GuardedSequenceFailure<F>> {
    // Outer Some marks a press; inner None means its release is unavailable.
    // Self-contained steps must not be mistaken for unmatched held presses.
    let mut release_for_press: Vec<Option<Option<usize>>> = vec![None; steps.len()];
    let mut unmatched_presses: Vec<usize> = Vec::new();
    for (index, step) in steps.iter().enumerate() {
        match step.role {
            SyntheticStepRole::Press => {
                release_for_press[index] = Some(None);
                unmatched_presses.push(index);
            }
            SyntheticStepRole::Release => {
                if let Some(press) = unmatched_presses.pop() {
                    release_for_press[press] = Some(Some(index));
                }
            }
            SyntheticStepRole::SelfContained => {}
        }
    }

    let mut steps: Vec<Option<SyntheticStep<E>>> = steps.into_iter().map(Some).collect();
    let mut posts_returned = 0_u64;
    let mut generation_verifications = 0_u64;
    for index in 0..steps.len() {
        let preparation = post(index, None, false);
        if preparation.is_err() || cancelled() {
            let held_state = recover_held_state(&release_for_press, &mut steps, index, &mut post);
            return Err(GuardedSequenceFailure {
                posts_returned,
                refusal: preparation.err(),
                held_state,
            });
        }
        let step = match steps[index].take() {
            Some(step) => step,
            None => continue,
        };
        let routed = post(index, Some(step.event), false);
        if let Ok(verifications) = &routed {
            generation_verifications += verifications;
        }
        if let Err(refusal) = routed {
            let held_state = recover_held_state(&release_for_press, &mut steps, index, &mut post);
            return Err(GuardedSequenceFailure {
                posts_returned,
                refusal: Some(refusal),
                held_state,
            });
        }
        posts_returned += 1;
    }
    Ok(SequencePostReport {
        posts_returned,
        generation_verifications,
    })
}

/// Release whatever the posted steps left held, and say how that went.
///
/// A press posted before the failure is still held when its paired release
/// never posted. Cancellation leaves the current event in hand, including a
/// release at that boundary; a failed routing attempt consumes its event.
fn recover_held_state<E, F>(
    release_for_press: &[Option<Option<usize>>],
    steps: &mut [Option<SyntheticStep<E>>],
    failed_index: usize,
    post: &mut impl FnMut(usize, Option<E>, bool) -> Result<u64, F>,
) -> HeldStateDisposition {
    let mut release_indices: Vec<usize> = Vec::new();
    let mut unrecoverable = false;
    for release in release_for_press.iter().take(failed_index).flatten() {
        let still_held = match release {
            Some(release) => *release >= failed_index,
            None => true,
        };
        if !still_held {
            continue;
        }
        match release {
            Some(release) if steps[*release].is_some() => release_indices.push(*release),
            _ => unrecoverable = true,
        }
    }
    if release_indices.is_empty() && !unrecoverable {
        return HeldStateDisposition::NoneHeld;
    }
    let mut released_posts = 0_u64;
    for index in release_indices {
        let step = match steps[index].take() {
            Some(step) => step,
            None => continue,
        };
        match post(index, Some(step.event), true) {
            Ok(_) => released_posts += 1,
            Err(_) => unrecoverable = true,
        }
    }
    if unrecoverable {
        HeldStateDisposition::Unknown
    } else {
        HeldStateDisposition::Released {
            posts_returned: released_posts,
        }
    }
}

/// Proof that one post-time identity check happened.
///
/// Returned rather than discarded so a caller can COUNT the checks it actually
/// performed. The containment rung claims events reached the process it
/// verified, and it earns that claim from atomic binding -- the check running
/// inside the delivery with no window between. A claim asserted beside the code
/// would survive someone hoisting the check out of the per-post loop; a claim
/// counted from these witnesses cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenerationVerified;

pub(crate) fn require_exact_generation(
    target: ProcessEventTarget,
    reading: ProcessGenerationReading,
) -> Result<GenerationVerified, ProcessEventRefusal> {
    match reading {
        ProcessGenerationReading::Started(observed) if observed == target.start_time_micros => {
            Ok(GenerationVerified)
        }
        ProcessGenerationReading::Started(observed) => Err(ProcessEventRefusal::ProcessReplaced {
            expected_start_time_micros: target.start_time_micros,
            observed_start_time_micros: observed,
        }),
        ProcessGenerationReading::Gone => Err(ProcessEventRefusal::ProcessGone),
        ProcessGenerationReading::NotInspectable => Err(ProcessEventRefusal::ProcessNotInspectable),
    }
}

/// What one step of a synthetic input sequence does to held input state.
///
/// The role decides what a mid-sequence failure must do: a posted press whose
/// paired release never posted has left a key or button down, and pretending
/// otherwise would return an error that implies nothing happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntheticStepRole {
    /// Nothing is held after this event's post call returns.
    SelfContained,
    /// This event holds state (a key or mouse button down) until the paired
    /// release posts.
    Press,
    /// This event releases the most recent unmatched press.
    Release,
}

/// One event in a synthetic input sequence, in posting order.
#[derive(Debug)]
pub struct SyntheticStep<E> {
    pub role: SyntheticStepRole,
    pub event: E,
}

/// What a completed sequence can truthfully say.
///
/// `posts_returned` counts post calls that RETURNED. CoreGraphics reports
/// nothing about receipt, so this is evidence of calls made and nothing more.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequencePostReport {
    pub posts_returned: u64,
    /// How many post-time identity checks this sequence actually performed.
    ///
    /// Counted from witnesses the checks themselves return rather than from the
    /// number of steps, so it measures what ran instead of what was intended.
    /// The containment rung reads this to decide whether its identity evidence
    /// is ATOMICALLY bound to the delivery: two checks per post means every post
    /// was preceded by one, with no window in between. Hoisting a check out of
    /// the per-post loop lowers this count and the atomic claim fails with it.
    pub generation_verifications: u64,
}

/// What a failed sequence did about input state its posted events left held.
///
/// Serialized into dispatch refusals for the same reason
/// [`ProcessEventRefusal`] is: `Unknown` in an audit record is the difference
/// between a target that may still have a key down and one that does not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "disposition", rename_all = "snake_case")]
pub enum HeldStateDisposition {
    /// No posted event could have left a key or button held.
    NoneHeld,
    /// Every held press had its paired releasing event posted; those post
    /// calls returned. Their receipt is not claimed any more than the main
    /// sequence's was.
    Released { posts_returned: u64 },
    /// At least one held press could not be released: its releasing event was
    /// lost in the failure that stopped the sequence, or its own routing or
    /// post failed. The target may still have a key or button down.
    Unknown,
}

/// Why a synthetic input sequence stopped, and what followed.
///
/// This is never a bare error: `posts_returned` says how far the sequence got
/// and `held_state` says what was done about what that may have left held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SequencePostFailure {
    /// Post calls that returned before the sequence stopped.
    pub posts_returned: u64,
    /// The routing refusal or post failure that stopped the sequence.
    pub refusal: ProcessEventRefusal,
    pub held_state: HeldStateDisposition,
}

/// Public CoreGraphics transport readings for production macOS callers.
#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
pub struct MacOsPerProcessEventTransport {
    window_list_timeout: Duration,
    keyboard: Option<super::input_route::KeyboardRoute>,
    recovery: bool,
    pub evidence: super::input_route::InputRouteEvidence,
}

#[cfg(target_os = "macos")]
impl MacOsPerProcessEventTransport {
    pub fn new(window_list_timeout: Duration) -> Self {
        Self {
            window_list_timeout,
            keyboard: None,
            recovery: false,
            evidence: Default::default(),
        }
    }

    pub fn for_keyboard(window_list_timeout: Duration) -> Self {
        Self {
            window_list_timeout,
            keyboard: Some(super::input_route::KeyboardRoute {
                reviewed: super::input_route::private_route_review_bound(),
                symbol_available: cerebellum_macos::skylight_available(),
                factory_available: cerebellum_macos::keyboard_auth_available(),
            }),
            recovery: false,
            evidence: Default::default(),
        }
    }
}

#[cfg(target_os = "macos")]
pub(super) fn mac_process_generation(pid: u32) -> ProcessGenerationReading {
    match cerebellum_macos::process_start_time(pid) {
        cerebellum_macos::ProcessStartTime::Started(micros) => {
            ProcessGenerationReading::Started(micros)
        }
        cerebellum_macos::ProcessStartTime::NoSuchProcess => ProcessGenerationReading::Gone,
        cerebellum_macos::ProcessStartTime::NotPermitted
        | cerebellum_macos::ProcessStartTime::LayoutMismatch
        | cerebellum_macos::ProcessStartTime::Unclassified(_)
        | cerebellum_macos::ProcessStartTime::NoStartTime => {
            ProcessGenerationReading::NotInspectable
        }
    }
}

#[cfg(target_os = "macos")]
impl PerProcessEventTransport for MacOsPerProcessEventTransport {
    type Event = cerebellum_macos::OwnedCgEvent;

    fn set_recovery(&mut self, recovery: bool) {
        self.recovery = recovery;
    }

    fn process_generation(&mut self, pid: u32) -> ProcessGenerationReading {
        #[cfg(feature = "desk-probe")]
        {
            keyboard_probe_timing::measure(Phase::GenerationRead, || mac_process_generation(pid))
        }
        #[cfg(not(feature = "desk-probe"))]
        {
            mac_process_generation(pid)
        }
    }

    fn window_server_visibility(&mut self, pid: u32) -> WindowServerVisibility {
        let enumerate = || {
            super::native::enumerate_windows_for(
                "sck_enumeration_for_window_server_visibility",
                self.window_list_timeout,
            )
        };
        #[cfg(feature = "desk-probe")]
        let windows = keyboard_probe_timing::measure(Phase::EnumerateWindows, enumerate);
        #[cfg(not(feature = "desk-probe"))]
        let windows = enumerate();
        match windows {
            Ok(windows) if windows.iter().any(|window| window.owner_pid == pid) => {
                WindowServerVisibility::Visible
            }
            // A running application can receive menu-bar commands before it
            // opens its first window. Generation is still checked per post.
            Ok(_) => {
                if cerebellum_macos::workspace_running_applications()
                    .is_ok_and(|apps| apps.iter().any(|app| app.pid == pid))
                {
                    WindowServerVisibility::Visible
                } else {
                    WindowServerVisibility::NotVisible
                }
            }
            Err(reason) => WindowServerVisibility::Unreadable(reason),
        }
    }

    fn menu_is_open(&mut self, pid: u32) -> bool {
        super::open_menu::shows_menu(cerebellum_macos::on_screen_window_layers(pid).as_deref())
    }

    fn apple_menu_shortcuts(&mut self, pid: u32) -> Vec<MenuShortcut> {
        let deadline = std::time::Instant::now() + APPLE_MENU_READ_TIMEOUT;
        cerebellum_macos::apple_menu_shortcuts(pid, deadline)
            .into_iter()
            .map(MenuShortcut::from)
            .collect()
    }

    fn post_to_pid(
        &mut self,
        pid: u32,
        event: Self::Event,
    ) -> Result<PostCallMade, PostCallFailure> {
        let pid = i32::try_from(pid)
            .map_err(|_| PostCallFailure::new("process id does not fit macOS pid_t"))?;
        let public = || {
            let _call_made_not_delivery = cerebellum_macos::post_event_to_pid(pid, &event);
            Ok(())
        };
        if let Some(keyboard) = self.keyboard {
            keyboard.post(
                self.recovery,
                &mut self.evidence,
                |attach_auth| {
                    let post =
                        || cerebellum_macos::post_single_key_to_pid(pid, &event, attach_auth);
                    #[cfg(feature = "desk-probe")]
                    let result = keyboard_probe_timing::measure(Phase::PrivateWrapper, post);
                    #[cfg(not(feature = "desk-probe"))]
                    let result = post();
                    match result {
                        cerebellum_macos::PostResult::Posted { .. } => Ok(()),
                        cerebellum_macos::PostResult::AuthUnavailable
                        | cerebellum_macos::PostResult::AuthFailed => Err(PostCallFailure::new(
                            super::input_route::PRIVATE_INPUT_AUTH_FAILED,
                        )),
                        error => Err(PostCallFailure::new(format!(
                            "SkyLight post failed: {error:?}"
                        ))),
                    }
                },
                public,
            )
        } else {
            public()?;
            self.evidence
                .record(PerProcessTransport::PublicCoreGraphics, self.recovery);
            Ok(PostCallMade::public_core_graphics())
        }
    }

    // The private route's authentication object is built and attached before
    // `last_check` is asked; the public route has no preparation. Either way
    // the OS post call follows its answer directly.
    fn post_to_pid_after(
        &mut self,
        pid: u32,
        event: Self::Event,
        last_check: &mut FinalPostCheck<'_>,
    ) -> Result<PostCallMade, ProcessEventRefusal> {
        let raw_pid = pid;
        let pid = i32::try_from(pid).map_err(|_| {
            ProcessEventRefusal::PostCallFailed(PostCallFailure::new(
                "process id does not fit macOS pid_t",
            ))
        })?;
        let refused = std::cell::RefCell::new(None);
        let gate = std::cell::RefCell::new(last_check);
        let check = || match (**gate.borrow_mut())(&mut || mac_process_generation(raw_pid)) {
            Ok(()) => true,
            Err(refusal) => {
                *refused.borrow_mut() = Some(refusal);
                false
            }
        };
        let withheld = || PostCallFailure::new("withheld before the post call");
        let public = || {
            if !check() {
                return Err(withheld());
            }
            let _call_made_not_delivery = cerebellum_macos::post_event_to_pid(pid, &event);
            Ok(())
        };
        let posted = if let Some(keyboard) = self.keyboard {
            keyboard.post(
                self.recovery,
                &mut self.evidence,
                |attach_auth| match cerebellum_macos::post_single_key_to_pid_after(
                    pid,
                    &event,
                    attach_auth,
                    &mut || check(),
                ) {
                    cerebellum_macos::PostResult::Posted { .. } => Ok(()),
                    cerebellum_macos::PostResult::Withheld => Err(withheld()),
                    cerebellum_macos::PostResult::AuthUnavailable
                    | cerebellum_macos::PostResult::AuthFailed => Err(PostCallFailure::new(
                        super::input_route::PRIVATE_INPUT_AUTH_FAILED,
                    )),
                    error => Err(PostCallFailure::new(format!(
                        "SkyLight post failed: {error:?}"
                    ))),
                },
                public,
            )
        } else {
            public().map(|()| {
                self.evidence
                    .record(PerProcessTransport::PublicCoreGraphics, self.recovery);
                PostCallMade::public_core_graphics()
            })
        };
        match refused.into_inner() {
            Some(refusal) => Err(refusal),
            None => posted.map_err(ProcessEventRefusal::PostCallFailed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    const PID: u32 = 41;
    const START_TIME: u64 = 8_000_123;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct FakeEvent(u8);

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Call {
        ReadGeneration,
        ReadVisibility,
        Post { pid: u32, event: FakeEvent },
    }

    struct FakeTransport {
        generations: VecDeque<ProcessGenerationReading>,
        visibility: WindowServerVisibility,
        post_results: VecDeque<Result<PostCallMade, PostCallFailure>>,
        calls: Vec<Call>,
        route: PerProcessTransport,
        selected_routes: Vec<PerProcessTransport>,
    }

    impl FakeTransport {
        fn new(
            generations: impl IntoIterator<Item = ProcessGenerationReading>,
            visibility: WindowServerVisibility,
            post_results: impl IntoIterator<Item = Result<PostCallMade, PostCallFailure>>,
        ) -> Self {
            Self {
                generations: generations.into_iter().collect(),
                visibility,
                post_results: post_results.into_iter().collect(),
                calls: Vec::new(),
                route: PerProcessTransport::PublicCoreGraphics,
                selected_routes: Vec::new(),
            }
        }

        fn posting(
            generations: impl IntoIterator<Item = ProcessGenerationReading>,
            visibility: WindowServerVisibility,
        ) -> Self {
            Self::new(
                generations,
                visibility,
                [Ok(PostCallMade::public_core_graphics())],
            )
        }

        fn post_count(&self) -> usize {
            self.calls
                .iter()
                .filter(|call| matches!(call, Call::Post { .. }))
                .count()
        }
    }

    impl PerProcessEventTransport for FakeTransport {
        type Event = FakeEvent;

        fn process_generation(&mut self, _pid: u32) -> ProcessGenerationReading {
            self.calls.push(Call::ReadGeneration);
            self.generations
                .pop_front()
                .expect("the test supplied every expected generation reading")
        }

        fn window_server_visibility(&mut self, _pid: u32) -> WindowServerVisibility {
            self.calls.push(Call::ReadVisibility);
            self.visibility.clone()
        }

        fn post_to_pid(
            &mut self,
            pid: u32,
            event: Self::Event,
        ) -> Result<PostCallMade, PostCallFailure> {
            let selected = post_on_selected_route(
                self.route,
                (),
                |_| PerProcessTransport::PrivateSkyLight,
                |_| PerProcessTransport::PublicCoreGraphics,
            );
            self.selected_routes.push(selected);
            self.calls.push(Call::Post { pid, event });
            self.post_results
                .pop_front()
                .unwrap_or_else(|| Err(PostCallFailure::new("unexpected second transport")))
        }
    }

    fn target() -> ProcessEventTarget {
        ProcessEventTarget {
            pid: PID,
            start_time_micros: START_TIME,
        }
    }

    fn current() -> ProcessGenerationReading {
        ProcessGenerationReading::Started(START_TIME)
    }

    fn route(transport: &mut FakeTransport) -> Result<PostCallMade, ProcessEventRefusal> {
        route_event_to_process(target(), FakeEvent(7), transport).map(|(made, _)| made)
    }

    #[test]
    fn one_synthesized_event_reaches_exactly_one_transport() {
        let mut transport =
            FakeTransport::posting([current(), current()], WindowServerVisibility::Visible);

        let result = route(&mut transport).expect("the selected post call should be made");

        assert_eq!(result.transport, PerProcessTransport::PublicCoreGraphics);
        assert_eq!(transport.post_count(), 1);
        assert_eq!(
            transport.calls,
            vec![
                Call::ReadGeneration,
                Call::ReadVisibility,
                Call::ReadGeneration,
                Call::Post {
                    pid: PID,
                    event: FakeEvent(7),
                },
            ]
        );
    }

    #[test]
    fn a_failed_post_is_not_retried_through_another_transport() {
        let failure = PostCallFailure::new("framework call failed");
        let mut transport = FakeTransport::new(
            [current(), current()],
            WindowServerVisibility::Visible,
            [Err(failure.clone())],
        );

        assert_eq!(
            route(&mut transport),
            Err(ProcessEventRefusal::PostCallFailed(failure))
        );
        assert_eq!(transport.post_count(), 1);
    }

    #[test]
    fn an_undeliverable_target_is_a_named_refusal_not_silent_success() {
        let mut transport = FakeTransport::posting([current()], WindowServerVisibility::NotVisible);

        assert_eq!(
            route(&mut transport),
            Err(ProcessEventRefusal::NotVisibleToWindowServer)
        );
        assert_eq!(transport.post_count(), 0);
    }

    #[test]
    fn a_recycled_pid_is_refused_by_the_final_generation_read() {
        let mut transport = FakeTransport::posting(
            [current(), ProcessGenerationReading::Started(START_TIME + 1)],
            WindowServerVisibility::Visible,
        );

        assert_eq!(
            route(&mut transport),
            Err(ProcessEventRefusal::ProcessReplaced {
                expected_start_time_micros: START_TIME,
                observed_start_time_micros: START_TIME + 1,
            })
        );
        assert_eq!(transport.post_count(), 0);
        assert_eq!(
            transport.calls,
            vec![
                Call::ReadGeneration,
                Call::ReadVisibility,
                Call::ReadGeneration,
            ]
        );
    }

    #[test]
    fn every_typed_refusal_is_preserved_for_the_caller() {
        let unreadable_window_list = "window list timed out".to_string();
        let post_failure = PostCallFailure::new("framework call failed");
        let cases = [
            (
                FakeTransport::posting(
                    [ProcessGenerationReading::Gone],
                    WindowServerVisibility::Visible,
                ),
                ProcessEventRefusal::ProcessGone,
            ),
            (
                FakeTransport::posting(
                    [ProcessGenerationReading::Started(START_TIME + 1)],
                    WindowServerVisibility::Visible,
                ),
                ProcessEventRefusal::ProcessReplaced {
                    expected_start_time_micros: START_TIME,
                    observed_start_time_micros: START_TIME + 1,
                },
            ),
            (
                FakeTransport::posting(
                    [ProcessGenerationReading::NotInspectable],
                    WindowServerVisibility::Visible,
                ),
                ProcessEventRefusal::ProcessNotInspectable,
            ),
            (
                FakeTransport::posting([current()], WindowServerVisibility::NotVisible),
                ProcessEventRefusal::NotVisibleToWindowServer,
            ),
            (
                FakeTransport::posting(
                    [current()],
                    WindowServerVisibility::Unreadable(unreadable_window_list.clone()),
                ),
                ProcessEventRefusal::WindowServerUnreadable {
                    reason: unreadable_window_list,
                },
            ),
            (
                FakeTransport::new(
                    [current(), current()],
                    WindowServerVisibility::Visible,
                    [Err(post_failure.clone())],
                ),
                ProcessEventRefusal::PostCallFailed(post_failure),
            ),
        ];

        for (mut transport, expected) in cases {
            assert_eq!(route(&mut transport), Err(expected));
        }
    }

    fn step(role: SyntheticStepRole, id: u8) -> SyntheticStep<FakeEvent> {
        SyntheticStep {
            role,
            event: FakeEvent(id),
        }
    }

    /// Press, drag, release — the shape of a drag, which is the sequence whose
    /// mid-flight failure can leave a mouse button held.
    fn drag_steps() -> Vec<SyntheticStep<FakeEvent>> {
        vec![
            step(SyntheticStepRole::Press, 1),
            step(SyntheticStepRole::SelfContained, 2),
            step(SyntheticStepRole::Release, 3),
        ]
    }

    fn posting_transport(
        generations: impl IntoIterator<Item = ProcessGenerationReading>,
        post_results: impl IntoIterator<Item = Result<PostCallMade, PostCallFailure>>,
    ) -> FakeTransport {
        FakeTransport::new(generations, WindowServerVisibility::Visible, post_results)
    }

    fn posted_events(transport: &FakeTransport) -> Vec<FakeEvent> {
        transport
            .calls
            .iter()
            .filter_map(|call| match call {
                Call::Post { event, .. } => Some(*event),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn every_sequence_event_is_posted_only_after_its_own_generation_reads() {
        for selected in [
            PerProcessTransport::PublicCoreGraphics,
            PerProcessTransport::PrivateSkyLight,
        ] {
            let mut transport = posting_transport(
                [
                    current(),
                    current(),
                    current(),
                    current(),
                    current(),
                    current(),
                ],
                [
                    Ok(PostCallMade::public_core_graphics()),
                    Ok(PostCallMade::public_core_graphics()),
                    Ok(PostCallMade::public_core_graphics()),
                ],
            );

            transport.route = selected;
            let report =
                post_event_sequence(target(), drag_steps(), &mut transport, &never_cancelled)
                    .expect("a fully routed sequence completes");
            assert_eq!(transport.selected_routes, vec![selected; 3]);

            assert_eq!(report.posts_returned, 3);
            // The generation is read once before the visibility read and again
            // immediately before EVERY post — the check covering the first event
            // of a drag says nothing about the process at the fifth. The window
            // list is read once: a `Visible` reading stands for the rest of a
            // sequence that runs inside `VISIBLE_READING_MAX_AGE`.
            assert_eq!(
                transport.calls,
                vec![
                    Call::ReadGeneration,
                    Call::ReadVisibility,
                    Call::ReadGeneration,
                    Call::Post {
                        pid: PID,
                        event: FakeEvent(1),
                    },
                    Call::ReadGeneration,
                    Call::ReadGeneration,
                    Call::Post {
                        pid: PID,
                        event: FakeEvent(2),
                    },
                    Call::ReadGeneration,
                    Call::ReadGeneration,
                    Call::Post {
                        pid: PID,
                        event: FakeEvent(3),
                    },
                ]
            );
            assert_eq!(report.generation_verifications, 6);
        }
    }

    /// A 300-character `type` posts 600 events. Reading the window list before
    /// each of them made typing take about 300 ms per character on a busy
    /// desktop; one sequence now reads it a handful of times at most, while
    /// every post keeps both of its generation checks.
    #[test]
    fn a_long_typed_sequence_reads_the_window_list_a_handful_of_times() {
        const EVENTS: usize = 600;
        let mut transport = FakeTransport::new(
            std::iter::repeat_n(current(), 2 * EVENTS),
            WindowServerVisibility::Visible,
            std::iter::repeat_n(Ok(PostCallMade::public_core_graphics()), EVENTS),
        );
        let steps = (0..EVENTS)
            .map(|index| SyntheticStep {
                event: FakeEvent((index % 251) as u8),
                role: if index % 2 == 0 {
                    SyntheticStepRole::Press
                } else {
                    SyntheticStepRole::Release
                },
            })
            .collect();
        let report = post_event_sequence(target(), steps, &mut transport, &never_cancelled)
            .expect("a fully routed sequence completes");
        assert_eq!(report.posts_returned, EVENTS as u64);
        assert_eq!(report.generation_verifications, 2 * EVENTS as u64);
        let visibility_reads = transport
            .calls
            .iter()
            .filter(|call| **call == Call::ReadVisibility)
            .count();
        assert!(
            (1..=5).contains(&visibility_reads),
            "{visibility_reads} window-list reads for {EVENTS} posts"
        );
    }

    /// Only `Visible` is remembered, and only for the bound: a target that was
    /// not listed or a list that could not be read is read again.
    #[test]
    fn only_a_visible_reading_is_remembered_and_only_for_its_bound() {
        let start = Instant::now();
        let mut memo = VisibilityMemo::new(Duration::from_secs(1));
        let mut reads = 0;
        let mut read = |memo: &mut VisibilityMemo, at, answer: WindowServerVisibility| {
            memo.read_at(at, || {
                reads += 1;
                answer
            })
        };
        for answer in [
            WindowServerVisibility::NotVisible,
            WindowServerVisibility::Unreadable("timed out".into()),
        ] {
            assert_eq!(read(&mut memo, start, answer.clone()), answer);
        }
        assert_eq!(
            read(&mut memo, start, WindowServerVisibility::Visible),
            WindowServerVisibility::Visible
        );
        // Inside the bound the earlier reading stands, whatever a read would say.
        assert_eq!(
            read(
                &mut memo,
                start + Duration::from_millis(999),
                WindowServerVisibility::NotVisible
            ),
            WindowServerVisibility::Visible
        );
        // At the bound the list is read again, and a refusal is not remembered.
        assert_eq!(
            read(
                &mut memo,
                start + Duration::from_secs(1),
                WindowServerVisibility::NotVisible
            ),
            WindowServerVisibility::NotVisible
        );
        assert_eq!(
            read(
                &mut memo,
                start + Duration::from_secs(1),
                WindowServerVisibility::NotVisible
            ),
            WindowServerVisibility::NotVisible
        );
        assert_eq!(reads, 5);
        let mut uncached = VisibilityMemo::uncached();
        let mut uncached_reads = 0;
        for _ in 0..3 {
            uncached.read_at(start, || {
                uncached_reads += 1;
                WindowServerVisibility::Visible
            });
        }
        assert_eq!(uncached_reads, 3);
    }

    #[test]
    fn private_keyboard_route_is_preferred_and_public_is_only_the_unavailable_fallback() {
        for (available, expected) in [
            (true, PerProcessTransport::PrivateSkyLight),
            (false, PerProcessTransport::PublicCoreGraphics),
        ] {
            let route = keyboard_transport(available);
            let selected = post_on_selected_route(route, 42, |_| "private", |_| "public");
            assert_eq!(route, expected);
            assert_eq!(selected, if available { "private" } else { "public" });
        }
    }

    #[test]
    fn a_generation_change_at_the_late_recheck_stops_the_sequence_before_that_post() {
        let mut transport = posting_transport(
            [
                current(),
                current(),
                current(),
                ProcessGenerationReading::Started(START_TIME + 1),
                // The recovery release is routed to the still-current process.
                current(),
                current(),
            ],
            [
                Ok(PostCallMade::public_core_graphics()),
                Ok(PostCallMade::public_core_graphics()),
            ],
        );

        let failure = post_event_sequence(target(), drag_steps(), &mut transport, &never_cancelled)
            .expect_err("a replaced target stops the sequence");

        assert_eq!(
            failure,
            SequencePostFailure {
                posts_returned: 1,
                refusal: ProcessEventRefusal::ProcessReplaced {
                    expected_start_time_micros: START_TIME,
                    observed_start_time_micros: START_TIME + 1,
                },
                held_state: HeldStateDisposition::Released { posts_returned: 1 },
            }
        );
        // The middle event was never posted, and the press that WAS posted
        // had its paired release posted rather than leaving the button down.
        assert_eq!(posted_events(&transport), vec![FakeEvent(1), FakeEvent(3)]);
    }

    #[test]
    fn a_mid_sequence_failure_releases_what_the_posted_events_left_held() {
        let post_failure = PostCallFailure::new("framework call failed");
        let mut transport = posting_transport(
            [
                current(),
                current(),
                current(),
                current(),
                current(),
                current(),
            ],
            [
                Ok(PostCallMade::public_core_graphics()),
                Err(post_failure.clone()),
                Ok(PostCallMade::public_core_graphics()),
            ],
        );

        let failure = post_event_sequence(target(), drag_steps(), &mut transport, &never_cancelled)
            .expect_err("a failed post stops the sequence");

        assert_eq!(
            failure,
            SequencePostFailure {
                posts_returned: 1,
                refusal: ProcessEventRefusal::PostCallFailed(post_failure),
                held_state: HeldStateDisposition::Released { posts_returned: 1 },
            }
        );
        // Post ATTEMPTS, in order: the press, the move that failed, and then
        // the release — attempted after the failure rather than abandoning
        // the held button.
        assert_eq!(
            posted_events(&transport),
            vec![FakeEvent(1), FakeEvent(2), FakeEvent(3)]
        );
    }

    #[test]
    fn a_failure_before_anything_is_held_posts_no_recovery_events() {
        let post_failure = PostCallFailure::new("framework call failed");
        let mut transport = posting_transport([current(), current()], [Err(post_failure.clone())]);

        let failure = post_event_sequence(target(), drag_steps(), &mut transport, &never_cancelled)
            .expect_err("the failed first post stops the sequence");

        assert_eq!(
            failure,
            SequencePostFailure {
                posts_returned: 0,
                refusal: ProcessEventRefusal::PostCallFailed(post_failure),
                held_state: HeldStateDisposition::NoneHeld,
            }
        );
        assert_eq!(transport.post_count(), 1);
    }

    #[test]
    fn a_failed_release_reports_the_held_state_as_unknown() {
        let post_failure = PostCallFailure::new("framework call failed");
        let mut transport = posting_transport(
            [
                current(),
                current(),
                current(),
                current(),
                current(),
                current(),
            ],
            [
                Ok(PostCallMade::public_core_graphics()),
                Ok(PostCallMade::public_core_graphics()),
                Err(post_failure.clone()),
            ],
        );

        let failure = post_event_sequence(target(), drag_steps(), &mut transport, &never_cancelled)
            .expect_err("the failed release stops the sequence");

        // The press posted and its release may not have landed; nothing may
        // claim the button came back up.
        assert_eq!(
            failure,
            SequencePostFailure {
                posts_returned: 2,
                refusal: ProcessEventRefusal::PostCallFailed(post_failure),
                held_state: HeldStateDisposition::Unknown,
            }
        );
        assert_eq!(transport.post_count(), 3);
    }

    #[test]
    fn a_recovery_release_the_routing_refuses_is_reported_as_unknown() {
        let post_failure = PostCallFailure::new("framework call failed");
        let mut transport = posting_transport(
            [
                current(),
                current(),
                current(),
                current(),
                // The process is gone by the time the release is attempted.
                ProcessGenerationReading::Gone,
            ],
            [
                Ok(PostCallMade::public_core_graphics()),
                Err(post_failure.clone()),
            ],
        );

        let failure = post_event_sequence(target(), drag_steps(), &mut transport, &never_cancelled)
            .expect_err("the failed drag move stops the sequence");

        // The release was attempted but refused before posting — correctly,
        // since the granted process no longer holds the pid — so the button
        // state is unknown rather than released.
        assert_eq!(
            failure,
            SequencePostFailure {
                posts_returned: 1,
                refusal: ProcessEventRefusal::PostCallFailed(post_failure),
                held_state: HeldStateDisposition::Unknown,
            }
        );
        assert_eq!(transport.post_count(), 2);
    }

    /// The recovery release can itself fail to post, and that must be the end
    /// of it: the sequence is already failing, so a recovery path that wedged
    /// would take down the path taken when things are going wrong.
    #[test]
    fn a_failed_post_followed_by_a_failed_recovery_release_reports_unknown_and_returns() {
        let first_failure = PostCallFailure::new("framework call failed");
        let second_failure = PostCallFailure::new("framework call failed again");
        let mut transport = posting_transport(
            [
                current(),
                current(),
                current(),
                current(),
                current(),
                current(),
            ],
            [
                Ok(PostCallMade::public_core_graphics()),
                Err(first_failure.clone()),
                Err(second_failure),
            ],
        );

        let failure = post_event_sequence(target(), drag_steps(), &mut transport, &never_cancelled)
            .expect_err("the failed drag move stops the sequence");

        // The press posted, the move's post failed, and the recovery release's
        // own post failed too. Nothing may claim the button came back up, and
        // the report must still arrive: this is the answer a caller gets when
        // the target may be wedged, so producing it cannot itself wedge.
        assert_eq!(
            failure,
            SequencePostFailure {
                posts_returned: 1,
                refusal: ProcessEventRefusal::PostCallFailed(first_failure),
                held_state: HeldStateDisposition::Unknown,
            }
        );
        assert_eq!(transport.post_count(), 3);
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use std::cell::Cell;

    struct CountingTransport<'a> {
        returned: &'a Cell<u64>,
        events: Vec<u8>,
        checks: u64,
        observer_calls: Option<&'a Cell<u64>>,
        observers_before_posts: Vec<u64>,
    }
    impl PerProcessEventTransport for CountingTransport<'_> {
        type Event = u8;
        fn process_generation(&mut self, _: u32) -> ProcessGenerationReading {
            self.checks += 1;
            ProcessGenerationReading::Started(123)
        }
        fn window_server_visibility(&mut self, _: u32) -> WindowServerVisibility {
            WindowServerVisibility::Visible
        }
        fn post_to_pid(&mut self, _: u32, event: u8) -> Result<PostCallMade, PostCallFailure> {
            self.events.push(event);
            if let Some(calls) = self.observer_calls {
                self.observers_before_posts.push(calls.get());
            }
            self.returned.set(self.returned.get() + 1);
            Ok(PostCallMade::public_core_graphics())
        }
    }

    #[test]
    fn a_cancelled_sequence_stops_at_the_next_post_boundary() {
        let returned = Cell::new(0);
        let mut transport = CountingTransport {
            returned: &returned,
            events: vec![],
            checks: 0,
            observer_calls: None,
            observers_before_posts: vec![],
        };
        let observer_calls = Cell::new(0);
        transport.observer_calls = Some(&observer_calls);
        let steps = (0..5)
            .map(|event| SyntheticStep {
                event,
                role: SyntheticStepRole::SelfContained,
            })
            .collect();
        let failure = post_event_sequence(
            ProcessEventTarget {
                pid: 10,
                start_time_micros: 123,
            },
            steps,
            &mut transport,
            &|| {
                observer_calls.set(observer_calls.get() + 1);
                returned.get() >= 2
            },
        )
        .unwrap_err();
        assert_eq!(failure.posts_returned, 2);
        assert_eq!(failure.refusal, ProcessEventRefusal::Cancelled);
        assert_eq!(transport.events, [0, 1]);
        assert_eq!(failure.held_state, HeldStateDisposition::NoneHeld);
        assert_eq!(transport.checks, 4);
        assert_eq!(
            transport.observers_before_posts,
            [1, 2],
            "cancellation must be checked BEFORE every post, not after it"
        );
    }

    #[test]
    fn a_cancelled_sequence_releases_what_it_was_holding() {
        let returned = Cell::new(0);
        let mut transport = CountingTransport {
            returned: &returned,
            events: vec![],
            checks: 0,
            observer_calls: None,
            observers_before_posts: vec![],
        };
        let steps = vec![
            SyntheticStep {
                event: 0,
                role: SyntheticStepRole::Press,
            },
            SyntheticStep {
                event: 1,
                role: SyntheticStepRole::Release,
            },
        ];
        let failure = post_event_sequence(
            ProcessEventTarget {
                pid: 10,
                start_time_micros: 123,
            },
            steps,
            &mut transport,
            &|| returned.get() >= 1,
        )
        .unwrap_err();
        assert_eq!(failure.posts_returned, 1);
        assert_eq!(
            failure.held_state,
            HeldStateDisposition::Released { posts_returned: 1 }
        );
        assert_eq!(transport.events, [0, 1]);
    }

    #[test]
    fn cancellation_after_the_last_post_is_completion() {
        let returned = Cell::new(0);
        let mut transport = CountingTransport {
            returned: &returned,
            events: vec![],
            checks: 0,
            observer_calls: None,
            observers_before_posts: vec![],
        };
        let steps = vec![SyntheticStep {
            event: 0,
            role: SyntheticStepRole::SelfContained,
        }];
        let report = post_event_sequence(
            ProcessEventTarget {
                pid: 10,
                start_time_micros: 123,
            },
            steps,
            &mut transport,
            &|| returned.get() >= 1,
        )
        .unwrap();
        assert_eq!(report.posts_returned, 1);
    }
}
