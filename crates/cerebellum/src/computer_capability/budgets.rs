//! Work phases and action budgets for desktop requests.

use cerebellum_core::budgets::{budget, lookup, ActionBudget, PREFLIGHT_MS, TARGET_CHECK_MS};

pub const AX_STEP_MS: u64 = 1_000;
pub const AX_TREE_PHASE_MS: u64 = 1_000;
pub const AX_MENU_PHASE_MS: u64 = 1_000;
// A read that finds a window showing only its own buttons waits once and
// reads that window again, bounded like the tree read.
pub const SHELL_RETRY_PHASE_MS: u64 =
    cerebellum_computer::app_state::source::SHELL_RETRY_DELAY_MS + AX_TREE_PHASE_MS;
pub const COMPUTER_SETTLE_MS: u64 = 500;
/// An action that shows the agent's badge waits for the badge to arrive on
/// the element before it acts, so the click and the badge's tap animation
/// happen together. This is the longest that wait can be: the badge's
/// geometry read, then its longest animation (a first appearance's entry; a
/// glide is shorter). Taken from the cursor's own timeline, so a change to
/// the entry or glide timing changes this budget with it.
pub const CURSOR_ARRIVAL_MS: u64 =
    crate::computer_capability::cursor::ARRIVAL_CAP.as_millis() as u64;
