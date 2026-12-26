use super::{Doctor, CONFIG_LIMIT};
use crate::browser_launch::{
    windows_recovery::active_supervisors, DurableLaunchJournal, LAUNCH_JOURNAL_FILE_NAME,
};
use crate::browser_launch_shared::launch_journal_config;
use crate::profile_custody::{
    KernelSupervisorLiveness, SupervisorLiveness, SupervisorLivenessProbe,
};
use crate::windows_launch::{
    data_root::launch_journal_dir,
    discovery::{DiscoveryError, DiscoveryRoots, InstallInspection},
    writability::InstallWritability,
};
use cerebellum_core::journal::{FilesystemJournalStorage, InMemoryJournalStorage};
use cerebellum_windows::profile_fs::read_bounded_no_follow;
use cortexkit_doctor::Finding;
use serde_json::Value;
use std::{io, path::Path};

mod manifest;

impl Doctor {
    pub(super) fn check_mode(&self, mode: cortexkit_doctor::Mode) -> io::Result<Vec<Finding>> {
        self.check_with_roots_mode(DiscoveryRoots::from_known_folders, mode)
    }

    #[cfg(test)]
    fn check_with_roots(
        &self,
        discovery_roots: impl FnOnce() -> DiscoveryRoots,
    ) -> io::Result<Vec<Finding>> {
        self.check_with_roots_mode(discovery_roots, cortexkit_doctor::Mode::Quick)
    }

    fn check_with_roots_mode(
        &self,
        discovery_roots: impl FnOnce() -> DiscoveryRoots,
        mode: cortexkit_doctor::Mode,
    ) -> io::Result<Vec<Finding>> {
        let mut findings = Vec::new();
        if automatic_in_user_config(&self.config_path) {
            findings.extend(install_findings(&discovery_roots()));
        }
        // Journal inspection must not depend on a config file or a discoverable image.
        findings.extend(teardown_findings(&self.data_home)?);
        findings.extend(super::checks::findings(self, mode)?);
        Ok(findings)
    }
}

fn automatic_in_user_config(path: &Path) -> bool {
    // The offline check uses the user file, not the running module's settings.
    // Unavailable or invalid config must not prevent journal inspection.
    read_bounded_no_follow(path, CONFIG_LIMIT)
        .ok()
        .and_then(|bytes| {
            let text = std::str::from_utf8(&bytes).ok()?;
            let json = subc_jsonc::jsonc_to_json(text).ok()?;
            serde_json::from_str::<Value>(&json).ok()
        })
        .is_some_and(|value| {
            value.pointer("/browser/mode").and_then(Value::as_str) == Some("automatic")
        })
}

fn install_findings(roots: &DiscoveryRoots) -> Vec<Finding> {
    match roots.inspect_writability(None) {
        Ok(inspection) => findings_for_install(inspection),
        Err(DiscoveryError::Exhausted { .. }) => vec![],
        Err(_) => vec![manifest::INSTALL_UNKNOWN.finding()],
    }
}

fn findings_for_install(inspection: InstallInspection) -> Vec<Finding> {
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
mod tests;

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
        "Couldn't tell whether a Chrome window started for your Fonsos is still in use."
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
        "The Chrome set for your Fonsos is not the one installed for everyone on this computer. It doesn't get that install's protection against changes."
    );
    assert_eq!(
        finding.summary(),
        manifest::MACHINE_INSTALL_BYPASSED_SUMMARY
    );
    assert!(finding.evidence().is_empty());
    assert_eq!(finding.fix().class(), cortexkit_doctor::FixClass::None);
}

#[cfg(test)]
#[test]
fn writable_install_is_a_warning_with_the_reviewed_summary() {
    let finding = manifest::INSTALL_WRITABLE.finding();
    assert_eq!(finding.id().as_str(), "browser.install_writable");
    assert_eq!(finding.severity(), cortexkit_doctor::Severity::Warning);
    assert_eq!(
        finding.summary(),
        "Chrome is installed in a folder that programs running as you can change. The Chrome program file is checked, but other files it loads from that folder are not."
    );
    assert!(finding.evidence().is_empty());
    assert_eq!(finding.fix().class(), cortexkit_doctor::FixClass::None);
}

/// A report for a per-user copy warns when a protected Program Files copy was
/// bypassed. Standard discovery selects the protected copy without a warning.
/// Its explicit discretionary access control lists leave out Administrators, so it
/// reads as protected even
/// for the elevated GitHub runner token.
#[cfg(test)]
#[test]
#[ignore = "ci: requires native Chrome copied into a test-owned protected machine root"]
fn windows_browser_real_doctor_reports_a_bypassed_protected_install() {
    use cerebellum_windows::writability::InstallFixtureAcl;
    use std::path::PathBuf;
    fn copy_tree(source: &Path, destination: &Path) {
        std::fs::create_dir_all(destination).unwrap();
        for entry in std::fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let target = destination.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    fn open_acls(path: &Path, acls: &mut Vec<InstallFixtureAcl>) {
        acls.push(InstallFixtureAcl::open(path).unwrap());
        if path.is_dir() {
            for entry in std::fs::read_dir(path).unwrap() {
                open_acls(&entry.unwrap().path(), acls);
            }
        }
    }
    let chrome = PathBuf::from(
        std::env::var_os("CK_WINDOWS_BROWSER_CHROME")
            .expect("the real-browser phase must name installed Chrome"),
    );
    let mut nonce = [0; 8];
    getrandom::getrandom(&mut nonce).unwrap();
    let scratch = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "ck-doctor-bypass-{:016x}",
        u64::from_le_bytes(nonce)
    ));
    let program_files = scratch.join("program-files");
    let machine = program_files.join(r"Google\Chrome\Application");
    let per_user = scratch.join(r"per-user\Application");
    copy_tree(chrome.parent().unwrap(), &machine);
    copy_tree(chrome.parent().unwrap(), &per_user);
    // Every WRITE_DAC handle is taken before any entry is protected, so the
    // handles' Drop can restore access for cleanup.
    let mut acls = Vec::new();
    open_acls(&machine, &mut acls);
    for acl in &acls {
        acl.read_execute().unwrap();
    }
    let roots = DiscoveryRoots::new(Some(program_files), None, None);
    let ids = |findings: Vec<Finding>| {
        findings
            .iter()
            .map(|finding| finding.id().as_str().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(findings_for_install(
            roots
                .inspect_writability(Some(&per_user.join("chrome.exe")))
                .unwrap()
        )),
        [
            "browser.install_writable",
            "browser.machine_install_bypassed"
        ]
    );
    assert_eq!(ids(install_findings(&roots)), Vec::<String>::new());
    drop(acls);
    std::fs::remove_dir_all(&scratch).unwrap();
}
