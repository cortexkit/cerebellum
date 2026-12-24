use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use objc2::rc::autoreleasepool;
use objc2::runtime::AnyObject;
use objc2_core_foundation::{
    kCFRunLoopDefaultMode, CFArray, CFRetained, CFRunLoop, CFRunLoopSource, CFString, CFType,
};
use objc2_foundation::{NSDictionary, NSLocale, NSString, NSURL};

use super::first_text::{first_static_text, Elements};
use super::PermissionWindowEvent;
use crate::ax_actions::{bound_messages, copy};
use crate::ax_state::{is_ax_element, owned, AxRetainedElement};
use crate::window_follow::{
    await_exit, on_follower, release_exit_watch, AXObserverAddNotification, AXObserverCreate,
    AXObserverGetRunLoopSource, AXObserverRemoveNotification, AXUIElementCreateApplication,
};

type CfTypeRef = *const c_void;

const AX_ERROR_SUCCESS: i32 = 0;
const AX_ERROR_FAILURE: i32 = -25_200;
const AX_ERROR_NO_VALUE: i32 = -25_212;
const WINDOW_CREATED: &str = "AXWindowCreated";
const DESTROYED: &str = "AXUIElementDestroyed";

/// The launchd name of the process, within a person's `gui` domain. macOS
/// starts it with the first question after a login.
pub const PERMISSION_WINDOW_AGENT: &str = "com.apple.UserNotificationCenterAgent";
const EXECUTABLE: &str =
    "/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter";
const SENTENCES: &str =
    "/System/Library/PrivateFrameworks/TCC.framework/Versions/A/Resources/Localizable.loctable";

/// The process that shows the permission windows of this process's user, when
/// it runs. Each logged-in person has one.
pub fn permission_window_process() -> Option<u32> {
    let uid = crate::effective_user_id();
    crate::all_process_ids().ok()?.into_iter().find(|pid| {
        crate::process_executable_path(*pid)
            .is_ok_and(|path| path.as_deref() == Some(Path::new(EXECUTABLE)))
            && matches!(
                crate::process_owner(*pid),
                crate::ProcessOwner::Running { uid: owner, zombie: false } if owner == uid
            )
    })
}

/// One text of macOS's own table for these windows, with `%@` for the names.
pub struct PermissionSentence {
    pub language: String,
    pub key: String,
    pub sentence: String,
}

/// macOS's table with the sentences of its permission windows in every
/// language, or `None` when it can't be read.
pub fn permission_sentences() -> Option<Vec<PermissionSentence>> {
    autoreleasepool(|_| read_sentences())
}

fn read_sentences() -> Option<Vec<PermissionSentence>> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(SENTENCES));
    // SAFETY: a property list's top level has strings as keys, and the values
    // are taken as objects of any class and checked below.
    let table =
        unsafe { NSDictionary::<NSString, AnyObject>::dictionaryWithContentsOfURL_error(&url) }
            .ok()?;
    let mut sentences = Vec::new();
    let (languages, texts) = table.to_vecs();
    for (language, texts) in languages.iter().zip(&texts) {
        let Some(texts) = texts.downcast_ref::<NSDictionary>() else {
            continue;
        };
        let (keys, values) = texts.to_vecs();
        for (key, value) in keys.iter().zip(&values) {
            let (Some(key), Some(sentence)) = (
                key.downcast_ref::<NSString>(),
                value.downcast_ref::<NSString>(),
            ) else {
                continue;
            };
            sentences.push(PermissionSentence {
                language: language.to_string(),
                key: key.to_string(),
                sentence: sentence.to_string(),
            });
        }
    }
    Some(sentences)
}

/// The person's languages, best first, such as `de-DE`.
pub fn preferred_languages() -> Vec<String> {
    autoreleasepool(|_| {
        NSLocale::preferredLanguages()
            .iter()
            .map(|language| language.to_string())
            .collect()
    })
}

