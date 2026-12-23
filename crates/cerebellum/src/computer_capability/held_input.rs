//! Held-input quarantine for the computer plane's synthetic keyboard and
//! mouse.
//!
//! A key or button press this module posted may still be down when its call
//! ends: the worker can be stuck inside a post, or its paired release can
//! fail. Nothing can confirm a physical release from a hung backend, so the
//! contract is an honest report: while any press may still be held, input
//! actions are refused with `held_input_unconfirmed` instead of typing into
//! a session that may have a modifier stuck down.
//!
//! The quarantine clears on exactly one of four events:
//!
//! 1. the stuck worker returns late and its own sequence reports the presses
//!    released (or never held);
//! 2. after the worker ends, its reaper posts the paired releases and they all
//!    return;
//! 3. a later input call posts the paired releases itself and they all
//!    return, which is allowed only once no worker with a possibly-held send
//!    is alive, so a delayed press cannot land after the release;
//! 4. the target process generations exit, which discharges only presses
//!    routed exclusively to those processes. Keys that are down for the whole
//!    session and global input stay quarantined.
//!
//! On Windows a key that stays down turns the person's next letters into
//! shortcuts, so its booking doesn't wait for a later call. The release is
//! tried when the press is booked, whenever the session is unlocked or another
//! window comes to the front, and once more when the module ends. It waits for
//! the person to pause, except right after an unlock.
//!
//! The bookings live in memory only. If the module is killed, or a key can't be
//! released before it ends, the key stays down until the person presses it once
//! themselves or signs out. The next start knows nothing about it, and until
//! then it refuses to type, because it presses no key while any key is down.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use cerebellum_computer::platform::{
    BookedRelease, HeldStateDisposition, PlatformDriver, ProcessGrant, SyntheticAction,
};
use serde_json::{json, Value};
use tokio::sync::{watch, Notify};

use crate::{HeldState, TerminalArbiter};

/// How a possibly-held press was delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HeldRoute {
    /// Posted to one process generation; that process exiting releases it.
    Process { pid: u32, generation: String },
    /// Posted through one process's window, but down on the keyboard that the
    /// whole session shares, as every key on Windows is. No process exit
    /// releases it; its paired release does.
    Session,
    /// Posted to the session as a whole; no process exit releases it.
    Global,
}

/// One tracked send. Its route and action identify any paired releases.
/// When an app is temporarily fronted for a global send, terminal restoration
/// (putting the previous front app back when the call ends) waits until its
/// worker has finished posting to the global stream.
#[derive(Debug, Clone)]
pub(crate) struct HeldPress {
    pub(crate) route: HeldRoute,
    pub(crate) grant: ProcessGrant,
    pub(crate) action: SyntheticAction,
}

impl HeldPress {
    /// The press an action posted per process to `grant` may leave held, or
    /// `None` when the action has no press at all.
    pub(crate) fn per_process(grant: &ProcessGrant, action: &SyntheticAction) -> Option<Self> {
        Self::new(
            HeldRoute::Process {
                pid: grant.pid,
                generation: grant.process_generation_evidence.clone(),
            },
            grant,
            action,
        )
    }

    /// The press of a key that stays down for the whole session, whatever
    /// happens to the process whose window it was posted through.
    pub(crate) fn for_session(grant: &ProcessGrant, action: &SyntheticAction) -> Option<Self> {
        Self::new(HeldRoute::Session, grant, action)
    }

    pub(crate) fn global(grant: &ProcessGrant, action: &SyntheticAction) -> Option<Self> {
        Self::new(HeldRoute::Global, grant, action)
    }

    /// Every bracketed global send needs a completion barrier, even a move
    /// or scroll with no button down. Cleanup must not restore another app
    /// while that worker could still post into the global stream.
    pub(crate) fn global_send(grant: &ProcessGrant, action: &SyntheticAction) -> Self {
        Self {
            route: HeldRoute::Global,
            grant: grant.clone(),
            action: action.clone(),
        }
    }

