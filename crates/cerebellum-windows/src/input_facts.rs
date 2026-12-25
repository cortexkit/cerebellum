//! Raw input observations and posts. The caller supplies the hook disposition.

use crate::message_pump::{self, Stop};
use std::cell::{Cell, RefCell};
use std::io;
use std::ptr::null_mut;
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::{
        SystemInformation::GetTickCount,
        Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL},
    },
    UI::{
        Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK},
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
            KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
            MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE,
            MOUSEEVENTF_MOVE_NOCOALESCE, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetAncestor, GetWindowThreadProcessId, PeekMessageW, SetWindowsHookExW,
            UnhookWindowsHookEx, EVENT_OBJECT_FOCUS, EVENT_SYSTEM_FOREGROUND, GA_ROOT, HC_ACTION,
            KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, WH_KEYBOARD_LL, WH_MOUSE_LL,
            WINEVENT_OUTOFCONTEXT,
        },
    },
};

#[derive(Debug, Clone, Copy)]
pub enum RawInputEvent {
    Keyboard {
        tag: usize,
        key: u32,
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        message: u32,
        flags: u32,
        up: bool,
        injected: bool,
        event_tick: u32,
    },
    Mouse {
        tag: usize,
        message: u32,
        point: (i32, i32),
        /// `mouseData`: the wheel amount or the side button, in the high word.
        data: u32,
        flags: u32,
        injected: bool,
        event_tick: u32,
    },
    Foreground {
        event_tick: u32,
    },
    /// The focus moved. `elsewhere` is `None` if that concerns the app that the
    /// hook follows. For a window of another program it is the topmost window
    /// around it, because the listener may be about to type into that one.
    Focus {
        event_tick: u32,
        elsewhere: Option<u32>,
    },
}

type InputCallback = Box<dyn Fn(RawInputEvent) -> bool + Send>;
thread_local! {
    static INPUT_CALLBACK: RefCell<Option<InputCallback>> = const { RefCell::new(None) };
    /// The app whose focus this pump thread follows.
    static FOCUS_PID: Cell<u32> = const { Cell::new(0) };
}

fn owner(hwnd: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: A window that is gone or null leaves the process id at zero.
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    pid
}

/// The topmost window around a focused window that isn't the app's, or `None` if
/// the focus concerns the app: it is in one of its own windows, or in a window of
/// another program inside one of them. The second has its own process, but keys
/// for the app go there.
///
/// The topmost window of a Store app belongs to Windows, not to the app, so the
/// caller has to compare the window, too. A window that is gone by now can't be
/// asked where it was, and it may have taken keys, so it counts as the app's.
fn elsewhere(hwnd: HWND, pid: u32) -> Option<u32> {
    // SAFETY: A window that is gone or null has no root, which nobody owns.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let theirs = owner(hwnd);
    (theirs != 0 && theirs != pid && owner(root) != pid).then_some(root as usize as u32)
}

fn dispatch(event: RawInputEvent) -> bool {
    // No Rust unwind may cross the system callback ABI.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        INPUT_CALLBACK.with_borrow(|read| read.as_ref().is_some_and(|callback| callback(event)))
    }))
    .unwrap_or(false)
}

unsafe extern "system" fn keyboard(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && data != 0 {
        // SAFETY: HC_ACTION provides a KBDLLHOOKSTRUCT for this call.
        let event = unsafe { &*(data as *const KBDLLHOOKSTRUCT) };
        if dispatch(RawInputEvent::Keyboard {
            tag: event.dwExtraInfo,
            key: event.vkCode,
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            message: message as u32,
            flags: event.flags,
            up: event.flags & 0x80 != 0,
            injected: event.flags & 0x10 != 0,
            event_tick: event.time,
        }) {
            return 1;
        }
    }
    // SAFETY: Forward the unchanged hook arguments; the first parameter is ignored.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn mouse(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && data != 0 {
        // SAFETY: HC_ACTION provides an MSLLHOOKSTRUCT for this call.
        let event = unsafe { &*(data as *const MSLLHOOKSTRUCT) };
        if dispatch(RawInputEvent::Mouse {
            tag: event.dwExtraInfo,
            message: message as u32,
            point: (event.pt.x, event.pt.y),
            data: event.mouseData,
            flags: event.flags,
            injected: event.flags & 1 != 0,
            event_tick: event.time,
        }) {
            return 1;
        }
    }
    // SAFETY: Forward the unchanged hook arguments; the first parameter is ignored.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

