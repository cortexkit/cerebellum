//! Programs on macOS that run other programs' code.
//!
//! An approval is kept under an app's identifier and signature. Those of a
//! runtime are the same whichever app runs in it, so a lasting yes for one app
//! would cover every other one. On Windows such a yes counts only for the
//! running process, and on Linux these programs aren't used as apps at all.

/// Read from the programs themselves: Python of Apple's developer tools, Python
/// from python.org and Homebrew, and the `java` launcher of an OpenJDK.
const MACOS: &[&str] = &[
    "com.apple.python3",
    "org.python.python",
    "net.java.openjdk.java",
];

/// What the choice on such a program's card says.
pub(super) const WARNING: &str = "Different apps can run in this program";

/// An identity on another system never looks like one of these.
pub(super) fn names_shared_runtime(identity: &str) -> bool {
    MACOS
        .iter()
        .any(|runtime| identity.eq_ignore_ascii_case(runtime))
}
