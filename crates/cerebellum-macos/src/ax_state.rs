//! One application's windows, sheets and menu bar read as retained elements.
//!
//! Unlike the name-addressed reader in `accessibility`, this keeps a retained
//! reference to every element it reads, so a later read can tell whether it
//! is looking at the same element: two references to one element compare
//! equal under `CFEqual`. The references never leave this crate as anything
//! but the opaque [`AxRetainedElement`].
//!
//! Every call here reads. Nothing is pressed, focused, raised or written.

use std::ffi::{c_int, c_void};
use std::ptr::NonNull;
use std::time::{Duration, Instant};

use objc2_core_foundation::{
    CFArray, CFBoolean, CFEqual, CFHash, CFNull, CFNumber, CFRetained, CFString, CFType,
};

use crate::ax_focus::leaves_focus_unknown;

type CfTypeRef = *const c_void;

const AX_ERROR_SUCCESS: i32 = 0;
const AX_ERROR_API_DISABLED: i32 = -25_211;
const AX_ERROR_INVALID_ELEMENT: i32 = -25_202;
const AX_ERROR_CANNOT_COMPLETE: i32 = -25_204;
const AX_ERROR_ATTRIBUTE_UNSUPPORTED: i32 = -25_205;
const AX_ERROR_NO_VALUE: i32 = -25_212;
/// The `AXValue` type that stands in for an attribute that could not be read,
/// inside the array a multiple-attribute copy returns.
const AX_VALUE_ERROR_TYPE: u32 = 5;

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: c_int) -> CfTypeRef;
    fn AXUIElementGetPid(element: CfTypeRef, pid: *mut c_int) -> i32;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementSetMessagingTimeout(element: CfTypeRef, timeout: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: CfTypeRef,
        attribute: CfTypeRef,
        value: *mut CfTypeRef,
    ) -> i32;
    fn AXUIElementGetAttributeValueCount(
        element: CfTypeRef,
        attribute: CfTypeRef,
        count: *mut isize,
    ) -> i32;
    fn AXUIElementCopyAttributeValues(
        element: CfTypeRef,
        attribute: CfTypeRef,
        index: isize,
        max_values: isize,
        values: *mut CfTypeRef,
    ) -> i32;
    fn AXUIElementCopyMultipleAttributeValues(
        element: CfTypeRef,
        attributes: CfTypeRef,
        options: u32,
        values: *mut CfTypeRef,
    ) -> i32;
    fn AXUIElementIsAttributeSettable(
        element: CfTypeRef,
        attribute: CfTypeRef,
        settable: *mut u8,
    ) -> i32;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetType(value: CfTypeRef) -> u32;
    fn AXValueGetValue(value: CfTypeRef, value_type: u32, out: *mut c_void) -> bool;
}

extern "C" {
    fn CFGetTypeID(value: CfTypeRef) -> usize;
    fn CFURLGetTypeID() -> usize;
    /// Follows the Get rule: the string belongs to the URL.
    fn CFURLGetString(url: CfTypeRef) -> CfTypeRef;
    #[link_name = "kill"]
    fn process_signal(pid: c_int, signal: c_int) -> c_int;
    #[link_name = "__error"]
    fn errno_location() -> *mut c_int;
}

/// A retained reference to one element of another application.
///
/// Opaque on purpose: nothing outside this crate can act on it, and the only
/// questions it answers are whether it names the same element as another
/// reference and a hash that agrees with that answer.
pub struct AxRetainedElement(pub(crate) CFRetained<CFType>);

// SAFETY: an AXUIElement is an immutable Core Foundation value naming an
// element in another process. Retain and release are thread-safe, and the
// accessibility calls made on it are messages to that process that may be
// sent from any thread.
unsafe impl Send for AxRetainedElement {}
// SAFETY: as above; no method mutates the reference.
unsafe impl Sync for AxRetainedElement {}

impl std::fmt::Debug for AxRetainedElement {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "AxRetainedElement({:x})", self.identity_hash())
    }
}

impl AxRetainedElement {
    /// Whether both references name the same element.
    pub fn same_element(&self, other: &Self) -> bool {
        CFEqual(Some(&self.0), Some(&other.0))
    }

    /// A hash that is equal for two references naming the same element.
    pub fn identity_hash(&self) -> u64 {
        CFHash(Some(&self.0)) as u64
    }

    pub(crate) fn as_ptr(&self) -> CfTypeRef {
        CFRetained::as_ptr(&self.0).as_ptr().cast()
    }
}

/// An element's `AXValue`, typed.
#[derive(Debug, Clone, PartialEq)]
pub enum AxStateValue {
    Absent,
    Text(String),
    Boolean(bool),
    Number(f64),
    Other,
    /// There is a value, but the application gave no answer about whether this
    /// is a password field, so the value isn't passed on.
    Withheld,
}

/// One element and what the state tree needs of it.
#[derive(Debug)]
pub struct AxStateElement {
    pub element: AxRetainedElement,
    pub role: Option<String>,
    pub subrole: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub value_description: Option<String>,
    pub value: AxStateValue,
    pub value_settable: bool,
    pub selected: bool,
    pub enabled: bool,
    pub focused: bool,
    pub offscreen: bool,
    /// Whether this window reports `AXMain`, or the application names it as
    /// its `AXMainWindow`. Read only for top-level windows; `false` when
    /// neither could be read.
    pub main: bool,
    /// Whether the application names this window as its `AXFocusedWindow`.
    /// Read only for top-level windows; `false` when that could not be read.
    pub focused_window: bool,
    pub expanded: Option<bool>,
    pub menu_visible: bool,
    pub closed_menu_children: usize,
    /// Where a link or a web page points (`AXURL`), as its absolute string.
    pub url: Option<String>,
    pub children: Vec<AxStateElement>,
    /// Children this element reported that could not be read.
    pub unreadable_children: usize,
}

