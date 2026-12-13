//! Opt-in, file-free measurement of background Raw Input delivery on Windows.
#![forbid(unsafe_code)]

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some(std::ffi::OsStr::new("1")) {
        println!("not run: CK_DESK_PROBE_APPROVED=1 is required");
        return std::process::ExitCode::from(2);
    }
    probe::run()
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    println!("this probe runs only on Windows");
    std::process::ExitCode::from(2)
}

#[cfg(windows)]
mod probe {
    use cerebellum_windows::raw_input_probe::{
        foreground_focus, window_at_pixel, Capture, ExtraInfo, Packet, RawInputPump, SetupError,
    };
    use cerebellum_windows::{
        absolute_mouse_probe, cursor_position, gui_thread_capture, post_input,
        set_process_per_monitor_v2, virtual_screen, RawInputPost,
    };
    use std::collections::{hash_map::RandomState, BTreeMap};
    use std::hash::BuildHasher;
    use std::io;
    use std::process::{self, Command, ExitCode, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    const IDLE: Duration = Duration::from_secs(3);
    const TAGGED_SLICE: Duration = Duration::from_millis(1100);
    const CHILD_PHASE: Duration = Duration::from_secs(3);
    const CHILD_ARG: &str = "--untagged-child";
    const POSTED_BASE: u8 = 10;
    const NO_FOCUS: u8 = 20;
    const NO_CURSOR: u8 = 21;
    const NO_MOUSE_TARGET: u8 = 22;
    const CURSOR_UNAVAILABLE: &str = "cursor pixel unavailable";
    const MOUSE_OUTSIDE: &str = "mouse movement would not route to the probe window";
    // The Windows input listener's heartbeat uses an unassigned key release
    // to send a marker without typing.
    const MARKER: RawInputPost = RawInputPost::VirtualKey {
        key: 0xE8,
        up: true,
        extended: false,
    };

    #[derive(Clone, Copy)]
    struct Target {
        hwnd: usize,
        pid: u32,
    }

    impl Target {
        fn focused(self) -> bool {
            foreground_focus(self.hwnd, self.pid)
        }
    }

    enum Post {
        None,
        Count { accepted: usize, attempted: usize },
        NotMeasured(&'static str),
    }

    impl std::fmt::Display for Post {
        fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::None => out.write_str("none"),
                Self::Count {
                    accepted,
                    attempted,
                } => write!(out, "accepted {accepted}/{attempted}"),
                Self::NotMeasured(reason) => write!(out, "not measured ({reason})"),
            }
        }
    }

    struct Interval {
        name: &'static str,
        start: Instant,
        end: Instant,
        post: Post,
    }

    fn measure(
        name: &'static str,
        span: Duration,
        inject: impl FnOnce(Instant) -> Post,
    ) -> Interval {
        let start = Instant::now();
        let deadline = start + span;
        let post = inject(deadline);
        thread::sleep(deadline.saturating_duration_since(Instant::now()));
        Interval {
            name,
            start,
            end: Instant::now(),
            post,
        }
    }

    fn send(
        target: Option<Target>,
        tag: usize,
        events: &[RawInputPost],
        mouse_pixel: Option<(i32, i32)>,
    ) -> Post {
        let Some(target) = target.filter(|target| target.focused()) else {
            return Post::NotMeasured("probe window not foreground and focused");
        };
        if let Some(pixel) = mouse_pixel {
            if window_at_pixel(pixel) != Some(target.hwnd)
                || !matches!(gui_thread_capture(0), Ok(None))
                || cursor_position().ok() != Some(pixel)
            {
                return Post::NotMeasured(MOUSE_OUTSIDE);
            }
        }
        if !target.focused() {
            return Post::NotMeasured("probe window not foreground and focused");
        }
        let accepted = post_input(tag, events);
        Post::Count {
            accepted,
            attempted: events.len(),
        }
    }

    fn heartbeat(target: Option<Target>, tag: usize) -> Post {
        if !target.is_some_and(Target::focused) {
            return Post::NotMeasured("probe window not foreground and focused");
        }
        let Ok(pixel) = cursor_position() else {
            return Post::NotMeasured(CURSOR_UNAVAILABLE);
        };
        let Some(movement) = absolute_mouse_probe(pixel, virtual_screen()) else {
            return Post::NotMeasured(CURSOR_UNAVAILABLE);
        };
        send(target, tag, &[movement, MARKER], Some(pixel))
    }

