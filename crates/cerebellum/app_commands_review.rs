//! The review keys of the abilities that send commands to another app, Apple
//! Mail and Photoshop: the forms each may have and its line in
//! `scripts/release-build.sh`. All three keys follow the same rules.
//!
//! The keys cover the same paths as the macOS readers key
//! (`readers_review_paths.rs`), which hold every file of all three abilities. A mail
//! is sent or a picture exported only after checks in code that every other
//! part of the module shares, such as the saved permissions and the approval
//! cards, so a list of an ability's own files alone would miss a change that
//! matters.

use super::readers_review_binding::Binding;

/// The review key of one ability that sends commands to another app.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CommandsKey {
    pub(crate) binding: Binding,
    /// The value tests bind. It attests to no review.
    pub(crate) test_value: &'static str,
    /// What the messages about a stale key call the review.
    #[allow(dead_code, reason = "read by build.rs, not by the integration tests")]
    pub(crate) subject: &'static str,
}

pub(crate) const COMMANDS: CommandsKey = CommandsKey {
    binding: Binding {
        key: "CEREBELLUM_APP_COMMANDS_REVIEW_REVISION",
        name: "macos-app-commands-review/v1@",
        anchor: "# The app commands binding line goes directly below this line.",
    },
    test_value: "app-commands-ci",
    subject: "Mail",
};

pub(crate) const ADDRESS: CommandsKey = CommandsKey {
    binding: Binding {
        key: "CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION",
        name: "mail-address-review/v1@",
        anchor: "# Mail address review binding (leave unbound until reviewed).",
    },
    test_value: "mail-address-ci",
    subject: "Mail",
};

pub(crate) const PHOTOSHOP: CommandsKey = CommandsKey {
    binding: Binding {
        key: "CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION",
        name: "macos-photoshop-export-review/v1@",
        anchor: "# The Photoshop export binding line goes directly below this line.",
    },
    test_value: "photoshop-export-ci",
    subject: "photoshop-export",
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Revision<'a> {
    Unbound,
    /// Turns the commands on for tests, or for a program that a person runs
    /// to try them with their own app. Only an unoptimised build may carry it,
    /// and it names no reviewed commit.
    Unreviewed,
    /// The reviewed commit.
    Reviewed(&'a str),
}

impl CommandsKey {
    /// Any value other than these forms is an error rather than an unbound key:
    /// a mistyped key must stop the build, not quietly ship without the
    /// commands.
    pub(crate) fn parse<'a>(
        &self,
        revision: &'a str,
        release: bool,
    ) -> Result<Revision<'a>, String> {
        if revision.is_empty() {
            return Ok(Revision::Unbound);
        }
        let unreviewed = if revision == self.test_value {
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
