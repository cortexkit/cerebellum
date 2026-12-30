//! The one line of `scripts/release-build.sh` allowed to differ from the
//! commit named by the macOS readers review key.
//!
//! release-build.sh is one of the reviewed reader paths, and binding the key
//! means writing its export line into that script after the reviewed commit.
//! Compared byte for byte, a bound key could therefore never pass the
//! stale-key check in build.rs. This module sets aside exactly that export
//! line, in exactly one form and in exactly one position, and compares the rest
//! of the script unchanged.
//!
//! The position matters as much as the form: the same line placed after a
//! `\` continuation, or inside a multi-line `if`, would change how the shell
//! parses the lines around it. So the line is set aside only directly below a
//! fixed anchor comment. The anchor itself is compared like every other line,
//! so it stays where the review saw it.
//!
//! Both Mail keys and the Photoshop export key follow the same rules with anchors of their own
//! (`app_commands_review.rs`), so the comparison takes the key as a [`Binding`].
//! Keys bound in one build set each other's lines aside
//! ([`without_bound_lines`]), so they can be bound in any order.
//!
//! Kept free of Git and of any dependency so the integration tests can call it
//! with plain text: build.rs reads each version of the script and passes it in.

/// The reviewed script whose binding line is set aside, relative to the
/// workspace root.
#[allow(dead_code, reason = "read by build.rs, not by the integration tests")]
pub(crate) const RELEASE_SCRIPT: &str = "scripts/release-build.sh";

/// The whole comment line in release-build.sh that the readers binding line
/// must sit directly below. Each version of the script must carry it exactly
/// once.
pub(crate) const ANCHOR: &str = "# The readers binding line goes directly below this line.";

pub(crate) const READERS: Binding = Binding {
    key: "CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION",
    name: "macos-ability-readers-review/v1@",
    anchor: ANCHOR,
};

/// One review key's line in the release script.
///
/// The accepted line is `export <key>=<name>` followed by 7 to 40 lowercase
/// hex digits and nothing else: no quotes, comment, command separator or
/// substitution. A new key name (a v2 review, for example) is refused until
/// `name` is updated.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Binding {
    pub(crate) key: &'static str,
    pub(crate) name: &'static str,
    pub(crate) anchor: &'static str,
}

impl Binding {
    /// The commit a revision of this key names, if it has the accepted form.
    pub(crate) fn reviewed_commit<'a>(&self, revision: &'a str) -> Option<&'a str> {
        revision.strip_prefix(self.name).filter(|sha| {
            (7..=40).contains(&sha.len())
                && sha
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
    }

    /// Compare the release script at the reviewed commit with a later version,
    /// ignoring only this key's binding line on each side. Each side must carry
    /// the anchor exactly once and may carry at most one binding line, directly
    /// below it; any other line beginning with this key's export makes the
    /// scripts differ.
    pub(crate) fn script_matches_review(
        &self,
        reviewed: &str,
        current: &str,
    ) -> Result<(), &'static str> {
        if self.without_binding_line(reviewed)? == self.without_binding_line(current)? {
            Ok(())
        } else {
            Err("lines other than the binding line differ")
        }
    }

    fn without_binding_line(&self, script: &str) -> Result<String, &'static str> {
        let export = format!("export {}", self.key);
        let below = self.line_below_anchor(script)?;
        let mut kept = Vec::new();
        for (index, line) in script.split('\n').enumerate() {
            if index == below && self.is_binding_line(line) {
                continue;
            }
            if line.trim_start().starts_with(&export) {
                return Err(
                    "an export line of the key is not the accepted binding line directly below the anchor",
                );
            }
            kept.push(line);
        }
        Ok(kept.join("\n"))
    }

    /// The script without this key's binding line, when that line binds
    /// exactly `revision`. Another key's check uses it to set aside the line of
    /// a key bound in the same build. Any other line of this key stays, and
    /// then differs from the reviewed script.
    pub(crate) fn without_bound_line(
        &self,
        script: &str,
        revision: &str,
    ) -> Result<String, &'static str> {
        let below = self.line_below_anchor(script)?;
        let bound = format!("export {}={revision}", self.key);
        let kept: Vec<_> = script
            .split('\n')
            .enumerate()
            .filter(|(index, line)| {
                !(*index == below && *line == bound && self.is_binding_line(line))
            })
            .map(|(_, line)| line)
            .collect();
        Ok(kept.join("\n"))
    }

    fn line_below_anchor(&self, script: &str) -> Result<usize, &'static str> {
        let mut anchors = script
            .split('\n')
            .enumerate()
            .filter(|(_, line)| *line == self.anchor)
            .map(|(index, _)| index);
        match (anchors.next(), anchors.next()) {
            (Some(anchor), None) => Ok(anchor + 1),
            _ => Err("the script does not carry the binding anchor line exactly once"),
        }
    }

    fn is_binding_line(&self, line: &str) -> bool {
        line.strip_prefix("export ")
            .and_then(|line| line.strip_prefix(self.key))
            .and_then(|line| line.strip_prefix('='))
            .is_some_and(|revision| self.reviewed_commit(revision).is_some())
    }
}

/// The script without the lines of the other keys that this build is bound with.
/// Each key is reviewed on its own, so its line must not make another key's
/// review stale. A line in another place, a second one or one with another value
/// stays, and then the script differs from the reviewed one.
pub(crate) fn without_bound_lines(
    script: String,
    others: &[(Binding, &str)],
) -> Result<String, &'static str> {
    others
        .iter()
        .try_fold(script, |script, (binding, revision)| {
            binding.without_bound_line(&script, revision)
        })
}

/// [`Binding::script_matches_review`] for the readers key.
pub(crate) fn release_script_matches_review(
    reviewed: &str,
    current: &str,
) -> Result<(), &'static str> {
    READERS.script_matches_review(reviewed, current)
}
