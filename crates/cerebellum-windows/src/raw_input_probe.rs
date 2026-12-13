//! Windows calls for the opt-in Raw Input example. Only reduced readings leave
//! the window procedure; the raw keyboard and mouse fields stay on its stack.

use std::cell::RefCell;
use std::io;
use std::mem::{offset_of, size_of, MaybeUninit};
use std::ptr::{addr_of, null_mut};
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::core::{w, PCWSTR};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RAWKEYBOARD, RAWMOUSE, RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEKEYBOARD,
    RIM_TYPEMOUSE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClassNameW,
    GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetWindowThreadProcessId,
    PostThreadMessageW, RegisterClassW, SetForegroundWindow, ShowWindow, WindowFromPoint,
    GUITHREADINFO, HWND_MESSAGE, MSG, SW_SHOW, WM_INPUT, WM_QUIT, WNDCLASSW, WS_CAPTION, WS_POPUP,
};

const SINK_CLASS: PCWSTR = w!("CortexKit.RawInputProbe.Sink");
const FOCUS_CLASS: PCWSTR = w!("CortexKit.RawInputProbe.Focus");
const SAMPLE_LIMIT: usize = 131_072;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum ExtraInfo {
    PrivateTag,
    Zero,
    Other,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Packet {
    Keyboard {
        flags: u16,
    },
    Mouse {
        flags: u16,
        button_flags: u16,
        zero_delta: bool,
    },
}

pub struct Sample {
    pub timestamp: Instant,
    pub handling: Duration,
    pub packet: Packet,
    pub has_device: bool,
    pub extra: ExtraInfo,
}

#[derive(Default)]
pub struct Capture {
    pub samples: Vec<Sample>,
    pub read_errors: usize,
    pub first_read_error: Option<io::Error>,
    pub overflow: usize,
    pub message_count: usize,
    pub handling_total: Duration,
    pub handling_max: Duration,
}

#[derive(Debug)]
pub struct SetupError {
    pub operation: &'static str,
    pub error: io::Error,
}

impl SetupError {
    fn last(operation: &'static str) -> Self {
        Self {
            operation,
            error: io::Error::last_os_error(),
        }
    }
}

pub struct Setup {
    pub message_only: Result<(), SetupError>,
    pub hidden_top_level: Option<Result<(), SetupError>>,
    pub focus_window: Option<Result<usize, SetupError>>,
}

pub struct RawInputPump {
    thread_id: u32,
    thread: Option<JoinHandle<io::Result<Capture>>>,
}

thread_local! {
    static CAPTURE: RefCell<(u32, Capture)> = RefCell::new((0, Capture::default()));
}

impl RawInputPump {
    pub fn start(private_tag: u32) -> io::Result<(Self, Setup)> {
        let (ready, setup) = mpsc::sync_channel(0);
        let thread = thread::Builder::new()
            .name("raw-input-probe-pump".into())
            .spawn(move || pump(private_tag, ready))?;
        let (thread_id, setup) = setup
            .recv()
            .map_err(|_| io::Error::other("Raw Input pump ended before reporting setup"))?;
        let listening = setup.message_only.is_ok()
            || setup.hidden_top_level.as_ref().is_some_and(Result::is_ok);
        let thread_id = if listening { thread_id } else { 0 };
        Ok((
            Self {
                thread_id,
                thread: Some(thread),
            },
            setup,
        ))
    }

    pub fn finish(mut self) -> io::Result<Capture> {
        self.stop()?;
        self.thread
            .take()
            .expect("pump thread owned until finish")
            .join()
            .map_err(|_| io::Error::other("Raw Input pump panicked"))?
    }

    fn stop(&self) -> io::Result<()> {
        if self.thread_id == 0
            || self
                .thread
                .as_ref()
                .is_none_or(|thread| thread.is_finished())
        {
            return Ok(());
        }
        // SAFETY: The thread created its message queue before reporting setup.
        // WM_QUIT has no pointer arguments.
        if unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for RawInputPump {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

struct Window(HWND);

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: This window was created on the pump thread and stays there.
        unsafe { DestroyWindow(self.0) };
    }
}

struct Sink {
    _window: Window,
}

impl Drop for Sink {
    fn drop(&mut self) {
        // A removal must specify a null target, and precedes dropping the sink window.
        let _ = register(
            &devices(null_mut(), RIDEV_REMOVE),
            "RegisterRawInputDevices(RIDEV_REMOVE)",
        );
    }
}

fn pump(private_tag: u32, ready: SyncSender<(u32, Setup)>) -> io::Result<Capture> {
    CAPTURE.with_borrow_mut(|state| state.0 = private_tag);
    let message_only = sink(HWND_MESSAGE);
    let (active_sink, message_only, hidden_top_level) = match message_only {
        Ok(window) => (Some(window), Ok(()), None),
        Err(message_error) => match sink(null_mut()) {
            Ok(window) => (Some(window), Err(message_error), Some(Ok(()))),
            Err(error) => (None, Err(message_error), Some(Err(error))),
        },
    };
    let focus = active_sink.as_ref().map(|_| focus_window());
    let (focus, focus_window) = match focus {
        Some(Ok(window)) => {
            let number = window.0 as usize;
            (Some(window), Some(Ok(number)))
        }
        Some(Err(error)) => (None, Some(Err(error))),
        None => (None, None),
    };
    // SAFETY: This reads the current thread ID without any pointer arguments.
    let tid = unsafe { GetCurrentThreadId() };
    if ready
        .send((
            tid,
            Setup {
                message_only,
                hidden_top_level,
                focus_window,
            },
        ))
        .is_ok()
        && active_sink.is_some()
    {
        let mut message = MSG::default();
        loop {
            // SAFETY: `message` is writable and the pump reads its own queue.
            match unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } {
                -1 => return Err(io::Error::last_os_error()),
                0 => break,
                // SAFETY: The message was supplied by GetMessageW. The blank
                // focus window need not translate keys to character messages.
                _ => unsafe { DispatchMessageW(&message) },
            };
        }
    }
    drop(focus);
    drop(active_sink);
    Ok(CAPTURE.with_borrow_mut(|state| std::mem::take(&mut state.1)))
}

fn window(class: PCWSTR, parent: HWND, style: u32, x: i32, y: i32) -> Result<Window, SetupError> {
    // SAFETY: A null name requests the current executable's module handle.
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    if instance.is_null() {
        return Err(SetupError::last("GetModuleHandleW"));
    }
    let spec = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: The initialized structure and static class name are valid for the call.
    if unsafe { RegisterClassW(&spec) } == 0 {
        return Err(SetupError::last("RegisterClassW"));
    }
    // SAFETY: The class and empty window name are terminated strings. The caller
    // supplies either HWND_MESSAGE or null as the parent; no application pointer is passed.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class,
            w!(""),
            style,
            x,
            y,
            240,
            100,
            parent,
            null_mut(),
            instance,
            std::ptr::null(),
        )
    };
    if hwnd.is_null() {
        return Err(SetupError::last("CreateWindowExW"));
    }
    Ok(Window(hwnd))
}

