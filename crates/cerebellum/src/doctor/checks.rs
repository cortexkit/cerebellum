//! Read-only checks of the module's own durable state.

use super::{finding, Doctor};
use crate::ability_grants::mail_limit::disk::{Fault as MailDiskFault, Kind as MailFileKind};
#[cfg(any(
    all(target_os = "macos", macos_ability_readers_reviewed),
    all(test, unix)
))]
use crate::ability_source::UnitKind;
use crate::causes::Code;
use crate::health_sentences::Sentence;
use cortexkit_doctor::module::{FixOutcome, FixRefusal, PreflightError};
use cortexkit_doctor::{
    Evidence, EvidenceValue, Finding, FindingId, Fix, Mode, PathCategory, Severity,
};
use sha2::{Digest, Sha256};
use std::io;
use std::path::Path;

const FORMAT_NEWER: &str = "format.newer_than_program";
const MAIL_LIMITS_DAMAGED: &str = "mail.limits_damaged";
const MAIL_LIMITS_NEWER: &str = "mail.limits_newer";
const MAIL_PROGRESS_DAMAGED: &str = "mail.progress_damaged";
const MAIL_PROGRESS_NEWER: &str = "mail.progress_newer";
const GRANTS_PENDING: &str = "grants.change_unconfirmed";
const PROFILE_UNIDENTIFIED: &str = "profile_folder.not_identified";
const STORE_UNREADABLE: &str = "store.unreadable";
const CALL_RECORDS_MISSING: &str = "call_records.missing";
const CALL_RECORDS_UNREADABLE: &str = "call_records.unreadable";
const CALL_RECORD_PATH: &str = "calls/call_records.jsonl";
const RESET_CALL_RECORDS: &str = "If no order, email or form is pending, delete the `calls` folder and run `ck module restart cerebellum`.";
const CALENDAR_HELPER_MISSING: &str = "readers.calendar_helper_missing";
const MAIL_HELPER_MISSING: &str = "readers.mail_helper_missing";
const PERMISSIONS_OPEN: &str = "data.permissions_open";
const PERMISSIONS_UNTRUSTED: &str = "data.saved_permissions_untrusted";
const PERMISSIONS_WERE_OPEN: &str = "data.saved_permissions_were_open";
#[cfg_attr(
    not(any(target_os = "macos", all(test, unix))),
    allow(
        dead_code,
        reason = "Only the Mail commands on macOS leave a signature"
    )
)]
const MAIL_TEXT_LEFT: &str = "mail.text_in_signatures";
const REGISTRY_RELATIVE: &str = "browser/.ck-browser-profile-registry-v1.json";
const SMALL_STORE_LIMIT: u64 = 8 * 1024 * 1024;
const FLOOR_LIMIT: u64 = 1024 * 1024;
const FULL_JOURNAL_LIMIT: u64 = 64 * 1024 * 1024;

struct Wording {
    id: &'static str,
    /// Says the same as the summary.
    cause: Code,
    summary: &'static str,
    step: Option<&'static str>,
}

