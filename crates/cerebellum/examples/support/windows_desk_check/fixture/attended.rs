//! The attended input test uses its own frame, controls and message protocol.

use super::{
    wide, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetModuleHandleW, Handle,
    Hwnd, Process, RegisterClassW, SendMessageTimeoutW, SetWindowTextW, ShowWindow,
    TranslateMessage, WindowClass,
};
use crate::input_cues::{
    check_owned_window, frame_at, seconds_left, sole_frame, Cue, FRAME_FAILURE, FRAME_TITLES,
    MANUAL, MODE,
};
use cerebellum_windows::{desktop_window_numbers, window_owner};
use std::{
    cell::{Cell, RefCell},
    env, io,
    process::Command,
    ptr::{null, null_mut},
    thread,
    time::{Duration, Instant},
};

const QUERY: usize = 0;
const COUNTDOWN_TIMER: usize = 1;
const CLASS: &str = "CerebellumAttendedInputFixture";

#[derive(Clone, Copy)]
struct Channel {
    message: u32,
    cookie: isize,
}

impl Channel {
    fn register(token: u128) -> io::Result<Self> {
        let name = wide(format!("CerebellumAttendedInput-{token:032x}"));
        // SAFETY: the name is terminated and lives through registration.
        let message = unsafe { RegisterWindowMessageW(name.as_ptr()) };
        if message == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            message,
            cookie: (token as isize) | 1,
        })
    }
}

pub(in super::super) struct Window {
    child: Process,
    channel: Channel,
    pub(in super::super) number: u32,
}

