//! Compiled only by scripts/lib/test-support-gate.sh. On macOS and Linux no approval is
//! bound to one running process, so a program's `AppCode` has no such method and this
//! must not compile. A build with the fixtures has it, and there this must compile.

#[cfg(process_approval_control)]
#[test]
fn reads_the_process_that_an_approval_is_bound_to() {
    use cerebellum_permissions::computer_grants::{AppCode, NoIdentityReader};
    assert!(NoIdentityReader.process_approval().is_ok());
}
