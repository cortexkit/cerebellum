//! Programs that run other programs' code.
//!
//! An approval is kept under an app's identifier and signature. Those of a
//! runtime are the same whichever app runs in it, so a lasting yes for one app
//! would cover every other one. On Windows such a yes counts only for the
//! running process, and on Linux these programs aren't used as apps at all.

use super::AppCode;
use cerebellum_computer::platform::windows_principal::{self, Principal};

/// Read from the programs themselves.
const MACOS: &[&str] = &[
    // Python of Apple's developer tools
    "com.apple.python3",
    // Python from python.org and Homebrew
    "org.python.python",
    // The `java` launcher of an OpenJDK
    "net.java.openjdk.java",
    // CrossOver's loader, in which every Windows program runs
    "com.codeweavers.CrossOver.wineloader",
    // XQuartz, which owns the windows of every X11 program
    "org.xquartz.X11",
    // Shows the dialogs of every script
    "com.apple.osascript",
];

/// What the choice on such a program's card says.
pub(super) const WARNING: &str = "Different apps can run in this program";

/// Whether an identity by itself names such a program, also on Windows, where
/// an earlier version saved a lasting yes for some. The identities of the
/// systems never look alike.
pub(crate) fn names_shared_runtime(identity: &str) -> bool {
    MACOS
        .iter()
        .any(|runtime| identity.eq_ignore_ascii_case(runtime))
        || identity
            .parse::<Principal>()
            .is_ok_and(|principal| windows_principal::shared_runtime(&principal, None))
}

/// Whether the app that a call needs is such a program. Every maker of Java
/// chooses how the identifier of its `java` launcher starts, so that is known by
/// its last part together with the file name. A launcher whose file name can't
/// be read counts as one.
pub(crate) fn is_shared_runtime(identity: &str, code: &dyn AppCode) -> bool {
    names_shared_runtime(identity)
        || (identity
            .rsplit_once('.')
            .is_some_and(|(_, last)| last.eq_ignore_ascii_case("java"))
            && code.program_name().map_or(true, |name| {
                name.is_some_and(|name| name.eq_ignore_ascii_case("java"))
            }))
}
