//! Watching another application's window move, resize or leave the screen, so
//! the agent cursor's badge can stay on its element or hide with its window.
//!
//! One thread, started the first time a window is watched, runs a Core
//! Foundation run loop that sleeps until something happens. Each watched
//! window has its own accessibility observer, whose notifications for that
//! window (moved, resized, minimized, destroyed) and its application (hidden)
//! wake the thread; a kqueue registered for each watched application's exit
//! wakes it when the application quits, which
//! some applications do without reporting their windows destroyed. Nothing
//! runs here between those events. If an application refuses a visibility
//! notification, the caller polls only that state while its badge is shown.
//!
//! Every observer is created, used and released on that one thread, so a
//! notification can never race the removal of its watch. Each notification
//! names its watch by number, not by pointer: one arriving for a watch already
//! removed finds nothing and is ignored.
//!
//! The watch for macOS's permission windows (`permission_window`) runs on the
//! same thread and shares the exit registrations.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use objc2_core_foundation::{
    kCFFileDescriptorReadCallBack, kCFRunLoopDefaultMode, CFFileDescriptor, CFOptionFlags,
    CFRetained, CFRunLoop, CFRunLoopSource, CFString, CFType,
};

use crate::ax_state::{owned, AxRetainedElement};

type CfTypeRef = *const c_void;

const AX_ERROR_SUCCESS: i32 = 0;
const MOVED: &str = "AXMoved";
const RESIZED: &str = "AXResized";
const DESTROYED: &str = "AXUIElementDestroyed";
const MINIATURIZED: &str = "AXWindowMiniaturized";
const APPLICATION_HIDDEN: &str = "AXApplicationHidden";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NotificationTarget {
    Window,
    Application,
}

const NOTIFICATIONS: [(&str, NotificationTarget); 5] = [
    (MOVED, NotificationTarget::Window),
    (RESIZED, NotificationTarget::Window),
    (DESTROYED, NotificationTarget::Window),
    (MINIATURIZED, NotificationTarget::Window),
    (APPLICATION_HIDDEN, NotificationTarget::Application),
];

fn register_notifications(
    mut add: impl FnMut(&'static str, NotificationTarget) -> bool,
) -> Option<u8> {
    let mut poll = 0;
    for (name, target) in NOTIFICATIONS {
        if !add(name, target) {
            match name {
                MINIATURIZED => poll |= 1,
                APPLICATION_HIDDEN => poll |= 2,
                _ => return None,
            }
        }
    }
    Some(poll)
}

fn notification_change(name: &str) -> Option<AxWindowChange> {
    match name {
        MOVED => Some(AxWindowChange::Moved),
        RESIZED => Some(AxWindowChange::Resized),
        DESTROYED | MINIATURIZED | APPLICATION_HIDDEN => Some(AxWindowChange::Gone),
        _ => None,
    }
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    pub(crate) fn AXObserverCreate(
        application: c_int,
        callback: unsafe extern "C" fn(CfTypeRef, CfTypeRef, CfTypeRef, *mut c_void),
        observer: *mut CfTypeRef,
    ) -> i32;
    pub(crate) fn AXObserverAddNotification(
        observer: CfTypeRef,
        element: CfTypeRef,
        notification: CfTypeRef,
        refcon: *mut c_void,
    ) -> i32;
    pub(crate) fn AXObserverRemoveNotification(
        observer: CfTypeRef,
        element: CfTypeRef,
        notification: CfTypeRef,
    ) -> i32;
    pub(crate) fn AXObserverGetRunLoopSource(observer: CfTypeRef) -> CfTypeRef;
    fn AXUIElementGetPid(element: CfTypeRef, pid: *mut c_int) -> i32;
    pub(crate) fn AXUIElementCreateApplication(pid: c_int) -> CfTypeRef;
}

use crate::kqueue::{
    kevent, kqueue, KernelEvent, Timespec, EVFILT_PROC, EV_ADD, EV_DELETE, EV_ONESHOT, NOTE_EXIT,
};

/// What happened to a watched window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AxWindowChange {
    Moved,
    Resized,
    /// The window left the screen, its application quit, or the watch could
    /// not be installed safely. The watch reports nothing after this.
    Gone,
}

