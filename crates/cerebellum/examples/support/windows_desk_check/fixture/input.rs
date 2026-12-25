//! What the typing, shortcut and pointer rows need from the fixture: a text
//! field and a password field that can be given the focus, a list that is a
//! window of its own and one that the frame draws itself. The probe reads all
//! of them straight from Windows, so it doesn't depend on the product's own
//! answers.

use super::{
    fixture_owner, increment, set_window_count, wide, window_count, window_identity_facts,
    GetDlgItem, Hwnd, Process, RemovePropW, CLASS, EDIT, FIRST, INVOKE, PASSWORD, WM_NCDESTROY,
};
use cerebellum_windows::{foreground_window_number, set_foreground_window, window_owner};
use std::{cell::Cell, io, ptr::null};

pub(in super::super) const MODE: &str = "--fixture-input";

/// Empty both fields and say what gets the focus: 1 for the password field, and
/// as in an app that draws its own fields 2 for the frame itself or 3 for a plain
/// window inside it.
const RESET: u32 = 0x8010;
/// The window in front hands the front to window `w` of process `l`. Windows
/// lets only the program in front give it away.
const GIVE_FRONT: u32 = 0x8011;

/// Let the dialog manager handle the keys, which moves the focus with Tab: 1 is
/// on, 0 off.
const DIALOG: u32 = 0x8012;
/// Answers how many characters the password field holds. Windows doesn't tell
/// another program.
const PASSWORD_LENGTH: u32 = 0x8013;

/// The same as [`GIVE_FRONT`] for a window that isn't a fixture's: the Edge that
/// the check started for a page of its own.
const HAND_FRONT: u32 = 0x8014;

const LIST: i32 = 110;
/// A window of the frame's own class inside it, which says nothing of itself.
const INNER: i32 = 111;
/// Where the frame's own list starts, in its client area. The child list is
/// above it, and the shared controls above that.
const OWN_LIST_TOP: i32 = 392;
const OWN_ROW: i32 = 20;
const ROWS: usize = 200;
const OWN_OFFSET: &str = "CerebellumDeskInputOffset";
const PASSWORD_CHANGES: &str = "CerebellumDeskInputPassword";
/// How many characters and shortcuts the frame itself and its inner window got.
const FRAME_CHARACTERS: &str = "CerebellumDeskInputCharacters";
const FRAME_SHORTCUTS: &str = "CerebellumDeskInputShortcuts";
/// The focus stays with the frame.
const NO_FIELD: i32 = 0;

const WM_SETFOCUS: u32 = 0x0007;
const WM_KEYDOWN: u32 = 0x0100;
const WM_CHAR: u32 = 0x0102;
const WM_SETTEXT: u32 = 0x000C;
const WM_GETTEXT: u32 = 0x000D;
const WM_GETTEXTLENGTH: u32 = 0x000E;
const WM_PAINT: u32 = 0x000F;
const WM_COMMAND: u32 = 0x0111;
const EN_CHANGE: usize = 0x0300;
const WM_MOUSEWHEEL: u32 = 0x020A;
const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const LB_ADDSTRING: u32 = 0x0180;
const LB_GETTOPINDEX: u32 = 0x018E;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static FOCUS: Cell<i32> = const { Cell::new(EDIT) };
    /// The frame whose keys go through the dialog manager.
    static DIALOG_FRAME: Cell<usize> = const { Cell::new(0) };
}

