use super::super::super::observer_desk_events::{ExtraInfo, Hook, HookEvents, HookReading, Use};
use cerebellum_windows::{desk_trace, input_tick, RawInputEvent};
use std::sync::{Mutex, OnceLock};

pub(super) struct Diagnostics {
    trace: desk_trace::Context,
    events: Mutex<Option<HookEvents>>,
    consumed: OnceLock<&'static str>,
    started: u32,
    /// What first made our input's window or focus count as changed, and how
    /// long after we began to follow it.
    pub(super) route: OnceLock<(&'static str, u32)>,
    pub(super) probe: OnceLock<ProbeResult>,
}

pub(super) struct ProbeResult {
    pub(super) stage: &'static str,
    pub(super) posted: Option<usize>,
    pub(super) matched_before_deadline: bool,
    pub(super) echo_counts_at_decision: Option<(usize, usize)>,
}

impl Diagnostics {
    pub(super) fn capture() -> Option<Self> {
        Some(Self {
            trace: desk_trace::Context::capture()?,
            events: Mutex::new(Some(HookEvents::new())),
            consumed: OnceLock::new(),
            started: input_tick(),
            route: OnceLock::new(),
            probe: OnceLock::new(),
        })
    }

    pub(super) fn observe(
        &self,
        event: RawInputEvent,
        our_tag: usize,
        heartbeat_tag: usize,
        used_as: Option<Use>,
    ) {
        let extra_info = |tag| match tag {
            0 => ExtraInfo::Unset,
            tag if tag == our_tag || tag == heartbeat_tag => ExtraInfo::OurTag,
            _ => ExtraInfo::Other,
        };
        let now = input_tick();
        let timing = |tick: u32| (now.wrapping_sub(self.started), now.wrapping_sub(tick));
        let event = match event {
            RawInputEvent::Keyboard {
                tag,
                message,
                flags,
                injected,
                event_tick,
                ..
            } => HookReading {
                hook: Hook::Keyboard,
                message,
                injected,
                lower_integrity_injected: flags & 0x02 != 0,
                extra_info: extra_info(tag),
                point: None,
                tick: event_tick,
                at_ms: timing(event_tick).0,
                late_ms: timing(event_tick).1,
            },
            RawInputEvent::Mouse {
                tag,
                message,
                point,
                flags,
                injected,
                event_tick,
                ..
            } => HookReading {
                hook: Hook::Mouse,
                message,
                injected,
                lower_integrity_injected: flags & 0x02 != 0,
                extra_info: extra_info(tag),
                point: Some(point),
                tick: event_tick,
                at_ms: timing(event_tick).0,
                late_ms: timing(event_tick).1,
            },
            _ => return,
        };
        // The native pump never waits for the caller or writes to the trace.
        if let Ok(mut events) = self.events.try_lock() {
            if let Some(events) = events.as_mut() {
                events.observe(event, used_as);
            }
        }
    }

    pub(super) fn consumed(&self, phase: &'static str) {
        let _ = self.consumed.set(phase);
    }

    pub(super) fn finish(
        &self,
        (markers, payload): (usize, usize),
        callback_slow: bool,
        (longest_callback, callbacks_over_2ms): (std::time::Duration, u64),
        observer_lost: bool,
        fallback_accepted: bool,
    ) {
        let Ok(mut events) = self.events.lock() else {
            return;
        };
        let Some(samples) = events.take() else { return };
        drop(events);
        self.trace.clone().run(|| {
            if let Some(probe) = self.probe.get() {
                let ProbeResult { stage, posted, matched_before_deadline, echo_counts_at_decision } = probe;
                cerebellum_windows::desk_note!(
                    "input_observer.liveness",
                    "stage={stage} SendInput_count={posted:?} matched_before_deadline={matched_before_deadline} \
                     (mouse_echoes,marker_echoes)_at_decision={echo_counts_at_decision:?} \
                     callback_slow={callback_slow} observer_lost={observer_lost}"
                );
            } else {
                cerebellum_windows::desk_note!("input_observer.liveness", "stage=not_attempted callback_slow={callback_slow} observer_lost={observer_lost}");
            }
            cerebellum_windows::desk_note!(
                "input_observer.callbacks",
                "longest={longest_callback:?} over_2ms={callbacks_over_2ms} limit={:?} too_slow={callback_slow}",
                super::super::super::observer_pace::CALLBACK_LIMIT
            );
            cerebellum_windows::desk_note!(
                "input_observer.own_events",
                "markers={markers} payload={payload} route_changed_by={:?}",
                self.route.get()
            );
            for line in samples.lines(self.consumed.get().copied(), fallback_accepted) {
                cerebellum_windows::desk_note!("input_observer.hook", "{line}");
            }
            if samples.omitted != 0 {
                cerebellum_windows::desk_note!("input_observer.hook", "{} further hook samples omitted", samples.omitted);
            }
        });
    }
}