type Changed = Arc<dyn Fn(AxWindowChange) + Send + Sync>;

struct Watch {
    observer: CFRetained<CFType>,
    window: AxRetainedElement,
    application: AxRetainedElement,
    pid: c_int,
    changed: Changed,
}

thread_local! {
    /// The live watches, by number. Only the follower thread touches it.
    static WATCHES: RefCell<HashMap<u64, Watch>> = RefCell::new(HashMap::new());
}

struct Follower {
    run_loop: CFRetained<CFRunLoop>,
    exits: c_int,
}

// SAFETY: the run loop is only used to schedule blocks on its own thread and
// to wake it, both of which Core Foundation documents as safe from any
// thread; the kqueue descriptor is a plain integer the kernel synchronises.
unsafe impl Send for Follower {}
// SAFETY: as above.
unsafe impl Sync for Follower {}

static FOLLOWER: OnceLock<Option<Follower>> = OnceLock::new();
static NEXT_WATCH: AtomicU64 = AtomicU64::new(1);

fn follower() -> Option<&'static Follower> {
    FOLLOWER
        .get_or_init(|| {
            let (ready, started) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("agent-cursor-window-follow".into())
                .spawn(move || run_follower(ready))
                .ok()?;
            started.recv().ok().flatten()
        })
        .as_ref()
}

fn run_follower(ready: std::sync::mpsc::Sender<Option<Follower>>) {
    // SAFETY: creates a kqueue descriptor, or -1.
    let exits = unsafe { kqueue() };
    if exits < 0 {
        let _ = ready.send(None);
        return;
    }
    // SAFETY: the descriptor is owned by the CFFileDescriptor from here on,
    // which closes it if it is ever invalidated; no context is passed.
    let descriptor =
        unsafe { CFFileDescriptor::new(None, exits, true, Some(on_exit), std::ptr::null()) };
    let (Some(descriptor), Some(run_loop)) = (descriptor, CFRunLoop::current()) else {
        let _ = ready.send(None);
        return;
    };
    let Some(source) = CFFileDescriptor::new_run_loop_source(None, Some(&descriptor), 0) else {
        let _ = ready.send(None);
        return;
    };
    // SAFETY: kCFRunLoopDefaultMode is a constant string Core Foundation
    // exports for the life of the process, so the reference never dangles.
    let mode = unsafe { kCFRunLoopDefaultMode };
    run_loop.add_source(Some(&source), mode);
    descriptor.enable_call_backs(kCFFileDescriptorReadCallBack);
    let _ = ready.send(Some(Follower {
        run_loop: run_loop.clone(),
        exits,
    }));
    // The exit source never goes away, so this sleeps until a notification,
    // an exit or a scheduled block, for the life of the process.
    CFRunLoop::run();
}

/// Run `work` on the follower thread, soon. Never waits for it.
pub(crate) fn on_follower(work: impl FnOnce() + Send + 'static) -> bool {
    let Some(follower) = follower() else {
        return false;
    };
    // The block may be called only once by Core Foundation, but its type
    // must be callable many times; the work is taken out on the first call.
    let work = Mutex::new(Some(work));
    let block = block2::RcBlock::new(move || {
        if let Some(work) = work.lock().ok().and_then(|mut work| work.take()) {
            work();
        }
    });
    // SAFETY: CFRunLoopPerformBlock may be called from any thread; it copies
    // the block, and the mode is a process-lifetime constant.
    unsafe {
        let mode = kCFRunLoopDefaultMode.map(|mode| -> &CFType { mode });
        follower.run_loop.perform_block(mode, Some(&block));
    }
    follower.run_loop.wake_up();
    true
}

/// A running watch. Dropping it removes the window's observer.
#[derive(Debug)]
pub struct AxWindowWatch {
    id: u64,
    poll: Arc<AtomicU8>,
}

