//! Bounded hook samples that omit key values, raw tags and absolute positions.

const MAX_SAMPLES: usize = 256;

#[derive(Clone, Copy, Debug)]
pub(in crate::platform::windows) enum Hook {
    Keyboard,
    Mouse,
}

#[derive(Debug)]
pub(in crate::platform::windows) enum ExtraInfo {
    Unset,
    OurTag,
    Other,
}

pub(in crate::platform::windows) struct HookReading {
    pub hook: Hook,
    pub message: u32,
    pub injected: bool,
    pub lower_integrity_injected: bool,
    pub extra_info: ExtraInfo,
    pub point: Option<(i32, i32)>,
    pub tick: u32,
    /// When the hook got it, since the observer started.
    pub at_ms: u32,
    /// How long after Windows stamped it that was.
    pub late_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::platform::windows) enum Use {
    Person,
    MouseEcho,
    MouseEchoPending,
    MouseEchoUntagged,
    /// Our own move or wheel turn, with our tag.
    PointerEcho,
    /// The same after another program replaced our tag.
    PointerEchoUntagged,
    MarkerEcho,
}

struct Sample {
    hook: Hook,
    message: u32,
    injected: bool,
    lower_integrity_injected: bool,
    extra_info: ExtraInfo,
    point_delta: Option<(i64, i64)>,
    tick_delta_ms: Option<u32>,
    at_ms: u32,
    late_ms: u32,
    used_as: Use,
}

pub(in crate::platform::windows) struct HookEvents {
    previous_tick: Option<u32>,
    previous_point: Option<(i32, i32)>,
    samples: Vec<Sample>,
    pub omitted: usize,
}

impl HookEvents {
    pub fn new() -> Self {
        Self {
            previous_tick: None,
            previous_point: None,
            samples: Vec::with_capacity(MAX_SAMPLES),
            omitted: 0,
        }
    }

    pub fn observe(&mut self, event: HookReading, used_as: Option<Use>) {
        let tick_delta_ms = self
            .previous_tick
            .replace(event.tick)
            .map(|previous| event.tick.wrapping_sub(previous));
        let point_delta = event.point.and_then(|point| {
            self.previous_point.replace(point).map(|previous| {
                (
                    i64::from(point.0) - i64::from(previous.0),
                    i64::from(point.1) - i64::from(previous.1),
                )
            })
        });
        if let Some(used_as) = used_as {
            if self.samples.len() == MAX_SAMPLES {
                self.omitted += 1;
                return;
            }
            self.samples.push(Sample {
                hook: event.hook,
                message: event.message,
                injected: event.injected,
                lower_integrity_injected: event.lower_integrity_injected,
                extra_info: event.extra_info,
                point_delta,
                tick_delta_ms,
                at_ms: event.at_ms,
                late_ms: event.late_ms,
                used_as,
            });
        }
    }

    pub fn lines(
        &self,
        consumed: Option<&'static str>,
        fallback_accepted: bool,
    ) -> impl Iterator<Item = String> + '_ {
        let mut first_consumed = consumed;
        self.samples.iter().map(move |sample| {
            let used_as = match sample.used_as {
                Use::MouseEchoPending if fallback_accepted => Use::MouseEchoUntagged,
                Use::MouseEchoPending => Use::Person,
                used_as => used_as,
            };
            let phase = if used_as == Use::Person {
                first_consumed.take()
            } else {
                None
            };
            let Sample {
                hook, message, injected, lower_integrity_injected, extra_info,
                point_delta, tick_delta_ms, at_ms, late_ms, ..
            } = sample;
            format!(
                "use={used_as:?} hook={hook:?} message={message:#06x} injected={injected} \
                 lower_integrity_injected={lower_integrity_injected} dwExtraInfo={extra_info:?} \
                 point_delta={point_delta:?} tick_delta_ms={tick_delta_ms:?} at_ms={at_ms} late_ms={late_ms} consumed_phase={phase:?}"
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desk_events_distinguish_the_echo_and_person_input_without_logging_positions() {
        let mut events = HookEvents::new();
        let mouse = |point, tick, injected| HookReading {
            hook: Hook::Mouse,
            message: 0x0200,
            injected,
            lower_integrity_injected: false,
            extra_info: ExtraInfo::OurTag,
            point: Some(point),
            tick,
            at_ms: 7,
            late_ms: 3,
        };
        events.observe(mouse((684, -231), u32::MAX - 2, true), Some(Use::MouseEcho));
        events.observe(mouse((682, -229), 0, true), None);
        events.observe(mouse((680, -226), 2, false), Some(Use::Person));
        events.observe(
            HookReading {
                hook: Hook::Keyboard,
                message: 0x0101,
                injected: true,
                lower_integrity_injected: true,
                extra_info: ExtraInfo::Other,
                point: None,
                tick: 6,
                at_ms: 7,
                late_ms: 3,
            },
            Some(Use::Person),
        );
        events.observe(
            HookReading {
                hook: Hook::Keyboard,
                message: 0x0101,
                injected: true,
                lower_integrity_injected: false,
                extra_info: ExtraInfo::OurTag,
                point: None,
                tick: 10,
                at_ms: 7,
                late_ms: 3,
            },
            Some(Use::MarkerEcho),
        );
        events.observe(
            HookReading {
                extra_info: ExtraInfo::Unset,
                ..mouse((680, -226), 12, false)
            },
            Some(Use::Person),
        );

        let lines: Vec<_> = events.lines(Some("heartbeat_echo"), false).collect();
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[0], "use=MouseEcho hook=Mouse message=0x0200 injected=true lower_integrity_injected=false dwExtraInfo=OurTag point_delta=None tick_delta_ms=None at_ms=7 late_ms=3 consumed_phase=None");
        assert_eq!(lines[1], "use=Person hook=Mouse message=0x0200 injected=false lower_integrity_injected=false dwExtraInfo=OurTag point_delta=Some((-2, 3)) tick_delta_ms=Some(2) at_ms=7 late_ms=3 consumed_phase=Some(\"heartbeat_echo\")");
        assert_eq!(lines[2], "use=Person hook=Keyboard message=0x0101 injected=true lower_integrity_injected=true dwExtraInfo=Other point_delta=None tick_delta_ms=Some(4) at_ms=7 late_ms=3 consumed_phase=None");
        assert_eq!(lines[4], "use=Person hook=Mouse message=0x0200 injected=false lower_integrity_injected=false dwExtraInfo=Unset point_delta=Some((0, 0)) tick_delta_ms=Some(2) at_ms=7 late_ms=3 consumed_phase=None");
    }

    #[test]
    fn desk_events_mark_a_provisional_move_only_after_heartbeat_resolution() {
        let mut events = HookEvents::new();
        events.observe(
            HookReading {
                hook: Hook::Mouse,
                message: 0x0200,
                injected: true,
                lower_integrity_injected: false,
                extra_info: ExtraInfo::Other,
                point: Some((100, 100)),
                tick: 1,
                at_ms: 7,
                late_ms: 3,
            },
            Some(Use::MouseEchoPending),
        );
        let line = events.lines(None, true).next().unwrap();
        assert!(line.starts_with("use=MouseEchoUntagged hook=Mouse"));
        let line = events.lines(Some("heartbeat_echo"), false).next().unwrap();
        assert!(line.starts_with("use=Person hook=Mouse"));
        assert!(line.ends_with("consumed_phase=Some(\"heartbeat_echo\")"));
    }
}
