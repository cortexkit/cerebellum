//! Read-only checks of the module's own durable state.

use super::{finding, Doctor};
use cortexkit_doctor::module::{FixOutcome, FixRefusal, PreflightError};
use cortexkit_doctor::{
    Evidence, EvidenceValue, Finding, FindingId, Fix, Mode, PathCategory, Severity,
};
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

const FORMAT_NEWER: &str = "format.newer_than_program";
const GRANTS_PENDING: &str = "grants.change_unconfirmed";
const PROFILE_UNIDENTIFIED: &str = "profile_folder.not_identified";
const STORE_UNREADABLE: &str = "store.unreadable";
const CALENDAR_HELPER_MISSING: &str = "readers.calendar_helper_missing";
const MAIL_HELPER_MISSING: &str = "readers.mail_helper_missing";
const PERMISSIONS_OPEN: &str = "data.permissions_open";
const REGISTRY_RELATIVE: &str = "browser/.ck-browser-profile-registry-v1.json";
const SMALL_STORE_LIMIT: u64 = 8 * 1024 * 1024;
const FLOOR_LIMIT: u64 = 1024 * 1024;
const FULL_JOURNAL_LIMIT: u64 = 64 * 1024 * 1024;

struct Wording {
    id: &'static str,
    summary: &'static str,
    step: Option<&'static str>,
}

// Every person-facing sentence for these checks lives in this one table.
const WORDING: &[Wording] = &[
    Wording {
        id: FORMAT_NEWER,
        summary: "Browser and Computer Use data was saved by a newer version, so this version can't open it. Run `ck upgrade` to install the newest release.",
        step: None,
    },
    Wording {
        id: GRANTS_PENDING,
        summary: "A permission change was interrupted, so new website and app approvals wait. Restart Browser and Computer Use with `ck module restart cerebellum`.",
        step: None,
    },
    Wording {
        id: PROFILE_UNIDENTIFIED,
        summary: "The Fonso browser's profile folder was moved or restored, so the Fonso browser won't open it until you confirm it.",
        step: Some("Accept the moved folder as the Fonso browser's own profile folder."),
    },
    Wording {
        id: STORE_UNREADABLE,
        summary: "A Browser and Computer Use permission or privacy file can't be read, so actions that depend on it are refused. Restore Browser and Computer Use from Backup & Restore in Alfonso Desktop.",
        step: None,
    },
    Wording {
        id: CALENDAR_HELPER_MISSING,
        summary: "The Calendar, Reminders and Contacts reader is missing from this install. Run `ck setup cerebellum` to put back its current release.",
        step: None,
    },
    Wording {
        id: MAIL_HELPER_MISSING,
        summary: "The Mail and Messages reader is missing from this install. Run `ck setup cerebellum` to put back its current release.",
        step: None,
    },
    Wording {
        id: PERMISSIONS_OPEN,
        summary: "Browser and Computer Use's data folder can be read by other accounts on this computer.",
        step: Some("Make the data folder readable only by you."),
    },
];

fn wording(id: &str) -> &'static Wording {
    WORDING
        .iter()
        .find(|wording| wording.id == id)
        .expect("doctor wording is registered")
}

fn diagnosed(id: &str, severity: Severity, evidence: Vec<Evidence>) -> Finding {
    let wording = wording(id);
    let finding_id = FindingId::new(id).expect("fixed doctor id");
    let fix = match (wording.step, id) {
        (Some(step), PROFILE_UNIDENTIFIED) => {
            Fix::risky(&finding_id, true, vec![step.to_owned()], 10_000)
        }
        (Some(step), PERMISSIONS_OPEN) => {
            Fix::safe(&finding_id, false, vec![step.to_owned()], 10_000)
        }
        (None, _) => Ok(Fix::none(false)),
        _ => unreachable!("only the two planned fixes have steps"),
    }
    .expect("valid doctor plan");
    finding(id, severity, wording.summary, evidence, fix)
}