// Every person-facing sentence for these checks lives in this one table.
const WORDING: &[Wording] = &[
    Wording {
        id: FORMAT_NEWER,
        cause: Code::DataNewer,
        summary: "Browser and Computer Use data was saved by a newer version, so this version can't open it. Run `ck upgrade` to install the newest release.",
        step: None,
    },
    Wording {
        id: MAIL_LIMITS_DAMAGED,
        cause: Sentence::MailLimitsDamaged.code(),
        summary: Sentence::MailLimitsDamaged.text(),
        step: None,
    },
    Wording {
        id: MAIL_LIMITS_NEWER,
        cause: Sentence::MailLimitsNewer.code(),
        summary: Sentence::MailLimitsNewer.text(),
        step: None,
    },
    Wording {
        id: MAIL_PROGRESS_DAMAGED,
        cause: Code::DataUnreadable,
        summary: "What was noted about new mail for one of your Fonsos can't be read. That Fonso gets no notices about new mail.",
        step: Some("On this Fonso's Mail page in Alfonso, remove the address and assign it again."),
    },
    Wording {
        id: MAIL_PROGRESS_NEWER,
        cause: Code::DataNewer,
        summary: "What was noted about new mail for one of your Fonsos comes from a newer version of Browser and Computer Use. That Fonso gets no notices about new mail.",
        step: Some("Update Browser and Computer Use."),
    },
    Wording {
        id: GRANTS_PENDING,
        cause: Code::PermissionChangeInterrupted,
        summary: "A permission change was interrupted, so new website and app approvals wait. Restart Browser and Computer Use with `ck module restart cerebellum`.",
        step: None,
    },
    Wording {
        id: PROFILE_UNIDENTIFIED,
        cause: Code::FonsoBrowserMoved,
        summary: "The Fonso browser's profile folder was moved or restored, so the Fonso browser won't open it. Ask a Fonso to use its browser, then choose \"Use them here\" on the approval card about the moved browser profiles.",
        step: None,
    },
    Wording {
        id: STORE_UNREADABLE,
        cause: Code::DataUnreadable,
        summary: "A Browser and Computer Use permission or privacy file can't be read, so actions that depend on it are refused. Restore Browser and Computer Use from Backup & Restore in Alfonso Desktop.",
        step: None,
    },
    Wording {
        id: CALL_RECORDS_MISSING,
        cause: Code::DataUnreadable,
        summary: "The list of recent actions is missing, so Fonsos can't repeat a request safely.",
        step: Some(RESET_CALL_RECORDS),
    },
    Wording {
        id: CALL_RECORDS_UNREADABLE,
        cause: Code::DataUnreadable,
        summary: "The list of recent actions can't be read, so Fonsos can't repeat a request safely.",
        step: Some(RESET_CALL_RECORDS),
    },
    Wording {
        id: CALENDAR_HELPER_MISSING,
        cause: Code::CalendarReaderMissing,
        summary: "The Calendar, Reminders and Contacts reader is missing from this install. Run `ck setup cerebellum` to put back its current release.",
        step: None,
    },
    Wording {
        id: MAIL_HELPER_MISSING,
        cause: Code::MailReaderMissing,
        summary: "The Mail and Messages reader is missing from this install. Run `ck setup cerebellum` to put back its current release.",
        step: None,
    },
    Wording {
        id: PERMISSIONS_OPEN,
        cause: Code::DataFolderOpen,
        summary: "Browser and Computer Use's data folder can be read by other accounts on this computer.",
        step: Some("Make the data folder readable only by you."),
    },
    Wording {
        id: PERMISSIONS_UNTRUSTED,
        cause: Code::PermissionFolderUnsafe,
        summary: "Saved permissions are unavailable. Make sure only your account can change this folder and its files, then restart Browser and Computer Use with `ck module restart cerebellum`.",
        step: None,
    },
    Wording {
        id: PERMISSIONS_WERE_OPEN,
        cause: Code::PermissionsWereOpen,
        summary: "Other accounts on this computer could change saved permissions here. That is closed now. Look through the permissions in Alfonso Desktop, because another account may have changed them.",
        step: None,
    },
    // Provisional wording: the product owner hasn't approved it yet.
    Wording {
        id: MAIL_TEXT_LEFT,
        cause: Code::MailTextMayBeLeft,
        summary: mail_text_left(cfg!(mail_reviewed)),
        step: Some(stop_mail_warning(cfg!(mail_reviewed))),
    },
];

/// Only a build with the Mail commands ever removes the text itself.
const fn mail_text_left(mail_commands: bool) -> &'static str {
    if mail_commands {
        "An email's text may be left in Mail's signatures as \"Alfonso temporary text\". Open Mail, and Alfonso removes it if it's allowed under Privacy & Security → Automation. Or delete it in Mail's settings."
    } else {
        "An email's text may be left in Mail's signatures as \"Alfonso temporary text\". Delete it in Mail's settings under Signatures."
    }
}

/// Confirmed at the operating system's prompt, which shows at most 400
/// characters of the summary and this together.
const fn stop_mail_warning(mail_commands: bool) -> &'static str {
    if mail_commands {
        "Stop this warning. Do this only if Mail's settings show no signature named \"Alfonso temporary text\". The next email Alfonso writes in Mail removes such a text by itself."
    } else {
        "Stop this warning. Do this only if Mail's settings show no signature named \"Alfonso temporary text\"."
    }
}

fn wording(id: &str) -> &'static Wording {
    WORDING
        .iter()
        .find(|wording| wording.id == id)
        .expect("doctor wording is registered")
}

