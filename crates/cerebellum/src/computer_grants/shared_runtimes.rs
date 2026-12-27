//! Programs that run other programs' code.
//!
//! An approval is kept under an app's identifier and signature. Those of a
//! runtime are the same whichever app runs in it, so a lasting yes for one app
//! would cover every other one. On Windows such a yes counts only for the
//! running process, and on Linux these programs aren't used as apps at all.

use cerebellum_computer::platform::windows_principal::{self, Principal};

use crate::consent_card::Phrase;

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
    // The `wish` of macOS, which runs programs written in Tcl/Tk
    "com.tcltk.wish",
];

/// What the choice on such a program's card says.
pub(super) const WARNING: Phrase = Phrase::DifferentAppsRunInIt;

/// Whether an identity names such a program, also on Windows, where an earlier
/// version saved a lasting yes for some. The identities of the systems never
/// look alike.
///
/// Every maker of Java chooses how the identifier of its `java` launcher starts,
/// so that one is known by its last part. The name of the file isn't asked: a
/// copy of the launcher under another name keeps its identifier and signature,
/// and still runs every Java app.
pub(crate) fn names_shared_runtime(identity: &str) -> bool {
    MACOS
        .iter()
        .any(|runtime| identity.eq_ignore_ascii_case(runtime))
        || identity
            .rsplit_once('.')
            .is_some_and(|(_, last)| last.eq_ignore_ascii_case("java"))
        || identity
            .parse::<Principal>()
            .is_ok_and(|principal| windows_principal::shared_runtime(&principal, None))
}