pub const COMPUTER_OBSERVE_MS: u64 = 1_000;
pub const KEYS_OBSERVE_MS: u64 = 1_500;
pub const MOVE_OBSERVE_MS: u64 = 200;
pub const DRAG_OBSERVE_MS: u64 = 2_000;
pub const SCROLL_OBSERVE_MS: u64 = 500;
pub const FRONTING_READ_MS: u64 = 300;
/// Needs-front app-grant bracket (shortcuts and pictures), counted from the
/// front request to its deadline. After the deadline nothing new is posted
/// or captured, and by the deadline the restore of the previous application
/// has been requested. Whether and when that restore is confirmed is
/// reported (the bracket's measured interval), not promised within this
/// bound. The vocabulary row's `maximum_fronting_bracket_interval_ms`
/// describes the takeover bracket; app-grant needs-front shortcuts use this
/// budget instead.
pub const FRONTING_BRACKET_MS: u64 = 200;
#[cfg(all(target_os = "linux", feature = "desk-probe"))]
pub(crate) const FRONTING_BRACKET_SOURCE: (&str, u32) = (file!(), line!() - 2);
/// Linux X11 app-grant typing, from the front request to the deadline for
/// requesting the restore. No new down is committed after +950 ms; its write
/// uses the 1 s held-input I/O bound. The restore is conditional: it
/// is declined on person input, on input the front may still hold, or when
/// the target is no longer the proven active window, and its confirmation is
/// reported rather than promised within this bound.
#[cfg(target_os = "linux")]
pub(crate) const X11_TYPING_FRONTING_BRACKET_MS: u64 = 1_000;
#[cfg(all(target_os = "linux", feature = "desk-probe"))]
pub(crate) const X11_TYPING_FRONTING_BRACKET_SOURCE: (&str, u32) = (file!(), line!() - 2);
/// Windows app-grant typing and shortcuts, for each piece of up to 32 UTF-16
/// units, from the front request to the deadline for sending new input.
/// The driver can wait longer for input it has already sent and seen at the
/// hook. Reading the field, sending its keys, and normally confirming the
/// piece take more time on busy machines than `FRONTING_BRACKET_MS` allows.
#[cfg(windows)]
pub(crate) const WINDOWS_INPUT_FRONTING_BRACKET_MS: u64 = 500;
/// How far before `FRONTING_BRACKET_MS` an app-use front's restore reserve
/// starts, so that the restore request itself, not merely the start of the
/// work leading to it, is made by the deadline. The work between the start
/// of the owner's restore preparation and the native restore request is two
/// frontmost readings (each a window-server window list), two reads of the
/// hardware observer's timestamps, the previous application's start-time
/// check and the accessibility write on an element resolved when the front
/// was registered. The in-memory reserve adds the recent worst time spent
/// finishing the action after the reserve starts and starting the restore
/// thread to the recent worst preparation time through the native write.
/// Measured on a desk
/// (two window-list reads and a start-time read, 40 runs): median about
/// 1 ms, 90th percentile about 5 ms, slowest 33 ms. This floor covers the
/// slowest with room for scheduling; a preparation measured slower raises
/// the reserve, up to `RESTORE_PREPARATION_RESERVE_MAX_MS`.
pub const RESTORE_PREPARATION_RESERVE_MS: u64 = 50;
/// Extra room above a measured preparation for variation in caller-side work.
pub const RESTORE_PREPARATION_SLACK_MS: u64 = 10;
/// The most the restore reserve starts early: half the bracket, to leave
/// time to act. A key release unsettled at the deadline holds the restore
/// until it settles confirmed. In-flight work may overrun the reserve or
/// deadline, including window-server setup and focus,
/// listing or visibility reads; event posts, auth preparation and
/// `AXIsProcessTrusted`; a process lookup; capture or a pixel copy while
/// holding the lock the caller needs to mark the capture `abandoned` on
/// timeout; thread creation; and the restore's own write.
/// An owner that never returns cannot restore or hand off the obligation.
/// If it returns past the deadline before writing, the first restore write
/// is refused and terminal cleanup can start the late watch.
pub const RESTORE_PREPARATION_RESERVE_MAX_MS: u64 = 100;
/// How long a fronted picture read may keep the fronting lock from its
/// start. Its pixels are refused past `FRONTING_BRACKET_MS` anyway; this
/// bounds only how long a read whose synchronous step never returns can
/// keep every other front waiting. Past it the lock is released as for a
/// read whose capture timed out, and module health counts the read
/// (`pictureReadsPastLifetime`).
pub const PICTURE_READ_LIFETIME_MS: u64 = 5_000;
// Bringing the target app to the front, for an action that needs it there.
// Only one call fronts an app at a time, process-wide; a caller waits this
// long for that lock, then stops with `fronting_busy`.
pub const FRONTING_LOCK_WAIT_MS: u64 = 1_000;
// The longest an action waits for its target to come to the front, whether it
// stays there (foreground mode) or is put back afterwards.
pub const FRONT_WAIT_MS: u64 = 300;
// A press on an element that is disabled while its app is in the background
// fronts the app, then polls the element for this long until it is enabled.
pub const ENABLE_POLL_MS: u64 = 500;
// Putting the previously frontmost app back has its own accessibility budget,
// so a call whose work time has run out can still restore.
pub const RESTORE_AX_MS: u64 = 300;
// A task for one pending activation, never an idle timer. The desk probe's
// request-to-landing latency distribution will determine this allowance.
pub const LATE_ACTIVATION_WATCH_MS: u64 = 5_000;
pub const SYNTHETIC_POST_PHASE_MS: u64 = 5_000;
// An editor whose content is controlled by page script (Discord's search box,
// for one) re-renders after each character; a character that arrives before
// that render lands at the caret's old position, so fast typing comes out
// reversed. Twenty milliseconds leaves more than one 60-Hz render frame
// between character pairs.
pub const TYPE_CHARACTER_INTERVAL_MS: u64 = 20;
// Callers give up on a call after about 60 seconds. The typing itself must
// leave room within that for admission, the on-screen agent cursor gliding to
// the field before the first key, and reading the field back afterwards, so
// pacing plus the existing posting overhead get 45 seconds.
pub const TYPE_POST_PHASE_MS: u64 = 45_000;
pub const TYPE_MAX_CHARACTERS: usize =
    ((TYPE_POST_PHASE_MS - SYNTHETIC_POST_PHASE_MS) / TYPE_CHARACTER_INTERVAL_MS) as usize;
pub const CAPTURE_IMAGE_MS: u64 = 2_000;
pub const INVENTORY_MS: u64 = 2_000;
pub const OPEN_APP_LAUNCH_MS: u64 = 120_000;
pub const WAIT_MS: u64 = 30_000;
pub const RESOLUTION_LIMIT_MS: u64 = 2_000;
pub const MAX_ELEMENT_PRESSES: u64 = 8;

// Five keyboard releases (four modifiers and a key), plus a mouse release.
pub const SYNTHETIC_RELEASE_MS: u64 = 6 * AX_STEP_MS;

