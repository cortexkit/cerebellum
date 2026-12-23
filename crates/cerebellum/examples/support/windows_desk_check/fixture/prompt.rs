use super::{fixture_owner, wide, CreateWindowExW, DestroyWindow, Handle, Hwnd, SetWindowTextW};
use super::{FIRST, SECOND};
use std::{cell::RefCell, ptr::null_mut};

const NO_ACTIVATE: u32 = 0x0010;
const KEEP_POSITION_AND_Z_ORDER: u32 = 0x0001 | 0x0002 | 0x0004;
const HWND_TOPMOST: Hwnd = -1isize as Hwnd;
const HWND_NOTOPMOST: Hwnd = -2isize as Hwnd;

#[repr(C)]
struct MonitorInfo {
    size: u32,
    monitor: [i32; 4],
    work_area: [i32; 4],
    flags: u32,
}

#[repr(C)]
struct TitleBarInfo {
    size: u32,
    rect: [i32; 4],
    states: [u32; 6],
}

#[link(name = "user32")]
unsafe extern "system" {
    fn MonitorFromWindow(window: Hwnd, flags: u32) -> Handle;
    fn GetMonitorInfoW(monitor: Handle, info: *mut MonitorInfo) -> i32;
    fn GetDpiForWindow(window: Hwnd) -> u32;
    fn GetWindowRect(window: Hwnd, rect: *mut [i32; 4]) -> i32;
    fn GetClientRect(window: Hwnd, rect: *mut [i32; 4]) -> i32;
    fn GetTitleBarInfo(window: Hwnd, info: *mut TitleBarInfo) -> i32;
    fn SetWindowPos(window: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn SendMessageW(window: Hwnd, message: u32, w: usize, l: isize) -> isize;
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

pub(in super::super) fn title_bar(hwnd: u32) -> Option<[i32; 4]> {
    let mut info = TitleBarInfo {
        size: std::mem::size_of::<TitleBarInfo>() as u32,
        rect: [0; 4],
        states: [0; 6],
    };
    // SAFETY: the initialized structure is writable for the call.
    (unsafe { GetTitleBarInfo(hwnd as Hwnd, &mut info) } != 0 && info.states[0] & 0x8000 == 0)
        .then_some(info.rect)
}

struct Prompt {
    window: Hwnd,
    sibling: u32,
    original: [i32; 4],
    banner: Hwnd,
    font: Handle,
}

thread_local! {
    static ACTIVE: RefCell<Option<Prompt>> = const { RefCell::new(None) };
}

/// Show the window with this title and banner text, or restore it.
pub(super) fn present(window: Hwnd, sibling: u32, texts: Option<(&str, &str)>) -> bool {
    let Some(texts) = texts else {
        // The layout is created and restored on the same fixture UI thread.
        let removed = ACTIVE.with_borrow_mut(|active| {
            if active
                .as_ref()
                .is_some_and(|prompt| prompt.window != window)
            {
                return Err(());
            }
            Ok(active.take())
        });
        return removed.is_ok_and(|prompt| prompt.is_none_or(Prompt::restore));
    };
    let pid = std::process::id();
    if fixture_owner(window as usize as u32, FIRST) != Some(pid)
        || fixture_owner(sibling, SECOND) != Some(pid)
        || ACTIVE.with_borrow(Option::is_some)
    {
        return false;
    }
    let Some((mut prompt, frame, dpi)) = Prompt::prepare(window, sibling) else {
        return false;
    };
    let shown = prompt.show(frame, dpi, texts);
    // Retain the original layout even on partial failure so the caller can
    // remove the prompt before proceeding with the normal fixture checks.
    ACTIVE.set(Some(prompt));
    shown
}

impl Prompt {
    fn prepare(window: Hwnd, sibling: u32) -> Option<(Self, [i32; 4], i32)> {
        let mut info = MonitorInfo {
            size: std::mem::size_of::<MonitorInfo>() as u32,
            monitor: [0; 4],
            work_area: [0; 4],
            flags: 0,
        };
        let mut original = [0; 4];
        // SAFETY: the helper owns the window and both out structures live for the calls.
        let dpi = unsafe {
            let monitor = MonitorFromWindow(window, 2); // MONITOR_DEFAULTTONEAREST
            if monitor.is_null()
                || GetMonitorInfoW(monitor, &mut info) == 0
                || GetWindowRect(window, &mut original) == 0
            {
                return None;
            }
            GetDpiForWindow(window) as i32
        };
        let frame = crate::setup::handoff_frame(info.work_area, dpi)?;
        Some((
            Self {
                window,
                sibling,
                original,
                banner: null_mut(),
                font: null_mut(),
            },
            frame,
            dpi,
        ))
    }

    fn show(
        &mut self,
        [x, y, width, height]: [i32; 4],
        dpi: i32,
        (title, banner): (&str, &str),
    ) -> bool {
        let scaled = |dip| dip * dpi / 96;
        // SAFETY: the caller checked that these are the thread's own A and B
        // fixtures. Only A is raised; NO_ACTIVATE leaves the click or the keys to
        // the person. All strings and output structures live for their calls.
        unsafe {
            if SetWindowPos(self.window, HWND_TOPMOST, x, y, width, height, NO_ACTIVATE) == 0 {
                return false;
            }
            let mut client = [0; 4];
            if GetClientRect(self.window, &mut client) == 0 {
                return false;
            }
            self.font = CreateFontW(
                -scaled(32),
                0,
                0,
                0,
                700,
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
            if self.font.is_null() {
                return false;
            }
            self.banner = CreateWindowExW(
                0,
                wide("Static").as_ptr(),
                wide(banner).as_ptr(),
                0x4000_0201, // WS_CHILD | SS_CENTERIMAGE | SS_CENTER
                0,
                client[3] - scaled(96),
                client[2],
                scaled(72),
                self.window,
                null_mut(),
                null_mut(),
                null_mut(),
            );
            if self.banner.is_null() {
                return false;
            }
            SendMessageW(self.banner, 0x0030, self.font as usize, 0); // WM_SETFONT
            super::ShowWindow(self.banner, 4); // SW_SHOWNOACTIVATE
            if !set_sibling_visible(self.sibling, false) {
                return false;
            }
            SetWindowTextW(self.window, wide(title).as_ptr()) != 0
        }
    }

    fn restore(self) -> bool {
        let [left, top, right, bottom] = self.original;
        // SAFETY: called by A's own window procedure. Destroy the owned banner
        // before freeing the font that it borrows, then restore A without activation.
        let restored = unsafe {
            let banner_removed = self.banner.is_null() || DestroyWindow(self.banner) != 0;
            if banner_removed && !self.font.is_null() {
                DeleteObject(self.font);
            }
            let moved = SetWindowPos(
                self.window,
                HWND_NOTOPMOST,
                left,
                top,
                right - left,
                bottom - top,
                NO_ACTIVATE,
            ) != 0;
            let titled = SetWindowTextW(self.window, wide(FIRST).as_ptr()) != 0;
            banner_removed && moved && titled
        };
        set_sibling_visible(self.sibling, true) && restored
    }
}

fn set_sibling_visible(sibling: u32, visible: bool) -> bool {
    // B can be hidden when restoring, so check the class, title and PID without
    // requiring its visible style.
    if !super::window_identity_facts(sibling).is_ok_and(|facts| {
        facts.pid == std::process::id() && facts.class == super::CLASS && facts.title == SECOND
    }) {
        return false;
    }
    let visibility = if visible { 0x0040 } else { 0x0080 }; // SWP_SHOWWINDOW / SWP_HIDEWINDOW
                                                            // SAFETY: the sibling is the exact owned B frame. Only its visibility changes.
    unsafe {
        SetWindowPos(
            sibling as Hwnd,
            null_mut(),
            0,
            0,
            0,
            0,
            NO_ACTIVATE | KEEP_POSITION_AND_Z_ORDER | visibility,
        ) != 0
    }
}
