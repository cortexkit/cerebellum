//! For tests that need the identity which this computer really has.

/// Whether the computer has one. Only a Linux machine that never made its
/// `/etc/machine-id`, such as a bare build container, may lack it, and never one
/// that runs our CI.
pub fn present() -> bool {
    if cerebellum::computer_grants::this_machine_uuid().is_some() {
        return true;
    }
    assert!(
        cfg!(target_os = "linux")
            && std::env::var_os("GITHUB_ACTIONS").is_none()
            && !std::path::Path::new("/etc/machine-id").exists(),
        "this computer's identity can't be read"
    );
    eprintln!("skipped: this machine has no /etc/machine-id");
    false
}