/// Everything one read of an application saw.
#[derive(Debug)]
pub struct AxAppState {
    pub roots: Vec<AxStateElement>,
    pub focused: Option<AxRetainedElement>,
    pub unreadable_subtrees: usize,
    pub limits_hit: AxStateLimitsHit,
}

#[derive(Debug, Default)]
pub struct AxStateLimitsHit {
    pub elements: Option<usize>,
    pub depth: Option<usize>,
    pub time: bool,
    /// The application gave no answer about whether some element has the
    /// focus, or about which elements there are. So an element that has the
    /// focus can be missing here or look as if it hadn't.
    pub focus: bool,
    /// The application gave no answer about whether a password field has the
    /// focus, or an element that may be one (see [`may_be_password_field`]).
    pub password_focus: bool,
}

impl AxStateLimitsHit {
    /// Keep what one element's reply left open about the focus.
    fn note_unread_focus(&mut self, values: &CFArray<CFType>) {
        let (focus, password_focus) = unread_focus(values);
        self.focus |= focus;
        self.password_focus |= password_focus;
    }
}

/// Why an application could not be read at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AxAppStateError {
    NotPermitted,
    ProcessGone,
    /// The application did not answer for its own element.
    Unreadable {
        ax_error: i32,
    },
}

/// Bounds on one read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AxAppStateBounds {
    pub max_elements: usize,
    pub max_depth: usize,
    pub timeout: Duration,
}

/// The attributes read per element, in one message to the application.
/// Their positions are the indexes `Reader::read` takes them by.
const ATTRIBUTES: [&str; 12] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValueDescription",
    "AXValue",
    "AXSelected",
    "AXEnabled",
    "AXFocused",
    "AXExpanded",
    "AXURL",
    "AXVisible",
];

pub(crate) fn process_exists(pid: c_int) -> bool {
    // SAFETY: signal zero sends nothing; it asks whether the pid exists.
    let result = unsafe { process_signal(pid, 0) };
    if result == 0 {
        return true;
    }
    const ESRCH: c_int = 3;
    // SAFETY: reads this thread's errno, set by the call above.
    unsafe { errno_location().read() != ESRCH }
}

/// Take ownership of a value a Copy or Create call returned.
///
/// # Safety
///
/// `value` must be null or carry one retain count the caller owns.
pub(crate) unsafe fn owned(value: CfTypeRef) -> Option<CFRetained<CFType>> {
    NonNull::new(value.cast_mut().cast::<CFType>()).map(|value| CFRetained::from_raw(value))
}

fn type_id(value: &CFType) -> usize {
    // SAFETY: the value is a live Core Foundation object for this call.
    unsafe { CFGetTypeID((value as *const CFType).cast()) }
}

/// A URL attribute's text. Web content reports `AXURL` as a URL object;
/// some applications report a plain string, which is taken as it is.
fn url_string(value: &CFType) -> Option<String> {
    if let Some(text) = value.downcast_ref::<CFString>() {
        return Some(text.to_string());
    }
    // SAFETY: takes no arguments and returns a stable type identifier.
    if type_id(value) != unsafe { CFURLGetTypeID() } {
        return None;
    }
    // SAFETY: the type check establishes this is a CFURL, live for the call.
    let string = unsafe { CFURLGetString((value as *const CFType).cast()) };
    let string = NonNull::new(string.cast_mut().cast::<CFString>())?;
    // SAFETY: under the Get rule the string is owned by the URL, which
    // `value` keeps alive for this borrow; it is copied out before returning.
    Some(unsafe { string.as_ref() }.to_string())
}

pub(crate) fn is_ax_element(value: &CFType) -> bool {
    // SAFETY: takes no arguments and returns a stable type identifier.
    type_id(value) == unsafe { AXUIElementGetTypeID() }
}

/// Whether a value in a multiple-attribute reply stands for a failed read.
fn is_error_marker(value: &CFType) -> bool {
    // SAFETY: takes no arguments and returns a stable type identifier.
    if type_id(value) != unsafe { AXValueGetTypeID() } {
        return false;
    }
    // SAFETY: the type check establishes this is an AXValue.
    unsafe { AXValueGetType((value as *const CFType).cast()) == AX_VALUE_ERROR_TYPE }
}

/// The error that stands in a multiple-attribute reply for a failed read.
fn marked_error(value: &CFType) -> Option<i32> {
    let mut code = 0i32;
    // SAFETY: the marker check establishes this is an AXValue that holds an
    // AXError, which is a 32-bit integer, and `code` is writable storage for it.
    (is_error_marker(value)
        && unsafe {
            AXValueGetValue(
                (value as *const CFType).cast(),
                AX_VALUE_ERROR_TYPE,
                (&mut code as *mut i32).cast(),
            )
        })
    .then_some(code)
}

/// One attribute of a multiple-attribute reply, unless its read failed.
fn value_at(values: &CFArray<CFType>, index: usize) -> Option<CFRetained<CFType>> {
    values.get(index).filter(|value| !is_error_marker(value))
}