// Each executing computer call holds two permits (work and release), so 8
// lets four calls on different applications run at once, as computer calls
// on different applications could before permits existed.
// The bound exists to cap the threads stuck applications can hold, not to
// serialize healthy ones; no budget or reply formula depends on it.
pub const MAX_BLOCKING_WORKERS_COMPUTER: usize = 8;

budget!(
    COMPUTER_READ_STATE,
    "read_state",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("fronting_lock", FRONTING_LOCK_WAIT_MS, 1),
        ("front", FRONT_WAIT_MS, 1),
        ("focus", AX_STEP_MS, 1),
        ("tree", AX_TREE_PHASE_MS, 1),
        ("shell_retry", SHELL_RETRY_PHASE_MS, 1),
        ("menubar", AX_MENU_PHASE_MS, 1),
        ("fronting_read", FRONTING_READ_MS, 1),
        ("settle", COMPUTER_SETTLE_MS, 1),
        ("image", CAPTURE_IMAGE_MS, 1),
    ]
);
budget!(
    COMPUTER_WAIT,
    "wait",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("poll", WAIT_MS, 1),
        ("final_read", AX_STEP_MS, 1),
    ]
);
budget!(
    COMPUTER_OPEN_APP,
    "open_app",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("inventory", INVENTORY_MS, 1),
        ("url_scheme", TARGET_CHECK_MS, 1),
        ("fronting_lock", FRONTING_LOCK_WAIT_MS, 1),
        ("front", FRONT_WAIT_MS, 1),
        ("launch", OPEN_APP_LAUNCH_MS, 1),
        ("ready_read", AX_STEP_MS, 1),
    ]
);
budget!(
    COMPUTER_LIST_APPS,
    "list_apps",
    [
        ("running_apps", AX_STEP_MS, 1),
        ("installed_apps", INVENTORY_MS, 1),
    ]
);
// Actions that may bring their target app to the front reserve the fronting
// lock wait and the front wait once per call. A press also reserves, for each
// press, the read that decides whether the element needs its app in front,
// the poll for the element to become enabled there, and putting the
// previously frontmost app back.
budget!(
    COMPUTER_PRESS_ELEMENT,
    "press_element",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("needs_front_read", AX_STEP_MS, MAX_ELEMENT_PRESSES),
        ("cursor_arrival", CURSOR_ARRIVAL_MS, MAX_ELEMENT_PRESSES),
        ("fronting_lock", FRONTING_LOCK_WAIT_MS, 1),
        ("front", FRONT_WAIT_MS, 1),
        ("enable_poll", ENABLE_POLL_MS, MAX_ELEMENT_PRESSES),
        ("press", AX_STEP_MS, MAX_ELEMENT_PRESSES),
        ("settle", COMPUTER_SETTLE_MS, MAX_ELEMENT_PRESSES),
        ("restore", RESTORE_AX_MS, MAX_ELEMENT_PRESSES),
        ("observe", COMPUTER_OBSERVE_MS, MAX_ELEMENT_PRESSES),
    ]
);
budget!(
    COMPUTER_PRESS_POINT,
    "press_point",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("hit_test", AX_STEP_MS, 1),
        ("needs_front_read", AX_STEP_MS, 1),
        ("cursor_arrival", CURSOR_ARRIVAL_MS, 1),
        ("fronting_lock", FRONTING_LOCK_WAIT_MS, 1),
        ("front", FRONT_WAIT_MS, 1),
        ("enable_poll", ENABLE_POLL_MS, 1),
        ("press", AX_STEP_MS, 1),
        ("settle", COMPUTER_SETTLE_MS, 1),
        ("restore", RESTORE_AX_MS, 1),
        ("observe", COMPUTER_OBSERVE_MS, 1),
    ]
);
budget!(
    COMPUTER_WRITE_TEXT,
    "write_text",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("target", AX_STEP_MS, 1),
        ("cursor_arrival", CURSOR_ARRIVAL_MS, 1),
        ("fronting_lock", FRONTING_LOCK_WAIT_MS, 1),
        ("front", FRONT_WAIT_MS, 1),
        ("write", AX_STEP_MS, 1),
        ("web_post", TYPE_POST_PHASE_MS, 1),
        ("read_back", AX_STEP_MS, 1),
        ("settle", COMPUTER_SETTLE_MS, 1),
        ("observe", COMPUTER_OBSERVE_MS, 1),
    ]
);
budget!(
    COMPUTER_TYPE,
    "type",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("security", AX_STEP_MS, 1),
        ("cursor_arrival", CURSOR_ARRIVAL_MS, 1),
        ("fronting_lock", FRONTING_LOCK_WAIT_MS, 1),
        ("front", FRONT_WAIT_MS, 1),
        ("fronting", FRONTING_BRACKET_MS, 1),
        ("focus", AX_STEP_MS, 1),
        ("post", TYPE_POST_PHASE_MS, 1),
        ("read_back", AX_STEP_MS, 1),
        ("settle", COMPUTER_SETTLE_MS, 1),
        ("observe", COMPUTER_OBSERVE_MS, 1),
    ]
);
budget!(
    COMPUTER_KEYS,
    "keys",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("cursor_arrival", CURSOR_ARRIVAL_MS, 1),
        ("fronting_lock", FRONTING_LOCK_WAIT_MS, 1),
        ("front", FRONT_WAIT_MS, 1),
        ("fronting", FRONTING_BRACKET_MS, 1),
        ("focus", AX_STEP_MS, 1),
        ("post", SYNTHETIC_POST_PHASE_MS, 1),
        ("settle", COMPUTER_SETTLE_MS, 1),
        ("observe", KEYS_OBSERVE_MS, 1),
    ]
);
budget!(
    COMPUTER_TAKEOVER_MOVE,
    "takeover_move",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("placement", AX_STEP_MS, 2),
        ("focus", AX_STEP_MS, 1),
        ("post", SYNTHETIC_POST_PHASE_MS, 1),
        ("observe", MOVE_OBSERVE_MS, 1),
    ]
);
budget!(
    COMPUTER_TAKEOVER_DRAG,
    "takeover_drag",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("placement", AX_STEP_MS, 2),
        ("focus", AX_STEP_MS, 1),
        ("post", SYNTHETIC_POST_PHASE_MS, 1),
        ("observe", DRAG_OBSERVE_MS, 1),
    ]
);
budget!(
    COMPUTER_TAKEOVER_SCROLL,
    "takeover_scroll",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("placement", AX_STEP_MS, 2),
        ("focus", AX_STEP_MS, 1),
        ("post", SYNTHETIC_POST_PHASE_MS, 1),
        ("observe", SCROLL_OBSERVE_MS, 1),
    ]
);
budget!(
    COMPUTER_TAKEOVER_CLICK,
    "takeover_click",
    [
        ("preflight", PREFLIGHT_MS, 1),
        ("placement", AX_STEP_MS, 2),
        ("fronting_lock", FRONTING_LOCK_WAIT_MS, 1),
        ("focus", AX_STEP_MS, 1),
        ("post", SYNTHETIC_POST_PHASE_MS, 1),
        ("observe", MOVE_OBSERVE_MS, 1),
    ]
);
pub const COMPUTER_ACTIONS: [ActionBudget; 13] = [
    COMPUTER_TAKEOVER_CLICK,
    COMPUTER_READ_STATE,
    COMPUTER_WAIT,
    COMPUTER_OPEN_APP,
    COMPUTER_LIST_APPS,
    COMPUTER_PRESS_ELEMENT,
    COMPUTER_PRESS_POINT,
    COMPUTER_WRITE_TEXT,
    COMPUTER_TYPE,
    COMPUTER_KEYS,
    COMPUTER_TAKEOVER_MOVE,
    COMPUTER_TAKEOVER_DRAG,
    COMPUTER_TAKEOVER_SCROLL,
];

pub fn computer(action: &str) -> Option<&'static ActionBudget> {
    lookup(&COMPUTER_ACTIONS, action)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_keyboard_fronting_stays_at_200_ms() {
        assert_eq!(FRONTING_BRACKET_MS, 200);
        #[cfg(target_os = "linux")]
        assert_eq!(X11_TYPING_FRONTING_BRACKET_MS, 1_000);
        #[cfg(windows)]
        assert_eq!(WINDOWS_INPUT_FRONTING_BRACKET_MS, 500);
    }
}
