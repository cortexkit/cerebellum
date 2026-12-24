//! The review keys of the two Apple Mail abilities: the forms they may have and
//! their lines in `scripts/release-build.sh`. One key is for the Mail commands,
//! which make drafts and send emails, the other for Mail to one address, which
//! reads mail and sends replies.
//!
//! Both keys cover the same paths as the macOS readers key
//! (`readers_review_paths.rs`). A mail is sent only after checks in code that
//! every other part of the module shares, such as the saved permissions and
//! the approval cards, so a list of the Mail files alone would miss a change
//! that matters.

use super::readers_review_binding::Binding;

/// One of the two keys.
pub(crate) struct MailKey {
    pub(crate) binding: Binding,
    /// The value that turns the ability on for tests.
    for_tests: &'static str,
}

pub(crate) const COMMANDS: MailKey = MailKey {
    binding: Binding {
        key: "CEREBELLUM_APP_COMMANDS_REVIEW_REVISION",
        name: "macos-app-commands-review/v1@",
        anchor: "# The app commands binding line goes directly below this line.",
    },
    for_tests: "app-commands-ci",
};

pub(crate) const ADDRESS: MailKey = MailKey {
    binding: Binding {
        key: "CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION",
        name: "mail-address-review/v1@",
        anchor: "# Mail address review binding (leave unbound until reviewed).",
    },
    for_tests: "mail-address-ci",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Revision<'a> {
    Unbound,
    /// Turns the ability on for tests, or for a program that a person runs to
    /// try it with their own Mail. Only an unoptimised build may carry it, and
    /// it names no reviewed commit.
    Unreviewed,
    /// The reviewed commit.
    Reviewed(&'a str),
}

impl MailKey {
    /// Any value other than these forms is an error rather than an unbound key: a
    /// mistyped key must stop the build, not quietly ship without the ability.
    pub(crate) fn parse<'a>(
        &self,
        revision: &'a str,
        release: bool,
    ) -> Result<Revision<'a>, String> {
        if revision.is_empty() {
            return Ok(Revision::Unbound);
        }
        let unreviewed = if revision == self.for_tests {
            Some(format!("{revision} is for tests only and"))
        } else if revision.starts_with("desk-check-only/") {
            Some("desk-check-only/ values".to_owned())
        } else {
            None
        };
        if let Some(what) = unreviewed {
            return if release {
                Err(format!("{what} must not be used in a release build"))
            } else {
                Ok(Revision::Unreviewed)
            };
        }
        self.binding
            .reviewed_commit(revision)
            .map(Revision::Reviewed)
            .ok_or_else(|| {
                let name = self.binding.name;
                format!("must have the form {name}<7–40 lowercase hex digits>")
            })
    }
}
