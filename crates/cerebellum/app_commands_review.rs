//! The review key of the Apple Mail commands: the forms it may have and its
//! line in `scripts/release-build.sh`.
//!
//! The key covers the same paths as the macOS readers key
//! (`readers_review_paths.rs`). A mail is sent only after checks in code that
//! every other part of the module shares, such as the saved permissions and
//! the approval cards, so a list of the Mail files alone would miss a change
//! that matters.

use super::readers_review_binding::Binding;

pub(crate) const BINDING: Binding = Binding {
    key: "CEREBELLUM_APP_COMMANDS_REVIEW_REVISION",
    name: "macos-app-commands-review/v1@",
    anchor: "# The app commands binding line goes directly below this line.",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Revision<'a> {
    Unbound,
    /// Turns the commands on for tests, or for a program that a person runs
    /// to try them with their own Mail. Only an unoptimised build may carry it,
    /// and it names no reviewed commit.
    Unreviewed,
    /// The reviewed commit.
    Reviewed(&'a str),
}

/// Any value other than these forms is an error rather than an unbound key: a
/// mistyped key must stop the build, not quietly ship without the commands.
pub(crate) fn parse(revision: &str, release: bool) -> Result<Revision<'_>, &'static str> {
    if revision.is_empty() {
        return Ok(Revision::Unbound);
    }
    if revision == "app-commands-ci" {
        return if release {
            Err("app-commands-ci is for tests only and must not be used in a release build")
        } else {
            Ok(Revision::Unreviewed)
        };
    }
    if revision.starts_with("desk-check-only/") {
        return if release {
            Err("desk-check-only/ values must not be used in a release build")
        } else {
            Ok(Revision::Unreviewed)
        };
    }
    BINDING
        .reviewed_commit(revision)
        .map(Revision::Reviewed)
        .ok_or("must have the form macos-app-commands-review/v1@<7–40 lowercase hex digits>")
}
