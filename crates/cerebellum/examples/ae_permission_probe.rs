//! Attended measurement of the macOS Automation permission. Workers build
//! this example but never run it; scripts/desk-build-ae-probe.sh builds the
//! signed copies the measurement compares and prints how to launch them.
//!
//! It sends one read-only Apple Event to the running TextEdit (asking for the
//! app's name), with the same send mode the Mail commands use, so macOS
//! treats it as it would treat the module. Open TextEdit first.
//!
//! Requires CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME under
//! /tmp/cereb-desk (every directory from /tmp/cereb-desk down owned by you,
//! mode 0700, not a symlink). It prints one line, `aesend=<status>
//! reply=<yes|no>`, and writes the same line to a run log under
//! /tmp/cereb-desk. A status of 0 with a reply means macOS let the event
//! through; -1743 means macOS refused it, and -1744 that macOS would have to
//! ask the person first.
//!
//! Exit status: 0 the event was sent and a result was recorded, 2 not
//! approved or no private scratch directory, 3 TextEdit is not running
//! exactly once, 4 the run log could not be written.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, Path, PathBuf};
    use std::process::ExitCode;
    use std::time::{SystemTime, UNIX_EPOCH};

    const ROOT: &str = "/tmp/cereb-desk";

    let uid = rustix::process::geteuid().as_raw();
    let private = |path: &Path| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| {
            meta.is_dir() && meta.mode() & 0o7777 == 0o700 && meta.uid() == uid
        })
    };
    let approved = std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref()
        == Some(std::ffi::OsStr::new("1"));
    // The probe reads and writes no journal, but it follows the desk rule that
    // every desk program runs against a private scratch data home.
    let scratch_ready = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .is_some_and(|scratch| {
            let Ok(relative) = scratch.strip_prefix(ROOT) else {
                return false;
            };
            let mut at = PathBuf::from(ROOT);
            !relative.as_os_str().is_empty()
                && private(&at)
                && relative.components().all(|component| {
                    let Component::Normal(name) = component else {
                        return false;
                    };
                    at.push(name);
                    private(&at)
                })
        });
    if !approved || !scratch_ready || std::env::args_os().len() != 1 {
        return ExitCode::from(2);
    }

    let Some(result) = cerebellum_macos::apple_mail::probe_text_edit_name() else {
        return ExitCode::from(3);
    };
    let line = format!(
        "aesend={} reply={}\n",
        result.status,
        if result.replied { "yes" } else { "no" }
    );
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let log = Path::new(ROOT).join(format!(
        "run-ae-probe-{}-{stamp}.log",
        std::process::id()
    ));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(log)
        .and_then(|mut file| file.write_all(line.as_bytes()));
    if written.is_err() {
        return ExitCode::from(4);
    }
    print!("{line}");
    ExitCode::SUCCESS
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(2)
}