fn string_at(values: &CFArray<CFType>, index: usize) -> Option<String> {
    value_at(values, index)?
        .downcast_ref::<CFString>()
        .map(ToString::to_string)
}

/// Whether this can be a password field without the reply saying so.
///
/// Such a field has the role of any other text field, and only its subrole
/// tells. Most text fields have no subrole, and an application that says that
/// has given its answer. Any other error leaves the question open.
fn may_be_password_field(values: &CFArray<CFType>) -> bool {
    let subrole_unread = values.get(1).is_some_and(|subrole| {
        is_error_marker(&subrole)
            && !matches!(
                marked_error(&subrole),
                Some(AX_ERROR_NO_VALUE | AX_ERROR_ATTRIBUTE_UNSUPPORTED)
            )
    });
    subrole_unread
        && matches!(
            string_at(values, 0).as_deref(),
            None | Some("AXTextField" | "AXTextArea" | "AXComboBox")
        )
}

/// Whether the application gave no answer about whether this element has the
/// focus, and whether the element is a password field or may be one.
///
/// Only yes and no are answers. The system can also put a null in the reply for
/// an attribute that the element doesn't have, which means the same as the error
/// for that. Any other value, such as the number 1, doesn't say whether the
/// element has the focus.
fn unread_focus(values: &CFArray<CFType>) -> (bool, bool) {
    let unread = values.get(8).is_some_and(|focused| {
        if is_error_marker(&focused) {
            marked_error(&focused).is_none_or(leaves_focus_unknown)
        } else {
            focused.downcast_ref::<CFBoolean>().is_none()
                && focused.downcast_ref::<CFNull>().is_none()
        }
    });
    let says_password = |index| string_at(values, index).as_deref() == Some("AXSecureTextField");
    let password = says_password(0) || says_password(1) || may_be_password_field(values);
    (unread, unread && password)
}

/// The element's value and the description of its value. An application can
/// repeat a typed password in the description, so both are withheld together.
fn value_and_description(values: &CFArray<CFType>) -> (AxStateValue, Option<String>) {
    let description = string_at(values, 4);
    let value = match value_at(values, 5) {
        None => AxStateValue::Absent,
        Some(value) => {
            if let Some(text) = value.downcast_ref::<CFString>() {
                AxStateValue::Text(text.to_string())
            } else if let Some(flag) = value.downcast_ref::<CFBoolean>() {
                AxStateValue::Boolean(flag.as_bool())
            } else if let Some(number) = value.downcast_ref::<CFNumber>() {
                number
                    .as_f64()
                    .map_or(AxStateValue::Other, AxStateValue::Number)
            } else {
                AxStateValue::Other
            }
        }
    };
    let has_value = value != AxStateValue::Absent || description.is_some();
    if has_value && may_be_password_field(values) {
        return (AxStateValue::Withheld, None);
    }
    (value, description)
}

struct Reader {
    expand_menus: bool,
    /// Every element already read, by hash. An element reachable twice -- an
    /// application that lists itself among its own children, which Electron
    /// applications do, or a child shared by two parents -- is read once, so
    /// a cycle cannot recurse until the depth bound and a shared element is
    /// not shown twice.
    visited_elements: std::collections::HashMap<u64, Vec<CFRetained<CFType>>>,
    names: CFRetained<CFArray<CFString>>,
    value_name: CFRetained<CFString>,
    deadline: Instant,
    max_elements: usize,
    child_slots_left: usize,
    max_depth: usize,
    visited: usize,
    unreadable: usize,
    limits_hit: AxStateLimitsHit,
}

enum ElementRead {
    Read(Box<AxStateElement>),
    Unreadable,
}

fn element_visibility(visible: Option<bool>, selected_menu: bool) -> (bool, bool) {
    // Unknown AXVisible isn't evidence of an offscreen element. Preserve the
    // selected-menu rule for deciding whether to read its children.
    (
        visible == Some(false),
        visible.unwrap_or(false) || selected_menu,
    )
}

impl Reader {
    fn out_of_visits(&mut self) -> bool {
        let elements = self.visited >= self.max_elements;
        let time = self.remaining_seconds().is_none();
        if elements {
            self.limits_hit.elements = Some(self.max_elements);
        }
        self.limits_hit.time |= time;
        elements || time
    }

    /// Record an element as read; false when it already was.
    fn first_visit(&mut self, element: &AxRetainedElement) -> bool {
        let seen = self
            .visited_elements
            .entry(element.identity_hash())
            .or_default();
        if seen
            .iter()
            .any(|earlier| CFEqual(Some(earlier), Some(&element.0)))
        {
            return false;
        }
        seen.push(element.0.clone());
        true
    }

    fn remaining_seconds(&self) -> Option<f32> {
        let remaining = self.deadline.checked_duration_since(Instant::now())?;
        (!remaining.is_zero()).then_some(remaining.as_secs_f32())
    }

    fn read(&mut self, element: AxRetainedElement, depth: usize) -> ElementRead {
        self.read_menu(element, depth, false)
    }

