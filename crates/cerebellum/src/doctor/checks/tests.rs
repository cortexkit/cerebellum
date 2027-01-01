use super::*;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cortexkit_doctor::{EvidenceValue, FixClass, PathCategory};

struct Fixture {
    root: PathBuf,
    doctor: Doctor,
}

impl Fixture {
    fn new() -> Self {
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce).unwrap();
        let root = scratch_parent().join(format!(
            "cerebellum-doctor-stores-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        fs::create_dir(&root).unwrap();
        let doctor = Doctor::new(&root.join("config"), &root.join("data"));
        Self { root, doctor }
    }

    fn module(&self) -> PathBuf {
        cerebellum_core::format_floor::module_directory(self.doctor.data_home.as_path())
    }

    /// The file under the module directory, joined one name at a time so a
    /// Windows path uses only `\` separators, as the doctor's reads and evidence do.
    fn path(&self, relative: &str) -> PathBuf {
        relative
            .split('/')
            .fold(self.module(), |path, name| path.join(name))
    }

    fn write(&self, relative: &str, bytes: impl AsRef<[u8]>) {
        let path = self.path(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn remove(&self, relative: &str) {
        fs::remove_file(self.path(relative)).unwrap();
    }

    fn findings(&self, mode: Mode) -> Vec<Finding> {
        findings(&self.doctor, mode).unwrap()
    }

    fn only(&self, id: &str, mode: Mode) -> Finding {
        let found: Vec<_> = self
            .findings(mode)
            .into_iter()
            .filter(|finding| finding.id().as_str() == id)
            .collect();
        assert_eq!(found.len(), 1, "expected exactly one {id}: {found:?}");
        found.into_iter().next().unwrap()
    }

    fn absent(&self, id: &str, mode: Mode) {
        assert!(
            self.findings(mode)
                .iter()
                .all(|finding| finding.id().as_str() != id),
            "unexpected {id}"
        );
    }

    fn mint_registry(&self) -> Vec<u8> {
        use crate::profile::{
            stamped_bind_context, BindFacts, InvocationToken, JournalReservationHandle,
            PrepareResult, ProfileLifecycle, RegistryConfig,
        };
        let root = self.path("browser");
        fs::create_dir_all(self.module()).unwrap();
        create_profile_root(&root);
        let mut lifecycle = ProfileLifecycle::open_with_config(
            &root,
            RegistryConfig {
                uuid_protocol_compatible: true,
                grant_verifier_available: true,
                grant_accepted: true,
                sealing_available: true,
                ..RegistryConfig::default()
            },
        )
        .unwrap()
        .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated());
        let invocation = InvocationToken::for_test("doctor-fixture");
        let reservation = JournalReservationHandle::for_test(&invocation, "doctor-reservation");
        let context = stamped_bind_context(BindFacts {
            principal: "direct:agent".into(),
            conversation_key: "doctor-fixture".into(),
            agent_project_id: "doctor-project".into(),
            session_kind: Some("primary".into()),
            session_kind_attested: true,
            profile_disposition: Some("durable".into()),
            effective_capability_scope: Some(vec!["browser.launch".into()]),
            provenance: "daemon_attested_spec_a".into(),
        })
        .unwrap();
        assert!(matches!(
            lifecycle.prepare_context_open(&invocation, &reservation, &context),
            PrepareResult::Prepared(_)
        ));
        drop(lifecycle);
        fs::read(root.join(".ck-browser-profile-registry-v1.json")).unwrap()
    }

    fn recreate_profile_root(&self) {
        let root = self.path("browser");
        let displaced = self.path("browser-old");
        fs::rename(&root, &displaced).unwrap();
        create_profile_root(&root);
        for entry in fs::read_dir(&displaced).unwrap() {
            let entry = entry.unwrap();
            fs::rename(entry.path(), root.join(entry.file_name())).unwrap();
        }
        fs::remove_dir(displaced).unwrap();
    }
}

/// Create a browser profile root the way the module does. On Windows the module
/// creates it with an owner-only DACL through `HeldManagedRoot`, and the Windows
/// rebind preview refuses a root without that DACL, so a root made with
/// `fs::create_dir` would never be reported as needing a rebind.
fn create_profile_root(path: &Path) {
    #[cfg(windows)]
    cerebellum_browser::for_tests::rebind::create_profile_root(path);
    #[cfg(not(windows))]
    fs::create_dir(path).unwrap();
}

/// Unix uses `/tmp`. On Windows `/tmp` has no drive letter, so it is not an
/// absolute path and the doctor's Windows reads refuse it. Use the system
/// temporary folder there in the plain `C:\...` form a real data home such as
/// `%LOCALAPPDATA%` has: canonicalizing turns a short `RUNNER~1` style name into
/// the long name the doctor's reads compare against, and the `\\?\` prefix that
/// canonicalizing adds is dropped again.
fn scratch_parent() -> PathBuf {
    #[cfg(windows)]
    {
        let canonical = std::env::temp_dir().canonicalize().unwrap();
        let forms =
            cerebellum_windows::identity::checked_path_forms(canonical.as_os_str()).unwrap();
        PathBuf::from(forms.spawn())
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/tmp")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn evidence<'a>(finding: &'a Finding, name: &str) -> &'a EvidenceValue {
    finding
        .evidence()
        .iter()
        .find(|evidence| evidence.name() == name)
        .unwrap_or_else(|| panic!("missing {name} evidence"))
        .value()
}

#[test]
fn wording_is_bounded_for_the_wire_and_mainstream_display() {
    assert_eq!(WORDING.len(), 16);
    for wording in WORDING {
        assert!(
            (1..=200).contains(&wording.summary.chars().count()),
            "{}",
            wording.id
        );
        assert!(
            !wording.summary.chars().any(char::is_control),
            "{}",
            wording.id
        );
        if let Some(step) = wording.step {
            assert!((1..=200).contains(&step.chars().count()), "{}", wording.id);
            assert!(!step.chars().any(char::is_control), "{}", wording.id);
        }
    }
}

#[cfg(unix)]
#[test]
fn doctor_names_the_unsafe_permission_folder_but_not_a_read_only_one() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    fixture.write("journal/ability-grants.json", br#"{"format":1,"rows":[]}"#);
    let journal = fixture.path("journal");
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o755)).unwrap();
    fixture.absent(PERMISSIONS_UNTRUSTED, Mode::Quick);
    fs::set_permissions(&journal, fs::Permissions::from_mode(0o775)).unwrap();
    let found = fixture.only(PERMISSIONS_UNTRUSTED, Mode::Quick);
    assert_eq!(found.severity(), Severity::Warning);
    assert_eq!(found.fix().class(), FixClass::None);
    assert_eq!(evidence(&found, "path"), data_path(journal).value());
}

#[cfg(unix)]
#[test]
fn doctor_names_a_permission_file_that_was_open_until_the_last_start() {
    let fixture = Fixture::new();
    fixture.write("journal/ability-grants.json", br#"{"format":1,"rows":[]}"#);
    fixture.absent(PERMISSIONS_WERE_OPEN, Mode::Quick);
    fixture.write("saved-permissions-were-open", "journal/ability-grants.json");
    let found = fixture.only(PERMISSIONS_WERE_OPEN, Mode::Quick);
    assert_eq!(found.severity(), Severity::Warning);
    assert_eq!(found.fix().class(), FixClass::None);
    assert_eq!(
        evidence(&found, "path"),
        data_path(fixture.path("journal/ability-grants.json")).value()
    );
    fixture.absent(PERMISSIONS_UNTRUSTED, Mode::Quick);
    // A text that this module can't have written names the data folder.
    fixture.write("saved-permissions-were-open", "../../elsewhere");
    assert_eq!(
        evidence(&fixture.only(PERMISSIONS_WERE_OPEN, Mode::Quick), "path"),
        data_path(fixture.module()).value()
    );
}

#[cfg(unix)]
#[test]
fn doctor_says_that_an_emails_text_may_be_in_mails_signatures_while_the_note_exists() {
    let fixture = Fixture::new();
    let note = "journal/mail-temporary-signature.json";
    fixture.absent(MAIL_TEXT_LEFT, Mode::Quick);
    for unreadable_too in [&b"{\"version\":1}"[..], b"{\"version\":2}", b"", b"\xff"] {
        fixture.write(note, unreadable_too);
        let found = fixture.only(MAIL_TEXT_LEFT, Mode::Quick);
        assert_eq!(found.severity(), Severity::Warning);
        assert_eq!(found.fix().class(), FixClass::Risky);
        assert!(!found.fix().needs_stop());
        assert_eq!(
            evidence(&found, "path"),
            data_path(fixture.path(note)).value()
        );
    }
    // A note that nobody may read is there all the same.
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(fixture.path(note), fs::Permissions::from_mode(0o000)).unwrap();
    fixture.only(MAIL_TEXT_LEFT, Mode::Quick);
    fixture.remove(note);
    fixture.absent(MAIL_TEXT_LEFT, Mode::Quick);
}

#[cfg(unix)]
#[test]
fn a_folder_that_cant_be_opened_is_no_note_about_an_emails_text() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    fs::create_dir_all(fixture.module()).unwrap();
    let journal = fixture.path("journal");
    // Not a folder at all. Root can't open this one either.
    fs::write(&journal, b"").unwrap();
    fixture.absent(MAIL_TEXT_LEFT, Mode::Quick);
    fs::remove_file(&journal).unwrap();

    fs::create_dir(&journal).unwrap();
    for folder in [journal, fixture.module()] {
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o000)).unwrap();
        let found = fixture.findings(Mode::Quick);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            found
                .iter()
                .all(|finding| finding.id().as_str() != MAIL_TEXT_LEFT),
            "{folder:?}"
        );
    }

    // A link to a folder elsewhere isn't followed, whatever is in there.
    let elsewhere = fixture.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join(crate::mail_leftovers::FILE), b"").unwrap();
    fs::remove_dir(fixture.path("journal")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, fixture.path("journal")).unwrap();
    fixture.absent(MAIL_TEXT_LEFT, Mode::Quick);
}