    fn new(route: HeldRoute, grant: &ProcessGrant, action: &SyntheticAction) -> Option<Self> {
        action
            .step_roles()
            .contains(&cerebellum_computer::platform::process_event::SyntheticStepRole::Press)
            .then(|| Self {
                route,
                grant: grant.clone(),
                action: action.clone(),
            })
    }
}

struct Outstanding {
    press: HeldPress,
    terminal: Option<Arc<TerminalArbiter>>,
    /// Set when the press's process exited while the blocking worker that
    /// posted it was still running.
    discharged: bool,
}

impl Outstanding {
    /// A worker still running after its call was answered: whatever it posts
    /// next, and whatever it already posted, is unconfirmed.
    fn stuck(&self) -> bool {
        !self.discharged
            && self
                .terminal
                .as_ref()
                .is_some_and(|terminal| terminal.gate.stopped())
    }
}

#[derive(Default)]
struct State {
    outstanding: BTreeMap<u64, Outstanding>,
    quarantined: BTreeMap<u64, HeldPress>,
    /// Retained even for an unknown global result: only a confirmed discharge
    /// can make it safe to front another application.
    fronting_exclusions: BTreeMap<u64, Arc<tokio::sync::OwnedMutexGuard<()>>>,
}

/// The held-input state of one plane's synthetic keyboard and mouse.
#[derive(Default)]
pub(crate) struct HeldInput {
    state: Mutex<State>,
    next: AtomicU64,
    /// Held while paired releases for booked presses are sent. A second attempt
    /// could otherwise act on bookings that the first one has just ended, and
    /// release the same key while the next call is pressing it.
    releasing: Mutex<()>,
    /// Wakes [`BookedKeys::release_whenever_woken`].
    wake: Notify,
}

/// Presses a later call must release before it may post.
pub(crate) struct PendingRelease {
    pub(crate) presses: Vec<(u64, HeldPress)>,
}

impl HeldInput {
    /// Global input and application fronts share one exclusion. Take it before
    /// registration and keep it until the worker has released its input. An
    /// unknown result retains the exclusion in quarantine. A temporary-front
    /// pointer dispatch instead adopts its already-held exclusion below.
    pub(crate) async fn begin_global_send(
        self: &Arc<Self>,
        press: HeldPress,
        terminal: Option<Arc<TerminalArbiter>>,
        lock: &super::fronting::FrontingLock,
        cancel: &crate::CancelHandle,
    ) -> Result<SendTicket, cerebellum_computer::dispatch::FrontingStop> {
        let exclusion = lock.take(cancel).await?;
        Ok(self.begin_global_send_under_lock(press, terminal, Arc::new(exclusion)))
    }

    /// Share an already-held exclusion with the restore obligation. Before
    /// registration, the caller must verify that no global send is in flight
    /// and no earlier input remains unconfirmed.
    pub(crate) fn begin_global_send_under_lock(
        self: &Arc<Self>,
        press: HeldPress,
        terminal: Option<Arc<TerminalArbiter>>,
        exclusion: Arc<tokio::sync::OwnedMutexGuard<()>>,
    ) -> SendTicket {
        let ticket = self.begin_send(press, terminal);
        self.state
            .lock()
            .unwrap()
            .fronting_exclusions
            .insert(ticket.id, exclusion);
        ticket
    }

    /// Track a send before it is posted. The ticket must be settled with how
    /// the send ended; dropping it unsettled counts as unknown.
    pub(crate) fn begin_send(
        self: &Arc<Self>,
        press: HeldPress,
        terminal: Option<Arc<TerminalArbiter>>,
    ) -> SendTicket {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.state.lock().unwrap().outstanding.insert(
            id,
            Outstanding {
                press,
                terminal,
                discharged: false,
            },
        );
        let (settled, _) = watch::channel(None);
        SendTicket {
            held: Arc::clone(self),
            id,
            settled,
            done: false,
        }
    }

