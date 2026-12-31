//! Management operations specific to the Fonso's browser.

/// Copy persistent encrypted login rows from the person's matching browser.
pub const IMPORT_LOGIN: &str = "browser.import_login";
/// Hand the calling route's browser window to the person for login.
pub const PRESENT: &str = "browser.present";
/// End or collect the result of a browser login handoff.
pub const RESUME: &str = "browser.resume";
/// Capture a fresh login in a throwaway profile, for the operator to store.
pub const CAPTURE_LOGIN: &str = "browser.capture_login";
/// Remove the calling agent's own standing browser access, all of it or one
/// origin's. Removing access doesn't need approval.
pub const REVOKE_ACCESS: &str = "browser.revoke_access";
