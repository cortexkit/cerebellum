pub use crate::platform::windows_principal::*;

#[cfg(any(windows, test))]
mod bounded;
#[cfg(any(windows, test))]
mod held_logon;
pub mod installed_program;
#[cfg(test)]
mod installed_program_tests;
#[cfg(any(windows, test))]
pub(in crate::platform::windows) mod listed_file;
#[cfg(windows)]
mod live;
pub mod packaged;
#[cfg(any(windows, test))]
mod remembered;
#[cfg(any(windows, test))]
mod version;
#[cfg(windows)]
pub use live::*;

/// Binds the review that allows the running-app identity reader to authorize
/// Windows app control. The release script verifies the reviewed commit is an
/// ancestor of the build commit.
#[cfg(windows)]
pub const APP_IDENTITY_REVIEW: Option<&str> =
    match option_env!("CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION") {
        // The release script treats an empty export as unbound.
        Some(revision) if !revision.is_empty() => Some(revision),
        _ => None,
    };