fn devices(hwnd: HWND, flags: u32) -> [RAWINPUTDEVICE; 2] {
    [6, 2].map(|usage| RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: usage,
        dwFlags: flags,
        hwndTarget: hwnd,
    })
}

fn register(devices: &[RAWINPUTDEVICE; 2], operation: &'static str) -> Result<(), SetupError> {
    // SAFETY: The array contains two initialized registrations with the documented size.
    if unsafe { RegisterRawInputDevices(devices.as_ptr(), 2, size_of::<RAWINPUTDEVICE>() as u32) }
        == 0
    {
        return Err(SetupError::last(operation));
    }
    Ok(())
}

fn sink(parent: HWND) -> Result<Sink, SetupError> {
    let class = if parent == HWND_MESSAGE {
        SINK_CLASS
    } else {
        w!("CortexKit.RawInputProbe.HiddenSink")
    };
    let window = window(class, parent, WS_POPUP, 0, 0)?;
    register(
        &devices(window.0, RIDEV_INPUTSINK),
        "RegisterRawInputDevices(RIDEV_INPUTSINK)",
    )?;
    Ok(Sink { _window: window })
}

fn focus_window() -> Result<Window, SetupError> {
    // Cover the existing cursor pixel without moving the cursor. Legacy mouse
    // movement routes by position, not necessarily to the keyboard focus.
    let (x, y) = crate::cursor_position().unwrap_or_default();
    let window = window(
        FOCUS_CLASS,
        null_mut(),
        WS_POPUP | WS_CAPTION,
        x.saturating_sub(120),
        y.saturating_sub(50),
    )?;
    // SAFETY: These operate only on the newly created probe window. Windows
    // can refuse foreground activation; the example checks the actual focus.
    unsafe {
        ShowWindow(window.0, SW_SHOW);
        SetForegroundWindow(window.0);
    }
    Ok(window)
}

pub fn window_at_pixel((x, y): (i32, i32)) -> Option<usize> {
    // SAFETY: WindowFromPoint takes a POINT by value and returns a borrowed HWND.
    let hwnd = unsafe { WindowFromPoint(POINT { x, y }) };
    (!hwnd.is_null()).then_some(hwnd as usize)
}

