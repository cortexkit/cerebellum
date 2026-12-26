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