    fn read_menu(
        &mut self,
        element: AxRetainedElement,
        depth: usize,
        selected_menu: bool,
    ) -> ElementRead {
        let Some(seconds) = self.remaining_seconds() else {
            self.limits_hit.time = true;
            return ElementRead::Unreadable;
        };
        // SAFETY: the element is retained; the timeout applies to messages
        // this process sends about it and changes nothing in the target.
        unsafe {
            AXUIElementSetMessagingTimeout(
                element.as_ptr(),
                crate::ax_budget::messaging_timeout_seconds(seconds),
            )
        };
        let mut values: CfTypeRef = std::ptr::null();
        // SAFETY: element and the attribute-name array are retained for the
        // call, and `values` is writable storage for one returned reference.
        let code = unsafe {
            AXUIElementCopyMultipleAttributeValues(
                element.as_ptr(),
                CFRetained::as_ptr(&self.names).as_ptr().cast(),
                0,
                &mut values,
            )
        };
        if code != AX_ERROR_SUCCESS {
            self.limits_hit.time |= self.remaining_seconds().is_none();
            return ElementRead::Unreadable;
        }
        // SAFETY: a successful Copy returns one owned reference.
        let Some(values) = (unsafe { owned(values) }) else {
            return ElementRead::Unreadable;
        };
        let Ok(values) = values.downcast::<CFArray>() else {
            return ElementRead::Unreadable;
        };
        // SAFETY: the reply is an array of Core Foundation values.
        let values: &CFArray<CFType> = unsafe { values.cast_unchecked() };
        let string_at = |index: usize| string_at(values, index);
        let bool_at = |index: usize| -> Option<bool> {
            value_at(values, index)?
                .downcast_ref::<CFBoolean>()
                .map(CFBoolean::as_bool)
        };

        self.limits_hit.note_unread_focus(values);

        let (value, value_description) = value_and_description(values);
        // Asked only where there is a value to set, so an element without one
        // costs no extra message. A withheld value isn't offered for writing.
        let value_settable = !matches!(value, AxStateValue::Absent | AxStateValue::Withheld) && {
            let mut settable = 0u8;
            // SAFETY: element and attribute name are retained for the call;
            // `settable` is writable storage for one Boolean.
            let code = unsafe {
                AXUIElementIsAttributeSettable(
                    element.as_ptr(),
                    CFRetained::as_ptr(&self.value_name).as_ptr().cast(),
                    &mut settable,
                )
            };
            code == AX_ERROR_SUCCESS && settable != 0
        };

        let (offscreen, menu_visible) = element_visibility(bool_at(11), selected_menu);
        let mut read = AxStateElement {
            role: string_at(0),
            subrole: string_at(1),
            title: string_at(2),
            description: string_at(3),
            value_description,
            value,
            value_settable,
            selected: bool_at(6).unwrap_or(false),
            enabled: bool_at(7).unwrap_or(true),
            focused: bool_at(8).unwrap_or(false),
            offscreen,
            main: false,
            focused_window: false,
            expanded: bool_at(9),
            menu_visible,
            closed_menu_children: 0,
            url: value_at(values, 10).and_then(|value| url_string(&value)),
            children: Vec::new(),
            unreadable_children: 0,
            element,
        };

        if !set_timeout_until(&read.element, self.deadline) {
            self.limits_hit.time = true;
            return ElementRead::Read(Box::new(read));
        }
        let name = CFString::from_static_str("AXChildren");
        let count = attribute_value_count(&read.element, &name).unwrap_or_else(|code| {
            self.limits_hit.time |= self.remaining_seconds().is_none();
            self.limits_hit.focus |= leaves_focus_unknown(code);
            0
        });
        // Read only the count for a closed menu, unless the caller requested
        // expanded menus. A selected menu title also makes its items visible.
        if read.role.as_deref() == Some("AXMenu") && !read.menu_visible && !self.expand_menus {
            read.closed_menu_children = count;
            return ElementRead::Read(Box::new(read));
        }
        if count == 0 {
            return ElementRead::Read(Box::new(read));
        }
        if depth >= self.max_depth {
            self.limits_hit.depth = Some(self.max_depth);
            self.limits_hit.time |= self.remaining_seconds().is_none();
            return ElementRead::Read(Box::new(read));
        }
        if !set_timeout_until(&read.element, self.deadline) {
            self.limits_hit.time = true;
            return ElementRead::Read(Box::new(read));
        }
        // Charge slots as well as visited nodes: repeated child references
        // must not let a depth-first walk retain many overlapping arrays.
        let requested = count
            .min(self.child_slots_left)
            .min(self.max_elements.saturating_sub(self.visited));
        self.child_slots_left -= requested;
        if requested < count {
            self.limits_hit.elements = Some(self.max_elements);
        }
        let children = collect_element_list(requested, |limit| {
            copy_attribute_prefix(&read.element, &name, limit)
        })
        .unwrap_or_else(|code| {
            self.limits_hit.time |= self.remaining_seconds().is_none();
            self.limits_hit.focus |= leaves_focus_unknown(code);
            Vec::new()
        });
        for child in children {
            if self.out_of_visits() {
                break;
            }
            if !self.first_visit(&child) {
                continue;
            }
            self.visited += 1;
            match self.read_menu(
                child,
                depth + 1,
                read.role.as_deref() == Some("AXMenuBarItem") && read.selected,
            ) {
                ElementRead::Read(child) => read.children.push(*child),
                ElementRead::Unreadable => {
                    read.unreadable_children += 1;
                    self.unreadable += 1;
                }
            }
        }
        ElementRead::Read(Box::new(read))
    }
}

