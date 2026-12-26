use super::*;
use crate::foreground_window_number;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Instant;
use windows_sys::Win32::{
    Foundation::POINT, System::LibraryLoader::GetModuleHandleW, UI::WindowsAndMessaging::*,
};

static UNASSIGNED_UP: AtomicUsize = AtomicUsize::new(0);

unsafe extern "system" fn receiver(hwnd: HWND, message: u32, key: WPARAM, data: LPARAM) -> LRESULT {
    if (message, key) == (WM_KEYUP, 0xE8) {
        UNASSIGNED_UP.fetch_add(1, Ordering::Release);
    }
    // SAFETY: The default procedure receives the original system message.
    unsafe { DefWindowProcW(hwnd, message, key, data) }
}

struct Receiver(HWND);

impl Receiver {
    fn new() -> Self {
        let pointer = cursor_position();
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        let title: Vec<_> = "Cerebellum input observer fixture\0"
            .encode_utf16()
            .collect();
        // SAFETY: The buffers are nul-terminated; the receiver runs on the
        // thread owning the window, which also destroys it.
        unsafe {
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP | WS_VISIBLE,
                pointer.x.saturating_sub(110),
                pointer.y.saturating_sub(60),
                220,
                120,
                null_mut(),
                null_mut(),
                GetModuleHandleW(null_mut()),
                null_mut(),
            );
            assert!(!window.is_null());
            let owned = Self(window);
            assert_ne!(
                SetWindowLongPtrW(window, GWLP_WNDPROC, receiver as *const () as isize),
                0
            );
            assert_ne!(
                SetForegroundWindow(window),
                0,
                "foreground rights for the owned receiver"
            );
            assert_eq!(foreground_window_number(), Some(window as usize as u32));
            owned
        }
    }

    fn contains_client_point(&self, point: POINT) -> bool {
        let (Ok(x), Ok(y)) = (i16::try_from(point.x), i16::try_from(point.y)) else {
            return false;
        };
        let lparam = (u32::from(x as u16) | (u32::from(y as u16) << 16)) as i32 as isize;
        // SAFETY: Both calls use screen coordinates. WM_NCHITTEST reads no
        // borrowed memory and is sent only to our own window on this thread.
        unsafe {
            WindowFromPoint(point) == self.0
                && SendMessageW(self.0, WM_NCHITTEST, 0, lparam) == HTCLIENT as isize
        }
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        // SAFETY: We own this window on this thread.
        unsafe { DestroyWindow(self.0) };
    }
}

fn cursor_position() -> POINT {
    let mut position = POINT::default();
    // SAFETY: The system writes into this local POINT.
    assert_ne!(unsafe { GetCursorPos(&mut position) }, 0);
    position
}

struct RestorePointer(POINT);

impl Drop for RestorePointer {
    fn drop(&mut self) {
        let mut now = POINT::default();
        // SAFETY: These calls read or set the hosted fixture's desktop cursor.
        unsafe {
            if GetCursorPos(&mut now) != 0 && (now.x, now.y) != (self.0.x, self.0.y) {
                SetCursorPos(self.0.x, self.0.y);
            }
        }
    }
}

const MOUSE_CONTROL_TAG: usize = 0xC3B1_5A08;
// Hook shutdown does not join the pump. A retiring hook must not swallow the
// other fixture's probe after it acquires the desktop lock.
const PHYSICAL_MOVE_TAG: usize = 0xC3B1_5A0B;
// Five distinct batches so a delayed echo cannot satisfy the next attempt.
const ABSOLUTE_PROBE_TAGS: Range<usize> = 0xC3B1_5A10..0xC3B1_5A15;
const WAIT: Duration = Duration::from_secs(2);
// Keep this at the Windows observer's ECHO_MS in fronting/observer.rs.
const PROBE_BOUND: Duration = Duration::from_millis(30);

#[derive(Debug, PartialEq, Eq)]
enum Echo {
    ZeroMove,
    KeyboardMarker { tag: usize },
    AbsoluteMove { tag: usize, point: (i32, i32) },
}

fn echo(event: RawInputEvent) -> Option<Echo> {
    match event {
        RawInputEvent::Mouse {
            tag,
            message: WM_MOUSEMOVE,
            point,
            injected: true,
            ..
        } if ABSOLUTE_PROBE_TAGS.contains(&tag) => Some(Echo::AbsoluteMove { tag, point }),
        RawInputEvent::Mouse {
            tag: MOUSE_CONTROL_TAG,
            message: WM_MOUSEMOVE,
            injected: true,
            ..
        } => Some(Echo::ZeroMove),
        RawInputEvent::Keyboard {
            tag,
            key: 0xE8,
            up: true,
            injected: true,
            ..
        } if ABSOLUTE_PROBE_TAGS.contains(&tag) => Some(Echo::KeyboardMarker { tag }),
        _ => None,
    }
}