    fn child(target: Option<Target>, deadline: Instant) -> Post {
        let Some(target) = target.filter(|target| target.focused()) else {
            return Post::NotMeasured("probe window not foreground and focused");
        };
        let Ok(image) = std::env::current_exe() else {
            return Post::NotMeasured("could not find this executable");
        };
        // Launch exactly this image. Completion and any timeout cleanup use
        // the returned process handle, never a PID found by name.
        let mut process = match Command::new(image)
            .arg(CHILD_ARG)
            .arg(target.hwnd.to_string())
            .arg(target.pid.to_string())
            .stdin(Stdio::null())
            .spawn()
        {
            Ok(process) => process,
            Err(error) => {
                println!("child launch: {error}");
                return Post::NotMeasured("could not launch this executable");
            }
        };
        // Leave part of the interval for delivery after the child's batch.
        let child_deadline = deadline - Duration::from_millis(300);
        loop {
            match process.try_wait() {
                Ok(Some(status)) => {
                    return match status.code().and_then(|code| u8::try_from(code).ok()) {
                        Some(code @ POSTED_BASE..=12) => Post::Count {
                            accepted: usize::from(code - POSTED_BASE),
                            attempted: 2,
                        },
                        Some(NO_FOCUS) => Post::NotMeasured(
                            "child did not see the probe window foreground and focused",
                        ),
                        Some(NO_CURSOR) => Post::NotMeasured("child could not read cursor pixel"),
                        Some(NO_MOUSE_TARGET) => Post::NotMeasured(MOUSE_OUTSIDE),
                        _ => Post::NotMeasured("unexpected child exit"),
                    };
                }
                Ok(None) if Instant::now() < child_deadline => {
                    thread::sleep(Duration::from_millis(15))
                }
                _ => {
                    let _ = process.kill();
                    let _ = process.wait();
                    return Post::NotMeasured("child did not report within the observation window");
                }
            }
        }
    }

    fn child_main(hwnd: &str, pid: &str) -> ExitCode {
        let (Ok(hwnd), Ok(pid)) = (hwnd.parse(), pid.parse()) else {
            return ExitCode::from(2);
        };
        let code = match heartbeat(Some(Target { hwnd, pid }), 0) {
            Post::Count { accepted, .. } => POSTED_BASE + accepted as u8,
            Post::NotMeasured(CURSOR_UNAVAILABLE) => NO_CURSOR,
            Post::NotMeasured(MOUSE_OUTSIDE) => NO_MOUSE_TARGET,
            _ => NO_FOCUS,
        };
        ExitCode::from(code)
    }

    fn setup_result(label: &str, result: Result<(), &SetupError>) {
        match result {
            Ok(()) => println!("{label}: OK"),
            Err(error) => println!(
                "{label}: {} failed; GetLastError={:?}; {}",
                error.operation,
                error.error.raw_os_error(),
                error.error,
            ),
        }
    }

    #[derive(Default)]
    struct Group {
        count: usize,
        first: Duration,
        last: Duration,
    }

