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
//! Kept free of Git and of any dependency so the integration tests can call it
//! with plain text: build.rs reads each version of the script and passes it in.

/// The reviewed script whose binding line is set aside, relative to the
/// workspace root.
#[allow(dead_code, reason = "read by build.rs, not by the integration tests")]
pub(crate) const RELEASE_SCRIPT: &str = "scripts/release-build.sh";

/// The whole comment line in release-build.sh that the binding line must sit
/// directly below. Each version of the script must carry it exactly once.
pub(crate) const ANCHOR: &str = "# The readers binding line goes directly below this line.";

/// Any line starting with this text is either the binding line in its one
/// accepted form and position or a reason to treat the script as changed.
const EXPORT: &str = "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION";

/// The accepted binding line is this prefix followed by 7 to 40 lowercase hex
/// digits and nothing else: no quotes, comment, command separator or
/// substitution. A new key name (a v2 review, for example) is refused until
/// this prefix is updated.
const BINDING_PREFIX: &str =
    "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION=macos-ability-readers-review/v1@";

/// Compare the release script at the reviewed commit with a later version,
/// ignoring only the readers binding line on each side. Each side must carry
/// the anchor exactly once and may carry at most one binding line, directly
/// below it; any other line beginning with the readers export makes the
/// scripts differ.
pub(crate) fn release_script_matches_review(
    reviewed: &str,
    current: &str,
) -> Result<(), &'static str> {
    let reviewed = without_binding_line(reviewed)?;
    let current = without_binding_line(current)?;
    if reviewed == current {
        Ok(())
    } else {
        Err("lines other than the readers binding line differ")
    }
}

fn without_binding_line(script: &str) -> Result<String, &'static str> {
    let lines: Vec<&str> = script.split('\n').collect();
    let mut anchors = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| **line == ANCHOR)
        .map(|(index, _)| index);
    let (Some(anchor), None) = (anchors.next(), anchors.next()) else {
        return Err("the script does not carry the readers binding anchor line exactly once");
    };
    let mut kept = Vec::with_capacity(lines.len());
    for (index, line) in lines.into_iter().enumerate() {
        if index == anchor + 1 && is_binding_line(line) {
            continue;
        }
        if line.trim_start().starts_with(EXPORT) {
            return Err(
                "a readers export line is not the accepted binding line directly below the anchor",
            );
        }
        kept.push(line);
    }
    Ok(kept.join("\n"))
}

fn is_binding_line(line: &str) -> bool {
    line.strip_prefix(BINDING_PREFIX).is_some_and(|sha| {
        (7..=40).contains(&sha.len())
            && sha
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    })
}
