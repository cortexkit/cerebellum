//! Checks of the package itself. The rules have their tests beside them in `src`.

#![forbid(unsafe_code)]

#[path = "../../fixture_request.rs"]
mod fixture_request;
mod fixture_request_tests;
// In a build of the whole workspace, cerebellum's tests ask for the fixtures, so
// scripts/lib/test-support-gate.sh builds this package alone to run these.
#[cfg(not(permission_fixtures))]
mod plain_dependency;
#[allow(
    unexpected_cfgs,
    reason = "only scripts/lib/test-support-gate.sh sets this cfg, for one compiler call"
)]
mod process_approval;
