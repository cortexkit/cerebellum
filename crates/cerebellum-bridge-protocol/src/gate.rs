const CI_REVISION: &str = "ci-unreviewed";

/// Whether the caller's compile-time review revision enables the bridge on its
/// platform. A build with test identities opens only with the CI revision, and
/// any other build never opens with it.
pub fn bridge_enabled(revision: Option<&str>) -> bool {
    revision.is_some_and(|revision| {
        !revision.is_empty()
            && (revision == CI_REVISION) == cfg!(feature = "bridge-test-identities")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_opens_only_for_the_revision_that_matches_the_build() {
        let test_build = cfg!(feature = "bridge-test-identities");
        for (revision, open) in [
            (None, false),
            (Some(""), false),
            (Some(CI_REVISION), test_build),
            (Some("reviewed-revision"), !test_build),
        ] {
            assert_eq!(bridge_enabled(revision), open, "{revision:?}");
        }
    }
}