fn copy_attribute(
    element: &AxRetainedElement,
    name: &'static str,
) -> Result<Option<CFRetained<CFType>>, i32> {
    let attribute = CFString::from_static_str(name);
    let mut value: CfTypeRef = std::ptr::null();
    // SAFETY: element and attribute are retained for the call, and `value` is
    // writable storage for one returned reference.
    let code = unsafe {
        AXUIElementCopyAttributeValue(
            element.as_ptr(),
            CFRetained::as_ptr(&attribute).as_ptr().cast(),
            &mut value,
        )
    };
    if code == AX_ERROR_SUCCESS {
        // SAFETY: a successful Copy returns one owned reference.
        Ok(unsafe { owned(value) })
    } else {
        Err(code)
    }
}

/// Mark which top-level windows are the application's main window and its
/// focused window.
///
/// A window counts as main when it reports `AXMain` or when the application
/// names it as its `AXMainWindow`, and as focused when the application names
/// it as its `AXFocusedWindow`. Only a positive answer marks a window: an
/// attribute that cannot be read marks nothing. With no `application`, as
/// when one retained element is read alone, only the window's own `AXMain`
/// is asked. These are reads; no window is raised or focused.
fn mark_windows(roots: &mut [AxStateElement], application: Option<&AxRetainedElement>) {
    let named_window = |name: &'static str| {
        application
            .and_then(|application| copy_attribute(application, name).ok().flatten())
            .filter(|value| is_ax_element(value))
            .map(AxRetainedElement)
    };
    let main_window = named_window("AXMainWindow");
    let focused_window = named_window("AXFocusedWindow");
    for root in roots
        .iter_mut()
        .filter(|root| root.role.as_deref() == Some("AXWindow"))
    {
        let reports_main = copy_attribute(&root.element, "AXMain")
            .ok()
            .flatten()
            .and_then(|value| value.downcast_ref::<CFBoolean>().map(CFBoolean::as_bool));
        root.main = reports_main == Some(true)
            || main_window
                .as_ref()
                .is_some_and(|window| window.same_element(&root.element));
        root.focused_window = focused_window
            .as_ref()
            .is_some_and(|window| window.same_element(&root.element));
    }
}

pub(crate) fn elements_of(
    value: Option<CFRetained<CFType>>,
    limit: usize,
) -> Vec<AxRetainedElement> {
    value
        .and_then(|value| value.downcast::<CFArray>().ok())
        .map(|array| {
            // SAFETY: an element list is an array of Core Foundation values;
            // each is type-checked before use.
            let array: &CFArray<CFType> = unsafe { array.cast_unchecked() };
            array
                .iter()
                .take(limit)
                .filter(|item| is_ax_element(item))
                .map(AxRetainedElement)
                .collect()
        })
        .unwrap_or_default()
}

fn collect_element_list(
    limit: usize,
    copy: impl FnOnce(usize) -> Result<Option<CFRetained<CFType>>, i32>,
) -> Result<Vec<AxRetainedElement>, i32> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    copy(limit).map(|value| elements_of(value, limit))
}

fn set_timeout_until(element: &AxRetainedElement, deadline: Instant) -> bool {
    let now = Instant::now();
    if now >= deadline {
        return false;
    }
    // SAFETY: the element is retained; setting a client timeout is not a write to the app.
    unsafe {
        AXUIElementSetMessagingTimeout(
            element.as_ptr(),
            crate::ax_budget::messaging_timeout_seconds((deadline - now).as_secs_f32()),
        )
    };
    true
}

fn attribute_value_count(element: &AxRetainedElement, name: &CFString) -> Result<usize, i32> {
    let mut count = 0isize;
    // SAFETY: both references are retained and `count` is writable CFIndex storage.
    let code = unsafe {
        AXUIElementGetAttributeValueCount(
            element.as_ptr(),
            std::ptr::from_ref(name).cast(),
            &mut count,
        )
    };
    if code != AX_ERROR_SUCCESS {
        return Err(code);
    }
    usize::try_from(count).map_err(|_| AX_ERROR_CANNOT_COMPLETE)
}

pub(crate) fn copy_attribute_prefix(
    element: &AxRetainedElement,
    name: &CFString,
    limit: usize,
) -> Result<Option<CFRetained<CFType>>, i32> {
    let mut values = std::ptr::null();
    let limit = isize::try_from(limit).unwrap_or(isize::MAX);
    // SAFETY: both inputs are retained and `values` is writable storage for an array reference.
    let code = unsafe {
        AXUIElementCopyAttributeValues(
            element.as_ptr(),
            std::ptr::from_ref(name).cast(),
            0,
            limit,
            &mut values,
        )
    };
    if code != AX_ERROR_SUCCESS {
        return Err(code);
    }
    // SAFETY: a successful Copy returns one owned reference.
    Ok(unsafe { owned(values) })
}

fn read_root_list(
    application: &AxRetainedElement,
    name: &'static str,
    max_elements: usize,
    deadline: Instant,
    limits_hit: &mut AxStateLimitsHit,
) -> Result<Vec<AxRetainedElement>, i32> {
    if !set_timeout_until(application, deadline) {
        limits_hit.time = true;
        return Ok(Vec::new());
    }
    let name = CFString::from_static_str(name);
    let count = attribute_value_count(application, &name)?;
    let limit = count.min(max_elements);
    if limit < count {
        limits_hit.elements = Some(max_elements);
    }
    if !set_timeout_until(application, deadline) {
        limits_hit.time = true;
        return Ok(Vec::new());
    }
    collect_element_list(limit, |limit| {
        copy_attribute_prefix(application, &name, limit)
    })
}