struct Observation {
    event: RawInputEvent,
    at: Instant,
}

fn report_observed(event: RawInputEvent) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    match event {
        RawInputEvent::Keyboard { tag, key, flags, up, injected, event_tick, .. } => writeln!(out,
            "S9 keyboard vk={key:#04x} flags={flags:#04x} up={up} injected={injected} time={event_tick} tag={tag:#x}"),
        RawInputEvent::Mouse { tag, message, flags, injected, event_tick, .. } => writeln!(out,
            "S9 mouse message={message:#06x} flags={flags:#04x} injected={injected} time={event_tick} tag={tag:#x}"),
        RawInputEvent::Foreground { event_tick } => writeln!(out, "S9 WinEvent foreground time={event_tick}"),
        RawInputEvent::Focus { event_tick, .. } => writeln!(out, "S9 WinEvent focus time={event_tick}"),
    }.unwrap();
}

fn wait_for_echoes(
    events: &mpsc::Receiver<Observation>,
    deadline: Instant,
    ready: impl Fn(&[(Echo, Instant)]) -> bool,
) -> Vec<(Echo, Instant)> {
    let mut echoes = Vec::new();
    let record = |echoes: &mut Vec<_>, observation: Observation| {
        report_observed(observation.event);
        echoes.extend(echo(observation.event).map(|echo| (echo, observation.at)));
    };
    loop {
        // Dispatch the receiver's own key messages while the hook thread
        // independently records low-level observations.
        let mut message = MSG::default();
        while Instant::now() < deadline
            // SAFETY: The message comes from this thread's own queue.
            && unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0
        {
            unsafe { DispatchMessageW(&message) };
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || ready(&echoes) {
            for observation in events.try_iter().take(128) {
                record(&mut echoes, observation);
            }
            return echoes;
        }
        match events.recv_timeout(remaining.min(Duration::from_millis(2))) {
            Ok(observation) => record(&mut echoes, observation),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return echoes,
        }
    }
}

#[test]
#[cfg_attr(
    target_arch = "aarch64",
    ignore = "manual: GitHub-hosted Windows Arm64 cannot acquire foreground for the owned fixture"
)]
fn github_hosted_absolute_mouse_probe_echoes_but_relative_zero_move_does_not() {
    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || std::env::var("RUNNER_ARCH").as_deref() != Ok("X64")
    {
        return;
    }
    crate::test_desktop::with_window_fixture(exercise_absolute_mouse_probe);
}

fn require_absolute_probe_echoes(window: &Receiver, events: &mpsc::Receiver<Observation>) {
    let hwnd = window.0 as usize as u32;
    let original = cursor_position();
    assert!(window.contains_client_point(original));
    let point = (original.x, original.y);
    let mut attempts = Vec::new();
    let mut observations = Vec::new();

    // The product refuses a missed probe. Only this fixture retries, so a
    // delayed callback on a shared runner does not decide the test by itself.
    for tag in ABSOLUTE_PROBE_TAGS {
        assert_eq!(foreground_window_number(), Some(hwnd));
        let before = cursor_position();
        assert_eq!((before.x, before.y), point, "the pointer must not drift");
        let start = Instant::now();
        let mouse = absolute_mouse_probe(point, crate::virtual_screen())
            .expect("cursor on virtual desktop");
        assert_eq!(
            post_input(
                tag,
                &[
                    mouse,
                    RawInputPost::VirtualKey {
                        key: 0xE8,
                        up: true,
                        extended: false
                    },
                ]
            ),
            2,
            "SendInput accepted the fixture probe batch"
        );
        let window = start..=start + PROBE_BOUND;
        let timely_pair = |echoes: &[(Echo, Instant)]| {
            let saw = |expected| {
                echoes
                    .iter()
                    .any(|(echo, at)| *echo == expected && window.contains(at))
            };
            saw(Echo::AbsoluteMove { tag, point }) && saw(Echo::KeyboardMarker { tag })
        };
        let probes = wait_for_echoes(events, *window.end(), timely_pair);
        let after = cursor_position();
        assert_eq!(
            (after.x, after.y),
            point,
            "the probe must leave the pointer still"
        );
        for (echo, _) in &probes {
            if let Echo::AbsoluteMove { point: echoed, .. } = echo {
                assert_eq!(*echoed, point, "the probe must echo at the original point");
            }
        }
        if timely_pair(&probes) {
            return;
        }
        attempts.push((tag, start));
        observations.extend(probes);
    }

    let timings: Vec<_> = attempts
        .into_iter()
        .map(|(tag, start)| {
            let echoes: Vec<_> = observations
                .iter()
                .filter_map(|(echo, at)| match echo {
                    Echo::AbsoluteMove { tag: seen, .. } | Echo::KeyboardMarker { tag: seen }
                        if *seen == tag =>
                    {
                        Some((echo, at.duration_since(start)))
                    }
                    _ => None,
                })
                .collect();
            (tag, echoes)
        })
        .collect();
    panic!(
        "no absolute mouse and keyboard probe pair echoed within {PROBE_BOUND:?}; \
         all attempts (tag, echoes with callback delays): {timings:#?}"
    );
}

