//! Offline doctor entry point. Module settings and state come from the runner's
//! `XDG_CONFIG_HOME` and `XDG_DATA_HOME`, never from the user's home directory.

use std::ffi::OsStr;
#[cfg(target_os = "macos")]
use std::fs::File;
#[cfg(any(target_os = "macos", windows))]
use std::io;
#[cfg(target_os = "macos")]
use std::io::Read;
#[cfg(any(target_os = "macos", windows))]
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cortexkit_doctor::module::{self, CheckError, FixOutcome, FixRefusal, PreflightError};
#[cfg(any(target_os = "macos", windows))]
use cortexkit_doctor::{Evidence, Finding, FindingId, Fix, Severity};
#[cfg(target_os = "macos")]
use rustix::fs::{open, Mode, OFlags};
#[cfg(target_os = "macos")]
use serde::Deserialize;

#[cfg(windows)]
mod windows;

const MANIFEST: &str = include_str!("../doctor-manifest.json");
#[cfg(any(target_os = "macos", windows))]
const CONFIG_LIMIT: u64 = 1024 * 1024;

/// Handle `doctor` before the runtime, registration, or stores are opened.
pub fn run(args: &[impl AsRef<OsStr>]) -> ExitCode {
    module::run(
        args,
        |_| {
            #[cfg(any(target_os = "macos", windows))]
            return with_doctor(|doctor| doctor.check());
            #[cfg(not(any(target_os = "macos", windows)))]
            Ok::<_, CheckError>(vec![])
        },
        |_| Err(PreflightError::Failed),
        |_| FixOutcome::refused(FixRefusal::PlanChanged),
        MANIFEST,
    )
}

#[cfg(any(target_os = "macos", windows))]
fn with_doctor(
    check: impl FnOnce(Doctor) -> io::Result<Vec<Finding>>,
) -> Result<Vec<Finding>, CheckError> {
    let doctor = Doctor::from_env().ok_or(CheckError)?;
    check(doctor).map_err(|_| CheckError)
}

#[cfg(any(target_os = "macos", windows))]
struct Doctor {
    config_path: PathBuf,
    #[cfg(windows)]
    data_home: PathBuf,
}

#[cfg(any(target_os = "macos", windows))]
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
        let _ = data_home;
        Self {
            config_path: config_home.join("cortexkit/cerebellum.jsonc"),
            #[cfg(windows)]
            data_home: data_home.to_owned(),
        }
    }

    #[cfg(target_os = "macos")]
    fn check(&self) -> io::Result<Vec<Finding>> {
        let text = match read_text(&self.config_path, CONFIG_LIMIT) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error),
        };
        let settings = BrowserSettings::parse(&text)?;
        let Some(path) = settings.executable_path.as_deref() else {
            return Ok(vec![]);
        };
        if !path.is_file() {
            return Ok(vec![missing_executable()]);
        }
        Ok(vec![])
    }
}

#[cfg(target_os = "macos")]
#[derive(Default, Deserialize)]
struct BrowserSettings {
    executable_path: Option<PathBuf>,
}

#[cfg(target_os = "macos")]
impl BrowserSettings {
    fn parse(text: &str) -> io::Result<Self> {
        #[derive(Deserialize)]
        struct Config {
            #[serde(default)]
            browser: BrowserSettings,
        }
        let json = subc_jsonc::jsonc_to_json(text).map_err(io::Error::other)?;
        let mut browser = serde_json::from_str::<Config>(&json)?.browser;
        browser.executable_path = browser
            .executable_path
            .filter(|path| !path.as_os_str().is_empty());
        if browser
            .executable_path
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(browser)
    }
}

#[cfg(target_os = "macos")]
fn open_regular(path: &Path) -> io::Result<File> {
    // Reject special files, and don't block on open if a FIFO races that check.
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let file = File::from(open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

#[cfg(target_os = "macos")]
fn read_text(path: &Path, limit: u64) -> io::Result<String> {
    read_open_text(&open_regular(path)?, limit)
}

#[cfg(target_os = "macos")]
fn read_open_text(file: &File, limit: u64) -> io::Result<String> {
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text)?;
    if text.len() as u64 > limit {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(text)
}

#[cfg(any(target_os = "macos", windows))]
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

#[cfg(any(target_os = "macos", windows))]
fn missing_executable() -> Finding {
    finding(
        "browser.executable_missing",
        Severity::Warning,
        "The configured browser program is missing; reinstall Chrome or clear the browser program setting.",
        vec![],
        Fix::none(false),
    )
}