impl AxWindowWatch {
    /// States without a working notification subscription: minimized, hidden.
    /// Both are checked while asynchronous registration is still pending.
    pub fn poll_visibility(&self) -> (bool, bool) {
        let poll = self.poll.load(Ordering::Acquire);
        (poll & 1 != 0, poll & 2 != 0)
    }
}

impl Drop for AxWindowWatch {
    fn drop(&mut self) {
        let id = self.id;
        on_follower(move || remove(id));
    }
}

/// Watch `window` for moves, resizes and its leaving the screen, reporting each to
/// `changed` on the follower thread until the watch is dropped. `None` when
/// the follower thread cannot run or the window's process cannot be named.
/// Registering happens on the follower thread, shortly after this returns;
/// if a required move/resize/destroy subscription fails, it reports `Gone`.
/// Visibility subscription failures instead require polling by the caller.
pub fn watch_window(
    window: &AxRetainedElement,
    changed: Box<dyn Fn(AxWindowChange) + Send + Sync>,
) -> Option<AxWindowWatch> {
    let mut pid: c_int = 0;
    // SAFETY: the element is retained for the call; `pid` is writable.
    if unsafe { AXUIElementGetPid(window.as_ptr(), &mut pid) } != AX_ERROR_SUCCESS || pid <= 0 {
        return None;
    }
    let id = NEXT_WATCH.fetch_add(1, Ordering::Relaxed);
    let window = AxRetainedElement(window.0.clone());
    let changed: Changed = Arc::from(changed);
    let poll = Arc::new(AtomicU8::new(3));
    let registration = poll.clone();
    if !on_follower(move || add(id, pid, window, changed, registration)) {
        return None;
    }
    Some(AxWindowWatch { id, poll })
}

fn add(id: u64, pid: c_int, window: AxRetainedElement, changed: Changed, poll: Arc<AtomicU8>) {
    let mut observer: CfTypeRef = std::ptr::null();
    // SAFETY: `observer` is writable storage for one owned reference.
    if unsafe { AXObserverCreate(pid, on_notification, &mut observer) } != AX_ERROR_SUCCESS {
        changed(AxWindowChange::Gone);
        return;
    }
    // SAFETY: a successful create returns one owned reference.
    let Some(observer) = (unsafe { owned(observer) }) else {
        changed(AxWindowChange::Gone);
        return;
    };
    // SAFETY: creates an application element for a pid passed by value,
    // returning one owned reference or null.
    let Some(application) = (unsafe { owned(AXUIElementCreateApplication(pid)) }) else {
        changed(AxWindowChange::Gone);
        return;
    };
    let watch = Watch {
        observer,
        window,
        application: AxRetainedElement(application),
        pid,
        changed,
    };
    let observer = &watch.observer;
    let observer_ptr: CfTypeRef = CFRetained::as_ptr(observer).as_ptr().cast();
    let registered = register_notifications(|name, target| {
        let name = CFString::from_static_str(name);
        // SAFETY: observer, element and name are retained for the call; the
        // refcon is the watch's number, never dereferenced.
        let code = unsafe {
            AXObserverAddNotification(
                observer_ptr,
                watch.element(target).as_ptr(),
                CFRetained::as_ptr(&name).as_ptr().cast(),
                id as *mut c_void,
            )
        };
        code == AX_ERROR_SUCCESS
    });
    // Check after subscribing so a window hidden during installation cannot
    // fall into the gap before the first notification is observed.
    if registered.is_none()
        || crate::ax_actions::window_minimized(&watch.window) != Some(false)
        || crate::ax_actions::application_hidden(&watch.application) != Some(false)
    {
        remove_notifications(&watch);
        (watch.changed)(AxWindowChange::Gone);
        return;
    }
    poll.store(registered.unwrap_or(3), Ordering::Release);
    // SAFETY: the source is owned by the observer, which outlives its use
    // here; the cast only names its Core Foundation type.
    let source = unsafe { &*AXObserverGetRunLoopSource(observer_ptr).cast::<CFRunLoopSource>() };
    if let Some(run_loop) = CFRunLoop::current() {
        // SAFETY: kCFRunLoopDefaultMode is a constant string Core Foundation
        // exports for the life of the process, so the reference never dangles.
        run_loop.add_source(Some(source), unsafe { kCFRunLoopDefaultMode });
    } else {
        remove_notifications(&watch);
        (watch.changed)(AxWindowChange::Gone);
        return;
    }
    watch_exit(pid, EV_ADD | EV_ONESHOT);
    WATCHES.with(|watches| watches.borrow_mut().insert(id, watch));
}