type Report = Arc<dyn Fn(PermissionWindowEvent) + Send + Sync>;

struct Watch {
    observer: CFRetained<CFType>,
    application: AxRetainedElement,
    pid: c_int,
    windows: Vec<(u64, AxRetainedElement)>,
    report: Report,
}

thread_local! {
    /// The live watches, by number. Only the follower thread touches it.
    static WATCHES: RefCell<HashMap<u64, Watch>> = RefCell::new(HashMap::new());
}

/// Numbers watches and windows alike, so that a late notification can never
/// name another one.
static NEXT_NUMBER: AtomicU64 = AtomicU64::new(1);

fn next_number() -> u64 {
    NEXT_NUMBER.fetch_add(1, Ordering::Relaxed)
}

/// A running watch. Dropping it removes the observer.
pub struct PermissionWindowWatch {
    id: u64,
}

impl Drop for PermissionWindowWatch {
    fn drop(&mut self) {
        let id = self.id;
        on_follower(move || {
            remove(id);
        });
    }
}

/// Report the windows of the process `pid`, first those that are open now and
/// then each new one. The open ones are reported before this returns. `report`
/// runs on the follower thread and must not wait for anything.
///
/// The error is the accessibility framework's code. A process that has just
/// started may answer -25204 and accept the same call a moment later.
pub fn watch_permission_windows(
    pid: u32,
    report: Box<dyn Fn(PermissionWindowEvent) + Send + Sync>,
) -> Result<PermissionWindowWatch, i32> {
    let pid = c_int::try_from(pid).map_err(|_| AX_ERROR_FAILURE)?;
    let id = next_number();
    let (done, attached) = std::sync::mpsc::channel();
    let report: Report = Arc::from(report);
    if !on_follower(move || {
        let _ = done.send(add(id, pid, report));
    }) {
        return Err(AX_ERROR_FAILURE);
    }
    attached
        .recv()
        .unwrap_or(Err(AX_ERROR_FAILURE))
        .map(|()| PermissionWindowWatch { id })
}

fn add(id: u64, pid: c_int, report: Report) -> Result<(), i32> {
    let mut observer: CfTypeRef = std::ptr::null();
    // SAFETY: `observer` is writable storage for one owned reference.
    let code = unsafe { AXObserverCreate(pid, on_notification, &mut observer) };
    if code != AX_ERROR_SUCCESS {
        return Err(code);
    }
    // SAFETY: a successful create returns one owned reference.
    let observer = unsafe { owned(observer) }.ok_or(AX_ERROR_FAILURE)?;
    // SAFETY: creates an application element for a pid passed by value,
    // returning one owned reference or null.
    let application =
        unsafe { owned(AXUIElementCreateApplication(pid)) }.ok_or(AX_ERROR_FAILURE)?;
    let watch = Watch {
        observer,
        application: AxRetainedElement(application),
        pid,
        windows: Vec::new(),
        report,
    };
    bound_messages(watch.application.as_ptr());
    subscribe(&watch.observer, &watch.application, WINDOW_CREATED, id)?;
    // Without the exit, nobody would hear that the process has to be found
    // again.
    if !await_exit(pid) {
        unsubscribe(&watch);
        return Err(AX_ERROR_FAILURE);
    }
    schedule(&watch.observer, true);
    let application = AxRetainedElement(watch.application.0.clone());
    WATCHES.with(|watches| watches.borrow_mut().insert(id, watch));
    // Read after the subscription, so that no window falls in between.
    match windows(&application) {
        Ok(open) => {
            for window in open {
                appeared(id, window);
            }
            Ok(())
        }
        Err(code) => {
            remove(id);
            Err(code)
        }
    }
}

fn windows(application: &AxRetainedElement) -> Result<Vec<AxRetainedElement>, i32> {
    match copy(application.as_ptr(), "AXWindows") {
        Ok(Some(windows)) => Ok(elements(&windows)),
        Ok(None) | Err(AX_ERROR_NO_VALUE) => Ok(Vec::new()),
        Err(code) => Err(code),
    }
}