fn exercise_absolute_mouse_probe() {
    use std::io::Write;
    assert_eq!(crate::input_desktop_name().as_deref().unwrap(), "Default");
    let window = Receiver::new();
    let (report, events) = mpsc::sync_channel(128);
    let overflow = Arc::new(AtomicBool::new(false));
    let overflow_on_pump = Arc::clone(&overflow);
    let _hooks = InputHooks::start(
        Some(std::process::id()),
        Duration::from_secs(1),
        move |event| {
            // Timestamp the callback, not the later read from the test thread.
            let observation = Observation {
                event,
                at: Instant::now(),
            };
            if report.try_send(observation).is_err() {
                overflow_on_pump.store(true, Ordering::Release);
            }
            echo(event).is_some()
        },
    )
    .expect("pump ready with keyboard, mouse and WinEvent hooks installed");
    writeln!(
        std::io::stdout().lock(),
        "Windows hooks ready; starting absolute mouse and keyboard probes"
    )
    .unwrap();
    require_absolute_probe_echoes(&window, &events);

    // GitHub Actions run 46120211536 saw no callback for the original
    // zero-distance probe. Keep it as a separately tagged control so a future
    // Windows image delivering it within 30 ms is noticed.
    let control_cutoff = Instant::now() + PROBE_BOUND;
    assert_eq!(
        post_input(
            MOUSE_CONTROL_TAG,
            &[RawInputPost::RelativeMouseMove { x: 0, y: 0 }]
        ),
        1
    );
    let control = wait_for_echoes(&events, control_cutoff, |_| false);
    writeln!(
        std::io::stdout().lock(),
        "Relative zero-distance control echoes: {control:?}"
    )
    .unwrap();
    assert!(!control.iter().any(|(echo, at)| *echo == Echo::ZeroMove && *at <= control_cutoff),
        "the Windows zero-distance move now echoes within {PROBE_BOUND:?}; review the production probe: {control:?}");
    assert!(
        !overflow.load(Ordering::Acquire),
        "hook diagnostic queue overflowed"
    );
    assert_eq!(
        UNASSIGNED_UP.load(Ordering::Acquire),
        0,
        "no keyboard marker should reach the owned receiver"
    );
}

#[test]
fn github_hosted_absolute_move_reports_the_owned_physical_point() {
    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        || std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
        || std::env::var("RUNNER_ARCH").as_deref() != Ok("X64")
    {
        return;
    }
    crate::test_desktop::with_window_fixture(exercise_absolute_move);
}

fn exercise_absolute_move() {
    assert_eq!(crate::input_desktop_name().unwrap(), "Default");
    let window = Receiver::new();
    let hwnd = window.0 as usize as u32;
    let original = cursor_position();
    let target = POINT {
        x: original.x + 1,
        y: original.y,
    };
    assert!(window.contains_client_point(target));
    assert_eq!(
        crate::window_at_point((target.x, target.y)).and_then(crate::root_window_number),
        Some(hwnd)
    );
    let [left, top, width, height] = crate::virtual_screen();
    let absolute = |pixel: i32, origin: i32, extent: i32| {
        let offset = i64::from(pixel) - i64::from(origin);
        u16::try_from((2 * offset + 1) * 65_536 / (2 * i64::from(extent))).unwrap()
    };
    let (report, events) = mpsc::sync_channel(1);
    let _hooks = InputHooks::start(None, WAIT, move |event| {
        if let RawInputEvent::Mouse {
            tag: PHYSICAL_MOVE_TAG,
            message: WM_MOUSEMOVE,
            point,
            injected: true,
            ..
        } = event
        {
            let _ = report.try_send(point);
            true
        } else {
            false
        }
    })
    .expect("hosted desktop input hooks");
    let restore = RestorePointer(original);
    assert_eq!(foreground_window_number(), Some(hwnd));
    assert_eq!(
        post_input(
            PHYSICAL_MOVE_TAG,
            &[RawInputPost::AbsoluteMouseMove {
                x: absolute(target.x, left, width),
                y: absolute(target.y, top, height),
            }]
        ),
        1
    );
    assert_eq!(
        events
            .recv_timeout(WAIT)
            .expect("absolute pointer hook echo"),
        (target.x, target.y)
    );
    let after = cursor_position();
    assert_eq!(
        (after.x, after.y),
        (original.x, original.y),
        "the hook should swallow the test move"
    );
    drop(restore);
}