impl Watch {
    fn element(&self, target: NotificationTarget) -> &AxRetainedElement {
        match target {
            NotificationTarget::Window => &self.window,
            NotificationTarget::Application => &self.application,
        }
    }
}

fn remove_notifications(watch: &Watch) {
    let observer: CfTypeRef = CFRetained::as_ptr(&watch.observer).as_ptr().cast();
    for (name, target) in NOTIFICATIONS {
        let name = CFString::from_static_str(name);
        // SAFETY: all three are retained for the call.
        unsafe {
            AXObserverRemoveNotification(
                observer,
                watch.element(target).as_ptr(),
                CFRetained::as_ptr(&name).as_ptr().cast(),
            )
        };
    }
}

fn remove(id: u64) {
    let Some(watch) = WATCHES.with(|watches| watches.borrow_mut().remove(&id)) else {
        return;
    };
    remove_notifications(&watch);
    let observer: CfTypeRef = CFRetained::as_ptr(&watch.observer).as_ptr().cast();
    // SAFETY: the observer owns its run-loop source and is still alive here
    // (it is released only when `watch` drops, after this); the cast only
    // names the source's Core Foundation type.
    let source = unsafe { &*AXObserverGetRunLoopSource(observer).cast::<CFRunLoopSource>() };
    if let Some(run_loop) = CFRunLoop::current() {
        // SAFETY: kCFRunLoopDefaultMode is a constant string Core Foundation
        // exports for the life of the process, so the reference never dangles.
        run_loop.remove_source(Some(source), unsafe { kCFRunLoopDefaultMode });
    }
    release_exit_watch(watch.pid);
}

/// Stop watching for the exit of `pid` unless a watch still needs it.
pub(crate) fn release_exit_watch(pid: c_int) {
    let followed = WATCHES.with(|watches| watches.borrow().values().any(|watch| watch.pid == pid));
    if !followed && !crate::permission_window::watches(pid) {
        watch_exit(pid, EV_DELETE);
    }
}

/// Report the exit of `pid` on this thread, once. False when that isn't
/// possible, for example because the process is already gone.
pub(crate) fn await_exit(pid: c_int) -> bool {
    watch_exit(pid, EV_ADD | EV_ONESHOT)
}

