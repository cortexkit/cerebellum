//! Operator-run native Windows desktop checklist. Never run this in CI or on
//! an operator's regular desktop. Use the runner from a disposable, signed-in
//! console VM and leave the keyboard and mouse alone while it runs, except
//! at the explicit checkpoints if the runner forwards `--operator-handoff`.
//! Select the owned Edge textarea and later click the owned Win32 fixture's
//! title bar when the fixtures ask, then leave input alone again. The default
//! does not request a handoff.
//!
//! With `--front-by-keys`, nobody has to click. The rows that need the Win32
//! fixture in front write the line `FRONT waiting-for-key` and wait up to 90
//! seconds for real key presses that bring it there, for example Alt+Tab sent
//! with `prlctl send-key-event`. Send it again until `FRONT in-front` appears,
//! then leave input alone. A row that has lost the front later asks in the same
//! way. Keys that a program inside the machine sends don't count. Windows must
//! still put Edge in front by itself for the Edge row.
//!
//! The last typing rows open three pages of their own in Edge, one after the
//! other, from files and with a new profile each. The fixture hands the front to
//! Edge, so a run with `--front-by-keys` can ask for the keys again before each.
//!
//! In the guest (e.g. through `prlctl exec`), run
//! `powershell -NoProfile -File windows-desk-run.ps1 -Binary C:\staging\windows_desk_check.exe -Approved`.
//! The runner starts the probe unelevated as the console user and returns the
//! private log; do not start the executable as SYSTEM or from a remote session.
//!
//! With `--packaged-apps` (the runner's `-PackagedApps`), the probe instead
//! runs the packaged-app phase, which needs no person: close Settings and
//! Calculator first. It checks open_app's refusal of a closed packaged app,
//! then opens Settings and Calculator itself, runs the package check, reads
//! and presses one control in each, and closes them. These checks need a
//! medium-integrity process on a desktop with UAC on, which GitHub's hosted
//! Windows runners can't provide.
//!
//! With `--lock-screen` (the runner's `-LockScreen`), the probe instead locks
//! the session itself and checks that every computer call is refused while it
//! is locked and works again after the unlock. No person is needed, but
//! something outside the machine must send the unlock keys, for example with
//! `prlctl send-key-event`, within three minutes of the log line
//! `LOCKED waiting-for-unlock` and not before it. Close Character Map first.
//! Without an unlock the probe ends and says so, and the session stays locked.
//!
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
#[path = "support/windows_desk_check/front_keys.rs"]
mod front_keys;

#[cfg(all(feature = "desk-probe", any(windows, test)))]
#[path = "support/windows_desk_check/input_rules.rs"]
mod input_rules;

#[cfg(all(feature = "desk-probe", any(windows, test)))]
#[path = "support/windows_desk_check/lock_order.rs"]
mod lock_order;

#[cfg(all(feature = "desk-probe", any(windows, test)))]
#[path = "support/windows_desk_check/setup.rs"]
mod setup;

#[cfg(all(windows, feature = "desk-probe"))]
#[path = "support/windows_private_directory.rs"]
mod private_directory;

#[cfg(all(windows, feature = "desk-probe"))]
#[path = "support/windows_desk_check/mod.rs"]
mod windows;

#[cfg(all(windows, feature = "desk-probe"))]
fn main() {
    std::process::exit(windows::main());
}