fn diagnosed(id: &str, severity: Severity, evidence: Vec<Evidence>) -> Finding {
    let wording = wording(id);
    let finding_id = FindingId::new(id).expect("fixed doctor id");
    let mut summary = std::borrow::Cow::Borrowed(wording.summary);
    let fix = match (wording.step, id) {
        (Some(step), PERMISSIONS_OPEN) => {
            Fix::safe(&finding_id, false, vec![step.to_owned()], 10_000)
        }
        // Risky, because nobody warns of a text that is still there afterwards.
        // The module may run: it notices within two minutes that the note is
        // gone.
        (Some(step), MAIL_TEXT_LEFT) => {
            Fix::risky(&finding_id, false, vec![step.to_owned()], 10_000)
        }
        (
            Some(step),
            CALL_RECORDS_MISSING
            | CALL_RECORDS_UNREADABLE
            | MAIL_PROGRESS_DAMAGED
            | MAIL_PROGRESS_NEWER,
        ) => {
            // These instructions require the person to decide what to change.
            summary = format!("{} {step}", wording.summary).into();
            Ok(Fix::none(false))
        }
        (None, _) => Ok(Fix::none(false)),
        _ => unreachable!("unregistered doctor guidance"),
    }
    .expect("valid doctor plan");
    finding(id, severity, &summary, wording.cause, evidence, fix)
}

pub(super) fn findings(doctor: &Doctor, mode: Mode) -> io::Result<Vec<Finding>> {
    let mut output = Vec::new();
    output.extend(mail_limits_finding(doctor));
    output.extend(
        crate::mail_address::inspect_progress(&doctor.data_home)
            .into_iter()
            .map(|fault| {
                use crate::mail_address::ProgressDiagnosis;
                let id = match fault {
                    ProgressDiagnosis::Damaged => MAIL_PROGRESS_DAMAGED,
                    ProgressDiagnosis::Newer => MAIL_PROGRESS_NEWER,
                };
                diagnosed(id, Severity::Error, Vec::new())
            }),
    );
    let (newer, calls_floor_is_newer) = format_floor_finding(doctor);
    let has_newer_floor = newer.is_some();
    output.extend(newer);
    output.extend(interrupted_grant_finding(doctor));

    let mut unreadable = Vec::new();
    let registry = read_module_file(doctor, Path::new(REGISTRY_RELATIVE), SMALL_STORE_LIMIT);
    if let Ok(bytes) = &registry {
        if cerebellum_browser::validate_registry_snapshot(bytes).is_err() {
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
            "cingulate_raised",
            "journal/cingulate_raised.json",
            crate::cingulate_client::desk::registry_snapshot_readable,
        ),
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
        let relative = "journal/browser-launch.json";
        let path = Path::new(relative);
        match read_module_file(doctor, path, FULL_JOURNAL_LIMIT) {
            Ok(bytes) if journal_snapshot(path, &bytes) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => unreadable.push(("launch_journal", relative)),
        }
        if !calls_floor_is_newer {
            output.extend(call_record_finding(doctor, has_newer_floor));
        }
    }
    output.extend(store_finding(doctor, &unreadable));

    if let Some(folder) = crate::permission_files::first_untrusted_folder(&doctor.module_root()) {
        let cause = Code::PermissionFolderUnsafe.in_folder(&native_separators(&folder));
        let finding = diagnosed(
            PERMISSIONS_UNTRUSTED,
            Severity::Warning,
            vec![data_path(folder)],
        );
        // A path that looks like a secret isn't accepted. The cause then names no folder.
        let naming_it = finding.clone().with_causes(vec![cause]);
        output.push(naming_it.unwrap_or(finding));
    }

    // Only a start on macOS or Linux closes folders and remembers it.
    #[cfg(unix)]
    if let Some(entry) = crate::permission_files::recently_open(&doctor.module_root()) {
        output.push(diagnosed(
            PERMISSIONS_WERE_OPEN,
            Severity::Warning,
            vec![data_path(entry)],
        ));
    }

    #[cfg(any(target_os = "macos", all(test, unix)))]
    output.extend(mail_text_finding(doctor));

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
    if let Ok(Some(program)) = cerebellum_macos::process_executable_path(std::process::id()) {
        output.extend(reader_findings_at(&program, true));
    }
    Ok(output)
}

