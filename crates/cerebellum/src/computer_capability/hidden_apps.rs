//! What to say when the desktop hides open apps.
//!
//! GNOME comes with its accessibility support off. Firefox and other apps then
//! stand open without any way to see them here, so "no app is running" or
//! "start the application" would send the agent the wrong way.

/// Added to a list of apps that may lack open ones.
#[cfg(target_os = "linux")]
pub(crate) const SOME_ARE_HIDDEN: &str = "Some open apps can't be seen because the desktop's accessibility support is off. To change that, the person runs `gsettings set org.gnome.desktop.interface toolkit-accessibility true` once in a terminal, then closes the app and opens it again.";

/// Refuses an app that wasn't found, without saying whether it's open.
pub(crate) const APP_MAY_BE_HIDDEN: &str = "The app isn't open, or it can't be seen because the desktop's accessibility support is off. To change that, the person runs `gsettings set org.gnome.desktop.interface toolkit-accessibility true` once in a terminal, then closes the app and opens it again.";

#[cfg(target_os = "linux")]
pub(super) const OPEN_HIDDEN_APP: &str = "The app isn't open, or it can't be seen because the desktop's accessibility support is off. Call `open_app` for the app you want. If the person still has to allow it, their yes also switches the support on. If they already did, open_app says what they can do.";
#[cfg(target_os = "linux")]
pub(super) const OPEN_SOME_HIDDEN_APPS: &str = "Some open apps can't be seen because the desktop's accessibility support is off. Call `open_app` for the app you want. If the person still has to allow it, their yes also switches the support on. If they already did, open_app says what they can do.";
#[cfg(target_os = "linux")]
pub(super) const APP_MAY_NEED_REOPENING: &str = "The app isn't open, or it was opened before the desktop's accessibility support was switched on. If it's already open, ask the person to close it and open it again.";
#[cfg(target_os = "linux")]
pub(super) const SOME_APPS_MAY_NEED_REOPENING: &str = "Apps opened before the desktop's accessibility support was switched on may still be hidden. Ask the person to close the app and open it again.";
#[cfg(target_os = "linux")]
pub(super) const REOPEN_AFTER_LAUNCH: &str = "If the app was already open before the desktop's accessibility support was switched on, ask the person to close it and open it again.";

#[cfg(target_os = "linux")]
pub(super) fn linux_remedy(
    switch: Option<bool>,
    can_ask: bool,
    list: bool,
    switched_on: bool,
    failed: bool,
) -> Option<&'static str> {
    match (switch, list) {
        (Some(false), true) if can_ask && !failed => Some(OPEN_SOME_HIDDEN_APPS),
        (Some(false), false) if can_ask && !failed => Some(OPEN_HIDDEN_APP),
        (Some(false), true) => Some(SOME_ARE_HIDDEN),
        (Some(false), false) => Some(APP_MAY_BE_HIDDEN),
        (Some(true), true) if can_ask && switched_on => Some(SOME_APPS_MAY_NEED_REOPENING),
        (Some(true), false) if can_ask && switched_on => Some(APP_MAY_NEED_REOPENING),
        _ => None,
    }
}

pub(crate) fn app_might_be_open(remedy: &str) -> bool {
    #[cfg(target_os = "linux")]
    if matches!(remedy, OPEN_HIDDEN_APP | APP_MAY_NEED_REOPENING) {
        return true;
    }
    remedy == APP_MAY_BE_HIDDEN
}

pub(crate) fn decorate_grant(
    admission: &cerebellum_permissions::computer_grants::GrantAdmission,
    reply: &mut serde_json::Value,
) {
    #[cfg(target_os = "linux")]
    note_attempt(reply, admission.accessibility);
    admission.decorate(reply);
}

#[cfg(target_os = "linux")]
const STILL_OFF: &str = "The desktop's accessibility support is still off. To switch it on, the person runs `gsettings set org.gnome.desktop.interface toolkit-accessibility true` once in a terminal, then closes the app and opens it again.";
#[cfg(target_os = "linux")]
const NOT_CONFIRMED: &str = "It isn't known whether the desktop's accessibility support switched on. If it's still off, the person runs `gsettings set org.gnome.desktop.interface toolkit-accessibility true` once in a terminal, then closes the app and opens it again.";

#[cfg(target_os = "linux")]
pub(crate) fn note_attempt(
    reply: &mut serde_json::Value,
    attempt: Option<cerebellum_permissions::computer_grants::linux_accessibility::Attempt>,
) {
    use cerebellum_permissions::computer_grants::linux_accessibility::Attempt;
    match attempt {
        Some(Attempt::Off) => append_remedy(reply, STILL_OFF),
        Some(Attempt::Unconfirmed) => append_remedy(reply, NOT_CONFIRMED),
        _ => {}
    }
}

#[cfg(target_os = "linux")]
pub(super) fn append_remedy(reply: &mut serde_json::Value, note: &str) {
    let Some(reply) = reply.as_object_mut() else {
        return;
    };
    let combined = reply
        .get("remedy")
        .and_then(serde_json::Value::as_str)
        .filter(|text| !text.is_empty())
        .map_or_else(|| note.to_owned(), |text| format!("{text} {note}"));
    reply.insert("remedy".into(), serde_json::Value::String(combined));
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_app_refusal_sends_an_attended_fonso_to_open_app_then_to_the_person() {
        for list in [false, true] {
            let opening = linux_remedy(Some(false), true, list, false, false).unwrap();
            assert!(opening.contains("`open_app`"));
            assert!(!opening.contains("gsettings"));
            let reopening = linux_remedy(Some(true), true, list, true, false).unwrap();
            assert!(reopening.contains("opened before"));
            assert!(reopening.contains("close"));
            assert!(!reopening.contains("gsettings"));
            for (attended, failed) in [(false, false), (true, true)] {
                assert!(linux_remedy(Some(false), attended, list, false, failed)
                    .unwrap()
                    .contains("gsettings"));
            }
            assert_eq!(linux_remedy(None, true, list, false, false), None);
            assert_eq!(linux_remedy(Some(true), false, list, true, false), None);
        }
        assert!(app_might_be_open(OPEN_HIDDEN_APP));
        assert!(app_might_be_open(APP_MAY_NEED_REOPENING));
    }
}