impl Window {
    pub(in super::super) fn open(timeout: Duration) -> super::Result<Self> {
        let mut bytes = [0; 16];
        getrandom::getrandom(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
        let token = u128::from_le_bytes(bytes);
        let channel = Channel::register(token)?;
        let mut child = Process::spawn(
            Command::new(env::current_exe()?)
                .arg(MODE)
                .arg(format!("{token:032x}")),
        )?;
        let deadline = Instant::now() + timeout;
        loop {
            if child.wait_for(Duration::ZERO)?.is_some() || Instant::now() >= deadline {
                return Err(FRAME_FAILURE.into());
            }
            let candidates =
                desktop_window_numbers().map_err(|_| io::Error::other(FRAME_FAILURE))?;
            let owned_visible = candidates
                .into_iter()
                .filter(|&number| check_owned_window(number, child.pid(), raw_owner, visible));
            if let Some(number) = sole_frame(owned_visible)? {
                let mut window = Self {
                    child,
                    channel,
                    number,
                };
                window.clicked()?; // Require the fixture's acknowledgement of its initial cue.
                return Ok(window);
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    pub(in super::super) fn pid(&self) -> u32 {
        self.child.pid()
    }

    pub(in super::super) fn show(&mut self, cue: Cue) -> io::Result<()> {
        self.request(cue as usize).map(|_| ())
    }

    pub(in super::super) fn clicked(&mut self) -> io::Result<bool> {
        self.request(QUERY).map(|result| result == 2)
    }

    pub(in super::super) fn closed(&mut self) -> bool {
        self.child
            .wait_for(Duration::ZERO)
            .is_ok_and(|status| status.is_some())
    }

    fn request(&mut self, command: usize) -> io::Result<usize> {
        if self.child.wait_for(Duration::ZERO)?.is_some()
            || !check_owned_window(self.number, self.pid(), raw_owner, |number| {
                visible(number) && has_fixture_class(number)
            })
        {
            return Err(io::Error::other(
                "UI failure: the retained child no longer owns the attended fixture window",
            ));
        }
        let mut result = 0;
        // SAFETY: the retained child owns this exact frame and the message
        // carries only a command and a per-launch cookie, never pointers.
        let delivered = unsafe {
            SendMessageTimeoutW(
                self.number as Hwnd,
                self.channel.message,
                command,
                self.channel.cookie,
                0x0023,
                2_000,
                &mut result,
            )
        }; // SMTO_ERRORONEXIT | SMTO_ABORTIFHUNG | SMTO_BLOCK
        if delivered != 0 && result != 0 {
            Ok(result)
        } else {
            Err(io::Error::other(
                "UI failure: the attended fixture did not confirm the cue",
            ))
        }
    }
}

fn raw_owner(number: u32) -> Option<(u32, u32)> {
    window_owner(number).ok()
}

fn visible(number: u32) -> bool {
    // SAFETY: this queries the window's visibility style, not its contents.
    unsafe { IsWindowVisible(number as Hwnd) != 0 }
}

fn has_fixture_class(number: u32) -> bool {
    let mut name = [0; 257];
    // SAFETY: the UTF-16 output buffer is writable for the supplied length.
    let len = unsafe { GetClassNameW(number as Hwnd, name.as_mut_ptr(), name.len() as i32) };
    len > 0
        && name[..len as usize]
            .iter()
            .copied()
            .eq(CLASS.encode_utf16())
}

pub(in super::super) fn helper() -> i32 {
    let mut args = env::args().skip(2);
    let Some(token) = args
        .next()
        .and_then(|arg| u128::from_str_radix(&arg, 16).ok())
    else {
        return 2;
    };
    if args.next().is_some() {
        return 2;
    }
    i32::from(Channel::register(token).and_then(make_window).is_err())
}

struct Surface {
    frame: Hwnd,
    label: Hwnd,
    edit: Hwnd,
    font: Handle,
    cue: Cue,
    clicked: bool,
    paint_failed: bool,
    manual_start: Option<Instant>,
    remaining: u64,
}

thread_local! {
    static CHANNEL: Cell<Option<Channel>> = const { Cell::new(None) };
    static SURFACE: RefCell<Option<Surface>> = const { RefCell::new(None) };
}

impl Surface {
    fn paint(&self) -> bool {
        let text = wide(self.cue.text(self.remaining));
        // SAFETY: these are our own static control and its terminated cue text.
        // The scratch edit is never read, including for failure messages.
        unsafe {
            SetWindowTextW(self.label, text.as_ptr()) != 0
                && RedrawWindow(self.label, null(), null_mut(), 0x0101) != 0 // RDW_UPDATENOW | RDW_INVALIDATE
        }
    }

    fn stop_timer(&mut self) {
        if self.manual_start.take().is_some() {
            // SAFETY: only the timer of this owned frame is affected.
            unsafe { KillTimer(self.frame, COUNTDOWN_TIMER) };
        }
    }

    fn fail_paint(&mut self) {
        self.stop_timer();
        self.cue = Cue::UiFailed;
        self.clicked = false;
        self.paint_failed = true;
        self.paint();
    }

    fn show(&mut self, cue: Cue) -> bool {
        if !self.cue.allows(cue, self.clicked)
            || (self.cue == Cue::UiFailed && cue != Cue::UiFailed)
        {
            return false;
        }
        self.stop_timer();
        self.cue = cue;
        self.clicked = false;
        if cue == Cue::Manual {
            self.remaining = MANUAL.as_secs();
            // SAFETY: the timer posts WM_TIMER to our own procedure, with no callback.
            if unsafe { SetTimer(self.frame, COUNTDOWN_TIMER, 100, None) } == 0 {
                self.fail_paint();
                return false;
            }
            self.manual_start = Some(Instant::now());
        }
        if !self.paint() {
            self.fail_paint();
            return false;
        }
        self.paint_failed = false;
        true
    }

    fn tick(&mut self) {
        let Some(started) = self.manual_start else {
            return;
        };
        let remaining = seconds_left(started.elapsed());
        if remaining == 0 {
            self.stop_timer();
        }
        if remaining != self.remaining {
            self.remaining = remaining;
            if !self.paint() {
                self.fail_paint();
            }
        }
    }
}

unsafe extern "system" fn window_proc(window: Hwnd, message: u32, w: usize, l: isize) -> isize {
    if let Some(channel) = CHANNEL.get().filter(|channel| channel.message == message) {
        if l != channel.cookie {
            return 0;
        }
        return SURFACE.with(|surface| {
            let Ok(mut surface) = surface.try_borrow_mut() else {
                return 0;
            };
            let Some(surface) = surface.as_mut().filter(|surface| surface.frame == window) else {
                return 0;
            };
            if w == QUERY {
                // SAFETY: the label belongs to this frame, including during teardown.
                return if surface.paint_failed || unsafe { IsWindowVisible(surface.label) } == 0 {
                    0
                } else {
                    1 + isize::from(surface.clicked)
                };
            }
            isize::from(Cue::from_command(w).is_some_and(|cue| surface.show(cue)))
        });
    }
    if message == 0x0113 && w == COUNTDOWN_TIMER {
        // WM_TIMER
        SURFACE.with_borrow_mut(|surface| {
            if let Some(surface) = surface.as_mut() {
                surface.tick();
            }
        });
        return 0;
    }
    if message == 0x0002 {
        // WM_DESTROY
        // SAFETY: this is the only top-level window on the current thread.
        unsafe { PostQuitMessage(0) };
        return 0;
    }
    // SAFETY: forward the untouched message delivered by user32.
    unsafe { DefWindowProcW(window, message, w, l) }
}

fn operator_click(target: Hwnd, caption: bool) {
    let edit = SURFACE.with_borrow_mut(|surface| {
        let surface = surface.as_mut()?;
        if (caption && target != surface.frame)
            || ![surface.frame, surface.label, surface.edit].contains(&target)
        {
            return None;
        }
        // SAFETY: query only; a click on a background surface must not start a step.
        if unsafe { GetForegroundWindow() } != surface.frame {
            return None;
        }
        surface.clicked = true;
        (surface.cue == Cue::Start).then_some(surface.edit)
    });
    if let Some(edit) = edit {
        // SAFETY: focus the scratch control inside the frame the operator
        // just clicked, and only while our frame is already foreground.
        unsafe { SetFocus(edit) };
    }
}

fn make_window(channel: Channel) -> io::Result<()> {
    let &[title] = FRAME_TITLES else {
        return Err(io::Error::other("the attended fixture requires one frame"));
    };
    let class = wide(CLASS);
    // SAFETY: all handles are created and used on this thread. The class
    // procedure is static and the terminated strings live through each call.
    unsafe {
        let instance = GetModuleHandleW(null());
        let descriptor = WindowClass {
            style: 0,
            proc: window_proc,
            class_extra: 0,
            window_extra: 0,
            instance,
            icon: null_mut(),
            cursor: LoadCursorW(null_mut(), 32512 as *const u16), // IDC_ARROW
            background: 6 as Handle,
            menu: null(),
            name: class.as_ptr(),
        };
        if RegisterClassW(&descriptor) == 0 {
            return Err(io::Error::last_os_error());
        }
        let frame = CreateWindowExW(
            0,
            class.as_ptr(),
            wide(title).as_ptr(),
            0x00c8_0000, // WS_CAPTION | WS_SYSMENU
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        );
        if frame.is_null() {
            return Err(io::Error::last_os_error());
        }
        let dpi = GetDpiForWindow(frame) as i32;
        let mut work_area = [0; 4];
        // The frame starts on the primary monitor, whose work area excludes the taskbar.
        if SystemParametersInfoW(0x0030, 0, &mut work_area, 0) == 0 {
            // SPI_GETWORKAREA
            return Err(io::Error::last_os_error());
        }
        let [x, y, width, height] = frame_at(work_area, dpi).ok_or_else(|| {
            io::Error::other("not enough work area to display attended input cues")
        })?;
        if SetWindowPos(frame, null_mut(), x, y, width, height, 0x0014) == 0 {
            // SWP_NOACTIVATE | SWP_NOZORDER
            return Err(io::Error::last_os_error());
        }
        let surface = create_controls(frame, instance, dpi)?;
        CHANNEL.set(Some(channel));
        SURFACE.set(Some(surface));
        ShowWindow(frame, 4); // SW_SHOWNOACTIVATE
        if !SURFACE.with_borrow(|surface| surface.as_ref().is_some_and(Surface::paint)) {
            return Err(io::Error::other(
                "could not display the initial attended input cue",
            ));
        }
        let mut message: super::Message = std::mem::zeroed();
        let result = loop {
            match GetMessageW(&mut message, null_mut(), 0, 0) {
                -1 => break Err(io::Error::last_os_error()),
                0 => break Ok(()),
                _ => {
                    if message.message == 0x0201 {
                        // WM_LBUTTONDOWN
                        operator_click(message.window, false);
                    } else if message.message == 0x00a1 && message.wparam == 2 {
                        // WM_NCLBUTTONDOWN / HTCAPTION
                        operator_click(message.window, true);
                    }
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
            }
        };
        if result.is_err() {
            super::DestroyWindow(frame);
        }
        if let Some(surface) = SURFACE.take() {
            DeleteObject(surface.font);
        }
        result
    }
}

fn create_controls(frame: Hwnd, instance: Handle, dpi: i32) -> io::Result<Surface> {
    let scale = |dip| dip * dpi / 96;
    let mut client = [0; 4];
    // SAFETY: the children belong to the frame created on this thread. All
    // string and rectangle arguments live through their calls.
    unsafe {
        if GetClientRect(frame, &mut client) == 0 {
            return Err(io::Error::last_os_error());
        }
        let margin = scale(16);
        let width = client[2] - 2 * margin;
        let edit_top = client[3] - scale(56);
        let label = CreateWindowExW(
            0,
            wide("Static").as_ptr(),
            null(),
            0x5000_0001, // WS_CHILD | WS_VISIBLE | SS_CENTER (wraps text)
            margin,
            margin,
            width,
            edit_top - 2 * margin,
            frame,
            null_mut(),
            instance,
            null_mut(),
        );
        let edit = CreateWindowExW(
            0,
            wide("Edit").as_ptr(),
            null(),
            0x5080_0080, // WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL
            margin,
            edit_top,
            width,
            scale(36),
            frame,
            null_mut(),
            instance,
            null_mut(),
        );
        let font = CreateFontW(
            -scale(24),
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            1,
            0,
            0,
            0,
            0,
            wide("Segoe UI").as_ptr(),
        );
        if label.is_null() || edit.is_null() || font.is_null() {
            return Err(io::Error::last_os_error());
        }
        SendMessageW(label, 0x0030, font as usize, 0); // WM_SETFONT
        SendMessageW(edit, 0x0030, font as usize, 0);
        Ok(Surface {
            frame,
            label,
            edit,
            font,
            cue: Cue::Start,
            clicked: false,
            paint_failed: false,
            manual_start: None,
            remaining: 0,
        })
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterWindowMessageW(name: *const u16) -> u32;
    fn GetForegroundWindow() -> Hwnd;
    fn SetFocus(window: Hwnd) -> Hwnd;
    fn PostQuitMessage(exit_code: i32);
    fn LoadCursorW(instance: Handle, name: *const u16) -> Handle;
    fn SystemParametersInfoW(action: u32, w: u32, data: *mut [i32; 4], flags: u32) -> i32;
    fn GetDpiForWindow(window: Hwnd) -> u32;
    fn GetClientRect(window: Hwnd, rect: *mut [i32; 4]) -> i32;
    fn SetWindowPos(window: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn SendMessageW(window: Hwnd, message: u32, w: usize, l: isize) -> isize;
    fn IsWindowVisible(window: Hwnd) -> i32;
    fn GetClassNameW(window: Hwnd, class: *mut u16, max: i32) -> i32;
    fn RedrawWindow(window: Hwnd, rect: *const [i32; 4], region: Handle, flags: u32) -> i32;
    fn SetTimer(
        window: Hwnd,
        id: usize,
        ms: u32,
        callback: Option<unsafe extern "system" fn(Hwnd, u32, usize, u32)>,
    ) -> usize;
    fn KillTimer(window: Hwnd, id: usize) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> Handle;
    fn DeleteObject(object: Handle) -> i32;
}