fn mail_limits_finding(doctor: &Doctor) -> Option<Finding> {
    let (id, kind) = match MailDiskFault::inspect(&doctor.data_home)? {
        MailDiskFault::Damaged(kind) => (MAIL_LIMITS_DAMAGED, kind),
        MailDiskFault::Newer(kind) => (MAIL_LIMITS_NEWER, kind),
    };
    let kind = match kind {
        MailFileKind::Tree => "tree",
        MailFileKind::Floor => "floor",
        MailFileKind::Limits => "limits",
    };
    Some(diagnosed(
        id,
        Severity::Error,
        vec![code("file_kind", kind)],
    ))
}

fn format_floor_finding(doctor: &Doctor) -> (Option<Finding>, bool) {
    use cerebellum_core::format_floor::{
        mail_restrictions_file_exists, MAIL_RESTRICTIONS_TREE, MAIL_RESTRICTION_FORMAT,
        MAIL_SOURCE_FORMAT, MAIL_SOURCE_TREE,
    };

    let supported: std::collections::BTreeMap<_, _> = crate::durable_formats::readable_formats()
        .into_iter()
        .map(|format| (format.name, format.version))
        .collect();
    let mut newer = Vec::new();
    for &tree in cerebellum_core::format_floor::FLOOR_TREES {
        let relative = Path::new("cortexkit/cerebellum")
            .join(tree)
            .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE);
        let path = doctor.data_home.join(&relative);
        let canonical_home;
        let data_home = if tree == MAIL_RESTRICTIONS_TREE {
            if mail_restrictions_file_exists(&path) != Ok(true) {
                continue;
            }
            // Only the data home may be linked. The bounded reader still opens
            // the tree and file without following either entry.
            let Ok(resolved) = doctor.data_home.canonicalize() else {
                continue;
            };
            canonical_home = resolved;
            canonical_home.as_path()
        } else {
            &doctor.data_home
        };
        let Ok(bytes) = read_data_file(data_home, &relative, FLOOR_LIMIT) else {
            continue;
        };
        match cerebellum_core::format_floor::decode_floors(&path, &bytes) {
            Ok(floors) => {
                for (format, found) in floors {
                    // The Mail finding already covers this entry, but not other formats.
                    if tree == MAIL_RESTRICTIONS_TREE && format == MAIL_RESTRICTION_FORMAT.name {
                        continue;
                    }
                    if tree == MAIL_SOURCE_TREE && format == MAIL_SOURCE_FORMAT.name {
                        continue;
                    }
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
            }) if !matches!(tree, MAIL_RESTRICTIONS_TREE | MAIL_SOURCE_TREE) => {
                newer.push((writer.format.to_owned(), writer.found, path));
            }
            Err(_) => {}
        }
    }
    let calls_floor_is_newer = newer
        .iter()
        .any(|(_, _, path)| path.ends_with("calls/format-floor.json"));
    let finding = newer.first().map(|(format, found, path)| {
        diagnosed(
            FORMAT_NEWER,
            Severity::Error,
            vec![
                code("format", format),
                version(found),
                count(newer.len()),
                data_path(path),
            ],
        )
    });
    (finding, calls_floor_is_newer)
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

/// The Mail commands remove this note once Mail no longer names a temporary
/// signature. What it says doesn't matter, so an unreadable one counts too. A
/// folder on the way to it that can't be opened says nothing about a note.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn mail_text_finding(doctor: &Doctor) -> Option<Finding> {
    let note = doctor
        .module_root()
        .join("journal")
        .join(crate::mail_leftovers::FILE);
    // Like the reads of the other files, this doesn't follow a link to a folder
    // elsewhere.
    let reached = note
        .ancestors()
        .skip(1)
        .take_while(|folder| folder.starts_with(&doctor.data_home))
        .all(|folder| std::fs::symlink_metadata(folder).is_ok_and(|folder| folder.is_dir()));
    (reached && std::fs::symlink_metadata(&note).is_ok())
        .then(|| diagnosed(MAIL_TEXT_LEFT, Severity::Warning, vec![data_path(note)]))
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

