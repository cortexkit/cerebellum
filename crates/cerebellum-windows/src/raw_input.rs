//! Background Raw Input and desktop/session notifications from one message pump.
//!
//! The pump thread only records. Each `WM_INPUT` packet is copied onto the
//! stack, sorted by its extra-information tag, and stored as a
//! `QueryPerformanceCounter` tick or a counter in atomics. Callers read those
//! atomics when an action asks whether the person touched anything. The one
//! thing that it reports by itself is a change of the desktop or of the window
//! in front, for a caller that waits for one.
//!
//! Only keyboards and mice are registered. Touch and pen contacts arrive here
//! only when Windows turns them into mouse input, which it doesn't do for an
//! app that handles them itself, and text from the touch keyboard may not
//! arrive at all. Windows' own last-input time does move on a touch that gives no
//! packet here, so callers compare it with these readings.

#[cfg(all(feature = "desk-probe", debug_assertions))]
mod meter;
mod readings;

#[cfg(all(feature = "desk-probe", debug_assertions))]
pub use meter::{SampledPacket, SinkMeterReading, SinkSample};
use readings::{sided_key, sort_packet, READINGS, RI_KEY_BREAK};
pub use readings::{RawInputKeys, RawInputReadings};

use std::cell::OnceCell;
use std::io;
use std::mem::{offset_of, size_of, MaybeUninit};
use std::ptr::{addr_of, null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows_sys::core::w;
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, WAIT_OBJECT_0, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        RemoteDesktop::{WTSRegisterSessionNotification, WTSUnRegisterSessionNotification},
        Threading::{CreateEventW, SetEvent, INFINITE},
    },
    UI::{
        Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
        Input::{
            GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE,
            RAWINPUTHEADER, RAWKEYBOARD, RAWMOUSE, RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT,
            RIM_TYPEKEYBOARD, RIM_TYPEMOUSE,
        },
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
            GetWindowThreadProcessId, MsgWaitForMultipleObjectsEx, PeekMessageW, RegisterClassW,
            UnregisterClassW, EVENT_SYSTEM_DESKTOPSWITCH, EVENT_SYSTEM_FOREGROUND, HWND_MESSAGE,
            MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, WINEVENT_OUTOFCONTEXT, WM_INPUT,
            WM_KEYDOWN, WM_KEYUP, WM_QUIT, WM_WTSSESSION_CHANGE, WNDCLASSW,
        },
    },
};

// windows-sys exposes these only behind a feature this crate does not enable.
// Both live in kernel32, which every Windows program already links.
#[link(name = "kernel32")]
extern "system" {
    fn QueryPerformanceCounter(count: *mut i64) -> i32;
    fn QueryPerformanceFrequency(frequency: *mut i64) -> i32;
}

/// Read the performance counter the pump stamps on every packet.
///
/// This is the clock behind `std::time::Instant` on Windows (the standard
/// library documents `QueryPerformanceCounter` as its source there), so a
/// tick can be placed on the same timeline as an `Instant`. Microsoft's
/// "Acquiring high-resolution time stamps" answers "Is the performance
/// counter monotonic (non-decreasing)?" with "Yes. QPC does not go
/// backward.", with one frequency fixed at boot for every processor. Where
/// the processor's timestamp counter backs it, a read needs no kernel
/// transition. The message time from `GetMessageTime` is instead a
/// `GetTickCount` value with 10-16 ms steps that wraps every 49.7 days.
pub fn performance_counter() -> u64 {
    let mut count = 0;
    // SAFETY: The pointer refers to one writable i64. The call cannot fail on
    // Windows XP or later.
    unsafe { QueryPerformanceCounter(&mut count) };
    count.max(0) as u64
}

/// Ticks per second of [`performance_counter`]; fixed at boot.
pub fn performance_frequency() -> u64 {
    let mut frequency = 0;
    // SAFETY: The pointer refers to one writable i64. The call cannot fail on
    // Windows XP or later.
    unsafe { QueryPerformanceFrequency(&mut frequency) };
    frequency.max(0) as u64
}

