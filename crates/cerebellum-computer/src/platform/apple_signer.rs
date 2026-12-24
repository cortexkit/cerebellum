//! Who published a signed macOS program, in words for an approval card.
//!
//! The name is taken from the certificate that signed the program, and only
//! after macOS has checked that the signature is valid and that Apple issued the
//! certificate. Anybody can make a certificate of their own with any name in it.

/// Code that Apple itself signed: macOS and its own applications.
const SIGNED_BY_APPLE: &str = "anchor apple";
/// Code signed with a certificate that Apple issued to a developer, or by the
/// App Store.
const CERTIFICATE_FROM_APPLE: &str = "anchor apple generic";
/// The App Store signs every application anew with this certificate, which
/// doesn't name the developer.
const APP_STORE_CERTIFICATE: &str = "Apple Mac OS Application Signing";

/// The publisher, or `None` when no checked certificate names one. The name is
/// as it is in the certificate, without the kind and the team ID around it, so
/// that a card can tell when it can't show the name unchanged.
/// `common_name` belongs to the certificate that signed the program, and
/// `satisfies` checks the program's signature against a requirement.
pub fn publisher(common_name: Option<&str>, satisfies: impl Fn(&str) -> bool) -> Option<String> {
    if satisfies(SIGNED_BY_APPLE) {
        return Some("Apple".into());
    }
    let common_name = common_name?;
    if !satisfies(CERTIFICATE_FROM_APPLE) {
        return None;
    }
    if common_name == APP_STORE_CERTIFICATE {
        return Some("unknown, from the Mac App Store".into());
    }
    // For example "Developer ID Application: Example, Inc. (ABCDE12345)". Apple
    // checks the name on these two. The name on an "Apple Development" or "Mac
    // Developer" certificate comes from an Apple account, where a person types
    // whatever they like, so such a program has no known publisher.
    let (kind, holder) = common_name.split_once(": ")?;
    if !matches!(kind, "Developer ID Application" | "Apple Distribution") {
        return None;
    }
    let (name, _) = holder.strip_suffix(')')?.rsplit_once(" (")?;
    (!name.trim().is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEVELOPER_ID: &str = "Developer ID Application: Example, Inc. (ABCDE12345)";

    #[test]
    fn the_publisher_is_named_only_by_a_certificate_that_apple_issued() {
        let by_apple = |_: &str| true;
        let issued = |requirement: &str| requirement == "anchor apple generic";
        let self_made = |_: &str| false;
        assert_eq!(publisher(None, by_apple).as_deref(), Some("Apple"));
        assert_eq!(publisher(Some(DEVELOPER_ID), self_made), None);
        for (common_name, expected) in [
            (DEVELOPER_ID, Some("Example, Inc.")),
            (
                "Developer ID Application: Example (UK) Ltd (ABCDE12345)",
                Some("Example (UK) Ltd"),
            ),
            (
                "Apple Distribution: Example, Inc. (ABCDE12345)",
                Some("Example, Inc."),
            ),
            // Apple issued these too, but nobody checked the name in them.
            ("Apple Development: Microsoft Corporation (XYZ987)", None),
            ("Mac Developer: Microsoft Corporation (XYZ987)", None),
            (
                "Apple Mac OS Application Signing",
                Some("unknown, from the Mac App Store"),
            ),
            ("Apple", None),
            ("Other: Example (ABCDE12345)", None),
            // The card says that this isn't the name it looks like.
            (
                "Developer ID Application: Example, Inc.  (ABCDE12345)",
                Some("Example, Inc. "),
            ),
            ("Developer ID Application:  (ABCDE12345)", None),
            ("Developer ID Application: Example", None),
        ] {
            assert_eq!(
                publisher(Some(common_name), issued).as_deref(),
                expected,
                "{common_name}"
            );
        }
    }
}
