use super::{missing_executable, Doctor, CONFIG_LIMIT};
use crate::browser_config::parse_expected_identity;
use crate::browser_launch::{
    windows_recovery::active_supervisors, DurableLaunchJournal, LAUNCH_JOURNAL_FILE_NAME,
};
use crate::browser_launch_shared::launch_journal_config;
use crate::profile_custody::{
    KernelSupervisorLiveness, SupervisorLiveness, SupervisorLivenessProbe,
};
use crate::windows_launch::{
    data_root::launch_journal_dir,
    discovery::{DiscoveryError, DiscoveryRoots},
    writability::InstallWritability,
};
use cerebellum_core::journal::{FilesystemJournalStorage, InMemoryJournalStorage};
use cerebellum_windows::profile_fs::read_bounded_no_follow;
use cortexkit_doctor::Finding;
use serde_json::Value;
use std::{
    io,
    path::{Path, PathBuf},
};

mod manifest;

impl Doctor {
    pub(super) fn check(&self) -> io::Result<Vec<Finding>> {
        let mut findings = Vec::new();
        if let Some(config) = read_optional(&self.config_path, CONFIG_LIMIT)? {
            if let Some(settings) = BrowserSettings::parse(&config)? {
                findings.extend(install_findings(
                    &DiscoveryRoots::from_known_folders(),
                    settings.executable_path.as_deref(),
                ));
            }
        }
        // Journal inspection must not depend on a config file or a discoverable image.
        findings.extend(teardown_findings(&self.data_home)?);
        Ok(findings)
    }
}

struct BrowserSettings {
    executable_path: Option<PathBuf>,
}

impl BrowserSettings {
    fn parse(bytes: &[u8]) -> io::Result<Option<Self>> {
        let text = std::str::from_utf8(bytes).map_err(io::Error::other)?;
        let json = subc_jsonc::jsonc_to_json(text).map_err(io::Error::other)?;
        let value: Value = serde_json::from_str(&json)?;
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        let Some(browser) = value.as_object().ok_or_else(invalid)?.get("browser") else {
            return Ok(None);
        };
        let browser = browser.as_object().ok_or_else(invalid)?;
        // This is the raw user layer, so unrelated settings supplied by defaults
        // or higher-priority layers are not required for an offline check.
        parse_expected_identity(browser.get("expected_identity")).map_err(io::Error::other)?;
        let executable_path = match browser.get("executable_path") {
            None => None,
            Some(Value::String(path)) if Path::new(path).is_absolute() => Some(path.into()),
            Some(_) => return Err(invalid()),
        };
        Ok(Some(Self { executable_path }))
    }
}

fn install_findings(roots: &DiscoveryRoots, explicit: Option<&Path>) -> Vec<Finding> {
    let inspection = match roots.inspect_writability(explicit) {
        Ok(inspection) => inspection,
        Err(DiscoveryError::Exhausted { .. }) => return vec![],
        Err(DiscoveryError::ExplicitMissing { .. }) => return vec![missing_executable()],
        Err(_) => return vec![manifest::INSTALL_UNKNOWN.finding()],
    };
    let mut findings = Vec::new();
    match inspection.writability {
        InstallWritability::Writable => findings.push(manifest::INSTALL_WRITABLE.finding()),
        InstallWritability::Unknown => findings.push(manifest::INSTALL_UNKNOWN.finding()),
        InstallWritability::NotWritable => {}
    }
    if inspection.machine_install_bypassed {
        findings.push(manifest::MACHINE_INSTALL_BYPASSED.finding());
    }
    findings
}

fn teardown_findings(home: &Path) -> io::Result<Vec<Finding>> {
    let path = launch_journal_dir(home).join(LAUNCH_JOURNAL_FILE_NAME);
    let config = launch_journal_config();
    // The stored snapshot is pretty-printed JSON; allow space beyond the
    // journal's accounted bytes without reading an unbounded file.
    let limit = 2 * config.journal_retention_bytes;
    let Some(bytes) = read_optional(&path, limit)? else {
        return Ok(vec![]);
    };
    let state =
        FilesystemJournalStorage::decode_snapshot(&path, &bytes).map_err(invalid_journal)?;
    drop(bytes);
    let journal = DurableLaunchJournal::open(config, InMemoryJournalStorage::from_snapshot(state))
        .map_err(invalid_journal)?;
    let supervisors = active_supervisors(&journal).map_err(invalid_journal)?;
    Ok(findings_for_supervisors(supervisors.map(|supervisor| {
        KernelSupervisorLiveness.observe(supervisor)
    })))
}

fn findings_for_supervisors(
    observations: impl Iterator<Item = SupervisorLiveness>,
) -> Vec<Finding> {
    let mut pending = false;
    let mut unknown = false;
    for observation in observations {
        match observation {
            SupervisorLiveness::NotLive => pending = true,
            SupervisorLiveness::Unavailable => unknown = true,
            SupervisorLiveness::Live => {}
        }
    }
    let mut findings = Vec::new();
    if pending {
        findings.push(manifest::TEARDOWN_PENDING.finding());
    }
    if unknown {
        findings.push(manifest::TEARDOWN_UNKNOWN.finding());
    }
    findings
}

fn invalid_journal(error: impl std::fmt::Debug) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{error:?}"))
}

fn read_optional(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    match read_bounded_no_follow(path, limit) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[test]
fn unavailable_supervisor_is_not_reported_as_pending() {
    let findings = findings_for_supervisors(
        [SupervisorLiveness::Live, SupervisorLiveness::Unavailable].into_iter(),
    );
    let [finding] = findings.as_slice() else {
        panic!("one unknown finding was expected");
    };
    assert_eq!(finding.id().as_str(), "browser.teardown_status_unknown");
    assert_eq!(finding.severity(), cortexkit_doctor::Severity::Info);
    assert_eq!(
        finding.summary(),
        "Couldn't tell whether a Chrome window started for your agents is still in use."
    );
    assert!(finding.evidence().is_empty());
    assert_eq!(finding.fix().class(), cortexkit_doctor::FixClass::None);
}

#[cfg(test)]
#[test]
fn bypassed_machine_install_is_a_warning_with_the_reviewed_summary() {
    let finding = manifest::MACHINE_INSTALL_BYPASSED.finding();
    assert_eq!(finding.id().as_str(), "browser.machine_install_bypassed");
    assert_eq!(finding.severity(), cortexkit_doctor::Severity::Warning);
    assert_eq!(
        finding.summary(),
        manifest::MACHINE_INSTALL_BYPASSED_SUMMARY
    );
    assert!(finding.evidence().is_empty());
    assert_eq!(finding.fix().class(), cortexkit_doctor::FixClass::None);
}