/// The fields one packet is sorted by.
struct PacketFacts {
    extra: u32,
    marker_release: bool,
    /// Only the attended meter reports whether a packet came from a mouse.
    #[cfg_attr(not(all(feature = "desk-probe", debug_assertions)), allow(dead_code))]
    mouse: bool,
    /// False outside an attended watch.
    probe_key_down: bool,
    /// The key a keyboard packet moved, and whether it went up. It is used
    /// only to know which keys are down right now.
    key: Option<(u8, bool)>,
}

#[derive(Clone, Copy)]
struct MarkerKeys {
    keys: RawInputKeys,
    attended_press: Option<u16>,
}

/// What the pump runs after the session's lock state, the input desktop or the
/// window in front changed. It runs on the thread that hears the person's
/// input, so it may only wake someone.
pub type DesktopNotice = Box<dyn Fn() + Send>;

thread_local! {
    static KEYS: OnceCell<MarkerKeys> = const { OnceCell::new() };
    static DESKTOP_NOTICE: OnceCell<DesktopNotice> = const { OnceCell::new() };
}

fn report_desktop_change() {
    DESKTOP_NOTICE.with(|slot| {
        if let Some(notice) = slot.get() {
            notice();
        }
    });
}

static REGISTERED: AtomicBool = AtomicBool::new(false);

/// `GetTickCount` when the sink last received keyboard or mouse input that this
/// process didn't tag as its own, or `None` if it has received none.
pub fn last_raw_input_tick() -> Option<u32> {
    READINGS.last_untagged_ms()
}

/// Whether the last keyboard packet for the virtual key `key` that this process
/// didn't tag as its own was a press. Shift, Ctrl and Alt are asked for by
/// side. False when packets may have been missed since.
pub fn raw_input_key_down(key: u8) -> bool {
    READINGS.untagged_key_down(key)
}

/// The number of the session's last unlock since the sink started, or `None`
/// if there was none, or if a key was pressed since, by anyone, or could have
/// been without this sink hearing it.
pub fn raw_input_unlock_without_press() -> Option<u64> {
    READINGS.unlock_without_press()
}

/// Owns the sole per-process mouse and keyboard Raw Input registration.
pub struct RawInputSink {
    stop: Arc<Stop>,
    thread: JoinHandle<()>,
}

impl RawInputSink {
    pub fn start(keys: RawInputKeys, wait: Duration) -> io::Result<Self> {
        Self::start_with_notice(keys, Box::new(|| {}), wait)
    }