/// The elements of an attribute that holds a list of them.
fn elements(list: &CFType) -> Vec<AxRetainedElement> {
    let Some(list) = list.downcast_ref::<CFArray>() else {
        return Vec::new();
    };
    // SAFETY: accessibility lists hold Core Foundation objects. Each is
    // checked to be an element before it is used as one.
    let list = unsafe { list.cast_unchecked::<CFType>() };
    list.iter()
        .filter(|value| is_ax_element(value))
        .map(AxRetainedElement)
        .collect()
}

/// How long reading a window may take altogether. The follower thread also moves
/// the agents' cursors, and each element may take as long as one message may.
const READ_LIMIT: Duration = Duration::from_secs(3);

struct Window {
    until: Instant,
}

impl Elements for Window {
    type Element = AxRetainedElement;

    fn role(&self, element: &AxRetainedElement) -> Option<String> {
        string(element, "AXRole")
    }

    fn text(&self, element: &AxRetainedElement) -> Option<String> {
        string(element, "AXValue")
    }

    fn children(&self, element: &AxRetainedElement) -> Vec<AxRetainedElement> {
        bound_messages(element.as_ptr());
        match copy(element.as_ptr(), "AXChildren") {
            Ok(Some(children)) => elements(&children),
            _ => Vec::new(),
        }
    }

    fn out_of_time(&self) -> bool {
        Instant::now() >= self.until
    }
}

fn string(element: &AxRetainedElement, name: &'static str) -> Option<String> {
    bound_messages(element.as_ptr());
    let value = copy(element.as_ptr(), name).ok()??;
    Some(value.downcast_ref::<CFString>()?.to_string())
}

fn subscribe(
    observer: &CFRetained<CFType>,
    element: &AxRetainedElement,
    name: &'static str,
    number: u64,
) -> Result<(), i32> {
    let name = CFString::from_static_str(name);
    // SAFETY: observer, element and name are retained for the call; the refcon
    // is a number, never dereferenced.
    let code = unsafe {
        AXObserverAddNotification(
            CFRetained::as_ptr(observer).as_ptr().cast(),
            element.as_ptr(),
            CFRetained::as_ptr(&name).as_ptr().cast(),
            number as *mut c_void,
        )
    };
    if code == AX_ERROR_SUCCESS {
        Ok(())
    } else {
        Err(code)
    }
}

fn unsubscribe(watch: &Watch) {
    let windows = watch.windows.iter().map(|(_, window)| (window, DESTROYED));
    for (element, name) in windows.chain([(&watch.application, WINDOW_CREATED)]) {
        let name = CFString::from_static_str(name);
        // SAFETY: all three are retained for the call.
        unsafe {
            AXObserverRemoveNotification(
                CFRetained::as_ptr(&watch.observer).as_ptr().cast(),
                element.as_ptr(),
                CFRetained::as_ptr(&name).as_ptr().cast(),
            )
        };
    }
}

fn schedule(observer: &CFRetained<CFType>, scheduled: bool) {
    let Some(run_loop) = CFRunLoop::current() else {
        return;
    };
    // SAFETY: the source is owned by the observer, which is retained here; the
    // cast only names its Core Foundation type.
    let source = unsafe {
        &*AXObserverGetRunLoopSource(CFRetained::as_ptr(observer).as_ptr().cast())
            .cast::<CFRunLoopSource>()
    };
    // SAFETY: kCFRunLoopDefaultMode is a constant string Core Foundation
    // exports for the life of the process, so the reference never dangles.
    let mode = unsafe { kCFRunLoopDefaultMode };
    if scheduled {
        run_loop.add_source(Some(source), mode);
    } else {
        run_loop.remove_source(Some(source), mode);
    }
}