unsafe extern "system" fn window_event(
    _: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    _: i32,
    _: i32,
    _: u32,
    event_tick: u32,
) {
    match event {
        EVENT_SYSTEM_FOREGROUND => dispatch(RawInputEvent::Foreground { event_tick }),
        EVENT_OBJECT_FOCUS if FOCUS_PID.get() != 0 => dispatch(RawInputEvent::Focus {
            event_tick,
            elsewhere: elsewhere(hwnd, FOCUS_PID.get()),
        }),
        _ => false,
    };
}

pub struct InputHooks {
    stop: Arc<Stop>,
    thread: Option<thread::JoinHandle<()>>,
}

impl InputHooks {
    /// `focus_pid` installs the foreground hook and a focus hook that says of
    /// each focused window whether it concerns that process.
    /// The callback runs on the pump thread and must not block.
    /// Success means the pump thread created its message queue and installed
    /// every requested hook, not that any input has been observed yet.
    pub fn start(
        focus_pid: Option<u32>,
        wait: Duration,
        callback: impl Fn(RawInputEvent) -> bool + Send + 'static,
    ) -> io::Result<Self> {
        let (started, ready) = mpsc::sync_channel(1);
        let stop = Stop::new()?;
        let stopping = Arc::clone(&stop);
        let thread = thread::Builder::new()
            .name("windows-input-events".into())
            .spawn(move || {
                subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
                // Every key press and mouse move of the session waits for this
                // thread, and it does almost nothing with each. On a busy
                // machine it has to run before the programs that keep the
                // machine busy. Without the priority it is only slower.
                // SAFETY: The pseudo handle names this very thread.
                unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL) };
                INPUT_CALLBACK.replace(Some(Box::new(callback)));
                // SAFETY: All callbacks have the system ABI. LL hooks execute
                // on this thread, with callbacks in the current executable.
                unsafe {
                    let mut message = MSG::default();
                    // PeekMessage creates this thread's queue even when it is
                    // empty. Create it before installing or reporting readiness.
                    PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
                    let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), null_mut(), 0);
                    let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), null_mut(), 0);
                    let mut events = [null_mut(); 2];
                    if let Some(pid) = focus_pid.filter(|pid| *pid != 0) {
                        FOCUS_PID.set(pid);
                        for (slot, event) in [EVENT_SYSTEM_FOREGROUND, EVENT_OBJECT_FOCUS]
                            .into_iter()
                            .enumerate()
                        {
                            events[slot] = SetWinEventHook(
                                event,
                                event,
                                null_mut(),
                                Some(window_event),
                                0,
                                0,
                                WINEVENT_OUTOFCONTEXT,
                            );
                        }
                    }
                    let installed = !keyboard.is_null()
                        && !mouse.is_null()
                        && (focus_pid.is_none() || events.iter().all(|hook| !hook.is_null()));
                    if started.send(installed).is_ok() && installed {
                        message_pump::run(&stopping);
                    }
                    for hook in events.into_iter().filter(|hook| !hook.is_null()) {
                        UnhookWinEvent(hook);
                    }
                    for hook in [keyboard, mouse].into_iter().filter(|hook| !hook.is_null()) {
                        UnhookWindowsHookEx(hook);
                    }
                }
            })?;
        let hooks = Self {
            stop,
            thread: Some(thread),
        };
        if ready.recv_timeout(wait) == Ok(true) {
            Ok(hooks)
        } else {
            Err(io::Error::other("Windows input hooks did not start"))
        }
    }
}

