//! What the lock-screen phase's fixture window counts for itself: the presses,
//! edits and wheel turns it receives, and the lock and unlock notices Windows sends
//! it. The probe reads the counts and judges the product's answers by them.
//!
//! The window registers for the notices itself. The product's own watcher for
//! the same notices may run once per process, and the probe's process already
//! belongs to the product under test.

use super::{
    increment, set_window_count, wide, window_count, GetDlgItem, Hwnd, RemovePropW, SetWindowTextW,
    EDIT, INVOKE, LABEL, WM_NCDESTROY,
};
use crate::lock_order::{Counts, Session, LOCKED_LABEL};
use std::{
    cell::{Cell, RefCell},
    io,
};

pub(in super::super) const MODE: &str = "--fixture-lock";
/// The text field's text before the probe writes to it.
pub(in super::super) const FIRST_VALUE: &str = "CK DESK ORDINARY";

const PRESSES: &str = "CerebellumDeskLockPresses";
const EDITS: &str = "CerebellumDeskLockEdits";
const TURNS: &str = "CerebellumDeskLockTurns";
const WHILE_LOCKED: &str = "CerebellumDeskLockWhileLocked";
const LOCKS: &str = "CerebellumDeskLockLocks";
const UNLOCKS: &str = "CerebellumDeskLockUnlocks";
const PROPERTIES: [&str; 6] = [PRESSES, EDITS, TURNS, WHILE_LOCKED, LOCKS, UNLOCKS];

const WM_SETFOCUS: u32 = 0x0007;
const WM_COMMAND: u32 = 0x0111;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const BN_CLICKED: usize = 0;
const EN_CHANGE: usize = 0x0300;
const WTS_SESSION_LOCK: usize = 7;
const WTS_SESSION_UNLOCK: usize = 8;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static VALUE: RefCell<String> = const { RefCell::new(String::new()) };
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SetFocus(window: Hwnd) -> Hwnd;
    fn GetWindowTextW(window: Hwnd, text: *mut u16, capacity: i32) -> i32;
    fn SetWindowPos(
        window: Hwnd,
        after: Hwnd,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        flags: u32,
    ) -> i32;
}

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSRegisterSessionNotification(window: Hwnd, flags: u32) -> i32;
    fn WTSUnRegisterSessionNotification(window: Hwnd) -> i32;
}

impl super::Process {
    /// The fixture's own counts, or None once it no longer publishes them.
    pub(in super::super) fn lock_counts(&self, frame: u32) -> Option<Counts> {
        Some(Counts {
            presses: self.count(frame, PRESSES)?,
            edits: self.count(frame, EDITS)?,
            turns: self.count(frame, TURNS)?,
            while_locked: self.count(frame, WHILE_LOCKED)?,
        })
    }

    pub(in super::super) fn lock_session(&self, frame: u32) -> Option<Session> {
        Some(Session {
            locks: self.count(frame, LOCKS)?,
            unlocks: self.count(frame, UNLOCKS)?,
        })
    }
}

/// Start counting on the finished frame. Its controls exist already, so the
/// text they were created with is not counted as an edit.
pub(super) fn start(frame: Hwnd) -> io::Result<()> {
    // SAFETY: the frame belongs to this thread; flag 0 asks for this session.
    if unsafe { WTSRegisterSessionNotification(frame, 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    for property in PROPERTIES {
        if !set_window_count(frame, property, 0) {
            return Err(io::Error::last_os_error());
        }
    }
    // Taller than the window that covers it, so its lower part stays under the
    // pointer. SAFETY: the frame belongs to this thread; the flags keep its
    // place, order and activation.
    if unsafe { SetWindowPos(frame, std::ptr::null_mut(), 0, 0, 510, 520, 0x0016) } == 0 {
        return Err(io::Error::last_os_error());
    }
    VALUE.set(FIRST_VALUE.into());
    ACTIVE.set(true);
    Ok(())
}

fn action(window: Hwnd, property: &str) {
    if window_count(window, LOCKS) > window_count(window, UNLOCKS) {
        increment(window, WHILE_LOCKED);
    }
    increment(window, property);
}

/// Whether the text field holds a new value. One write can send more than one
/// change notice, so the notices themselves are not counted.
fn new_value(window: Hwnd) -> bool {
    let mut text = [0; 128];
    // SAFETY: the buffer is writable for its length, and the text field is a
    // child of this thread's own window.
    let length = unsafe {
        GetWindowTextW(
            GetDlgItem(window, EDIT),
            text.as_mut_ptr(),
            text.len() as i32,
        )
    };
    let now = String::from_utf16_lossy(&text[..length.max(0) as usize]);
    !now.is_empty() && VALUE.replace(now.clone()) != now
}

fn label(window: Hwnd, text: &str) {
    // SAFETY: the label is a child of this thread's own window and the text is
    // terminated.
    unsafe { SetWindowTextW(GetDlgItem(window, LABEL), wide(text).as_ptr()) };
}

/// Handle a message for the lock-screen fixture. None leaves it to the shared
/// fixture procedure, as does every message of the other fixtures.
pub(super) fn observe(window: Hwnd, message: u32, w: usize) -> Option<isize> {
    if !ACTIVE.get() {
        return None;
    }
    match (message, w) {
        (WM_NCDESTROY, _) => {
            // SAFETY: clean up our own window's registration and properties.
            unsafe {
                WTSUnRegisterSessionNotification(window);
                for property in PROPERTIES {
                    RemovePropW(window, wide(property).as_ptr());
                }
            }
            return None;
        }
        // Typing goes to the focused control, so a frame that comes forward
        // passes focus to its text field.
        // SAFETY: the text field is a child of this thread's own window.
        (WM_SETFOCUS, _) => unsafe {
            SetFocus(GetDlgItem(window, EDIT));
        },
        (WM_COMMAND, w) if w & 0xffff == INVOKE as usize && (w >> 16) & 0xffff == BN_CLICKED => {
            action(window, PRESSES);
            label(window, "CK DESK PRESSED");
        }
        (WM_COMMAND, w) if w & 0xffff == EDIT as usize && (w >> 16) & 0xffff == EN_CHANGE => {
            if new_value(window) {
                action(window, EDITS);
            }
        }
        (WM_MOUSEWHEEL, _) => action(window, TURNS),
        (WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK) => {
            increment(window, LOCKS);
            label(window, LOCKED_LABEL);
        }
        (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK) => increment(window, UNLOCKS),
        _ => return None,
    }
    Some(0)
}
