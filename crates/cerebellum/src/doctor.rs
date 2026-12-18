//! Offline doctor entry point. Module settings and state come from the runner's
//! `XDG_CONFIG_HOME` and `XDG_DATA_HOME`, never from the user's home directory.

use std::ffi::OsStr;
#[cfg(windows)]
use std::io;
#[cfg(windows)]
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cortexkit_doctor::module::{self, CheckError, FixOutcome, FixRefusal, PreflightError};
#[cfg(windows)]
use cortexkit_doctor::{Evidence, Finding, FindingId, Fix, Severity};

#[cfg(windows)]
mod windows;

const MANIFEST: &str = include_str!("../doctor-manifest.json");
#[cfg(windows)]
const CONFIG_LIMIT: u64 = 1024 * 1024;

/// Handle `doctor` before the runtime, registration, or stores are opened.
pub fn run(args: &[impl AsRef<OsStr>]) -> ExitCode {
    module::run(
        args,
        |_| {
            #[cfg(windows)]
            return with_doctor(|doctor| doctor.check());
            #[cfg(not(windows))]
            Ok::<_, CheckError>(vec![])
        },
        |_| Err(PreflightError::Failed),
        |_| FixOutcome::refused(FixRefusal::PlanChanged),
        MANIFEST,
    )
}

#[cfg(windows)]
fn with_doctor(
    check: impl FnOnce(Doctor) -> io::Result<Vec<Finding>>,
) -> Result<Vec<Finding>, CheckError> {
    let doctor = Doctor::from_env().ok_or(CheckError)?;
    check(doctor).map_err(|_| CheckError)
}

#[cfg(windows)]
struct Doctor {
    config_path: PathBuf,
    data_home: PathBuf,
}

#[cfg(windows)]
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
        Self {
            config_path: config_home.join("cortexkit/cerebellum.jsonc"),
            data_home: data_home.to_owned(),
        }
    }
}

#[cfg(windows)]
fn finding(id: &str, level: Severity, summary: &str, evidence: Vec<Evidence>, fix: Fix) -> Finding {
    Finding::new(
        FindingId::new(id).expect("fixed doctor id"),
        level,
        summary,
        evidence,
        fix,
    )
    .expect("valid doctor finding")
}
