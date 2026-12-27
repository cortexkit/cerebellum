//! How much macOS lets this process control through its accessibility interface.

use std::ffi::{c_char, c_void, CStr};
use std::sync::OnceLock;

use objc2_core_foundation::{CFDictionary, CFString};

/// What macOS lets this process control. From macOS 27.3 on, a person can also
/// choose single apps instead of allowing everything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlPermission {
    None,
    /// The person chose single apps. `AXIsProcessTrusted` says yes then, too, but every
    /// other app refuses its elements, and an event tap is made and hears nothing.
    ChosenApps,
    EveryApp,
}

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const CFDictionary) -> bool;
}

extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// Read the permission without asking the person.
pub fn control_permission() -> ControlPermission {
    // SAFETY: takes no arguments, reads a Boolean and presents no prompt.
    let trusted = unsafe { AXIsProcessTrusted() };
    classify(trusted, trusted.then(trusted_for_every_app).flatten())
}

fn classify(trusted: bool, for_every_app: Option<bool>) -> ControlPermission {
    match (trusted, for_every_app) {
        (false, _) => ControlPermission::None,
        (true, Some(false)) => ControlPermission::ChosenApps,
        // Before macOS 27.3 there is only the one permission for every app.
        (true, Some(true) | None) => ControlPermission::EveryApp,
    }
}

/// `None` where macOS doesn't know the question.
fn trusted_for_every_app() -> Option<bool> {
    static QUESTION: OnceLock<Option<Question>> = OnceLock::new();
    let question = QUESTION
        .get_or_init(|| {
            Some(Question {
                option: constant(c"kAXTrustedCheckOptionTargetBundleIdentifier")?,
                every_app: constant(c"kAXTrustedCheckTargetAllApplications")?,
            })
        })
        .as_ref()?;
    let options = CFDictionary::from_slices(&[question.option], &[question.every_app]);
    // SAFETY: the dictionary is live and holds what Apple's header asks for. Without
    // `kAXTrustedCheckOptionPrompt` the call only reads.
    Some(unsafe { AXIsProcessTrustedWithOptions(std::ptr::from_ref(&*options).cast()) })
}

struct Question {
    option: &'static CFString,
    every_app: &'static CFString,
}

// SAFETY: both are immutable constants of a system framework.
unsafe impl Send for Question {}
// SAFETY: as above.
unsafe impl Sync for Question {}

/// A string constant that only newer systems have, so it can't be linked.
fn constant(name: &CStr) -> Option<&'static CFString> {
    const RTLD_DEFAULT: *mut c_void = (-2isize) as *mut c_void;
    // SAFETY: the name is NUL-terminated. ApplicationServices is linked, so its constants
    // are found once it's loaded, and it's never unloaded.
    let address = unsafe { dlsym(RTLD_DEFAULT, name.as_ptr()) }.cast::<*const CFString>();
    if address.is_null() {
        return None;
    }
    // SAFETY: Apple's header declares the symbol as `CFStringRef const`, which the framework
    // sets before `dlsym` can find it.
    unsafe { address.read().as_ref() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_chosen_apps_are_not_the_whole_permission() {
        assert_eq!(classify(false, None), ControlPermission::None);
        assert_eq!(classify(false, Some(true)), ControlPermission::None);
        assert_eq!(classify(true, Some(false)), ControlPermission::ChosenApps);
        assert_eq!(classify(true, Some(true)), ControlPermission::EveryApp);
        assert_eq!(classify(true, None), ControlPermission::EveryApp);
    }

    #[test]
    fn macos_knows_the_question_from_27_3_on() {
        let known = crate::macos_version().unwrap() >= (27, 3);
        assert_eq!(trusted_for_every_app().is_some(), known);
        assert!(constant(c"kAXTrustedCheckOptionPrompt").is_some());
        assert!(constant(c"kAXNoSuchConstant").is_none());
    }
}