pub(super) fn findings(doctor: &Doctor, mode: Mode) -> io::Result<Vec<Finding>> {
    let mut output = Vec::new();
    output.extend(format_floor_finding(doctor));
    output.extend(interrupted_grant_finding(doctor));

    let mut unreadable = Vec::new();
    let registry = read_module_file(doctor, Path::new(REGISTRY_RELATIVE), SMALL_STORE_LIMIT);
    if let Ok(bytes) = &registry {
        if crate::profile::validate_registry_snapshot(bytes).is_err() {
            unreadable.push(("profile_registry", REGISTRY_RELATIVE));
        } else {
            if let Ok(registry) =
                crate::profile::ProfileRegistry::open(doctor.module_root().join("browser"))
            {
                if let Ok(Some(report)) = registry.rebind_preview_from_snapshot(bytes) {
                    output.push(profile_finding(doctor, &report));
                }
            }
        }
    } else if !not_found(&registry) {
        unreadable.push(("profile_registry", REGISTRY_RELATIVE));
    }

    for (code, relative, decode) in [
        (
            "agent_grants",
            "journal/agent-grants.json",
            (|bytes| {
                crate::agent_grants::FilesystemAgentGrantStorage::decode_snapshot(bytes).is_ok()
            }) as fn(&[u8]) -> bool,
        ),
        ("computer_grants", "journal/computer_grants.json", |bytes| {
            crate::computer_grants::FilesystemGrantStorage::decode_snapshot(bytes).is_ok()
        }),
        ("ability_grants", "journal/ability-grants.json", |bytes| {
            crate::ability_grants::validate_store_snapshot(bytes).is_ok()
        }),
        (
            "private_content",
            "private-content/private-content-marks.json",
            |bytes| crate::private_content::validate_snapshot(bytes).is_ok(),
        ),
    ] {
        let path = Path::new(relative);
        match read_module_file(doctor, path, SMALL_STORE_LIMIT) {
            Ok(bytes) if decode(&bytes) => {}
            Ok(_) => unreadable.push((code, relative)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => unreadable.push((code, relative)),
        }
    }

    if mode == Mode::Full {
        for (code, relative, decode) in [
            (
                "browser_journal",
                "journal/browser.json",
                journal_snapshot as fn(&Path, &[u8]) -> bool,
            ),
            (
                "computer_journal",
                "journal/computer.json",
                journal_snapshot,
            ),
            (
                "launch_journal",
                "journal/browser-launch.json",
                journal_snapshot,
            ),
            (
                "call_records",
                "journal/call_records.jsonl",
                call_record_snapshot,
            ),
        ] {
            match read_module_file(doctor, Path::new(relative), FULL_JOURNAL_LIMIT) {
                Ok(bytes) if decode(Path::new(relative), &bytes) => {}
                Ok(_) => unreadable.push((code, relative)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(_) => unreadable.push((code, relative)),
            }
        }
    }
    output.extend(store_finding(doctor, &unreadable));

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if cerebellum_core::private_fs::data_tree_permissions_open(&doctor.module_root()) {
        output.push(diagnosed(
            PERMISSIONS_OPEN,
            Severity::Warning,
            vec![
                code("state", "group_or_other_readable"),
                count(1),
                data_path(doctor.module_root()),
            ],
        ));
    }

    #[cfg(all(target_os = "macos", macos_ability_readers_reviewed))]
    if let Some(directory) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
    {
        output.extend(reader_findings_at(&directory, true));
    }
    Ok(output)
}

fn format_floor_finding(doctor: &Doctor) -> Option<Finding> {
    let supported: std::collections::BTreeMap<_, _> = crate::durable_formats::readable_formats()
        .into_iter()
        .map(|format| (format.name, format.version))
        .collect();
    let mut newer = Vec::new();
    for tree in cerebellum_core::format_floor::FLOOR_TREES {
        let relative = Path::new("cortexkit/cerebellum")
            .join(tree)
            .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE);
        let path = doctor.data_home.join(&relative);
        let Ok(bytes) = read_data_file(&doctor.data_home, &relative, FLOOR_LIMIT) else {
            continue;
        };
        match cerebellum_core::format_floor::decode_floors(&path, &bytes) {
            Ok(floors) => {
                for (format, found) in floors {
                    if supported
                        .get(format.as_str())
                        .is_some_and(|supported| found > *supported)
                    {
                        newer.push((format, found, path.clone()));
                    }
                }
            }
            Err(cerebellum_core::format_floor::FloorError::NewerWriter {
                newer: writer, ..
            }) => {
                newer.push((writer.format.to_owned(), writer.found, path));
            }
            Err(_) => {}
        }
    }
    let (format, found, path) = newer.first()?;
    Some(diagnosed(
        FORMAT_NEWER,
        Severity::Error,
        vec![
            code("format", format),
            version(found),
            count(newer.len()),
            data_path(path),
        ],
    ))
}

fn interrupted_grant_finding(doctor: &Doctor) -> Option<Finding> {
    const RELATIVE: &str = "journal/agent-grants.json.pending";
    match read_module_file(doctor, Path::new(RELATIVE), 1) {
        Ok(_) => Some(diagnosed(
            GRANTS_PENDING,
            Severity::Warning,
            vec![data_path(doctor.module_root().join(RELATIVE))],
        )),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Some(diagnosed(
            GRANTS_PENDING,
            Severity::Warning,
            vec![data_path(doctor.module_root().join(RELATIVE))],
        )),
        Err(_) => None,
    }
}

fn profile_finding(doctor: &Doctor, report: &crate::profile::ActiveRebindReport) -> Finding {
    diagnosed(
        PROFILE_UNIDENTIFIED,
        Severity::Warning,
        vec![
            code("state", "root_identity_changed"),
            code("transition", &transition_token(report)),
            version(report.generation_before),
            count(report.record_count),
            data_path(doctor.module_root().join("browser")),
        ],
    )
}

fn transition_token(report: &crate::profile::ActiveRebindReport) -> String {
    let bytes = serde_json::to_vec(report).expect("rebind report serializes");
    let digest = Sha256::digest(bytes);
    let mut token = String::from("rebind-");
    for byte in &digest[..12] {
        use std::fmt::Write;
        write!(token, "{byte:02x}").expect("writing a token");
    }
    token
}

fn store_finding(doctor: &Doctor, unreadable: &[(&'static str, &'static str)]) -> Option<Finding> {
    let (store, relative) = unreadable.first()?;
    Some(diagnosed(
        STORE_UNREADABLE,
        Severity::Error,
        vec![
            code("store", store),
            count(unreadable.len()),
            data_path(doctor.module_root().join(relative)),
        ],
    ))
}

fn journal_snapshot(path: &Path, bytes: &[u8]) -> bool {
    cerebellum_core::journal::FilesystemJournalStorage::decode_snapshot(path, bytes).is_ok()
}

fn call_record_snapshot(_path: &Path, bytes: &[u8]) -> bool {
    crate::journal::call_records::validate_call_record_snapshot(bytes).is_ok()
}

fn code(name: &str, value: &str) -> Evidence {
    Evidence::new(name, EvidenceValue::Code(value.to_owned())).expect("fixed doctor code")
}

fn version(value: impl ToString) -> Evidence {
    Evidence::new("version", EvidenceValue::Version(value.to_string())).expect("format version")
}

fn count(value: usize) -> Evidence {
    Evidence::new("count", EvidenceValue::Count(value as u64)).expect("small finding count")
}

fn data_path(path: impl AsRef<Path>) -> Evidence {
    Evidence::new(
        "path",
        EvidenceValue::Path {
            category: PathCategory::Data,
            path: native_separators(path.as_ref())
                .to_string_lossy()
                .into_owned(),
        },
    )
    .expect("synthetic or runner data path")
}

/// Rebuild `path` from its components. The relative paths in this file are
/// written with `/`, and on Windows joining one onto a plain `C:\...` data home
/// keeps that `/` inside the path. The Windows no-follow reader refuses a name
/// containing `/`, so every read would fail; rebuilding writes `\` throughout.
/// On Unix only `.` components and repeated separators can change.
fn native_separators(path: &Path) -> std::path::PathBuf {
    path.components().collect()
}

fn not_found(result: &io::Result<Vec<u8>>) -> bool {
    result
        .as_ref()
        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

#[cfg(any(
    all(target_os = "macos", macos_ability_readers_reviewed),
    all(test, unix)
))]
fn reader_findings_at(directory: &Path, readers_bound: bool) -> Vec<Finding> {
    if !readers_bound {
        return Vec::new();
    }
    let executable = |name: &str| {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(directory.join(name))
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    };
    let mut findings = Vec::new();
    if !executable("ck-cerebellum-pim") {
        findings.push(diagnosed(
            CALENDAR_HELPER_MISSING,
            Severity::Error,
            vec![code("reader", "calendar_reminders_contacts")],
        ));
    }
    if !executable("ck-cerebellum-fda") {
        findings.push(diagnosed(
            MAIL_HELPER_MISSING,
            Severity::Error,
            vec![code("reader", "mail_messages")],
        ));
    }
    findings
}