    /// Whether input may be held that nothing has confirmed released.
    #[cfg(test)]
    pub(crate) fn unconfirmed(&self) -> bool {
        let state = self.state.lock().unwrap();
        !state.quarantined.is_empty() || state.outstanding.values().any(Outstanding::stuck)
    }

    /// Whether a send posted to the session as a whole is still in flight in
    /// some call: its keys or button may be down right now, and no process
    /// exit releases them. Nothing here says it is stuck; it may return and
    /// release on its own.
    pub(crate) fn global_send_outstanding(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .outstanding
            .values()
            .any(|outstanding| {
                outstanding.press.route == HeldRoute::Global && !outstanding.discharged
            })
    }

    /// The presses a later input call must release first. `Err` while a
    /// stuck worker's send is outstanding, and, when presses are quarantined,
    /// while any worker with a possibly-held send is alive: a release then
    /// could be overtaken by that worker's delayed press.
    pub(crate) fn pending_release(&self) -> Result<Option<PendingRelease>, ()> {
        let state = self.state.lock().unwrap();
        if state.outstanding.values().any(Outstanding::stuck) {
            return Err(());
        }
        if state.quarantined.is_empty() {
            return Ok(None);
        }
        if state
            .outstanding
            .values()
            .any(|outstanding| !outstanding.discharged)
        {
            return Err(());
        }
        Ok(Some(PendingRelease {
            presses: state
                .quarantined
                .iter()
                .map(|(id, press)| (*id, press.clone()))
                .collect(),
        }))
    }

    /// The paired releases for `released` all returned: those presses are no
    /// longer held.
    pub(crate) fn released(&self, released: &[u64]) {
        let mut state = self.state.lock().unwrap();
        for id in released {
            state.quarantined.remove(id);
            state.fronting_exclusions.remove(id);
        }
    }

    /// Discharge presses routed only to process generations that have exited.
    /// `alive` answers whether the pid still runs the generation the press
    /// was posted to. Session and global presses are never discharged this way.
    pub(crate) fn discharge_exited(&self, alive: impl Fn(u32, &str) -> bool) {
        let mut state = self.state.lock().unwrap();
        let exited = |press: &HeldPress| match &press.route {
            HeldRoute::Process { pid, generation } => !alive(*pid, generation),
            HeldRoute::Session | HeldRoute::Global => false,
        };
        state.quarantined.retain(|_, press| !exited(press));
        for outstanding in state.outstanding.values_mut() {
            if exited(&outstanding.press) {
                outstanding.discharged = true;
            }
        }
    }

    fn settle(&self, id: u64, held: HeldState) {
        let mut state = self.state.lock().unwrap();
        let Some(outstanding) = state.outstanding.remove(&id) else {
            return;
        };
        if matches!(held, HeldState::Unknown) && !outstanding.discharged {
            state.quarantined.insert(id, outstanding.press);
        } else {
            state.fronting_exclusions.remove(&id);
        }
        // A send that has just ended may have been what kept an earlier
        // booking from being released.
        if !state.quarantined.is_empty() {
            self.wake.notify_one();
        }
    }