/// Read the application `pid` runs: every window, with the sheets and dialogs
/// attached to them beneath, and its menu bar, plus its own focused element.
///
/// Windows are taken from both the application's children and its window
/// list, because some applications report windows in only one of the two.
pub fn read_app_state(pid: u32, bounds: AxAppStateBounds) -> Result<AxAppState, AxAppStateError> {
    fn populated_web(nodes: &[AxStateElement]) -> bool {
        nodes.iter().any(|node| {
            (node.role.as_deref() == Some("AXWebArea") && !node.children.is_empty())
                || populated_web(&node.children)
        })
    }
    crate::manual_accessibility::read_with_manual_accessibility(
        |force| crate::manual_accessibility::prepare(pid, force),
        |timeout| read_app_state_once(pid, AxAppStateBounds { timeout, ..bounds }),
        |state| populated_web(&state.roots),
        std::thread::sleep,
        bounds.timeout,
    )
}

fn read_app_state_once(pid: u32, bounds: AxAppStateBounds) -> Result<AxAppState, AxAppStateError> {
    read_app_state_with_menus(pid, bounds, false)
}

/// Expand dormant menu items only for an explicit zoom request.
pub fn read_app_state_with_menus(
    pid: u32,
    bounds: AxAppStateBounds,
    expand_menus: bool,
) -> Result<AxAppState, AxAppStateError> {
    let Ok(pid) = c_int::try_from(pid) else {
        return Err(AxAppStateError::ProcessGone);
    };
    if pid <= 0 || !process_exists(pid) {
        return Err(AxAppStateError::ProcessGone);
    }
    // SAFETY: a non-prompting Boolean query.
    if !unsafe { AXIsProcessTrusted() } {
        return Err(AxAppStateError::NotPermitted);
    }
    // SAFETY: creates an application element for a pid passed by value; it
    // returns one owned reference or null.
    let application = unsafe { owned(AXUIElementCreateApplication(pid)) }
        .map(AxRetainedElement)
        .ok_or(AxAppStateError::Unreadable { ax_error: 0 })?;
    // The whole read, not just each message, ends by the calling worker's
    // remaining work budget.
    let deadline = Instant::now() + crate::ax_budget::messaging_timeout(bounds.timeout);
    let mut limits_hit = AxStateLimitsHit::default();
    let mut tops = match read_root_list(
        &application,
        "AXChildren",
        bounds.max_elements,
        deadline,
        &mut limits_hit,
    ) {
        Ok(children) => children,
        Err(AX_ERROR_API_DISABLED) => return Err(AxAppStateError::NotPermitted),
        Err(code @ (AX_ERROR_INVALID_ELEMENT | AX_ERROR_CANNOT_COMPLETE)) => {
            if !process_exists(pid) {
                return Err(AxAppStateError::ProcessGone);
            }
            return Err(AxAppStateError::Unreadable { ax_error: code });
        }
        Err(code) => return Err(AxAppStateError::Unreadable { ax_error: code }),
    };
    // The reader's hashed visit set deduplicates roots and descendants together.
    let windows = read_root_list(
        &application,
        "AXWindows",
        bounds.max_elements,
        deadline,
        &mut limits_hit,
    );
    limits_hit.focus |= matches!(windows, Err(code) if leaves_focus_unknown(code));
    tops.extend(windows.unwrap_or_default());
    let focused = set_timeout_until(&application, deadline)
        .then(|| copy_attribute(&application, "AXFocusedUIElement"))
        .and_then(Result::ok)
        .flatten()
        .filter(|value| is_ax_element(value))
        .map(AxRetainedElement);

    let names: Vec<CFRetained<CFString>> = ATTRIBUTES
        .iter()
        .map(|name| CFString::from_static_str(name))
        .collect();
    let mut reader = Reader {
        expand_menus,
        visited_elements: std::collections::HashMap::new(),
        names: CFArray::from_retained_objects(&names),
        value_name: CFString::from_static_str("AXValue"),
        deadline,
        max_elements: bounds.max_elements,
        child_slots_left: bounds.max_elements,
        max_depth: bounds.max_depth,
        visited: 0,
        unreadable: 0,
        limits_hit,
    };
    reader.first_visit(&application);
    let mut roots = Vec::new();
    for top in tops {
        if reader.out_of_visits() {
            break;
        }
        if !reader.first_visit(&top) {
            continue;
        }
        reader.visited += 1;
        match reader.read(top, 0) {
            ElementRead::Read(root) => roots.push(*root),
            ElementRead::Unreadable => reader.unreadable += 1,
        }
    }
    mark_windows(&mut roots, Some(&application));
    Ok(AxAppState {
        roots,
        focused,
        unreadable_subtrees: reader.unreadable,
        limits_hit: reader.limits_hit,
    })
}

/// The application element of the process that owns `element`, with its
/// messages bounded like a read's. `None` when the owner cannot be read.
fn application_of(element: &AxRetainedElement, timeout: Duration) -> Option<AxRetainedElement> {
    let mut pid: c_int = 0;
    // SAFETY: the element is retained for the call; `pid` is writable storage.
    let code = unsafe { AXUIElementGetPid(element.as_ptr(), &mut pid) };
    if code != AX_ERROR_SUCCESS || pid <= 0 {
        return None;
    }
    // SAFETY: creates an application element for a pid passed by value; it
    // returns one owned reference or null.
    let application = unsafe { owned(AXUIElementCreateApplication(pid)) }.map(AxRetainedElement)?;
    // SAFETY: the timeout applies to this element's messages and changes
    // nothing in the target.
    unsafe {
        AXUIElementSetMessagingTimeout(
            application.as_ptr(),
            crate::ax_budget::messaging_timeout(timeout).as_secs_f32(),
        )
    };
    Some(application)
}

