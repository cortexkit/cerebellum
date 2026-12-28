//! Offline doctor entry point. Module settings and state come from the runner's
//! `XDG_CONFIG_HOME` and `XDG_DATA_HOME`, never from the user's home directory.

use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cortexkit_doctor::module::{self, CheckError, FixOutcome, FixRefusal, PreflightError};
use cortexkit_doctor::{Evidence, Finding, FindingId, Fix, Severity};

use crate::causes::Code;

#[cfg(windows)]
mod windows;

mod checks;

const MANIFEST: &str = include_str!("../doctor-manifest.json");
#[cfg(windows)]
const CONFIG_LIMIT: u64 = 1024 * 1024;

/// Handle `doctor` before the runtime, registration, or stores are opened.
pub fn run(args: &[impl AsRef<OsStr>]) -> ExitCode {
    // The conformance runner supplies both switches only to a debug test build.
    // Release builds contain no environment-controlled confirmation override.
    #[cfg(debug_assertions)]
    if std::env::var_os("CORTEXKIT_DOCTOR_CONFORMANCE").is_some_and(|value| value == "1")
        && std::env::var_os("CORTEXKIT_DOCTOR_TEST_PRESENCE")
            .is_some_and(|value| value == "no_presence")
    {
        let hooks = module::Hooks {
            presence: std::sync::Arc::new(|_, _| module::Outcome::NoPresence),
            ..module::Hooks::default()
        };
        return run_entry(args, Some(hooks));
    }
    run_entry(args, None)
}

fn run_entry(args: &[impl AsRef<OsStr>], hooks: Option<module::Hooks<'_>>) -> ExitCode {
    let check = |mode| with_doctor(|doctor| doctor.check_mode(mode));
    let preflight = |finding: &Finding| {
        let Some(doctor) = Doctor::from_env() else {
            return Err(PreflightError::Failed);
        };
        doctor.preflight(finding)
    };
    let fix = |finding| match Doctor::from_env() {
        Some(doctor) => doctor.fix(finding),
        None => FixOutcome::refused(FixRefusal::PlanChanged),
    };
    match hooks {
        Some(hooks) => module::run_with(args, check, preflight, fix, MANIFEST, hooks),
        None => module::run(args, check, preflight, fix, MANIFEST),
    }
}

fn with_doctor(
    check: impl FnOnce(Doctor) -> io::Result<Vec<Finding>>,
) -> Result<Vec<Finding>, CheckError> {
    let doctor = Doctor::from_env().ok_or(CheckError)?;
    check(doctor).map_err(|_| CheckError)
}

struct Doctor {
    #[cfg(windows)]
    config_path: PathBuf,
    data_home: PathBuf,
}

impl Doctor {
    fn from_env() -> Option<Self> {
        fn home(name: &str) -> Option<PathBuf> {
            let path = PathBuf::from(std::env::var_os(name)?);
            path.is_absolute().then_some(path)
        }
        Some(Self::new(
            &home("XDG_CONFIG_HOME")?,
            &home("XDG_DATA_HOME")?,
        ))
    }

    fn new(config_home: &Path, data_home: &Path) -> Self {
        #[cfg(not(windows))]
        let _ = config_home;
        Self {
            #[cfg(windows)]
            // One name per join: a `/` inside one name survives on a plain
            // `C:\...` config home, and the Windows no-follow reader refuses it.
            config_path: config_home.join("cortexkit").join("cerebellum.jsonc"),
            data_home: data_home.to_owned(),
        }
    }

    fn module_root(&self) -> PathBuf {
        cerebellum_core::format_floor::module_directory(&self.data_home)
    }

    #[cfg(not(windows))]
    fn check_mode(&self, mode: cortexkit_doctor::Mode) -> io::Result<Vec<Finding>> {
        checks::findings(self, mode)
    }

    fn preflight(&self, finding: &Finding) -> Result<(), PreflightError> {
        if let Some(result) = checks::preflight(finding) {
            return result;
        }
        let _ = finding;
        Err(PreflightError::Failed)
    }

    fn fix(&self, finding: Finding) -> FixOutcome {
        if let Some(result) = checks::fix(self, finding.clone()) {
            return result;
        }
        let _ = finding;
        FixOutcome::refused(FixRefusal::PlanChanged)
    }
}

/// The cause says the same as the summary, for apps that show it in the person's language.
fn finding(
    id: &str,
    level: Severity,
    summary: &str,
    cause: Code,
    evidence: Vec<Evidence>,
    fix: Fix,
) -> Finding {
    Finding::new(
        FindingId::new(id).expect("fixed doctor id"),
        level,
        summary,
        evidence,
        fix,
    )
    .and_then(|finding| finding.with_causes(vec![cause.cause()]))
    .expect("valid doctor finding")
}