    /// Try to end every booking, and say how that went. `Unconfirmed` also
    /// while a worker with a possibly-held send is alive.
    fn release_booked(&self, release: impl FnMut(&HeldPress) -> BookedRelease) -> BookedRelease {
        let _alone = self
            .releasing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match self.pending_release() {
            Ok(None) => BookedRelease::Ended,
            Ok(Some(pending)) => release_pending(self, pending, release),
            Err(()) => BookedRelease::Unconfirmed,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_clear(&self) -> bool {
        let state = self.state.lock().unwrap();
        state.quarantined.is_empty() && state.outstanding.is_empty()
    }
}

/// One tracked send. Settled once, by the worker, when its post returns.
pub(crate) struct SendTicket {
    held: Arc<HeldInput>,
    id: u64,
    settled: watch::Sender<Option<HeldState>>,
    done: bool,
}

impl SendTicket {
    /// The press this send may leave held.
    pub(crate) fn press(&self) -> Option<HeldPress> {
        self.held
            .state
            .lock()
            .unwrap()
            .outstanding
            .get(&self.id)
            .map(|outstanding| outstanding.press.clone())
    }

    /// How the send ended, as the call's terminal reply reports it. Resolves
    /// when the ticket settles; a ticket dropped unsettled reads as unknown.
    pub(crate) fn outcome(&self) -> impl std::future::Future<Output = HeldState> + Send + 'static {
        let mut settled = self.settled.subscribe();
        async move {
            match settled.wait_for(Option::is_some).await {
                Ok(held) => held.unwrap_or(HeldState::Unknown),
                Err(_) => HeldState::Unknown,
            }
        }
    }

    /// Settle with the sequence's own report. An unknown held state is
    /// handed to `reaper`, which posts the paired releases now that the
    /// worker has returned and reports whether they all returned.
    pub(crate) fn settle(
        mut self,
        disposition: HeldStateDisposition,
        reaper: impl FnOnce(&HeldPress) -> bool,
    ) -> HeldState {
        let held = match disposition {
            HeldStateDisposition::NoneHeld => HeldState::NoneHeld,
            HeldStateDisposition::Released { .. } => HeldState::Released,
            HeldStateDisposition::Unknown => match self.press() {
                Some(press) if reaper(&press) => HeldState::Released,
                _ => HeldState::Unknown,
            },
        };
        self.finish(held);
        held
    }

    fn finish(&mut self, held: HeldState) {
        self.done = true;
        self.held.settle(self.id, held);
        self.settled.send_replace(Some(held));
    }
}

impl Drop for SendTicket {
    fn drop(&mut self) {
        if !self.done {
            self.finish(HeldState::Unknown);
        }
    }
}

/// The held state a dispatch result leaves, from the sequence's own report.
pub(crate) fn disposition_of<T>(
    result: &Result<T, cerebellum_computer::dispatch::DispatchError>,
) -> HeldStateDisposition {
    match result {
        // A sequence that returned posted each release with its press.
        Ok(_) => HeldStateDisposition::NoneHeld,
        Err(error) => error.held_state(),
    }
}

/// Post the paired releases for one press. Only a press posted to one process
/// or through its window can be released this way; global input has no such
/// route, so it stays unconfirmed.
pub(crate) fn release_one_observed<D: PlatformDriver>(
    press: &HeldPress,
    driver: &mut D,
    cutoff: Option<&cerebellum_computer::dispatch::CutoffGate>,
) -> bool {
    match press.route {
        HeldRoute::Process { .. } | HeldRoute::Session => {
            let started = cutoff.map(|_| std::time::Instant::now());
            let released = driver.release_held(&press.grant, &press.action).is_ok();
            if let Some((cutoff, started)) = cutoff.zip(started) {
                cutoff.native_call(started, std::time::Instant::now());
            }
            released
        }
        HeldRoute::Global => false,
    }
}

/// The paired releases for `pending`, sent after the calls that pressed. The
/// quarantine clears only when every booking ended; a partial release confirms
/// nothing. Otherwise the answer is that of the first booking that is left.
pub(crate) fn release_pending(
    held: &HeldInput,
    pending: PendingRelease,
    mut release: impl FnMut(&HeldPress) -> BookedRelease,
) -> BookedRelease {
    let mut released = Vec::new();
    for (id, press) in pending.presses {
        match release(&press) {
            BookedRelease::Ended => released.push(id),
            left => return left,
        }
    }
    held.released(&released);
    BookedRelease::Ended
}

/// The bookings of one plane, with the way to release them.
#[derive(Clone)]
pub(crate) struct BookedKeys {
    held: Arc<HeldInput>,
    release: Arc<dyn Fn(&HeldPress) -> BookedRelease + Send + Sync>,
}

impl BookedKeys {
    pub(crate) fn new(
        held: Arc<HeldInput>,
        release: impl Fn(&HeldPress) -> BookedRelease + Send + Sync + 'static,
    ) -> Self {
        Self {
            held,
            release: Arc::new(release),
        }
    }