/// Read only one retained element and its descendants, within one bounded traversal.
pub fn read_element_state(
    element: &AxRetainedElement,
    bounds: AxAppStateBounds,
    expand_menus: bool,
) -> Result<AxAppState, AxAppStateError> {
    // SAFETY: AXIsProcessTrusted checks current trust without showing the
    // Accessibility permission prompt.

    if !unsafe { AXIsProcessTrusted() } {
        return Err(AxAppStateError::NotPermitted);
    }
    let deadline = Instant::now() + crate::ax_budget::messaging_timeout(bounds.timeout);
    let names: Vec<CFRetained<CFString>> = ATTRIBUTES
        .iter()
        .map(|name| CFString::from_static_str(name))
        .collect();
    let mut reader = Reader {
        expand_menus,
        visited_elements: std::collections::HashMap::new(),
        names: CFArray::from_retained_objects(&names),
        value_name: CFString::from_static_str("AXValue"),
        deadline,
        max_elements: bounds.max_elements,
        child_slots_left: bounds.max_elements,
        max_depth: bounds.max_depth,
        visited: 0,
        unreadable: 0,
        limits_hit: AxStateLimitsHit::default(),
    };
    reader.first_visit(element);
    let mut roots = if reader.out_of_visits() {
        Vec::new()
    } else {
        reader.visited += 1;
        match reader.read(AxRetainedElement(element.0.clone()), 0) {
            ElementRead::Read(root) => vec![*root],
            ElementRead::Unreadable => {
                reader.unreadable += 1;
                Vec::new()
            }
        }
    };
    // A zoomed window is marked against its own application, so the same
    // window does not read as focused in an outline and unfocused in a zoom.
    // Only a window root needs the application; any other zoom asks nothing.
    let application = roots
        .iter()
        .any(|root| root.role.as_deref() == Some("AXWindow"))
        .then(|| application_of(element, bounds.timeout))
        .flatten();
    mark_windows(&mut roots, application.as_ref());
    Ok(AxAppState {
        roots,
        focused: None,
        unreadable_subtrees: reader.unreadable,
        limits_hit: reader.limits_hit,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_negative_ax_visible_reading_marks_an_element_offscreen() {
        assert_eq!(element_visibility(Some(false), false), (true, false));
        assert_eq!(element_visibility(Some(true), false), (false, true));
        assert_eq!(element_visibility(None, false), (false, false));
        assert_eq!(element_visibility(None, true), (false, true));
    }

    /// What stands in a reply for an attribute whose read failed with `code`.
    fn failed(code: i32) -> CFRetained<CFType> {
        extern "C" {
            fn AXValueCreate(value_type: u32, value: *const c_void) -> CfTypeRef;
        }
        // SAFETY: the value type says that the pointer names an AXError, and
        // Create returns one owned reference.
        unsafe {
            owned(AXValueCreate(
                AX_VALUE_ERROR_TYPE,
                std::ptr::from_ref(&code).cast(),
            ))
        }
        .unwrap()
    }

    /// A focus that got no answer must not read like an element that has none.
    #[test]
    fn a_failed_read_inside_a_reply_keeps_its_error() {
        for code in [AX_ERROR_CANNOT_COMPLETE, AX_ERROR_NO_VALUE] {
            assert_eq!(marked_error(&failed(code)), Some(code));
        }
        assert_eq!(marked_error(CFBoolean::new(false)), None);
    }

    type Attribute = Result<&'static str, i32>;

    /// A reply with these attributes and nothing else.
    fn reply_with(attributes: &[(&str, Attribute)]) -> CFRetained<CFArray<CFType>> {
        let mut reply = vec![Err(AX_ERROR_NO_VALUE); ATTRIBUTES.len()];
        for &(name, attribute) in attributes {
            let index = ATTRIBUTES.iter().position(|known| *known == name).unwrap();
            reply[index] = attribute;
        }
        let reply: Vec<CFRetained<CFType>> = reply
            .into_iter()
            .map(|attribute| match attribute {
                Ok(text) => CFString::from_static_str(text).into(),
                Err(code) => failed(code),
            })
            .collect();
        CFArray::from_retained_objects(&reply)
    }

    /// What is taken from a reply with these attributes.
    fn value_of(
        role: Attribute,
        subrole: Attribute,
        description: Attribute,
        value: Attribute,
    ) -> (AxStateValue, Option<String>) {
        value_and_description(&reply_with(&[
            ("AXRole", role),
            ("AXSubrole", subrole),
            ("AXValueDescription", description),
            ("AXValue", value),
        ]))
    }

    const SECRET: &str = "hunter2";
    /// kAXErrorFailure, one of the errors that say nothing about the subrole.
    const FAILURE: i32 = -25_200;

    /// Whether the focus is unknown, and whether it is that of a password field.
    #[test]
    fn a_focus_that_got_no_answer_is_unknown_whatever_the_error_is() {
        let unread = |subrole, focused| {
            unread_focus(&reply_with(&[
                ("AXRole", Ok("AXTextField")),
                ("AXSubrole", subrole),
                ("AXFocused", focused),
            ]))
        };
        let (ordinary, password) = (Err(AX_ERROR_NO_VALUE), Ok("AXSecureTextField"));
        for silence in [AX_ERROR_CANNOT_COMPLETE, FAILURE] {
            assert_eq!(unread(ordinary, Err(silence)), (true, false), "{silence}");
            assert_eq!(unread(password, Err(silence)), (true, true), "{silence}");
            // Nobody can tell that this isn't a password field.
            assert_eq!(unread(Err(FAILURE), Err(silence)), (true, true));
        }
        for answer in [
            AX_ERROR_NO_VALUE,
            AX_ERROR_ATTRIBUTE_UNSUPPORTED,
            AX_ERROR_INVALID_ELEMENT,
        ] {
            assert_eq!(unread(password, Err(answer)), (false, false), "{answer}");
        }
    }

    /// The same reply with `focused` for `AXFocused`.
    fn with_focused(
        reply: &CFArray<CFType>,
        focused: CFRetained<CFType>,
    ) -> CFRetained<CFArray<CFType>> {
        let mut values: Vec<_> = (0..ATTRIBUTES.len())
            .map(|index| reply.get(index).unwrap())
            .collect();
        values[8] = focused;
        CFArray::from_retained_objects(&values)
    }

    #[test]
    fn only_yes_and_no_answer_whether_a_password_field_has_the_focus() {
        use objc2_core_foundation::Type;

        let password = reply_with(&[
            ("AXRole", Ok("AXTextField")),
            ("AXSubrole", Ok("AXSecureTextField")),
        ]);
        let unread = |focused| unread_focus(&with_focused(&password, focused));
        for number in [0, 1] {
            assert_eq!(unread(CFNumber::new_i32(number).into()), (true, true));
        }
        let text = CFString::from_static_str("true");
        assert_eq!(unread(text.into()), (true, true));
        for answer in [true, false] {
            let answer: &CFType = CFBoolean::new(answer);
            assert_eq!(unread(answer.retain()), (false, false));
        }
        // SAFETY: a constant that Core Foundation sets before any code runs.
        let null: &CFType = unsafe { objc2_core_foundation::kCFNull }.unwrap();
        assert_eq!(unread(null.retain()), (false, false));
    }

    /// One reply after the other, as the read of an application's tree goes.
    #[test]
    fn an_unread_focus_of_one_element_stays_noted_after_the_next_ones() {
        let field = |subrole, focused| {
            reply_with(&[
                ("AXRole", Ok("AXTextField")),
                ("AXSubrole", subrole),
                ("AXFocused", focused),
            ])
        };
        let (ordinary, password) = (Err(AX_ERROR_NO_VALUE), Ok("AXSecureTextField"));
        let answered = field(ordinary, Err(AX_ERROR_NO_VALUE));
        let mut hit = AxStateLimitsHit::default();
        hit.note_unread_focus(&answered);
        assert!(!hit.focus && !hit.password_focus);
        hit.note_unread_focus(&field(ordinary, Err(FAILURE)));
        assert!(hit.focus && !hit.password_focus);
        hit.note_unread_focus(&field(password, Err(FAILURE)));
        hit.note_unread_focus(&answered);
        assert!(hit.focus && hit.password_focus);
    }

    #[test]
    fn a_text_field_that_may_be_a_password_field_keeps_its_value_back() {
        let none = Err(AX_ERROR_NO_VALUE);
        for unread in [AX_ERROR_CANNOT_COMPLETE, FAILURE] {
            for role in [
                Ok("AXTextField"),
                Ok("AXTextArea"),
                Ok("AXComboBox"),
                Err(unread),
            ] {
                for (description, value) in [
                    (none, Ok(SECRET)),
                    (Ok(SECRET), none),
                    (Ok(SECRET), Ok(SECRET)),
                ] {
                    assert_eq!(
                        value_of(role, Err(unread), description, value),
                        (AxStateValue::Withheld, None),
                        "{role:?}, {unread}"
                    );
                }
            }
        }
        assert_eq!(
            value_of(Ok("AXTextField"), Err(FAILURE), none, none),
            (AxStateValue::Absent, None),
            "there is nothing to withhold"
        );
    }

    /// Most applications have no subrole on their text fields.
    #[test]
    fn a_field_whose_application_answered_shows_its_value() {
        let shown = (
            AxStateValue::Text("draft".into()),
            Some("a draft".to_owned()),
        );
        for (role, subrole) in [
            ("AXTextField", Err(AX_ERROR_NO_VALUE)),
            ("AXTextField", Err(AX_ERROR_ATTRIBUTE_UNSUPPORTED)),
            ("AXTextField", Ok("AXSearchField")),
            // No password field, whatever its subrole is.
            ("AXStaticText", Err(AX_ERROR_CANNOT_COMPLETE)),
        ] {
            assert_eq!(
                value_of(Ok(role), subrole, Ok("a draft"), Ok("draft")),
                shown,
                "{role}, {subrole:?}"
            );
        }
    }

    #[test]
    fn an_accessibility_array_requests_at_most_the_remaining_budget() {
        const AVAILABLE: usize = 50_000;
        let mut fetched = 0;
        collect_element_list(3, |requested| {
            fetched = AVAILABLE.min(requested);
            Ok(None)
        })
        .unwrap();
        assert_eq!(fetched, 3);
        collect_element_list(0, |_| panic!("there is nothing left to fetch")).unwrap();
    }
}