    fn report(intervals: &[Interval], capture: &Capture) {
        println!("phase/slice        span-ms   key mouse private unmatched  send");
        let mut detail = Vec::new();
        let mut in_phase = 0;
        for interval in intervals {
            let mut keys = 0;
            let mut mice = 0;
            let mut private = 0;
            let mut groups = BTreeMap::<_, Group>::new();
            for sample in capture.samples.iter().filter(|sample| {
                interval.start <= sample.timestamp && sample.timestamp < interval.end
            }) {
                match sample.packet {
                    Packet::Keyboard { .. } => keys += 1,
                    Packet::Mouse { .. } => mice += 1,
                }
                if sample.extra == ExtraInfo::PrivateTag {
                    private += 1;
                }
                let group = groups
                    .entry((sample.packet, sample.has_device, sample.extra))
                    .or_default();
                let time = sample.timestamp.duration_since(interval.start);
                if group.count == 0 {
                    group.first = time;
                }
                group.last = time;
                group.count += 1;
            }
            in_phase += keys + mice;
            println!(
                "{:<18} {:>7} {:>5} {:>5} {:>7} {:>9}  {}",
                interval.name,
                interval.end.duration_since(interval.start).as_millis(),
                keys,
                mice,
                private,
                keys + mice - private,
                interval.post,
            );
            detail.push((interval.name, groups));
        }

        println!("counts by phase/slice, kind, hDevice, tag class and flags (first..last milliseconds within slice):");
        for (name, groups) in detail {
            for ((packet, has_device, extra), group) in groups {
                let kind = match packet {
                    Packet::Keyboard { flags } => {
                        let edge = if flags & 1 == 0 { "down" } else { "up" };
                        format!("key {edge} flags={flags:#06x}")
                    }
                    Packet::Mouse {
                        flags,
                        button_flags,
                        zero_delta,
                    } => {
                        let mode = if flags & 1 == 0 {
                            "relative"
                        } else {
                            "absolute"
                        };
                        format!("mouse {mode} flags={flags:#06x} button-flags={button_flags:#06x} zero-delta={zero_delta}")
                    }
                };
                let device = if has_device { "nonzero" } else { "zero" };
                println!(
                    "  {name}  hDevice={device} extra={extra:?}  {kind}  count={}  t={:.3}..{:.3}",
                    group.count,
                    group.first.as_secs_f64() * 1_000.0,
                    group.last.as_secs_f64() * 1_000.0
                );
            }
        }

        println!("unmatched = no private tag; can include our own packets if Windows dropped the tag, or the untagged child");
        println!(
            "WM_INPUT: messages={} outside-phase={} read-errors={} overflow={}",
            capture.message_count,
            capture.samples.len() - in_phase,
            capture.read_errors,
            capture.overflow
        );
        if let Some(error) = &capture.first_read_error {
            println!("first read error: {error}");
        }
        if capture.message_count > 0 {
            println!(
                "WM_INPUT handling (us): mean={:.3} max={:.3} first-sample={}",
                capture.handling_total.as_secs_f64() * 1_000_000.0 / capture.message_count as f64,
                capture.handling_max.as_secs_f64() * 1_000_000.0,
                capture.samples.first().map_or_else(
                    || "n/a".into(),
                    |sample| format!("{:.3}", sample.handling.as_secs_f64() * 1_000_000.0)
                ),
            );
        } else {
            println!("WM_INPUT handling: not measured (no messages)");
        }
    }

    fn parent() -> io::Result<()> {
        // Raw extra information is 32 bits even though SendInput accepts a
        // pointer-sized value. Sample a nonzero tag that fits both fields.
        let private_tag = RandomState::new().hash_one(process::id()) as u32 | 0x8000_0000;
        println!(
            "Windows Raw Input probe ({}) — per-message GetRawInputData, not GetRawInputBuffer",
            std::env::consts::ARCH
        );
        let (pump, setup) = RawInputPump::start(private_tag)?;
        setup_result("message-only sink", setup.message_only.as_ref().map(|_| ()));
        if let Some(result) = &setup.hidden_top_level {
            setup_result("hidden top-level sink", result.as_ref().map(|_| ()));
        }
        let target = match setup.focus_window {
            Some(Ok(hwnd)) => Some(Target {
                hwnd,
                pid: process::id(),
            }),
            Some(Err(error)) => {
                setup_result("blank focus window", Err(&error));
                None
            }
            None => {
                pump.finish()?;
                println!("all phases not measured (no sink registered)");
                return Ok(());
            }
        };
        let tag = private_tag as usize;
        let intervals = [
            measure("a idle", IDLE, |_| Post::None),
            measure("b tagged heartbeat", TAGGED_SLICE, |_| {
                heartbeat(target, tag)
            }),
            measure("b tagged relative", TAGGED_SLICE, |_| {
                let Ok(pixel) = cursor_position() else {
                    return Post::NotMeasured(CURSOR_UNAVAILABLE);
                };
                send(
                    target,
                    tag,
                    &[RawInputPost::RelativeMouseMove { x: 0, y: 0 }],
                    Some(pixel),
                )
            }),
            measure("b tagged key only", TAGGED_SLICE, |_| {
                send(target, tag, &[MARKER], None)
            }),
            measure("c untagged child", CHILD_PHASE, |deadline| {
                child(target, deadline)
            }),
        ];
        report(&intervals, &pump.finish()?);
        Ok(())
    }

    pub fn run() -> ExitCode {
        // The parent and child must interpret sampled virtual-screen pixels
        // the same way, including on scaled and mixed-DPI displays.
        set_process_per_monitor_v2();
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        if let [mode, hwnd, pid] = args.as_slice() {
            if mode == CHILD_ARG {
                if let (Some(hwnd), Some(pid)) = (hwnd.to_str(), pid.to_str()) {
                    return child_main(hwnd, pid);
                }
            }
        }
        if !args.is_empty() {
            println!("usage: windows_raw_input_probe.exe");
            return ExitCode::from(2);
        }
        match parent() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                println!("probe error: {error}");
                ExitCode::FAILURE
            }
        }
    }
}