    /// Release what is booked, waiting at most `limit` for the person to be
    /// idle. Returns whether nothing is booked any more.
    pub(crate) async fn release_within(&self, limit: Duration) -> bool {
        let end = tokio::time::Instant::now() + limit;
        self.release_until(Some(end)).await
    }

    async fn release_until(&self, end: Option<tokio::time::Instant>) -> bool {
        loop {
            let keys = self.clone();
            let released =
                tokio::task::spawn_blocking(move || keys.held.release_booked(&*keys.release)).await;
            match released {
                Ok(BookedRelease::Ended) => return true,
                Ok(BookedRelease::PersonActive(wait)) => {
                    let again = tokio::time::Instant::now() + wait;
                    if end.is_some_and(|end| again > end) {
                        return false;
                    }
                    // The earliest moment at which they can have been idle
                    // long enough.
                    let idle = tokio::time::sleep_until(again);
                    if end.is_some() {
                        idle.await;
                    } else {
                        // The unlock itself can be reported after the desktop
                        // that this look saw. The first look after an unlock
                        // releases at once, so it mustn't wait for them.
                        tokio::select! {
                            () = idle => {}
                            () = self.held.wake.notified() => {}
                        }
                    }
                }
                Ok(BookedRelease::Unconfirmed) | Err(_) => return false,
            }
        }
    }

    /// What to run when the session was unlocked, or when another desktop or
    /// window came to the front. It never blocks.
    #[cfg(any(windows, test))]
    pub(crate) fn waker(&self) -> impl Fn() + Send + Sync + 'static {
        let held = Arc::clone(&self.held);
        move || held.wake.notify_one()
    }

    /// Release booked keys each time something happened that may allow it. A
    /// key whose state can't be read, as on a locked screen, stays booked until
    /// the next wake; unlocking causes one.
    #[cfg(any(windows, test))]
    pub(crate) async fn release_whenever_woken(self) {
        loop {
            self.held.wake.notified().await;
            self.release_until(None).await;
        }
    }
}

#[cfg(windows)]
impl<B, R, T, S, D> super::ComputerPlane<B, R, T, S, D>
where
    R: super::Redactor,
    T: super::SeverityTaxonomy,
    S: super::JournalStorage,
    D: PlatformDriver + 'static,
{
    /// This plane's bookings, for whoever releases them outside a call.
    pub(crate) fn booked_keys(&self) -> BookedKeys {
        let make_driver = Arc::clone(&self.make_synthetic_driver);
        BookedKeys::new(Arc::clone(&self.held_input), move |press| {
            release_booked_one(press, &mut make_driver())
        })
    }
}

/// End one booking, or say why it stays. As with [`release_one_observed`],
/// global input has no paired release.
pub(crate) fn release_booked_one<D: PlatformDriver>(
    press: &HeldPress,
    driver: &mut D,
) -> BookedRelease {
    match press.route {
        HeldRoute::Process { .. } | HeldRoute::Session => {
            driver.release_booked(&press.grant, &press.action)
        }
        HeldRoute::Global => BookedRelease::Unconfirmed,
    }
}

/// The refusal for an input action while held input is unconfirmed.
pub(crate) fn held_input_unconfirmed_reply(call: &str) -> Value {
    json!({
        "outcome": "target_busy",
        "detail": {
            "reason": "held_input_unconfirmed",
            "dispatched": false,
            "step": "preflight",
            "call": call,
            "held_state": "unknown",
        },
        "remedy": "held input could not be confirmed released; the next input action retries \
                   the release first",
    })
}