fn appeared(id: u64, window: AxRetainedElement) {
    let number = next_number();
    let Some((observer, report)) = WATCHES.with(|watches| {
        let watches = watches.borrow();
        let watch = watches.get(&id)?;
        // A window that opens while the watch is being added is in the list of
        // open windows and has a notification as well.
        let known = watch
            .windows
            .iter()
            .any(|(_, known)| known.same_element(&window));
        (!known).then(|| (watch.observer.clone(), watch.report.clone()))
    }) else {
        return;
    };
    bound_messages(window.as_ptr());
    // A window whose end can't be reported would seem to be open forever.
    if subscribe(&observer, &window, DESTROYED, number).is_err() {
        return;
    }
    let reading = Window {
        until: Instant::now() + READ_LIMIT,
    };
    let first_text = first_static_text(&reading, &window);
    WATCHES.with(|watches| {
        if let Some(watch) = watches.borrow_mut().get_mut(&id) {
            watch.windows.push((number, window));
        }
    });
    report(PermissionWindowEvent::Appeared {
        window: number,
        first_text,
    });
}

fn gone(window: u64) {
    let report = WATCHES.with(|watches| {
        watches.borrow_mut().values_mut().find_map(|watch| {
            let at = watch
                .windows
                .iter()
                .position(|(known, _)| *known == window)?;
            watch.windows.remove(at);
            Some(watch.report.clone())
        })
    });
    if let Some(report) = report {
        report(PermissionWindowEvent::Gone { window });
    }
}

fn remove(id: u64) -> Option<Watch> {
    let watch = WATCHES.with(|watches| watches.borrow_mut().remove(&id))?;
    unsubscribe(&watch);
    schedule(&watch.observer, false);
    release_exit_watch(watch.pid);
    Some(watch)
}

/// Whether a watch needs the exit of `pid`.
pub(crate) fn watches(pid: c_int) -> bool {
    WATCHES.with(|watches| watches.borrow().values().any(|watch| watch.pid == pid))
}

/// The process `pid` has ended, so its windows have as well.
pub(crate) fn process_ended(pid: c_int) {
    let ended: Vec<u64> = WATCHES.with(|watches| {
        watches
            .borrow()
            .iter()
            .filter(|(_, watch)| watch.pid == pid)
            .map(|(id, _)| *id)
            .collect()
    });
    for watch in ended.into_iter().filter_map(remove) {
        for (window, _) in &watch.windows {
            (watch.report)(PermissionWindowEvent::Gone { window: *window });
        }
        (watch.report)(PermissionWindowEvent::Ended);
    }
}

unsafe extern "C" fn on_notification(
    _observer: CfTypeRef,
    element: CfTypeRef,
    notification: CfTypeRef,
    refcon: *mut c_void,
) {
    let Some(element) = NonNull::new(element.cast_mut().cast::<CFType>()) else {
        return;
    };
    if notification.is_null() {
        return;
    }
    // SAFETY: the accessibility API passes the notification's name, a live
    // CFString, for the duration of the callback.
    let name = unsafe { &*notification.cast::<CFString>() }.to_string();
    let number = refcon as u64;
    match name.as_str() {
        WINDOW_CREATED => {
            // SAFETY: the element is live for the callback, and is retained here
            // to outlive it.
            let window = AxRetainedElement(unsafe { CFRetained::retain(element) });
            appeared(number, window);
        }
        DESTROYED => gone(number),
        _ => {}
    }
}

/// How many windows the process shows now. The desk check compares this with
/// the reported events.
#[cfg(feature = "desk-probe")]
pub fn permission_window_count_for_probe(pid: u32) -> Option<usize> {
    // SAFETY: creates an application element for a pid passed by value,
    // returning one owned reference or null.
    let application = unsafe { owned(AXUIElementCreateApplication(c_int::try_from(pid).ok()?)) }?;
    let application = AxRetainedElement(application);
    bound_messages(application.as_ptr());
    windows(&application).ok().map(|windows| windows.len())
}