/// The entries of the module's folder, without those of the browser.
#[cfg(unix)]
fn journal_entries(fixture: &Fixture) -> Vec<String> {
    let entries = fs::read_dir(fixture.path("journal")).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
#[test]
fn the_confirmed_fix_removes_only_the_note_about_an_emails_text() {
    let fixture = Fixture::new();
    let note = "journal/mail-temporary-signature.json";
    fixture.write("journal/ability-grants.json", br#"{"format":1,"rows":[]}"#);
    fixture.write(note, br#"{"version":1}"#);
    let confirmed = fixture.only(MAIL_TEXT_LEFT, Mode::Quick);
    let step = &confirmed.fix().plan().unwrap().steps()[0];
    assert_eq!(step, stop_mail_warning(cfg!(mail_reviewed)));
    let without = "Stop this warning. Do this only if Mail's settings show no signature named \
        \"Alfonso temporary text\".";
    assert_eq!(stop_mail_warning(false), without);
    assert_eq!(
        stop_mail_warning(true),
        format!("{without} The next email Alfonso writes in Mail removes such a text by itself.")
    );
    let shown = format!("CortexKit cerebellum: {} Fix: {step}", confirmed.summary());
    assert!(shown.chars().count() <= 400);
    assert_eq!(fixture.doctor.preflight(&confirmed), Ok(()));
    let fixed = FixOutcome::fixed(Vec::new()).unwrap();
    assert_eq!(fixture.doctor.fix(confirmed.clone()), fixed);
    assert_eq!(journal_entries(&fixture), ["ability-grants.json"]);
    fixture.absent(MAIL_TEXT_LEFT, Mode::Quick);
    let gone = FixOutcome::refused(FixRefusal::PlanChanged);
    assert_eq!(fixture.doctor.fix(confirmed), gone);
}

#[cfg(unix)]
#[test]
fn the_fix_for_an_emails_text_removes_no_link_and_no_folder() {
    let fixture = Fixture::new();
    let note = fixture.path("journal/mail-temporary-signature.json");
    fs::create_dir_all(&note).unwrap();
    fs::write(note.join("inside"), b"").unwrap();
    let failed = FixOutcome::failed("mail_note_not_removed", Vec::new()).unwrap();
    let confirmed = fixture.only(MAIL_TEXT_LEFT, Mode::Quick);
    assert_eq!(fixture.doctor.fix(confirmed.clone()), failed);
    assert!(note.join("inside").exists());
    fs::remove_dir_all(&note).unwrap();

    let elsewhere = fixture.root.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let target = elsewhere.join("mail-temporary-signature.json");
    fs::write(&target, b"another file").unwrap();
    std::os::unix::fs::symlink(&target, &note).unwrap();
    assert_eq!(fixture.doctor.fix(confirmed.clone()), failed);
    assert!(fs::symlink_metadata(&note).unwrap().is_symlink());
    fs::remove_file(&note).unwrap();

    // Now the folder is the link.
    fs::remove_dir(fixture.path("journal")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, fixture.path("journal")).unwrap();
    let changed = FixOutcome::refused(FixRefusal::PlanChanged);
    assert_eq!(fixture.doctor.fix(confirmed), changed);
    assert_eq!(fs::read(&target).unwrap(), b"another file");
}

#[test]
fn only_a_build_with_the_mail_commands_says_that_it_removes_an_emails_text() {
    assert_eq!(
        wording(MAIL_TEXT_LEFT).summary,
        mail_text_left(cfg!(mail_reviewed))
    );
    let settings = "elete it in Mail's settings under Signatures.";
    assert!(mail_text_left(true).contains("Alfonso removes it"));
    assert!(mail_text_left(true).contains("Privacy & Security → Automation"));
    assert!(mail_text_left(true).ends_with("Or delete it in Mail's settings."));
    assert!(!mail_text_left(false).contains("removes"));
    assert!(mail_text_left(false).ends_with(settings));
    assert!(mail_text_left(true).chars().count() <= 200);
    assert!(mail_text_left(false).chars().count() <= 200);
}

#[test]
fn a_newer_format_floor_is_present_and_absent() {
    let fixture = Fixture::new();
    fixture.absent(FORMAT_NEWER, Mode::Quick);
    let supported = crate::agent_grants::AGENT_GRANT_STORE_FORMAT;
    for tree in cerebellum_core::format_floor::FLOOR_TREES {
        let relative = format!("{tree}/format-floor.json");
        fixture.write(
            &relative,
            format!(
                "{{\"version\":1,\"floors\":{{\"{}\":{}}}}}",
                supported.name,
                supported.version + 1
            ),
        );
        let found = fixture.only(FORMAT_NEWER, Mode::Quick);
        assert_eq!(found.severity(), Severity::Error);
        assert_eq!(found.fix().class(), FixClass::None);
        assert_eq!(
            evidence(&found, "format"),
            &EvidenceValue::Code(supported.name.into())
        );
        assert_eq!(
            evidence(&found, "version"),
            &EvidenceValue::Version((supported.version + 1).to_string())
        );
        assert_eq!(evidence(&found, "count"), &EvidenceValue::Count(1));
        assert_eq!(
            evidence(&found, "path"),
            &EvidenceValue::Path {
                category: PathCategory::Data,
                path: fixture.path(&relative).to_string_lossy().into_owned(),
            }
        );
        fixture.remove(&relative);
        fixture.absent(FORMAT_NEWER, Mode::Quick);
    }
}

#[test]
fn mail_progress_findings_report_no_assignment_or_path() {
    let fixture = Fixture::new();
    let name = "a".repeat(64);
    let file = format!("mail-source/{name}.json");
    fixture.absent(MAIL_PROGRESS_DAMAGED, Mode::Quick);
    fixture.absent(MAIL_PROGRESS_NEWER, Mode::Quick);
    cerebellum_core::private_fs::create_dir_all_durable(&fixture.path("mail-source")).unwrap();
    fixture.write(
        &file,
        br#"{"version":1,"message":"private@example.invalid"}"#,
    );
    for (id, absent, cause) in [
        (
            MAIL_PROGRESS_DAMAGED,
            MAIL_PROGRESS_NEWER,
            Code::DataUnreadable,
        ),
        (MAIL_PROGRESS_NEWER, MAIL_PROGRESS_DAMAGED, Code::DataNewer),
    ] {
        if id == MAIL_PROGRESS_NEWER {
            fixture.write(&file, br#"{"version":2,"other":"private@example.invalid"}"#);
        }
        let found = fixture.only(id, Mode::Quick);
        fixture.absent(absent, Mode::Quick);
        assert_eq!(found.severity(), Severity::Error);
        assert_eq!(found.fix().class(), FixClass::None);
        let serialized = serde_json::to_string(&found).unwrap();
        assert_eq!(found.causes(), &[cause.cause()]);
        assert!(!serialized.contains(&name));
        assert!(!serialized.contains("private@example.invalid"));
    }
    fixture.remove(&file);
    fixture.absent(MAIL_PROGRESS_DAMAGED, Mode::Quick);
    fixture.absent(MAIL_PROGRESS_NEWER, Mode::Quick);
}

#[test]
#[cfg(unix)]
fn mail_progress_without_directory_permissions_is_not_absent() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let directory = fixture.path("mail-source");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o111)).unwrap();
    fixture.only(MAIL_PROGRESS_DAMAGED, Mode::Quick);
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test]
async fn d13_mail_limits_reports_are_private_and_clear_after_a_clean_recheck() {
    use crate::ability_grants::{AbilityGrants, GuardRefusal};
    use serde_json::json;
    use std::{sync::Arc, time::Duration};
    use tokio::time::Instant;

    const OWNER: &str = "synthetic-owner-not-for-reporting";
    const DAMAGED: &str = "Browser and Computer Use can't read the limits on Apple Mail access. Fonsos can't use Apple Mail abilities. Ask for help.";
    const NEWER: &str =
        "A newer version saved the limits on Apple Mail access. Update Browser and Computer Use.";
    const FLOOR: &str = "mail-restrictions/format-floor.json";
    const LIMITS: &str = "mail-restrictions/limits.json";
    const VALID_FLOOR: &str = r#"{"version":1,"floors":{"mail-restriction":1}}"#;
    const VALID_LIMITS: &str = concat!(
        r#"{"version":1,"decisions":[{"agent_id":"synthetic-owner-not-for-reporting","restriction_revision":"1","restricted":false}],"#,
        r#""sha256":"4fb11377b99952b157b15863f727e801465cb7b3e3e61cacbbd72ec213a1554a"}"#,
    );

    for (relative, kind, contents, newer) in [
        ("mail-restrictions", "tree", OWNER, false),
        (FLOOR, "floor", "{}", false),
        (
            FLOOR,
            "floor",
            r#"{"version":1,"floors":{"mail-restriction":2}}"#,
            true,
        ),
        (FLOOR, "floor", r#"{"version":2}"#, true),
        (LIMITS, "limits", OWNER, false),
        (LIMITS, "limits", r#"{"version":2}"#, true),
    ] {
        let fixture = Fixture::new();
        let health = Arc::new(crate::HealthState::new());
        let mut planes = crate::isolated_test_planes(&health);
        let store = Arc::new(AbilityGrants::at_data_home(&fixture.doctor.data_home, None));
        let management = Arc::get_mut(&mut planes.management).unwrap();
        management.abilities.ability_grants = Some(Arc::clone(&store));
        let report = || {
            serde_json::to_value(
                crate::control::collected_health(&health, &planes.routes, Some(&planes))
                    .into_answer(),
            )
            .unwrap()
        };
        let answer = || store.fresh_mail_answer(OWNER, Instant::now() + Duration::from_secs(5));
        store.enable_unrestricted_mail_fixture(OWNER);
        store.check_mail_files().unwrap();
        assert!(answer().await.is_ok());

        if relative == LIMITS {
            fixture.write(FLOOR, VALID_FLOOR);
        }
        fixture.write(relative, contents);
        let (id, other_id, cause, group, sentence) = if newer {
            (
                "mail.limits_newer",
                "mail.limits_damaged",
                "mail_limits_newer",
                "update",
                NEWER,
            )
        } else {
            (
                "mail.limits_damaged",
                "mail.limits_newer",
                "mail_limits_damaged",
                "disk",
                DAMAGED,
            )
        };
        let expected = json!([{"code": cause, "group": group}]);

        assert_eq!(report()["status"], "ok", "health does not read the file");
        let found = fixture.only(id, Mode::Quick);
        assert_eq!(found.summary(), sentence);
        assert_eq!(found.severity(), Severity::Error);
        assert_eq!(found.fix().class(), FixClass::None);
        assert_eq!(found.evidence().len(), 1);
        assert_eq!(
            evidence(&found, "file_kind"),
            &EvidenceValue::Code(kind.into())
        );
        assert_eq!(serde_json::to_value(found.causes()).unwrap(), expected);
        assert_eq!(
            fixture.doctor.preflight(&found),
            Err(PreflightError::Failed)
        );
        fixture.absent(other_id, Mode::Quick);
        fixture.absent(FORMAT_NEWER, Mode::Quick);

        store.check_mail_files().unwrap();
        let report_of_fault = report();
        assert_eq!(report_of_fault["status"], "degraded");
        assert_eq!(report_of_fault["summary"], sentence);
        assert_eq!(report_of_fault["causes"], expected);
        assert!(!report_of_fault.to_string().contains(OWNER));
        assert_eq!(
            answer().await.err(),
            Some(GuardRefusal::MailLimitUnknown { retryable: false })
        );
        assert_eq!(
            fs::read_to_string(fixture.path(relative)).unwrap(),
            contents
        );

        // Only the operator removes the unusable entry. Health still sees the old check.
        fixture.remove(relative);
        fixture.write(FLOOR, VALID_FLOOR);
        fixture.write(LIMITS, VALID_LIMITS);
        fixture.absent(id, Mode::Quick);
        fixture.absent(other_id, Mode::Quick);
        let cached = report();
        for field in ["status", "summary", "detail", "causes"] {
            assert_eq!(cached[field], report_of_fault[field]);
        }
        store.check_mail_files().unwrap();
        let clean = report();
        assert_eq!(clean["status"], "ok");
        assert!(clean["summary"].is_null());
        assert!(clean["causes"].is_null());
    }
}

#[cfg(unix)]
#[test]
fn doctor_finds_a_real_mail_floor_but_does_not_read_linked_mail_entries() {
    use std::os::unix::fs::symlink;

    let fixture = Fixture::new();
    let relative = "mail-restrictions/format-floor.json";
    let bytes = br#"{"version":1,"floors":{"mail-restriction":1,"agent-grants":99}}"#;
    fixture.write(relative, bytes);
    let found = fixture.only(FORMAT_NEWER, Mode::Quick);
    assert_eq!(
        evidence(&found, "format"),
        &EvidenceValue::Code("agent-grants".into())
    );

    let alias = fixture.root.join("linked-data-home");
    symlink(&fixture.doctor.data_home, &alias).unwrap();
    let via_alias = Doctor::new(&fixture.root.join("config"), &alias);
    let found = format_floor_finding(&via_alias)
        .0
        .expect("data home links do not hide a real floor");
    assert_eq!(
        evidence(&found, "format"),
        &EvidenceValue::Code("agent-grants".into())
    );

    let target = fixture.root.join("elsewhere");
    let tree = fixture.path("mail-restrictions");
    fs::rename(&tree, &target).unwrap();
    for dest in [&target, &fixture.root.join("missing")] {
        symlink(dest, &tree).unwrap();
        fixture.absent(FORMAT_NEWER, Mode::Quick);
        let found = fixture.only(MAIL_LIMITS_DAMAGED, Mode::Quick);
        assert_eq!(
            evidence(&found, "file_kind"),
            &EvidenceValue::Code("tree".into())
        );
        fs::remove_file(&tree).unwrap();
    }
    fs::create_dir(&tree).unwrap();
    for dest in [target.join("format-floor.json"), target.join("missing")] {
        symlink(dest, fixture.path(relative)).unwrap();
        fixture.absent(FORMAT_NEWER, Mode::Quick);
        let found = fixture.only(MAIL_LIMITS_DAMAGED, Mode::Quick);
        assert_eq!(
            evidence(&found, "file_kind"),
            &EvidenceValue::Code("floor".into())
        );
        fixture.remove(relative);
    }
    let target_limits = target.join("limits.json");
    fs::write(&target_limits, br#"{"version":2}"#).unwrap();
    for dest in [target_limits.clone(), target.join("missing")] {
        symlink(dest, tree.join("limits.json")).unwrap();
        let found = fixture.only(MAIL_LIMITS_DAMAGED, Mode::Quick);
        assert_eq!(
            evidence(&found, "file_kind"),
            &EvidenceValue::Code("limits".into())
        );
        fixture.absent(MAIL_LIMITS_NEWER, Mode::Quick);
        fixture.remove("mail-restrictions/limits.json");
    }
    assert_eq!(fs::read(target.join("format-floor.json")).unwrap(), bytes);
    assert_eq!(fs::read(target_limits).unwrap(), br#"{"version":2}"#);
}

#[test]
fn an_interrupted_grant_change_is_present_and_absent() {
    let fixture = Fixture::new();
    fixture.absent(GRANTS_PENDING, Mode::Quick);
    fixture.write("journal/agent-grants.json.pending", []);
    let found = fixture.only(GRANTS_PENDING, Mode::Quick);
    assert_eq!(found.severity(), Severity::Warning);
    assert_eq!(found.fix().class(), FixClass::None);
    assert!(found.summary().contains("ck module restart cerebellum"));
    fixture.remove("journal/agent-grants.json.pending");
    fixture.absent(GRANTS_PENDING, Mode::Quick);
}

#[test]
fn an_unidentified_profile_root_is_present_and_absent() {
    let fixture = Fixture::new();
    fixture.mint_registry();
    fixture.absent(PROFILE_UNIDENTIFIED, Mode::Quick);
    fixture.recreate_profile_root();
    let found = fixture.only(PROFILE_UNIDENTIFIED, Mode::Quick);
    assert_eq!(found.severity(), Severity::Warning);
    assert_eq!(
        evidence(&found, "state"),
        &EvidenceValue::Code("root_identity_changed".into())
    );
    assert!(matches!(
        evidence(&found, "transition"),
        EvidenceValue::Code(token) if token.starts_with("rebind-")
    ));
    assert_eq!(evidence(&found, "count"), &EvidenceValue::Count(1));
    assert_eq!(
        evidence(&found, "path"),
        &EvidenceValue::Path {
            category: PathCategory::Data,
            path: fixture.path("browser").to_string_lossy().into_owned(),
        }
    );
    // Accepting a moved folder is the person's decision on the approval card,
    // so the doctor reports the folder and names that route but offers no fix.
    assert_eq!(found.fix().class(), FixClass::None);
    assert!(!found.fix().needs_stop());
    assert!(found.fix().plan().is_none());
    assert!(found.summary().contains(
        "choose \"Use them here\" on the approval card about the moved browser profiles."
    ));
}

#[test]
fn problem_reports_do_not_disclose_the_activity_folder_or_sites() {
    let fixture = Fixture::new();
    fs::create_dir_all(fixture.module()).unwrap();
    let quick = format!("{:?}", fixture.findings(Mode::Quick));
    let full = format!("{:?}", fixture.findings(Mode::Full));
    let name = "activity/activity.jsonl";
    let site = "marked-private-site.example";
    fixture.write(
        name,
        format!(r#"{{"do":"begin","where":"https://{site}"}}"#),
    );
    let has_private = |s: &str| s.contains("activity") || s.contains(site);
    assert!(has_private(&format!("{name} contains {site}")));
    for (mode, baseline) in [(Mode::Quick, quick), (Mode::Full, full)] {
        let report = format!("{:?}", fixture.findings(mode));
        assert_eq!(report, baseline);
        assert!(!has_private(&report));
    }
}

#[test]
fn every_small_authority_store_reports_decode_failure_and_valid_bytes_do_not() {
    let fixture = Fixture::new();
    let registry = fixture.mint_registry();
    let stores = [
        (
            "agent_grants",
            "journal/agent-grants.json",
            br#"{"version":1,"grants":[]}"#.as_slice(),
        ),
        (
            "computer_grants",
            "journal/computer_grants.json",
            br#"{"version":2,"records":[]}"#.as_slice(),
        ),
        (
            "ability_grants",
            "journal/ability-grants.json",
            br#"{"format":1,"rows":[]}"#.as_slice(),
        ),
        (
            "profile_registry",
            "browser/.ck-browser-profile-registry-v1.json",
            registry.as_slice(),
        ),
        (
            "private_content",
            "private-content/private-content-marks.json",
            br#"{"version":2,"heads":{},"runs":{}}"#.as_slice(),
        ),
        (
            "cingulate_raised",
            "journal/cingulate_raised.json",
            br#"{"version":1,"cards":[]}"#.as_slice(),
        ),
    ];
    for (code, relative, valid) in stores {
        fixture.write(relative, valid);
        fixture.absent(STORE_UNREADABLE, Mode::Quick);
        fixture.write(relative, b"{not json");
        let found = fixture.only(STORE_UNREADABLE, Mode::Quick);
        assert_eq!(found.severity(), Severity::Error);
        assert_eq!(found.fix().class(), FixClass::None);
        assert_eq!(evidence(&found, "store"), &EvidenceValue::Code(code.into()));
        assert_eq!(evidence(&found, "count"), &EvidenceValue::Count(1));
        assert_eq!(
            evidence(&found, "path"),
            &EvidenceValue::Path {
                category: PathCategory::Data,
                path: fixture.path(relative).to_string_lossy().into_owned(),
            }
        );
        fixture.write(relative, valid);
        fixture.absent(STORE_UNREADABLE, Mode::Quick);
    }
}

#[test]
fn the_launch_journal_is_checked_only_in_full_mode() {
    let fixture = Fixture::new();
    let relative = "journal/browser-launch.json";
    fixture.write(relative, b"not a journal\n");
    fixture.absent(STORE_UNREADABLE, Mode::Quick);
    let found = fixture.only(STORE_UNREADABLE, Mode::Full);
    assert_eq!(
        evidence(&found, "store"),
        &EvidenceValue::Code("launch_journal".into())
    );
    fixture.remove(relative);
    fixture.absent(STORE_UNREADABLE, Mode::Full);
}

#[test]
fn doctor_checks_local_calls_and_its_reset_advice_allows_keyed_calls_again() {
    use crate::journal::call_records::{startup, Begin, CallRecords};

    let fixture = Fixture::new();
    let data_home = &fixture.doctor.data_home;
    let open = CallRecords::open_prepared_in_test;
    let expected = [
        (
            CALL_RECORDS_UNREADABLE,
            "The list of recent actions can't be read, so Fonsos can't repeat a request safely.",
        ),
        (
            CALL_RECORDS_MISSING,
            "The list of recent actions is missing, so Fonsos can't repeat a request safely.",
        ),
    ];
    for (id, summary) in expected {
        assert!(startup::prepare(data_home).is_ok());
        fixture.absent(CALL_RECORDS_UNREADABLE, Mode::Full);
        fixture.absent(CALL_RECORDS_MISSING, Mode::Full);
        if id == CALL_RECORDS_MISSING {
            fixture.remove(CALL_RECORD_PATH);
        } else {
            fixture.write(CALL_RECORD_PATH, b"not a record\n");
        }
        fixture.absent(id, Mode::Quick);
        let report = fixture.only(id, Mode::Full);
        assert_eq!(report.summary(), format!("{summary} If no order, email or form is pending, delete the `calls` folder and run `ck module restart cerebellum`."));
        assert_eq!(report.fix().class(), FixClass::None);
        assert_eq!(
            evidence(&report, "path"),
            &EvidenceValue::Path {
                category: PathCategory::Data,
                path: fixture.path(CALL_RECORD_PATH).display().to_string(),
            }
        );
        assert!(matches!(
            open(startup::prepare(data_home), 0).begin("direct", "reset", "c", 0),
            Begin::Unavailable(_)
        ));

        fs::remove_dir_all(fixture.path("calls")).unwrap();
        assert!(matches!(
            open(startup::prepare(data_home), 0).begin("direct", "reset", "c", 0),
            Begin::Execute(_)
        ));
    }

    fixture.write(
        CALL_RECORD_PATH,
        b"{\"format\":\"call-records\",\"version\":8}\n",
    );
    let newer = fixture.only(FORMAT_NEWER, Mode::Full);
    assert_eq!(
        evidence(&newer, "format"),
        &EvidenceValue::Code("call-records".into())
    );
    fixture.absent(CALL_RECORDS_UNREADABLE, Mode::Full);
    fixture.write(
        CALL_RECORD_PATH,
        b"this program cannot read these records\n",
    );
    fixture.write(
        "calls/format-floor.json",
        br#"{"version":1,"floors":{"call-records":8}}"#,
    );
    fixture.only(FORMAT_NEWER, Mode::Full);
    fixture.absent(CALL_RECORDS_UNREADABLE, Mode::Full);
}

#[test]
fn doctor_findings_do_not_name_the_activity_log_or_its_contents() {
    let fixture = Fixture::new();
    const SITE: &str = "private-site-marker.invalid";
    fixture.write(
        "activity/activity.jsonl",
        format!(r#"{{"do":"note","what":"browser.read_page","where":"https://{SITE}"}}"#),
    );
    fixture.write("activity/activity.1.jsonl", format!("torn line for {SITE}"));

    for mode in [Mode::Quick, Mode::Full] {
        let report = format!("{:?}", fixture.findings(mode));
        assert!(!report.contains("activity"), "{report}");
        assert!(!report.contains(SITE), "{report}");
    }
}

#[cfg(unix)]
#[test]
fn missing_readers_are_reported_independently_and_executables_are_not() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let module = fixture.root.join("ck-cerebellum");
    for (id, file) in [
        (CALENDAR_HELPER_MISSING, "ck-cerebellum-pim"),
        (MAIL_HELPER_MISSING, "ck-cerebellum-fda"),
    ] {
        let found: Vec<_> = reader_findings_at(&module, true)
            .into_iter()
            .filter(|finding| finding.id().as_str() == id)
            .collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].severity(), Severity::Error);
        assert_eq!(found[0].fix().class(), FixClass::None);
        fs::write(fixture.root.join(file), b"fixture").unwrap();
        fs::set_permissions(fixture.root.join(file), fs::Permissions::from_mode(0o700)).unwrap();
        assert!(reader_findings_at(&module, true)
            .iter()
            .all(|finding| finding.id().as_str() != id));
    }
    assert!(reader_findings_at(&module, true).is_empty());
    assert_eq!(reader_findings_at(&module, false).len(), 0);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn open_permissions_are_present_and_absent_without_widening_access() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    fs::create_dir_all(fixture.path("journal")).unwrap();
    fs::set_permissions(fixture.module(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(fixture.path("journal"), fs::Permissions::from_mode(0o700)).unwrap();
    fixture.absent(PERMISSIONS_OPEN, Mode::Quick);
    fs::set_permissions(fixture.module(), fs::Permissions::from_mode(0o755)).unwrap();
    let found = fixture.only(PERMISSIONS_OPEN, Mode::Quick);
    assert_eq!(found.severity(), Severity::Warning);
    assert_eq!(found.fix().class(), FixClass::Safe);
    assert!(!found.fix().needs_stop());
    fs::set_permissions(fixture.module(), fs::Permissions::from_mode(0o700)).unwrap();
    fixture.absent(PERMISSIONS_OPEN, Mode::Quick);

    fixture.write("journal/agent-grants.json", br#"{"version":1,"grants":[]}"#);
    fs::set_permissions(
        fixture.path("journal/agent-grants.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    fixture.only(PERMISSIONS_OPEN, Mode::Quick);
}

#[derive(Debug, PartialEq, Eq)]
struct SnapshotEntry {
    bytes: Option<Vec<u8>>,
    modified: SystemTime,
    #[cfg(unix)]
    mode: u32,
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, SnapshotEntry> {
    fn visit(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, SnapshotEntry>) {
        let metadata = fs::symlink_metadata(path).unwrap();
        out.insert(
            path.strip_prefix(root).unwrap().to_owned(),
            SnapshotEntry {
                bytes: metadata.is_file().then(|| fs::read(path).unwrap()),
                modified: metadata.modified().unwrap(),
                #[cfg(unix)]
                mode: {
                    use std::os::unix::fs::PermissionsExt;
                    metadata.permissions().mode()
                },
            },
        );
        if metadata.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                visit(root, &entry.unwrap().path(), out);
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

#[test]
fn quick_and_full_checks_leave_bytes_mtimes_modes_and_the_entry_set_unchanged() {
    let fixture = Fixture::new();
    fixture.write(
        "journal/format-floor.json",
        br#"{"version":1,"floors":{"agent-grants":1}}"#,
    );
    fixture.write("journal/agent-grants.json", br#"{"version":1,"grants":[]}"#);
    fixture.write(
        "journal/computer_grants.json",
        br#"{"version":2,"records":[]}"#,
    );
    fixture.write("journal/ability-grants.json", br#"{"format":1,"rows":[]}"#);
    fixture.write(
        "private-content/private-content-marks.json",
        br#"{"version":2,"heads":{},"runs":{}}"#,
    );
    fixture.write("journal/agent-grants.json.pending", []);
    fixture.mint_registry();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for relative in [
            "",
            "journal",
            "browser",
            "browser/profiles",
            "private-content",
        ] {
            fs::set_permissions(
                fixture.module().join(relative),
                fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        }
        for relative in [
            "journal/format-floor.json",
            "journal/agent-grants.json",
            "journal/computer_grants.json",
            "journal/ability-grants.json",
            "journal/agent-grants.json.pending",
            "browser/.ck-browser-profile-registry-v1.json",
            "private-content/private-content-marks.json",
        ] {
            fs::set_permissions(fixture.path(relative), fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
    let before = snapshot(&fixture.root);
    let _ = fixture.findings(Mode::Quick);
    let _ = fixture.findings(Mode::Full);
    assert_eq!(snapshot(&fixture.root), before);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn permission_fix_reuses_the_startup_modes_and_refuses_a_stale_plan() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    fixture.write("journal/agent-grants.json", br#"{"version":1,"grants":[]}"#);
    fs::set_permissions(fixture.module(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(
        fixture.path("journal/agent-grants.json"),
        fs::Permissions::from_mode(0o644),
    )
    .unwrap();
    let confirmed = fixture.only(PERMISSIONS_OPEN, Mode::Quick);
    assert_eq!(
        fix(&fixture.doctor, confirmed.clone()),
        Some(FixOutcome::fixed(Vec::new()).unwrap())
    );
    assert_eq!(
        fs::metadata(fixture.module()).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(fixture.path("journal/agent-grants.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    fixture.absent(PERMISSIONS_OPEN, Mode::Quick);
    assert_eq!(
        fix(&fixture.doctor, confirmed),
        Some(FixOutcome::refused(FixRefusal::PlanChanged))
    );
}

/// A moved profile folder is accepted only on the person's approval card, so a
/// doctor apply for that finding is refused before anything is read or written.
/// The second finding carries the risky, needs-stop plan that earlier releases
/// offered for it, as a stale `ck doctor` plan or a hand-made request would.
#[test]
fn a_confirmed_profile_fix_is_refused_and_leaves_the_registry_unchanged() {
    let fixture = Fixture::new();
    fixture.mint_registry();
    fixture.recreate_profile_root();
    let reported = fixture.only(PROFILE_UNIDENTIFIED, Mode::Quick);
    let id = FindingId::new(PROFILE_UNIDENTIFIED).unwrap();
    let earlier_plan = finding(
        PROFILE_UNIDENTIFIED,
        Severity::Warning,
        reported.summary(),
        Code::FonsoBrowserMoved,
        reported.evidence().to_vec(),
        Fix::risky(
            &id,
            true,
            vec!["Accept the moved folder as the agent browser's own profile folder.".into()],
            10_000,
        )
        .unwrap(),
    );
    let provenance = fixture.path("browser/.ck-browser-profile-root-rebinds.jsonl");
    let before = snapshot(&fixture.root);
    for confirmed in [reported.clone(), earlier_plan] {
        assert_eq!(preflight(&confirmed), None);
        assert_eq!(
            fixture.doctor.preflight(&confirmed),
            Err(PreflightError::Failed)
        );
        assert_eq!(fix(&fixture.doctor, confirmed.clone()), None);
        assert_eq!(
            fixture.doctor.fix(confirmed),
            FixOutcome::refused(FixRefusal::PlanChanged)
        );
        assert_eq!(snapshot(&fixture.root), before);
        assert!(!provenance.exists());
        assert_eq!(fixture.only(PROFILE_UNIDENTIFIED, Mode::Quick), reported);
    }
}

#[cfg(unix)]
#[test]
fn a_symlinked_data_tree_is_never_read_outside_the_runner_home() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside");
    fs::create_dir(&outside).unwrap();
    let floor = outside.join("format-floor.json");
    fs::write(&floor, br#"{"version":1,"floors":{"agent-grants":999}}"#).unwrap();
    fs::create_dir_all(fixture.module()).unwrap();
    std::os::unix::fs::symlink(&outside, fixture.path("journal")).unwrap();
    let before = fs::read(&floor).unwrap();
    fixture.absent(FORMAT_NEWER, Mode::Quick);
    assert_eq!(fs::read(&floor).unwrap(), before);
}

/// An app shows the cause in the person's language where others read the summary. So it has to
/// be the same trouble.
#[test]
fn every_finding_names_its_cause() {
    let named: Vec<_> = WORDING
        .iter()
        .map(|wording| {
            let finding = diagnosed(wording.id, Severity::Warning, Vec::new());
            let [cause] = finding.causes() else {
                panic!("{} has one cause", wording.id)
            };
            crate::causes::check(cause).unwrap();
            (wording.id, cause.code.clone())
        })
        .collect();
    let expected = [
        (FORMAT_NEWER, "data_newer"),
        (MAIL_LIMITS_DAMAGED, "mail_limits_damaged"),
        (MAIL_LIMITS_NEWER, "mail_limits_newer"),
        (MAIL_PROGRESS_DAMAGED, "data_unreadable"),
        (MAIL_PROGRESS_NEWER, "data_newer"),
        (GRANTS_PENDING, "permission_change_interrupted"),
        (PROFILE_UNIDENTIFIED, "fonso_browser_moved"),
        (STORE_UNREADABLE, "data_unreadable"),
        (CALL_RECORDS_MISSING, "data_unreadable"),
        (CALL_RECORDS_UNREADABLE, "data_unreadable"),
        (CALENDAR_HELPER_MISSING, "calendar_reader_missing"),
        (MAIL_HELPER_MISSING, "mail_reader_missing"),
        (PERMISSIONS_OPEN, "data_folder_open"),
        (PERMISSIONS_UNTRUSTED, "permission_folder_unsafe"),
        (PERMISSIONS_WERE_OPEN, "permissions_were_open"),
        (MAIL_TEXT_LEFT, "mail_text_may_be_left"),
    ];
    assert_eq!(named, expected.map(|(id, code)| (id, code.to_owned())));
}