/// Add or remove the exit registration for `pid`. Failure is harmless for a
/// followed window: an application already gone is reported by its windows'
/// destruction or by the next read of its window failing.
fn watch_exit(pid: c_int, flags: u16) -> bool {
    let Some(follower) = FOLLOWER.get().and_then(Option::as_ref) else {
        return false;
    };
    let change = KernelEvent {
        ident: pid as usize,
        filter: EVFILT_PROC,
        flags,
        fflags: NOTE_EXIT,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    // SAFETY: `change` is one valid kevent registration read for the call;
    // passing no output buffer and a zero event count asks the kernel only to
    // apply it, so nothing is written back and the call never blocks.
    unsafe {
        kevent(
            follower.exits,
            &change,
            1,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        ) == 0
    }
}

/// Report `change` to watch `id` without holding the registry while the
/// report runs, so the report itself may drop watches.
fn report(id: u64, change: AxWindowChange) {
    let changed = WATCHES.with(|watches| watches.borrow().get(&id).map(|w| w.changed.clone()));
    if let Some(changed) = changed {
        changed(change);
    }
}

unsafe extern "C" fn on_notification(
    _observer: CfTypeRef,
    _element: CfTypeRef,
    notification: CfTypeRef,
    refcon: *mut c_void,
) {
    if notification.is_null() {
        return;
    }
    // SAFETY: the accessibility API passes the notification's name, a live
    // CFString, for the duration of the callback.
    let name = unsafe { &*notification.cast::<CFString>() }.to_string();
    let id = refcon as u64;
    if let Some(change) = notification_change(&name) {
        report(id, change);
        if change == AxWindowChange::Gone {
            remove(id);
        }
    }
}

unsafe extern "C-unwind" fn on_exit(
    descriptor: *mut CFFileDescriptor,
    _types: CFOptionFlags,
    _info: *mut c_void,
) {
    let Some(follower) = FOLLOWER.get().and_then(Option::as_ref) else {
        return;
    };
    let mut events = [KernelEvent {
        ident: 0,
        filter: 0,
        flags: 0,
        fflags: 0,
        data: 0,
        udata: std::ptr::null_mut(),
    }; 16];
    let zero = Timespec {
        seconds: 0,
        nanoseconds: 0,
    };
    // SAFETY: a buffer of 16 events and a zero timeout: it never waits.
    let count = unsafe {
        kevent(
            follower.exits,
            std::ptr::null(),
            0,
            events.as_mut_ptr(),
            events.len() as c_int,
            &zero,
        )
    };
    for event in events.iter().take(count.max(0) as usize) {
        if event.filter != EVFILT_PROC || event.fflags & NOTE_EXIT == 0 {
            continue;
        }
        let pid = event.ident as c_int;
        let ended: Vec<u64> = WATCHES.with(|watches| {
            watches
                .borrow()
                .iter()
                .filter(|(_, watch)| watch.pid == pid)
                .map(|(id, _)| *id)
                .collect()
        });
        for id in ended {
            report(id, AxWindowChange::Gone);
            remove(id);
        }
        crate::permission_window::process_ended(pid);
    }
    // Callbacks are one-shot; ask for the next exit.
    // SAFETY: Core Foundation passes the live descriptor this source wraps.
    if let Some(descriptor) = unsafe { descriptor.as_ref() } {
        descriptor.enable_call_backs(kCFFileDescriptorReadCallBack);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_cover_window_lifecycle_and_application_hiding() {
        let mut registered = Vec::new();
        assert_eq!(
            register_notifications(|name, target| {
                registered.push((name, target));
                true
            }),
            Some(0)
        );
        assert_eq!(
            registered,
            [
                ("AXMoved", NotificationTarget::Window),
                ("AXResized", NotificationTarget::Window),
                ("AXUIElementDestroyed", NotificationTarget::Window),
                ("AXWindowMiniaturized", NotificationTarget::Window),
                ("AXApplicationHidden", NotificationTarget::Application),
            ]
        );
    }

    #[test]
    fn geometry_notifications_are_required_but_visibility_refusals_request_polling() {
        for rejected in ["AXMoved", "AXResized", "AXUIElementDestroyed"] {
            assert!(
                register_notifications(|name, _| name != rejected).is_none(),
                "a refused {rejected} subscription must fail closed"
            );
        }
        assert_eq!(
            register_notifications(|name, _| name != MINIATURIZED),
            Some(1)
        );
        assert_eq!(
            register_notifications(|name, _| name != APPLICATION_HIDDEN),
            Some(2)
        );
        assert_eq!(
            register_notifications(|name, _| name != MINIATURIZED && name != APPLICATION_HIDDEN),
            Some(3)
        );
    }

    #[test]
    fn hidden_or_gone_notifications_end_the_watch() {
        for name in [
            "AXWindowMiniaturized",
            "AXUIElementDestroyed",
            "AXApplicationHidden",
        ] {
            assert_eq!(notification_change(name), Some(AxWindowChange::Gone));
        }
        assert_eq!(notification_change("AXMoved"), Some(AxWindowChange::Moved));
        assert_eq!(
            notification_change("AXResized"),
            Some(AxWindowChange::Resized)
        );
        assert_eq!(notification_change("AXWindowDeminiaturized"), None);
        assert_eq!(notification_change("AXApplicationShown"), None);
    }
}
