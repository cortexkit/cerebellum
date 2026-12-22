//! Hosted measurement of the Raw Input sink's own cost per packet.
//!
//! Starts the real sink, injects keyboard and mouse input both with and
//! without this process's private tag, plus heartbeat marker releases, then
//! prints how long the sink spent on each packet. The durations come from
//! performance-counter readings the sink takes inside its `WM_INPUT` handler,
//! not from timing around it. Output is only counts and durations: never a
//! tag, a key or a pointer position.
//!
//! The injected input types nothing and leaves the pointer where it was: key
//! releases of an unassigned virtual key, and one-pixel pointer steps that
//! alternate direction. It still goes to whatever window is in front, so this
//! refuses to run without `CK_DESK_PROBE_APPROVED=1`.
#![forbid(unsafe_code)]

const DEFAULT_ROUNDS: usize = 500;

#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
fn main() -> std::process::ExitCode {
    if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some(std::ffi::OsStr::new("1")) {
        println!("not run: CK_DESK_PROBE_APPROVED=1 is required");
        return std::process::ExitCode::from(2);
    }
    let rounds = match std::env::args()
        .nth(1)
        .map(|rounds| rounds.parse::<usize>())
    {
        None => DEFAULT_ROUNDS,
        Some(Ok(rounds)) if (1..=3_000).contains(&rounds) => rounds,
        Some(_) => {
            println!("usage: windows_raw_input_sink_cost [rounds from 1 to 3000]");
            return std::process::ExitCode::from(2);
        }
    };
    cost::run(rounds)
}

#[cfg(not(all(windows, feature = "desk-probe", debug_assertions)))]
fn main() -> std::process::ExitCode {
    let _ = DEFAULT_ROUNDS;
    println!(
        "not run: this measurement needs Windows and --features desk-probe in a build with debug assertions"
    );
    std::process::ExitCode::from(2)
}

#[cfg(all(windows, feature = "desk-probe", debug_assertions))]
mod cost {
    use cerebellum_windows::{
        current_process_token_facts, performance_frequency, post_input, RawInputKeys, RawInputPost,
        RawInputSink, SampledPacket, SinkSample,
    };
    use std::collections::BTreeMap;
    use std::hash::{BuildHasher, RandomState};
    use std::process::ExitCode;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    const MARKER_KEY: u16 = 0xE8;
    /// Unassigned in the Windows virtual-key table, so its release types nothing.
    const QUIET_KEY: u16 = 0x97;
    const ECHO_EVERY: usize = 25;
    const ECHO_WAIT: Duration = Duration::from_millis(50);
    static ACTIVE_MARKER: AtomicU32 = AtomicU32::new(0);

    type Group = (&'static str, &'static str);

    fn group(mouse: bool, packet: SampledPacket) -> Group {
        let device = if mouse { "mouse" } else { "keyboard" };
        let packet = match packet {
            SampledPacket::Ours => "tagged",
            SampledPacket::Untagged => "untagged",
            SampledPacket::Echo => "marker_echo",
            SampledPacket::Unread => "unread",
        };
        (device, packet)
    }

    struct Spread {
        count: usize,
        p50: f64,
        p95: f64,
        max: f64,
    }

    fn spread(mut ticks: Vec<u32>, frequency: u64) -> Spread {
        ticks.sort_unstable();
        let micros = |ticks: u32| f64::from(ticks) * 1e6 / frequency as f64;
        let rank = |share: usize| {
            ticks
                .len()
                .checked_sub(1)
                .map_or(0.0, |last| micros(ticks[last * share / 100]))
        };
        Spread {
            count: ticks.len(),
            p50: rank(50),
            p95: rank(95),
            max: rank(100),
        }
    }

    fn line(name: &str, samples: &[&SinkSample], frequency: u64) {
        let handled = spread(samples.iter().map(|s| s.handled_ticks).collect(), frequency);
        let read = spread(samples.iter().map(|s| s.read_ticks).collect(), frequency);
        println!(
            "sink_cost {name} packets={} handled_p50_us={:.3} handled_p95_us={:.3} handled_max_us={:.3} read_p50_us={:.3} read_p95_us={:.3} read_max_us={:.3}",
            handled.count, handled.p50, handled.p95, handled.max, read.p50, read.p95, read.max
        );
    }