/// Read whether the given probe window belongs to the expected process and is
/// both the foreground window and its thread's focus window right now.
pub fn foreground_focus(window: usize, owner: u32) -> bool {
    let hwnd = window as HWND;
    if hwnd.is_null() || owner == 0 {
        return false;
    }
    let mut pid = 0;
    let mut name = [0u16; 64];
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: All out-pointers point to initialized, writable storage. These
    // APIs accept borrowed or stale HWND values and report lookup failure.
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, &mut pid);
        if tid == 0 || pid != owner {
            return false;
        }
        let len = GetClassNameW(hwnd, name.as_mut_ptr(), name.len() as i32);
        len > 0
            && name[..len as usize]
                .iter()
                .copied()
                .eq("CortexKit.RawInputProbe.Focus".encode_utf16())
            && GetGUIThreadInfo(tid, &mut gui) != 0
            && gui.hwndFocus == hwnd
            && GetForegroundWindow() == hwnd
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message != WM_INPUT {
        // SAFETY: Forward the original window and message parameters unmodified.
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let timestamp = Instant::now();
    let read = read_packet(lparam as HRAWINPUT);
    // SAFETY: Forward the original parameters, including the live raw-input
    // handle. Foreground WM_INPUT in particular requires default cleanup.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    CAPTURE.with_borrow_mut(|(tag, capture)| {
        let result = read.map(|(packet, has_device, extra)| {
            let extra = if extra == 0 {
                ExtraInfo::Zero
            } else if extra == *tag {
                ExtraInfo::PrivateTag
            } else {
                ExtraInfo::Other
            };
            (packet, has_device, extra)
        });
        let handling = timestamp.elapsed();
        capture.message_count += 1;
        capture.handling_total += handling;
        capture.handling_max = capture.handling_max.max(handling);
        match result {
            Ok((packet, has_device, extra)) if capture.samples.len() < SAMPLE_LIMIT => {
                capture.samples.push(Sample {
                    timestamp,
                    handling,
                    packet,
                    has_device,
                    extra,
                });
            }
            Ok(_) => capture.overflow += 1,
            Err(error) => {
                capture.read_errors += 1;
                capture.first_read_error.get_or_insert(error);
            }
        }
    });
    0
}

fn read_packet(handle: HRAWINPUT) -> io::Result<(Packet, bool, u32)> {
    let mut raw = MaybeUninit::<RAWINPUT>::uninit();
    let mut bytes = size_of::<RAWINPUT>() as u32;
    // SAFETY: During WM_INPUT, the handle can be read via GetRawInputData. The
    // buffer has RAWINPUT alignment and holds the advertised number of bytes.
    let copied = unsafe {
        GetRawInputData(
            handle,
            RID_INPUT,
            raw.as_mut_ptr().cast(),
            &mut bytes,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if copied == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    let copied = copied as usize;
    let raw = raw.as_ptr();
    let malformed = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected raw input type or length",
        )
    };
    if !(size_of::<RAWINPUTHEADER>()..=size_of::<RAWINPUT>()).contains(&copied) {
        return Err(malformed());
    }
    // SAFETY: The reported byte count covers the header, and the per-kind size
    // checks cover its union member before any field is read. No references to
    // the partially initialized RAWINPUT are formed.
    unsafe {
        let header = addr_of!((*raw).header).read();
        let has_device = !header.hDevice.is_null();
        let offset = offset_of!(RAWINPUT, data);
        match header.dwType {
            RIM_TYPEKEYBOARD if copied >= offset + size_of::<RAWKEYBOARD>() => {
                let key = addr_of!((*raw).data.keyboard);
                Ok((
                    Packet::Keyboard {
                        flags: addr_of!((*key).Flags).read(),
                    },
                    has_device,
                    addr_of!((*key).ExtraInformation).read(),
                ))
            }
            RIM_TYPEMOUSE if copied >= offset + size_of::<RAWMOUSE>() => {
                let mouse = addr_of!((*raw).data.mouse);
                Ok((
                    Packet::Mouse {
                        flags: addr_of!((*mouse).usFlags).read(),
                        button_flags: addr_of!((*mouse).Anonymous.Anonymous.usButtonFlags).read(),
                        zero_delta: addr_of!((*mouse).lLastX).read() == 0
                            && addr_of!((*mouse).lLastY).read() == 0,
                    },
                    has_device,
                    addr_of!((*mouse).ulExtraInformation).read(),
                ))
            }
            _ => Err(malformed()),
        }
    }
}