#[repr(C)]
struct Paint {
    context: usize,
    erase: i32,
    rect: [i32; 4],
    restore: i32,
    update: i32,
    reserved: [u8; 32],
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetFocus(window: Hwnd) -> Hwnd;
    fn GetParent(window: Hwnd) -> Hwnd;
    fn GetKeyState(key: i32) -> i16;
    fn IsDialogMessageW(dialog: Hwnd, message: *const super::Message) -> i32;
    fn GetWindowLongW(window: Hwnd, index: i32) -> i32;
    fn SetWindowLongW(window: Hwnd, index: i32, value: i32) -> i32;
    fn SendMessageW(window: Hwnd, message: u32, w: usize, l: isize) -> isize;
    fn SetWindowPos(
        window: Hwnd,
        after: Hwnd,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> i32;
    fn GetWindowRect(window: Hwnd, rect: *mut [i32; 4]) -> i32;
    fn InvalidateRect(window: Hwnd, rect: *const [i32; 4], erase: i32) -> i32;
    fn BeginPaint(window: Hwnd, paint: *mut Paint) -> usize;
    fn EndPaint(window: Hwnd, paint: *const Paint) -> i32;
    fn ClientToScreen(window: Hwnd, point: *mut [i32; 2]) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn TextOutW(context: usize, x: i32, y: i32, text: *const u16, length: i32) -> i32;
}

/// Prepare one of the fixture's windows. Only the first gets the lists; the
/// second exists because the handoff prompt expects the pair.
pub(super) fn start(frame: Hwnd) -> io::Result<()> {
    ACTIVE.set(true);
    if fixture_title(frame) != Some(FIRST.into()) {
        return Ok(());
    }
    for property in [
        OWN_OFFSET,
        PASSWORD_CHANGES,
        FRAME_CHARACTERS,
        FRAME_SHORTCUTS,
    ] {
        if !set_window_count(frame, property, 0) {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: the frame belongs to this thread and every string is terminated
    // and lives for its call.
    unsafe {
        // SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE.
        SetWindowPos(frame, std::ptr::null_mut(), 0, 0, 510, 620, 0x0016);
        // Both fields are stops of the Tab key: the password field is the next
        // one after the ordinary field.
        for field in [EDIT, PASSWORD] {
            const GWL_STYLE: i32 = -16;
            const WS_TABSTOP: i32 = 0x0001_0000;
            let field = GetDlgItem(frame, field);
            SetWindowLongW(
                field,
                GWL_STYLE,
                GetWindowLongW(field, GWL_STYLE) | WS_TABSTOP,
            );
        }
        let list = super::CreateWindowExW(
            0,
            wide("ListBox").as_ptr(),
            null(),
            0x50A0_0000, // WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL
            15,
            250,
            455,
            130,
            frame,
            LIST as super::Handle,
            super::GetModuleHandleW(null()),
            std::ptr::null_mut(),
        );
        if list.is_null() {
            return Err(io::Error::last_os_error());
        }
        let inner = super::CreateWindowExW(
            0,
            wide(CLASS).as_ptr(),
            null(),
            0x5000_0000, // WS_CHILD | WS_VISIBLE
            490,
            0,
            10,
            10,
            frame,
            INNER as super::Handle,
            super::GetModuleHandleW(null()),
            std::ptr::null_mut(),
        );
        if inner.is_null() {
            return Err(io::Error::last_os_error());
        }
        for row in 0..ROWS {
            let text = wide(format!("CK DESK LIST ROW {row}"));
            SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as isize);
        }
    }
    Ok(())
}

/// Give `message` to the dialog manager while a row asks for it. True when it
/// dealt with the message.
pub(super) fn dialog_message(message: &super::Message) -> bool {
    let frame = DIALOG_FRAME.get();
    // SAFETY: the frame belongs to this thread, and the message lives for the
    // call.
    frame != 0 && unsafe { IsDialogMessageW(frame as Hwnd, message) } != 0
}

fn fixture_title(frame: Hwnd) -> Option<String> {
    window_identity_facts(frame as usize as u32)
        .ok()
        .map(|facts| facts.title)
}

fn is_fixture(hwnd: u32) -> bool {
    window_identity_facts(hwnd).is_ok_and(|facts| facts.class == CLASS && facts.visible_style)
}

/// Handle a message of these rows. None leaves it to the shared procedure.
pub(super) fn observe(window: Hwnd, message: u32, w: usize, l: isize) -> Option<isize> {
    if matches!(message, GIVE_FRONT | HAND_FRONT) {
        let receiver = w as u32;
        let transferred = foreground_window_number() == Some(window as usize as u32)
            && (message == HAND_FRONT || is_fixture(receiver))
            && window_owner(receiver).is_ok_and(|(pid, _)| pid as isize == l);
        if transferred {
            set_foreground_window(receiver);
        }
        return Some(isize::from(transferred));
    }
    if !ACTIVE.get() {
        return None;
    }
    // SAFETY: each call names this thread's own window or its controls, and
    // every string and structure lives for its call.
    unsafe {
        let frame = GetParent(window);
        if !frame.is_null() {
            // The inner window only counts what it gets, for its frame.
            return match message {
                WM_CHAR if w >= 0x20 => {
                    increment(frame, FRAME_CHARACTERS);
                    Some(0)
                }
                WM_KEYDOWN if w == 0x53 && GetKeyState(0x11) < 0 => {
                    increment(frame, FRAME_SHORTCUTS);
                    Some(0)
                }
                _ => None,
            };
        }
        match message {
            RESET => {
                FOCUS.set(match w {
                    1 => PASSWORD,
                    2 => NO_FIELD,
                    3 => INNER,
                    _ => EDIT,
                });
                for field in [EDIT, PASSWORD] {
                    SendMessageW(
                        GetDlgItem(window, field),
                        WM_SETTEXT,
                        0,
                        wide("").as_ptr() as isize,
                    );
                }
                if foreground_window_number() == Some(window as usize as u32) {
                    SetFocus(match FOCUS.get() {
                        NO_FIELD => window,
                        field => GetDlgItem(window, field),
                    });
                }
                Some(1)
            }
            DIALOG => {
                DIALOG_FRAME.set(if w == 1 { window as usize } else { 0 });
                Some(1)
            }
            PASSWORD_LENGTH => Some(SendMessageW(
                GetDlgItem(window, PASSWORD),
                WM_GETTEXTLENGTH,
                0,
                0,
            )),
            // Windows gives the focus to the frame when it comes forward, and
            // typing needs a field that has it.
            WM_SETFOCUS if FOCUS.get() != NO_FIELD => {
                SetFocus(GetDlgItem(window, FOCUS.get()));
                Some(0)
            }
            // Control makes a control character of a letter, below the space.
            WM_CHAR if w >= 0x20 => {
                increment(window, FRAME_CHARACTERS);
                Some(0)
            }
            WM_KEYDOWN if w == 0x53 && GetKeyState(0x11) < 0 => {
                increment(window, FRAME_SHORTCUTS);
                Some(0)
            }
            WM_MOUSEWHEEL => {
                let offset = window_count(window, OWN_OFFSET)?;
                let turns = i32::from((w >> 16) as u16 as i16) / 120;
                let moved = offset.saturating_add_signed(-(turns as isize)).min(ROWS);
                set_window_count(window, OWN_OFFSET, moved);
                InvalidateRect(window, null(), 1);
                Some(0)
            }
            WM_PAINT => {
                let offset = window_count(window, OWN_OFFSET)?;
                let mut paint: Paint = std::mem::zeroed();
                let context = BeginPaint(window, &mut paint);
                for line in 0..8 {
                    let text = wide(format!("CK DESK DRAWN ROW {}", offset + line));
                    let y = OWN_LIST_TOP + line as i32 * OWN_ROW;
                    TextOutW(context, 15, y, text.as_ptr(), text.len() as i32 - 1);
                }
                EndPaint(window, &paint);
                Some(0)
            }
            WM_COMMAND if w == (EN_CHANGE << 16) | PASSWORD as usize => {
                increment(window, PASSWORD_CHANGES);
                Some(0)
            }
            WM_NCDESTROY => {
                for property in [
                    OWN_OFFSET,
                    PASSWORD_CHANGES,
                    FRAME_CHARACTERS,
                    FRAME_SHORTCUTS,
                ] {
                    RemovePropW(window, wide(property).as_ptr());
                }
                None
            }
            _ => None,
        }
    }
}

/// One message to a window that `owner` still owns, answered within 2 seconds.
/// The system copies the text buffers of these messages between processes.
fn ask(owner: &Process, window: Hwnd, message: u32, w: usize, l: isize) -> io::Result<usize> {
    if !window_owner(window as usize as u32).is_ok_and(|(pid, _)| pid == owner.pid()) {
        return Err(io::Error::other(
            "window is no longer owned by the probe fixture",
        ));
    }
    let mut result = 0;
    // SAFETY: the window was just checked to be our own fixture's, and every
    // pointer argument lives for this synchronous call.
    let answered =
        unsafe { super::SendMessageTimeoutW(window, message, w, l, 0x0002, 2_000, &mut result) };
    if answered == 0 {
        return Err(io::Error::other("the fixture did not answer in time"));
    }
    Ok(result)
}

/// The fixture's input window, as the probe sees it.
#[derive(Clone, Copy)]
pub(in super::super) struct Surface(pub(in super::super) u32);

impl Surface {
    fn control(self, owner: &Process, id: i32) -> io::Result<Hwnd> {
        if fixture_owner(self.0, FIRST) != Some(owner.pid()) {
            return Err(io::Error::other("the input window is gone"));
        }
        // SAFETY: this reads a child of our own window by its control number.
        let control = unsafe { GetDlgItem(self.0 as usize as Hwnd, id) };
        if control.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(control)
    }

    pub(in super::super) fn reset(self, owner: &Process, password: bool) -> io::Result<()> {
        ask(
            owner,
            self.0 as usize as Hwnd,
            RESET,
            usize::from(password),
            0,
        )
        .map(|_| ())
    }

    /// Take the focus away from every field, so that the frame itself has it, or
    /// the plain window inside it.
    pub(in super::super) fn focus_window(self, owner: &Process, inner: bool) -> io::Result<()> {
        let focus = if inner { 3 } else { 2 };
        ask(owner, self.0 as usize as Hwnd, RESET, focus, 0).map(|_| ())
    }

    /// How many characters, and how many Control+S, the frame itself or its inner
    /// window got.
    pub(in super::super) fn frame_input(self) -> io::Result<[usize; 2]> {
        let count = |property| {
            window_count(self.0 as usize as Hwnd, property)
                .ok_or_else(|| io::Error::other("the frame's count is gone"))
        };
        Ok([count(FRAME_CHARACTERS)?, count(FRAME_SHORTCUTS)?])
    }

    pub(in super::super) fn dialog_keys(self, owner: &Process, on: bool) -> io::Result<()> {
        ask(owner, self.0 as usize as Hwnd, DIALOG, usize::from(on), 0).map(|_| ())
    }

    pub(in super::super) fn password_length(self, owner: &Process) -> io::Result<usize> {
        ask(owner, self.0 as usize as Hwnd, PASSWORD_LENGTH, 0, 0)
    }

    pub(in super::super) fn set_text(self, owner: &Process, text: &str) -> io::Result<()> {
        let text = wide(text);
        let field = self.control(owner, EDIT)?;
        ask(owner, field, WM_SETTEXT, 0, text.as_ptr() as isize)?;
        ask(owner, field, EM_SETSEL, 0, 0).map(|_| ())
    }

    fn field_text(self, owner: &Process, id: i32) -> io::Result<String> {
        let mut text = vec![0_u16; 4096];
        let field = self.control(owner, id)?;
        let length = ask(
            owner,
            field,
            WM_GETTEXT,
            text.len(),
            text.as_mut_ptr() as isize,
        )?;
        text.truncate(length);
        Ok(String::from_utf16_lossy(&text))
    }

    pub(in super::super) fn text(self, owner: &Process) -> io::Result<String> {
        self.field_text(owner, EDIT)
    }

    /// How often the password field changed, as the fixture itself counts it.
    /// Windows doesn't let another program read what the field holds.
    pub(in super::super) fn password_changes(self) -> io::Result<usize> {
        window_count(self.0 as usize as Hwnd, PASSWORD_CHANGES)
            .ok_or_else(|| io::Error::other("the password count is gone"))
    }

    pub(in super::super) fn selection(self, owner: &Process) -> io::Result<(usize, usize)> {
        let packed = ask(owner, self.control(owner, EDIT)?, EM_GETSEL, 0, 0)?;
        Ok((packed & 0xffff, (packed >> 16) & 0xffff))
    }

    pub(in super::super) fn child_list_top(self, owner: &Process) -> io::Result<usize> {
        ask(owner, self.control(owner, LIST)?, LB_GETTOPINDEX, 0, 0)
    }

    pub(in super::super) fn own_list_top(self) -> io::Result<usize> {
        window_count(self.0 as usize as Hwnd, OWN_OFFSET)
            .ok_or_else(|| io::Error::other("the drawn list is gone"))
    }

    pub(in super::super) fn button(self, owner: &Process) -> io::Result<[i32; 4]> {
        rect(self.control(owner, INVOKE)?)
    }

    pub(in super::super) fn child_list(self, owner: &Process) -> io::Result<[i32; 4]> {
        rect(self.control(owner, LIST)?)
    }

    pub(in super::super) fn own_list(self) -> io::Result<[i32; 4]> {
        let mut corner = [15, OWN_LIST_TOP];
        // SAFETY: the point is writable for the call.
        if unsafe { ClientToScreen(self.0 as usize as Hwnd, &mut corner) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let [left, top] = corner;
        Ok([left, top, left + 300, top + 7 * OWN_ROW])
    }
}

fn rect(window: Hwnd) -> io::Result<[i32; 4]> {
    let mut rect = [0; 4];
    // SAFETY: the rectangle is writable for the call.
    if unsafe { GetWindowRect(window, &mut rect) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(rect)
}

/// Let `from`, whose window is in front, hand the front to `to`.
pub(in super::super) fn give_front(from: (&Process, u32), to: (&Process, u32)) -> io::Result<bool> {
    transfer_front(GIVE_FRONT, from, to)
}

/// [`give_front`] for a program that the check started and that isn't a fixture.
pub(in super::super) fn hand_front_to(
    from: (&Process, u32),
    to: (&Process, u32),
) -> io::Result<bool> {
    transfer_front(HAND_FRONT, from, to)
}

fn transfer_front(
    message: u32,
    (from, source): (&Process, u32),
    (to, receiver): (&Process, u32),
) -> io::Result<bool> {
    ask(
        from,
        source as usize as Hwnd,
        message,
        receiver as usize,
        to.pid() as isize,
    )
    .map(|transferred| transferred == 1)
}
