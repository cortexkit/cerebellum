//! Attended Apple Mail rehearsal. Workers build this example but never run it.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk. Use `--from ADDRESS` to select an enabled Mail sender.
//! `--send-to ADDRESS` additionally sends one fixed test message to that address.
//! Read the private run log under /tmp/cereb-desk; the example prints nothing.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    cerebellum::mail_desk::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