fn call_record_finding(doctor: &Doctor, has_newer_floor: bool) -> Option<Finding> {
    use crate::journal::call_records::{
        validate_call_record_snapshot, CallRecordError, CALL_RECORD_FORMAT,
    };

    let path = Path::new(CALL_RECORD_PATH);
    let id = match read_module_file(doctor, path, FULL_JOURNAL_LIMIT) {
        Ok(bytes) => match validate_call_record_snapshot(&bytes) {
            Ok(()) => return None,
            Err(CallRecordError::UnknownVersion(found)) if found > CALL_RECORD_FORMAT.version => {
                return (!has_newer_floor).then(|| {
                    diagnosed(
                        FORMAT_NEWER,
                        Severity::Error,
                        vec![
                            code("format", CALL_RECORD_FORMAT.name),
                            version(found),
                            count(1),
                            data_path(doctor.module_root().join(path)),
                        ],
                    )
                });
            }
            Err(_) => CALL_RECORDS_UNREADABLE,
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // The local floor is the evidence that this installation already
            // has (or was creating) a local record. Doctor never reads the journal copy.
            match read_module_file(doctor, Path::new("calls/format-floor.json"), FLOOR_LIMIT) {
                Ok(_) => CALL_RECORDS_MISSING,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return None,
                Err(_) => CALL_RECORDS_UNREADABLE,
            }
        }
        Err(_) => CALL_RECORDS_UNREADABLE,
    };
    Some(diagnosed(
        id,
        Severity::Error,
        vec![data_path(doctor.module_root().join(path))],
    ))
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
fn reader_findings_at(program: &Path, readers_bound: bool) -> Vec<Finding> {
    if !readers_bound {
        return Vec::new();
    }
    let executable = |kind| {
        use std::os::unix::fs::PermissionsExt;
        crate::ability_helper::helper_executable(program, kind)
            .and_then(|helper| std::fs::symlink_metadata(helper).ok())
            .is_some_and(|metadata| {
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            })
    };
    let mut findings = Vec::new();
    if !executable(UnitKind::Pim) {
        findings.push(diagnosed(
            CALENDAR_HELPER_MISSING,
            Severity::Error,
            vec![code("reader", "calendar_reminders_contacts")],
        ));
    }
    if !executable(UnitKind::Fda) {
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

// The moved profile folder finding has no fix here: accepting a moved folder
// is the person's decision, made on the approval card that Browser and
// Computer Use raises when an agent asks to re-identify the folder. A doctor
// apply for that finding falls through to the refusal in `Doctor::fix`.
pub(super) fn preflight(finding: &Finding) -> Option<Result<(), PreflightError>> {
    match finding.id().as_str() {
        PERMISSIONS_OPEN => Some(Ok(())),
        #[cfg(any(target_os = "macos", all(test, unix)))]
        MAIL_TEXT_LEFT => Some(Ok(())),
        _ => None,
    }
}

pub(super) fn fix(doctor: &Doctor, confirmed: Finding) -> Option<FixOutcome> {
    match confirmed.id().as_str() {
        PERMISSIONS_OPEN => Some(apply_permissions(doctor, confirmed)),
        #[cfg(any(target_os = "macos", all(test, unix)))]
        MAIL_TEXT_LEFT => Some(remove_mail_note(doctor, &confirmed)),
        _ => None,
    }
}

/// Remove the note about an email's text after the person has confirmed it. Only
/// a file is removed, and no link on the way to it is followed.
#[cfg(any(target_os = "macos", all(test, unix)))]
fn remove_mail_note(doctor: &Doctor, confirmed: &Finding) -> FixOutcome {
    use rustix::fs::{open, openat, statat, unlinkat, AtFlags, FileType, Mode as FsMode, OFlags};

    if mail_text_finding(doctor).as_ref() != Some(confirmed) {
        return FixOutcome::refused(FixRefusal::PlanChanged);
    }
    let folder = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let remove = || -> rustix::io::Result<bool> {
        let mut journal = open(&doctor.data_home, folder, FsMode::empty())?;
        for name in ["cortexkit", "cerebellum", "journal"] {
            journal = openat(&journal, name, folder, FsMode::empty())?;
        }
        let note = crate::mail_leftovers::FILE;
        let found = statat(&journal, note, AtFlags::SYMLINK_NOFOLLOW)?;
        if FileType::from_raw_mode(found.st_mode) != FileType::RegularFile {
            return Ok(false);
        }
        unlinkat(&journal, note, AtFlags::empty())?;
        // Without this, a crash may bring the note back, which does no harm.
        let _ = rustix::fs::fsync(&journal);
        Ok(true)
    };
    match remove() {
        Ok(true) => FixOutcome::fixed(Vec::new()).expect("valid note fix"),
        Ok(false) | Err(_) => {
            FixOutcome::failed("mail_note_not_removed", Vec::new()).expect("valid note failure")
        }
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

#[cfg(test)]
mod tests;
