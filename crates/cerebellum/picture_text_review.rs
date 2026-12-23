//! Inputs and release binding for the macOS picture-text review.

pub(crate) const KEY: &str = "CEREBELLUM_MACOS_PICTURE_TEXT_REVIEW_REVISION";
const PREFIX: &str = "macos-picture-text-review/v1@";
pub(crate) const ANCHOR: &str =
    "# macOS picture-text review binding (leave unbound until reviewed).\n";

/// The binding line [`ANCHOR`] and [`PREFIX`] describe, for the check of
/// another key bound in the same build.
pub(crate) const BINDING: super::readers_review_binding::Binding =
    super::readers_review_binding::Binding {
        key: KEY,
        name: PREFIX,
        anchor: "# macOS picture-text review binding (leave unbound until reviewed).",
    };

/// Both keys must name the same unbound script. Build the only permitted
/// intermediate script (readers only), then check each insertion using its
/// own single-key comparator. Neither key can hide an edit to the other.
pub(crate) fn paired_script_matches_review(
    reviewed: &str,
    current: &str,
    readers: &str,
    picture: &str,
) -> Result<(), &'static str> {
    use super::readers_review_binding as personal;

    let sha = parse_revision(picture)?;
    if readers != format!("macos-ability-readers-review/v1@{sha}") {
        return Err("both macOS reviews must name the same revision");
    }
    let reader_anchor = format!("{}\n", personal::ANCHOR);
    let mut intermediate = String::new();
    let mut picture_seen = false;
    for line in reviewed.split_inclusive('\n') {
        intermediate.push_str(line);
        if line == ANCHOR {
            picture_seen = true;
        }
        if line == reader_anchor {
            if picture_seen {
                return Err("the readers anchor must come first");
            }
            intermediate.push_str(&format!(
                "export CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION={readers}\n"
            ));
        }
    }
    personal::release_script_matches_review(reviewed, &intermediate)?;
    if current == intermediate || intermediate == reviewed {
        return Err("a combined build requires both binding lines");
    }
    release_script_matches_review(&intermediate, current, sha)
}

/// Bind whole source and release trees so new build inputs do not need to be
/// added to a file-by-file inventory. Build.rs compares release-build.sh apart
/// from the other scripts because it is where the key is bound.
pub(crate) const PROTECTED_PATHS: &[&str] = &[
    ":(top,icase,literal).cargo",
    ".gitattributes",
    ".github",
    ".gitignore",
    "Cargo.toml",
    "Cargo.lock",
    "crates",
    "engram-catalog.json",
    "extension",
    ":(top,icase,glob)rust-toolchain*",
    "scripts",
];

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Review<'a> {
    pub(crate) sha: &'a str,
    pub(crate) activate: bool,
}

/// A supplied key requires the same source checks on every target. Only
/// emission of the feature flag depends on the target operating system.
pub(crate) fn review_for_target<'a>(
    revision: Option<&'a str>,
    target_os: &str,
) -> Result<Option<Review<'a>>, &'static str> {
    Ok(revision.map(parse_revision).transpose()?.map(|sha| Review {
        sha,
        activate: target_os == "macos",
    }))
}

fn parse_revision(revision: &str) -> Result<&str, &'static str> {
    revision
        .strip_prefix(PREFIX)
        .filter(|sha| {
            (7..=40).contains(&sha.len())
                && sha
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
        .ok_or("must have the form macos-picture-text-review/v1@<7–40 lowercase hex digits>")
}

/// The reviewed script must be unbound. A later copy can be identical or add
/// exactly the export for the active revision immediately after its anchor.
pub(crate) fn release_script_matches_review(
    reviewed: &str,
    current: &str,
    sha: &str,
) -> Result<(), &'static str> {
    let mut anchors = reviewed
        .match_indices(ANCHOR)
        .filter(|(index, _)| *index == 0 || reviewed.as_bytes()[index - 1] == b'\n');
    let (index, _) = anchors.next().ok_or("the reviewed anchor is missing")?;
    if anchors.next().is_some() {
        return Err("the reviewed anchor is not unique");
    }
    let export = format!("export {KEY}");
    if reviewed
        .lines()
        .any(|line| line.trim_start().starts_with(&export))
    {
        return Err("the reviewed script must be unbound");
    }
    let (before, after) = reviewed.split_at(index + ANCHOR.len());
    let binding = format!("{export}={PREFIX}{sha}\n");
    if current == reviewed
        || current
            .strip_prefix(before)
            .and_then(|tail| tail.strip_prefix(&binding))
            == Some(after)
    {
        Ok(())
    } else {
        Err("only the exact export at the picture-text anchor may be added")
    }
}
