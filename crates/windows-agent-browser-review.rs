//! Build-script binding for the Windows agent browser review.

pub(super) const WINDOWS_AGENT_BROWSER_KEY: &str =
    "CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION";

pub(super) fn windows_agent_browser_reviewed(revision: &str) -> bool {
    // Keep the Windows launcher and its test hooks out of builds without a review.
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() || revision.trim().is_empty() {
        return false;
    }
    assert!(
        revision != "windows-browser-ci" || std::env::var("PROFILE").as_deref() != Ok("release"),
        "{WINDOWS_AGENT_BROWSER_KEY}=windows-browser-ci is for CI tests only and must not be used in a Windows release build"
    );
    true
}