    pub fn start_with_notice(
        keys: RawInputKeys,
        notice: DesktopNotice,
        wait: Duration,
    ) -> io::Result<Self> {
        Self::start_with_keys(
            MarkerKeys {
                keys,
                attended_press: None,
            },
            notice,
            wait,
        )
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    #[doc(hidden)]
    pub fn start_attended(keys: RawInputKeys, probe_key: u16, wait: Duration) -> io::Result<Self> {
        Self::start_with_keys(
            MarkerKeys {
                keys,
                attended_press: Some(probe_key),
            },
            Box::new(|| {}),
            wait,
        )
    }

    fn start_with_keys(
        keys: MarkerKeys,
        notice: DesktopNotice,
        wait: Duration,
    ) -> io::Result<Self> {
        if REGISTERED.swap(true, Ordering::AcqRel) {
            return Err(io::Error::other("Raw Input sink already exists"));
        }
        let slot = Slot;
        // The previous sink's pump has exited (it released REGISTERED), so no
        // thread writes these while they are cleared.
        READINGS.reset();
        // SAFETY: Null attributes and name create a private event owned by the sink.
        let event = unsafe { CreateEventW(null(), 1, 0, null()) } as usize;
        if event == 0 {
            return Err(io::Error::last_os_error());
        }
        let stop = Arc::new(Stop(event));
        let stopping = Arc::clone(&stop);
        let (ready, started) = mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("windows-raw-input".into())
            .spawn(move || {
                let _slot = slot;
                if subc_os::protect_current_thread().is_err() {
                    let _ = ready.send(Err(io::Error::other("could not protect Raw Input thread")));
                    return;
                }
                KEYS.with(|slot| {
                    let _ = slot.set(keys);
                });
                DESKTOP_NOTICE.with(|slot| {
                    let _ = slot.set(notice);
                });
                match Registration::start() {
                    Ok(_registration) => {
                        if ready.send(Ok(())).is_ok() {
                            pump(stopping.handle());
                        }
                    }
                    Err(error) => {
                        let _ = ready.send(Err(error));
                    }
                }
            })?;
        let sink = Self { stop, thread };
        started.recv_timeout(wait).map_err(io::Error::other)??;
        Ok(sink)
    }

    pub fn running(&self) -> bool {
        !self.thread.is_finished()
    }

    /// Copy the pump's counters and newest untagged-input tick.
    pub fn readings(&self) -> RawInputReadings {
        READINGS.snapshot()
    }

    /// The tick at which the pump received `marker`'s heartbeat echo, if that
    /// echo is the newest one it recorded.
    pub fn echo_tick(&self, marker: u32) -> Option<u64> {
        READINGS.echo_tick(marker)
    }

    /// Start timing every `WM_INPUT` inside the pump, discarding earlier samples.
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    #[doc(hidden)]
    pub fn arm_meter(&self) {
        meter::arm();
    }

    /// Stop timing and return the samples taken since [`Self::arm_meter`].
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    #[doc(hidden)]
    pub fn take_meter(&self) -> SinkMeterReading {
        meter::take()
    }
}

const CLASS: windows_sys::core::PCWSTR = w!("CortexKit.RawInputSink");

struct Registration {
    instance: windows_sys::Win32::Foundation::HINSTANCE,
    window: HWND,
    input: bool,
    session: bool,
    desktop: HWINEVENTHOOK,
    foreground: HWINEVENTHOOK,
}

impl Registration {
    fn start() -> io::Result<Self> {
        // SAFETY: Null requests this executable's loaded module handle.
        let instance = unsafe { GetModuleHandleW(null()) };
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: CLASS,
            ..Default::default()
        };
        // SAFETY: The class has a valid procedure and a static terminated name.
        if instance.is_null() || unsafe { RegisterClassW(&class) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut registration = Self {
            instance,
            window: null_mut(),
            input: false,
            session: false,
            desktop: null_mut(),
            foreground: null_mut(),
        };
        // SAFETY: The registered class and empty window name are terminated. This
        // creates a window on this thread without showing or activating it.
        registration.window = unsafe {
            CreateWindowExW(
                0,
                CLASS,
                w!(""),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                instance,
                null(),
            )
        };
        if registration.window.is_null() {
            return Err(io::Error::last_os_error());
        }
        devices(registration.window, RIDEV_INPUTSINK)?;
        registration.input = true;
        // SAFETY: Register notifications for this session (flag 0) on our live window.
        if unsafe { WTSRegisterSessionNotification(registration.window, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        registration.session = true;
        // SAFETY: The out-of-context callback is delivered on this pumping thread.
        registration.desktop = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_DESKTOPSWITCH,
                EVENT_SYSTEM_DESKTOPSWITCH,
                null_mut(),
                Some(desktop_switch),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if registration.desktop.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: As above; this callback also runs on this pumping thread.
        registration.foreground = unsafe {
            SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                null_mut(),
                Some(foreground_change),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if registration.foreground.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(registration)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: Each set handle belongs to this thread; the window is
        // destroyed only after its subscriptions have been released.
        unsafe {
            if !self.foreground.is_null() {
                UnhookWinEvent(self.foreground);
            }
            if !self.desktop.is_null() {
                UnhookWinEvent(self.desktop);
            }
            if self.session {
                WTSUnRegisterSessionNotification(self.window);
            }
            if self.input {
                let _ = devices(null_mut(), RIDEV_REMOVE);
            }
            if !self.window.is_null() {
                DestroyWindow(self.window);
            }
            UnregisterClassW(CLASS, self.instance);
        }
    }
}

fn devices(window: HWND, flags: u32) -> io::Result<()> {
    let rows = [6, 2].map(|usage| RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: flags,
        hwndTarget: window,
    });
    // SAFETY: The array contains two initialized registrations with the documented size.
    if unsafe { RegisterRawInputDevices(rows.as_ptr(), 2, size_of::<RAWINPUTDEVICE>() as u32) } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn pump(stop: HANDLE) {
    let mut message = MSG::default();
    loop {
        // SAFETY: The pointer refers to one event retained until this pump has joined.
        let ready = unsafe {
            MsgWaitForMultipleObjectsEx(1, &stop, INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if ready != WAIT_OBJECT_0 + 1 {
            break;
        }
        // SAFETY: The writable buffer receives a message from this thread's queue.
        if unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if message.message == WM_QUIT {
                break;
            }
            // SAFETY: Dispatch the unmodified queued message.
            unsafe { DispatchMessageW(&message) };
        }
    }
}

unsafe extern "system" fn desktop_switch(
    _: HWINEVENTHOOK,
    _: u32,
    _: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    READINGS.record_desktop_switch();
    report_desktop_change();
}

/// Count each foreground change by the new window's token integrity.
///
/// A window in a higher-integrity process may stop this sink's Raw Input:
/// User Interface Privilege Isolation (UIPI) lets only UIAccess processes
/// "Use read input for all integrity levels by using low-level hooks, raw
/// input, GetKeyState, GetAsyncKeyState, and GetKeyboardInput." (Microsoft
/// Learn, "User Account Control: Only elevate UIAccess applications that are
/// installed in secure locations", Security considerations > Vulnerability,
/// https://learn.microsoft.com/en-us/previous-versions/windows/it-pro/windows-10/security/threat-protection/security-policy-settings/user-account-control-only-elevate-uiaccess-applications-that-are-installed-in-secure-locations).
/// Callers treat such a foreground as missing coverage, not as an idle person.
/// This reads only the owning process's token, never the window's title.
/// It runs once per foreground change, not once per input packet.
unsafe extern "system" fn foreground_change(
    _: HWINEVENTHOOK,
    _: u32,
    window: HWND,
    _: i32,
    _: i32,
    _: u32,
    _: u32,
) {
    READINGS.record_foreground(foreground_token(window));
    report_desktop_change();
}

fn foreground_token(window: HWND) -> Option<(bool, u32)> {
    if window.is_null() {
        return None;
    }
    let mut pid = 0;
    // SAFETY: GetWindowThreadProcessId tolerates a stale handle and writes one u32.
    if unsafe { GetWindowThreadProcessId(window, &mut pid) } == 0 || pid == 0 {
        return None;
    }
    let facts = crate::retain_process_handle(pid).ok()?.token_facts()?;
    Some((facts.elevated, facts.integrity_rid))
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_INPUT => {
            // Only atomic stores follow: no allocation, lock, channel or callback.
            let tick = performance_counter();
            let Some(keys) = KEYS.with(|slot| slot.get().copied()) else {
                // SAFETY: No keys are installed; forward the original message.
                return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
            };
            let packet = read(lparam as HRAWINPUT, keys).map(|facts| {
                let active = keys.keys.active_marker.load(Ordering::Acquire);
                let sorted = sort_packet(
                    facts.extra,
                    facts.marker_release,
                    keys.keys.private_tag,
                    active,
                );
                (facts, sorted)
            });
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            let read_end = meter::armed().then(performance_counter);
            // SAFETY: Release the packet only after reading it. Foreground
            // WM_INPUT requires cleanup through the default procedure.
            let result = unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
            match &packet {
                Some((facts, sorted)) => {
                    READINGS.record(*sorted, tick, crate::input_tick());
                    if let Some((key, up)) = facts.key {
                        READINGS.record_key(*sorted, key, up);
                    }
                    if facts.probe_key_down {
                        READINGS.record_probe_key_down();
                    }
                }
                None => READINGS.record_read_failure(),
            }
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            if let Some(read_end) = read_end {
                let kind = packet
                    .as_ref()
                    .map(|(facts, sorted)| (facts.mouse, *sorted));
                meter::sample(tick, read_end, performance_counter(), kind);
            }
            return result;
        }
        WM_WTSSESSION_CHANGE => {
            READINGS.record_session_change(wparam);
            report_desktop_change();
        }
        _ => {}
    }
    // SAFETY: Forward the original non-input message parameters.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn read(handle: HRAWINPUT, keys: MarkerKeys) -> Option<PacketFacts> {
    let mut raw = MaybeUninit::<RAWINPUT>::uninit();
    let mut bytes = size_of::<RAWINPUT>() as u32;
    // SAFETY: The WM_INPUT handle is live and the stack buffer is aligned and
    // large enough for keyboard or mouse packets.
    let copied = unsafe {
        GetRawInputData(
            handle,
            RID_INPUT,
            raw.as_mut_ptr().cast(),
            &mut bytes,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    } as usize;
    if !(size_of::<RAWINPUTHEADER>()..=size_of::<RAWINPUT>()).contains(&copied) {
        return None;
    }
    let raw = raw.as_ptr();
    let offset = offset_of!(RAWINPUT, data);
    // SAFETY: Each length check covers the selected fields before they are read.
    // Do not form a reference to the partially initialized packet.
    let (extra, marker_release, mouse, probe_key_down, key) = unsafe {
        match addr_of!((*raw).header.dwType).read() {
            RIM_TYPEKEYBOARD if copied >= offset + size_of::<RAWKEYBOARD>() => {
                let key = addr_of!((*raw).data.keyboard);
                let message = addr_of!((*key).Message).read();
                let flags = addr_of!((*key).Flags).read();
                (
                    addr_of!((*key).ExtraInformation).read(),
                    message == WM_KEYUP && addr_of!((*key).VKey).read() == keys.keys.marker,
                    false,
                    message == WM_KEYDOWN
                        && keys
                            .attended_press
                            .is_some_and(|probe| addr_of!((*key).VKey).read() == probe),
                    Some((
                        sided_key(
                            addr_of!((*key).VKey).read(),
                            addr_of!((*key).MakeCode).read(),
                            flags,
                        ),
                        flags & RI_KEY_BREAK != 0,
                    )),
                )
            }
            RIM_TYPEMOUSE if copied >= offset + size_of::<RAWMOUSE>() => (
                addr_of!((*raw).data.mouse.ulExtraInformation).read(),
                false,
                true,
                false,
                None,
            ),
            _ => return None,
        }
    };
    Some(PacketFacts {
        extra,
        marker_release,
        mouse,
        probe_key_down,
        key,
    })
}

impl Drop for RawInputSink {
    fn drop(&mut self) {
        // SAFETY: Both owners keep the event open. Do not join a stalled Windows
        // registration; a late pump sees the signal before reading its queue.
        unsafe { SetEvent(self.stop.handle()) };
    }
}

struct Stop(usize);

impl Stop {
    fn handle(&self) -> HANDLE {
        self.0 as HANDLE
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        // SAFETY: Neither the owner nor the pump can use the event after the last reference.
        unsafe { CloseHandle(self.handle()) };
    }
}

struct Slot;

impl Drop for Slot {
    fn drop(&mut self) {
        REGISTERED.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    /// `WTS_SESSION_UNLOCK`.
    const UNLOCK: WPARAM = 0x8;

    #[test]
    fn unlocking_and_every_change_of_desktop_or_front_window_is_reported() {
        let reports = Arc::new(AtomicU32::new(0));
        let counted = Arc::clone(&reports);
        DESKTOP_NOTICE.with(|slot| {
            let notice: DesktopNotice = Box::new(move || {
                counted.fetch_add(1, Ordering::Relaxed);
            });
            assert!(slot.set(notice).is_ok());
        });
        // SAFETY: The null window has no state, and Windows' default handling
        // of these messages does nothing for it.
        unsafe { window_proc(null_mut(), WM_WTSSESSION_CHANGE, UNLOCK, 0) };
        assert_eq!(reports.load(Ordering::Relaxed), 1);
        // SAFETY: The callbacks read none of these arguments but the window,
        // and a null window is read as an unreadable owner.
        unsafe {
            desktop_switch(null_mut(), 0, null_mut(), 0, 0, 0, 0);
            foreground_change(null_mut(), 0, null_mut(), 0, 0, 0, 0);
        }
        assert_eq!(reports.load(Ordering::Relaxed), 3);
        // SAFETY: As above; an ordinary message is not a change.
        unsafe { window_proc(null_mut(), WM_KEYUP, 0, 0) };
        assert_eq!(reports.load(Ordering::Relaxed), 3);
    }
}
