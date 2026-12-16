//! Operator-run native Windows desktop checklist. Never run this in CI or on
//! an operator's regular desktop. Use the runner from a disposable, signed-in
//! console VM and leave the keyboard and mouse alone while it runs, except
//! at the explicit checkpoints if the runner forwards `--operator-handoff`.
//! Select the owned Edge textarea and later click the owned Win32 fixture's
//! title bar when the fixtures ask, then leave input alone again. The default
//! does not request a handoff.
//!
//! In the guest (e.g. through `prlctl exec`), run
//! `powershell -NoProfile -File windows-desk-run.ps1 -Binary C:\staging\windows_desk_check.exe -Approved`.
//! The runner starts the probe unelevated as the console user and returns the
//! private log; do not start the executable as SYSTEM or from a remote session.
//! Build it with `build-windows-desk-check-arm64.sh` on the Windows build host.

#[cfg(not(all(windows, feature = "desk-probe")))]
fn main() {
    std::process::exit(2);
}

#[cfg(all(windows, feature = "desk-probe"))]
#[path = "support/allowing_cingulate.rs"]
mod allowing_cingulate;

#[cfg(all(feature = "desk-probe", any(windows, test)))]
#[path = "support/windows_desk_check/readback.rs"]
mod readback;

#[cfg(all(feature = "desk-probe", any(windows, test)))]
#[path = "support/windows_desk_check/input_cues.rs"]
mod input_cues;

#[cfg(all(feature = "desk-probe", any(windows, test)))]
#[path = "support/windows_desk_check/setup.rs"]
mod setup;

#[cfg(all(windows, feature = "desk-probe"))]
#[path = "support/windows_desk_check/mod.rs"]
mod windows;

#[cfg(all(windows, feature = "desk-probe"))]
fn main() {
    std::process::exit(windows::main());
}