    fn next_marker(serial: &mut u32, private: u32) -> u32 {
        loop {
            *serial = serial.wrapping_add(1);
            let marker = 0x4000_0000 | *serial;
            if marker != private {
                return marker;
            }
        }
    }

    pub fn run(rounds: usize) -> ExitCode {
        let frequency = performance_frequency();
        let private = RandomState::new().hash_one(std::process::id()) as u32 | 1;
        let keys = RawInputKeys {
            marker: MARKER_KEY,
            private_tag: private,
            active_marker: &ACTIVE_MARKER,
        };
        let Ok(sink) = RawInputSink::start(keys, Duration::from_secs(2)) else {
            println!("sink_cost setup=failed");
            return ExitCode::from(3);
        };
        let own = current_process_token_facts();
        println!(
            "sink_cost setup=ready rounds={rounds} counter_hz={frequency} own_integrity_rid={} own_elevated={}",
            own.map_or("unreadable".into(), |facts| format!("{:#x}", facts.integrity_rid)),
            own.map_or("unreadable".into(), |facts| facts.elevated.to_string()),
        );
        let mut sent: BTreeMap<Group, usize> = BTreeMap::new();
        let mut serial = 0;
        let (mut echoes_posted, mut echoes_seen) = (0, 0);
        sink.arm_meter();
        for round in 0..rounds {
            let step = if round % 2 == 0 { 1 } else { -1 };
            for (tag, packet) in [(0, "untagged"), (private as usize, "tagged")] {
                let key = RawInputPost::VirtualKey {
                    key: QUIET_KEY,
                    up: true,
                    extended: false,
                };
                *sent.entry(("keyboard", packet)).or_default() += post_input(tag, &[key]);
                let pointer = RawInputPost::RelativeMouseMove { x: step, y: 0 };
                *sent.entry(("mouse", packet)).or_default() += post_input(tag, &[pointer]);
            }
            if round % ECHO_EVERY == 0 {
                let marker = next_marker(&mut serial, private);
                ACTIVE_MARKER.store(marker, Ordering::Release);
                let release = RawInputPost::VirtualKey {
                    key: MARKER_KEY,
                    up: true,
                    extended: false,
                };
                if post_input(marker as usize, &[release]) == 1 {
                    echoes_posted += 1;
                    let posted = Instant::now();
                    while posted.elapsed() < ECHO_WAIT {
                        if sink.echo_tick(marker).is_some() {
                            echoes_seen += 1;
                            break;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                ACTIVE_MARKER.store(0, Ordering::Release);
            }
            // Pace the input so the sink's queue never backs up behind it.
            thread::sleep(Duration::from_millis(1));
        }
        thread::sleep(Duration::from_millis(500));
        let meter = sink.take_meter();
        let readings = sink.readings();
        for ((device, packet), count) in &sent {
            println!("sink_cost sent {device}_{packet}={count}");
        }
        println!("sink_cost sent marker_echo={echoes_posted} echoed={echoes_seen}");
        let mut groups: BTreeMap<Group, Vec<&SinkSample>> = BTreeMap::new();
        for sample in &meter.samples {
            groups
                .entry(group(sample.mouse, sample.packet))
                .or_default()
                .push(sample);
        }
        for ((device, packet), samples) in &groups {
            line(&format!("{device}_{packet}"), samples, frequency);
        }
        let read: Vec<&SinkSample> = meter
            .samples
            .iter()
            .filter(|sample| sample.packet != SampledPacket::Unread)
            .collect();
        line("all", &read, frequency);
        println!(
            "sink_cost readings read_failures={} overflowed={} desktop_switches={} session_changes={} foreground_unreadable={} foreground_above_medium={} foreground_above_high={}",
            readings.read_failures,
            meter.overflowed,
            readings.desktop_switches,
            readings.session_changes,
            readings.foreground_unreadable,
            readings.foreground_above_medium,
            readings.foreground_above_high,
        );
        let every_kind_seen = [
            ("keyboard", "untagged"),
            ("keyboard", "tagged"),
            ("mouse", "untagged"),
            ("mouse", "tagged"),
        ]
        .iter()
        .all(|kind| groups.get(kind).is_some_and(|samples| !samples.is_empty()));
        let complete = every_kind_seen && echoes_seen > 0 && readings.read_failures == 0;
        println!("sink_cost complete={complete}");
        if complete {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        }
    }
}
