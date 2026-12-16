use super::{BrowserProduct, Candidate};
use cerebellum_linux::identity::Refusal;
use std::{fmt, io, sync::Mutex, time::Duration};

#[derive(Debug)]
pub(crate) enum ImageReadFailure {
    UnprotectedPath,
    MountEvidenceUnverifiable,
    Io,
}

#[derive(Debug)]
pub(crate) enum Phase {
    IdentityReaderFailed,
    ReadExecutable,
    ExecutableReadFailed,
    CheckPackageAbsence,
    PackageLookupFailed,
    PackageRecordAbsent,
    VerifyExecutable,
    HashHeldImage,
    DeadlineElapsed,
    Resolved,
}

static TRACE: Mutex<Option<Vec<String>>> = Mutex::new(None);

pub(crate) fn begin() {
    *TRACE.lock().unwrap() = Some(Vec::new());
}

pub(crate) fn note(phase: impl fmt::Debug) {
    if let Some(trace) = TRACE.lock().unwrap().as_mut() {
        if trace.len() < 24 {
            trace.push(format!("{phase:?}"));
        }
    }
}

pub(super) fn note_read_failure(error: &io::Error) {
    let detail = error.get_ref().map(ToString::to_string);
    let failure = match detail.as_deref() {
        Some(message) if message.starts_with("unprotected path component ") => {
            ImageReadFailure::UnprotectedPath
        }
        Some(message) if message == Refusal::ExecutableMappingUnverifiable.reason() => {
            ImageReadFailure::MountEvidenceUnverifiable
        }
        _ => ImageReadFailure::Io,
    };
    note((Phase::ExecutableReadFailed, failure, error.kind()));
}

pub(crate) fn report_debian_failure(elapsed: Duration, budget_ms: u64) {
    let phases = TRACE.lock().unwrap().take().unwrap_or_default();
    let candidate = Candidate::from(BrowserProduct::DebianChromium);
    // Linux's OVERLAYFS_SUPER_MAGIC. Report the comparison, not mount details.
    let image_overlay = rustix::fs::statfs(candidate.path)
        .map(|fs| fs.f_type == 0x794c_7630)
        .ok();
    let display_set = std::env::var_os("DISPLAY").is_some_and(|value| !value.is_empty());
    let xauthority_set = std::env::var_os("XAUTHORITY").is_some_and(|value| !value.is_empty());
    let running_as_root = rustix::process::geteuid().is_root();
    let elapsed_ms = elapsed.as_millis().min(30_000);
    // Debian's dpkg-only backend reads records directly; it executes no package CLI.
    eprintln!(
        "Automatic Debian diagnostic: phases={phases:?} image_overlay={image_overlay:?} \
         display_set={display_set} xauthority_set={xauthority_set} running_as_root={running_as_root} \
         package_cli_required=false elapsed_ms_capped={elapsed_ms} budget_ms={budget_ms}"
    );
}
