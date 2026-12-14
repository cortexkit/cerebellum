//! Background Raw Input and desktop/session notifications from one message pump.

use std::cell::OnceCell;
use std::io;
use std::mem::{offset_of, size_of, MaybeUninit};
use std::ptr::{addr_of, null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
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
            MsgWaitForMultipleObjectsEx, PeekMessageW, RegisterClassW, UnregisterClassW,
            EVENT_SYSTEM_DESKTOPSWITCH, HWND_MESSAGE, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE,
            QS_ALLINPUT, WINEVENT_OUTOFCONTEXT, WM_INPUT, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
            WM_WTSSESSION_CHANGE, WNDCLASSW,
        },
    },
};

pub struct RawInputReading {
    pub received: Instant,
    pub extra: u32,
    pub marker_release: bool,
    pub mouse: bool,
    /// False outside an attended watch; never exposes the packet's key code.
    pub probe_key_down: bool,
}

pub enum RawInputSignal {
    Input(RawInputReading),
    ReadFailed,
    DesktopSwitch,
    SessionChange(usize),
}

type Listener = Box<dyn Fn(RawInputSignal)>;

#[derive(Clone, Copy)]
struct MarkerKeys {
    release: u16,
    attended_press: Option<u16>,
}

thread_local! {
    static LISTENER: OnceCell<(MarkerKeys, Listener)> = const { OnceCell::new() };
}

static REGISTERED: AtomicBool = AtomicBool::new(false);

/// Owns the sole per-process mouse and keyboard Raw Input registration.
pub struct RawInputSink {
    stop: Arc<Stop>,
    thread: JoinHandle<()>,
}

impl RawInputSink {
    pub fn start(
        marker: u16,
        wait: Duration,
        listener: impl Fn(RawInputSignal) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_with_keys(
            MarkerKeys {
                release: marker,
                attended_press: None,
            },
            wait,
            listener,
        )
    }

    #[cfg(all(feature = "desk-probe", debug_assertions))]
    #[doc(hidden)]
    pub fn start_attended(
        marker: u16,
        probe_key: u16,
        wait: Duration,
        listener: impl Fn(RawInputSignal) + Send + 'static,
    ) -> io::Result<Self> {
        Self::start_with_keys(
            MarkerKeys {
                release: marker,
                attended_press: Some(probe_key),
            },
            wait,
            listener,
        )
    }

    fn start_with_keys(
        keys: MarkerKeys,
        wait: Duration,
        listener: impl Fn(RawInputSignal) + Send + 'static,
    ) -> io::Result<Self> {
        if REGISTERED.swap(true, Ordering::AcqRel) {
            return Err(io::Error::other("Raw Input sink already exists"));
        }
        let slot = Slot;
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
                LISTENER.with(|slot| {
                    let _ = slot.set((keys, Box::new(listener)));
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
}

const CLASS: windows_sys::core::PCWSTR = w!("CortexKit.RawInputSink");

struct Registration {
    instance: windows_sys::Win32::Foundation::HINSTANCE,
    window: HWND,
    input: bool,
    session: bool,
    desktop: HWINEVENTHOOK,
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
        Ok(registration)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: Each set handle belongs to this thread; the window is
        // destroyed only after its subscriptions have been released.
        unsafe {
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

fn report(signal: RawInputSignal) {
    LISTENER.with(|slot| {
        if let Some((_, listener)) = slot.get() {
            listener(signal);
        }
    });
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
    report(RawInputSignal::DesktopSwitch);
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_INPUT => {
            let received = Instant::now();
            return LISTENER.with(|slot| {
                if let Some((marker, listener)) = slot.get() {
                    let reading = read(lparam as HRAWINPUT, received, *marker)
                        .map_or(RawInputSignal::ReadFailed, RawInputSignal::Input);
                    // SAFETY: Release the packet only after reading it. Foreground
                    // WM_INPUT requires cleanup through the default procedure.
                    let result = unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
                    listener(reading);
                    return result;
                }
                // SAFETY: No listener is installed; forward the original message.
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            });
        }
        WM_WTSSESSION_CHANGE => report(RawInputSignal::SessionChange(wparam)),
        _ => {}
    }
    // SAFETY: Forward the original non-input message parameters.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn read(handle: HRAWINPUT, received: Instant, keys: MarkerKeys) -> Option<RawInputReading> {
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
    let (extra, marker_release, mouse, probe_key_down) = unsafe {
        match addr_of!((*raw).header.dwType).read() {
            RIM_TYPEKEYBOARD if copied >= offset + size_of::<RAWKEYBOARD>() => {
                let key = addr_of!((*raw).data.keyboard);
                let message = addr_of!((*key).Message).read();
                (
                    addr_of!((*key).ExtraInformation).read(),
                    message == WM_KEYUP && addr_of!((*key).VKey).read() == keys.release,
                    false,
                    message == WM_KEYDOWN
                        && keys
                            .attended_press
                            .is_some_and(|probe| addr_of!((*key).VKey).read() == probe),
                )
            }
            RIM_TYPEMOUSE if copied >= offset + size_of::<RAWMOUSE>() => (
                addr_of!((*raw).data.mouse.ulExtraInformation).read(),
                false,
                true,
                false,
            ),
            _ => return None,
        }
    };
    Some(RawInputReading {
        received,
        extra,
        marker_release,
        mouse,
        probe_key_down,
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