fn read_module_file(doctor: &Doctor, relative: &Path, limit: u64) -> io::Result<Vec<u8>> {
    read_data_file(
        &doctor.data_home,
        &Path::new("cortexkit/cerebellum").join(relative),
        limit,
    )
}

fn read_data_file(data_home: &Path, relative: &Path, limit: u64) -> io::Result<Vec<u8>> {
    if !relative.is_relative()
        || relative
            .components()
            .any(|component| !matches!(component, std::path::Component::Normal(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    let path = native_separators(&data_home.join(relative));
    #[cfg(windows)]
    return cerebellum_windows::profile_fs::read_bounded_no_follow(&path, limit);
    #[cfg(unix)]
    {
        use rustix::fs::{open, openat, Mode as FsMode, OFlags};
        use std::fs::File;
        use std::io::Read;

        let directory_flags = OFlags::RDONLY
            .union(OFlags::DIRECTORY)
            .union(OFlags::NOFOLLOW)
            .union(OFlags::CLOEXEC);
        let mut directory = open(data_home, directory_flags, FsMode::empty())?;
        let mut components = relative.components();
        let Some(std::path::Component::Normal(name)) = components.next_back() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        for component in components {
            let std::path::Component::Normal(component) = component else {
                return Err(io::ErrorKind::InvalidInput.into());
            };
            directory = openat(&directory, component, directory_flags, FsMode::empty())?;
        }
        let file = File::from(openat(
            &directory,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            FsMode::empty(),
        )?);
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut bytes = Vec::new();
        file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }
}

pub(super) fn preflight(doctor: &Doctor, finding: &Finding) -> Option<Result<(), PreflightError>> {
    match finding.id().as_str() {
        PERMISSIONS_OPEN => Some(Ok(())),
        PROFILE_UNIDENTIFIED => Some(profile_preflight(doctor)),
        _ => None,
    }
}

fn profile_preflight(doctor: &Doctor) -> Result<(), PreflightError> {
    use std::fs::{OpenOptions, TryLockError};
    let path = crate::module_liveness::lock_path(&doctor.data_home);
    let file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(PreflightError::Failed),
    };
    match file.try_lock() {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => Err(PreflightError::ModuleRunning),
        Err(TryLockError::Error(_)) => Err(PreflightError::Failed),
    }
}

pub(super) fn fix(doctor: &Doctor, confirmed: Finding) -> Option<FixOutcome> {
    match confirmed.id().as_str() {
        PERMISSIONS_OPEN => Some(apply_permissions(doctor, confirmed)),
        PROFILE_UNIDENTIFIED => Some(apply_profile_rebind(doctor, confirmed)),
        _ => None,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn apply_permissions(doctor: &Doctor, confirmed: Finding) -> FixOutcome {
    let current = findings(doctor, Mode::Quick).ok().and_then(|findings| {
        findings
            .into_iter()
            .find(|finding| finding.id() == confirmed.id())
    });
    if current.as_ref() != Some(&confirmed) {
        return FixOutcome::refused(FixRefusal::PlanChanged);
    }
    let failures = cerebellum_core::private_fs::tighten_data_tree(&doctor.module_root());
    if failures != 0
        || cerebellum_core::private_fs::data_tree_permissions_open(&doctor.module_root())
    {
        return FixOutcome::failed("permissions_tighten_failed", Vec::new())
            .expect("valid permissions failure");
    }
    FixOutcome::fixed(Vec::new()).expect("valid permissions fix")
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn apply_permissions(_doctor: &Doctor, _confirmed: Finding) -> FixOutcome {
    FixOutcome::refused(FixRefusal::PlanChanged)
}

fn apply_profile_rebind(doctor: &Doctor, confirmed: Finding) -> FixOutcome {
    let expected = confirmed
        .evidence()
        .iter()
        .find(|evidence| evidence.name() == "transition")
        .and_then(|evidence| match evidence.value() {
            EvidenceValue::Code(value) => Some(value.as_str()),
            _ => None,
        });
    let Some(expected) = expected else {
        return FixOutcome::refused(FixRefusal::PlanChanged);
    };
    let liveness = match cerebellum_core::private_fs::open_lock(&crate::module_liveness::lock_path(
        &doctor.data_home,
    )) {
        Ok(file) => file,
        Err(_) => {
            return FixOutcome::failed("profile_rebind_failed", Vec::new())
                .expect("valid profile failure")
        }
    };
    match liveness.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return FixOutcome::refused(FixRefusal::ModuleRunning)
        }
        Err(std::fs::TryLockError::Error(_)) => {
            return FixOutcome::failed("profile_rebind_failed", Vec::new())
                .expect("valid profile failure")
        }
    }
    let _module_liveness = liveness;
    let registry = match crate::profile::ProfileRegistry::open(doctor.module_root().join("browser"))
    {
        Ok(registry) => registry,
        Err(_) => return FixOutcome::refused(FixRefusal::PlanChanged),
    };
    let at_unix_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok());
    let Some(at_unix_ms) = at_unix_ms else {
        return FixOutcome::failed("profile_rebind_failed", Vec::new())
            .expect("valid profile failure");
    };
    let provenance = crate::profile::RebindProvenance {
        ask_id: format!("doctor-rebind-{}", std::process::id()),
        conversation_key: "doctor".to_owned(),
        at_unix_ms,
    };
    #[cfg(not(windows))]
    let result = registry
        .rebind_managed_root_confirmed(&provenance, |report| transition_token(report) == expected);
    #[cfg(windows)]
    let result = registry
        .rebind_windows_confirmed(&provenance, |report| transition_token(report) == expected);
    match result {
        Ok(_) => FixOutcome::fixed(Vec::new()).expect("valid profile fix"),
        Err(error) => rebind_failure(error),
    }
}

fn rebind_failure(error: crate::profile::RebindRefusal) -> FixOutcome {
    use crate::profile::RebindRefusal;
    match error {
        RebindRefusal::Io(error) if error.kind() == io::ErrorKind::WouldBlock => {
            FixOutcome::refused(FixRefusal::ModuleRunning)
        }
        RebindRefusal::AlreadyBound | RebindRefusal::RootUnstable => {
            FixOutcome::refused(FixRefusal::PlanChanged)
        }
        _ => {
            FixOutcome::failed("profile_rebind_failed", Vec::new()).expect("valid profile failure")
        }
    }
}

#[cfg(test)]
mod tests;
