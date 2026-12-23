//! Attended Apple Mail rehearsal. Workers build this example but never run it.
//!
//! Build and sign it with `scripts/desk-build-mail.sh`, which gives it the
//! release module's Apple Events entitlement under its own identifier, with no
//! Info.plist, like the module, and prints how to launch it as responsible
//! for itself, so the Automation prompt names this program rather than the
//! terminal.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk. Use `--from ADDRESS` to select an enabled Mail sender.
//! `--send-to ADDRESS` additionally sends one fixed test message to that address.
//! A run leaves five saved drafts with the subject "Apple Mail desk check": four
//! to `probe-0@example.invalid` and one to 50 `probe-N@example.invalid`
//! recipients (N = 0 through 49). No program can remove a message that Mail has
//! made, so a run that stops early may leave an incomplete one as well.
//! Read the private run log under /tmp/cereb-desk; the example prints nothing.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    cerebellum::mail_desk::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