impl Drop for InputHooks {
    fn drop(&mut self) {
        self.stop.set();
        // Do not wait on a stalled pump. Once resumed it only unhooks; callers
        // must deactivate any swallowing callback before dropping this handle.
        drop(self.thread.take());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawInputPost {
    VirtualKey { key: u16, up: bool, extended: bool },
    Unicode { unit: u16, up: bool },
    RelativeMouseMove { x: i32, y: i32 },
    AbsoluteMouseMove { x: u16, y: u16 },
    AbsoluteMouseProbe { x: u16, y: u16 },
    LeftMouseButton { up: bool },
    MouseWheel { delta: i32, horizontal: bool },
}

/// Build a move to the sampled cursor pixel on the virtual desktop.
pub fn absolute_mouse_probe(
    (x, y): (i32, i32),
    [left, top, width, height]: [i32; 4],
) -> Option<RawInputPost> {
    let axis = |pixel, origin, extent| {
        let offset = i64::from(pixel) - i64::from(origin);
        let extent = i64::from(extent);
        if !(0..extent).contains(&offset) {
            return None;
        }
        // Aim at the center of the pixel's interval in the 65536-value grid.
        u16::try_from((offset * 65_536 + 32_768) / extent).ok()
    };
    Some(RawInputPost::AbsoluteMouseProbe {
        x: axis(x, left, width)?,
        y: axis(y, top, height)?,
    })
}

pub fn post_input(tag: usize, events: &[RawInputPost]) -> usize {
    post_tagged_input(events.iter().copied().map(|event| (tag, event)))
}

/// Submit one batch, with a separate extra-info tag on each entry.
pub fn post_tagged_input(events: impl IntoIterator<Item = (usize, RawInputPost)>) -> usize {
    let raw: Vec<_> = events
        .into_iter()
        .map(|(tag, event)| {
            let keyboard = |key, scan, flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: key,
                        wScan: scan,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: tag,
                    },
                },
            };
            let mouse = |dx, dy, mouse_data, flags| INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx,
                        dy,
                        mouseData: mouse_data,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: tag,
                    },
                },
            };
            let released = |up| if up { KEYEVENTF_KEYUP } else { 0 };
            match event {
                RawInputPost::VirtualKey { key, up, extended } => keyboard(
                    key,
                    0,
                    released(up) | if extended { KEYEVENTF_EXTENDEDKEY } else { 0 },
                ),
                RawInputPost::Unicode { unit, up } => {
                    keyboard(0, unit, released(up) | KEYEVENTF_UNICODE)
                }
                RawInputPost::RelativeMouseMove { x, y } => mouse(x, y, 0, MOUSEEVENTF_MOVE),
                RawInputPost::AbsoluteMouseMove { x, y } => mouse(
                    i32::from(x),
                    i32::from(y),
                    0,
                    MOUSEEVENTF_MOVE
                        | MOUSEEVENTF_ABSOLUTE
                        | MOUSEEVENTF_VIRTUALDESK
                        | MOUSEEVENTF_MOVE_NOCOALESCE,
                ),
                RawInputPost::AbsoluteMouseProbe { x, y } => mouse(
                    i32::from(x),
                    i32::from(y),
                    0,
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                ),
                RawInputPost::LeftMouseButton { up } => mouse(
                    0,
                    0,
                    0,
                    if up {
                        MOUSEEVENTF_LEFTUP
                    } else {
                        MOUSEEVENTF_LEFTDOWN
                    },
                ),
                RawInputPost::MouseWheel { delta, horizontal } => mouse(
                    0,
                    0,
                    delta as u32,
                    if horizontal {
                        MOUSEEVENTF_HWHEEL
                    } else {
                        MOUSEEVENTF_WHEEL
                    },
                ),
            }
        })
        .collect();
    let Ok(len) = raw.len().try_into() else {
        return 0;
    };
    // SAFETY: `raw` holds `len` initialized INPUT values for the duration of the call.
    unsafe { SendInput(len, raw.as_ptr(), std::mem::size_of::<INPUT>() as i32) as usize }
}

pub fn async_key_down(key: u8) -> bool {
    // SAFETY: GetAsyncKeyState takes only a virtual-key value.
    unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
}

pub fn input_tick() -> u32 {
    // SAFETY: GetTickCount takes no arguments and returns a value.
    unsafe { GetTickCount() }
}

#[cfg(test)]
mod tests;
