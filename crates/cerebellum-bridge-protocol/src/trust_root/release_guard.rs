//! This file is compiled only when `bridge-test-identities` puts the test root
//! into the build. `scripts/release-build.sh` sets the variable below for the
//! compiler, whatever features its caller asks for, so a release that contains
//! the test root doesn't compile. The file has no other dependencies, so that a
//! test can compile it alone.

const _: () = assert!(
    option_env!("CEREBELLUM_RELEASE_SIGNING_TOPOLOGY_REVISION").is_none(),
    "bridge-test-identities is forbidden in attested release builds"
);
