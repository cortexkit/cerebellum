use super::*;
use crate::{
    browser_choice::{BrowserChoice, BrowserProduct, PlaneInputs},
    settings::{config_apply, config_declaration, StartupSettings},
    HealthState, JournalPersistence, Planes,
};
use serde_json::json;
use std::{fs, path::PathBuf, sync::Arc};
use subc_client_rs::config::{LayerValue, Schema, ValidationContext};
use subc_protocol::config::{ConfigStatus, ConfigView, Layer};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ck-doctor-mode-{:016x}", u64::from_le_bytes(nonce)));
        cerebellum_core::private_fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn doctor(&self) -> Doctor {
        let doctor = Doctor::new(&self.0.join("config"), &self.0.join("data"));
        fs::create_dir_all(doctor.config_path.parent().unwrap()).unwrap();
        doctor
    }

    fn writable_install(&self) -> PathBuf {
        let local = self.0.join("local-app-data");
        let application = local.join(r"Google\Chrome\Application");
        fs::create_dir_all(&application).unwrap();
        // Writability inspection needs a native PE header, not an executable program.
        let mut image = [0_u8; 70];
        image[..2].copy_from_slice(b"MZ");
        image[60] = 64;
        image[64..68].copy_from_slice(b"PE\0\0");
        image[68..].copy_from_slice(
            &cerebellum_windows::identity::native_pe_machine()
                .unwrap()
                .to_le_bytes(),
        );
        fs::write(application.join("chrome.exe"), image).unwrap();
        local
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn windows_doctor_uses_pending_user_mode_without_changing_the_applied_choice() {
    let scratch = Scratch::new();
    let doctor = scratch.doctor();
    let install = scratch.writable_install();
    let schema = Schema::new(config_declaration(&doctor.config_path).unwrap().schema).unwrap();
    let view = |generation, status, value| {
        let tuple = schema
            .review_tuple(
                &[LayerValue::new(Layer::User, value)],
                &ValidationContext::default(),
            )
            .unwrap();
        ConfigView::new(generation, tuple.effective, tuple.sources, vec![], status)
    };

    for (running, edit, expected_running) in [
        ("off", Some("automatic"), BrowserChoice::Disabled),
        (
            "automatic",
            Some("off"),
            BrowserChoice::Automatic {
                product: BrowserProduct::ChromeStable,
            },
        ),
        (
            "automatic",
            None,
            BrowserChoice::Automatic {
                product: BrowserProduct::ChromeStable,
            },
        ),
    ] {
        let applied = view(1, ConfigStatus::Active, json!({"browser":{"mode":running}}));
        let startup = StartupSettings::from_view(&applied).unwrap();
        let planes = Planes::with_browser_state_impl(
            Arc::new(HealthState::new()),
            JournalPersistence::Isolated,
            None,
            None,
            PlaneInputs::new(startup.browser, true),
        );
        assert_eq!(planes.browser_choice, expected_running);

        let raw = match edit {
            Some(mode) => json!({"browser":{"mode":mode}}),
            None => json!({}),
        };
        let text = raw.to_string();
        let pending = view(2, ConfigStatus::Pending, raw);
        let live = config_apply(&pending).unwrap();
        if let Ok(computer) = &planes.computer {
            computer.apply_live_settings(live.app_use_settings());
        }
        *planes.approvals.write().unwrap() = live.approvals;

        fs::write(&doctor.config_path, &text).unwrap();
        let findings = doctor
            .check_with_roots(|| {
                assert_eq!(
                    edit,
                    Some("automatic"),
                    "disabled mode read the install roots"
                );
                DiscoveryRoots::new(None, None, Some(install.clone()))
            })
            .unwrap();
        if edit == Some("automatic") {
            assert_eq!(findings.len(), 1);
            assert_eq!(findings[0].id().as_str(), "browser.install_writable");
        } else {
            assert!(findings.is_empty());
        }
        assert_eq!(planes.browser_choice, expected_running);
        assert_eq!(fs::read_to_string(&doctor.config_path).unwrap(), text);
        assert!(!doctor.data_home.exists());
    }
}

#[test]
fn windows_doctor_warns_when_install_writability_cannot_be_determined() {
    use cerebellum_windows::writability::InstallFixtureAcl;
    use cortexkit_doctor::{FixClass, Severity};

    let scratch = Scratch::new();
    let doctor = scratch.doctor();
    let install = scratch.writable_install();
    let application = install.join(r"Google\Chrome\Application");
    let image = application.join("chrome.exe");
    let config = br#"{"browser":{"mode":"automatic"}}"#;
    fs::write(&doctor.config_path, config).unwrap();
    let image_bytes = fs::read(&image).unwrap();

    let check = |expected_id, expected_summary| {
        let findings = doctor
            .check_with_roots(|| DiscoveryRoots::new(None, None, Some(install.clone())))
            .unwrap();
        let [finding] = findings.as_slice() else {
            panic!("expected one install finding, got {findings:?}");
        };
        assert_eq!(finding.id().as_str(), expected_id);
        assert_eq!(finding.summary(), expected_summary);
        assert_eq!(finding.severity(), Severity::Warning);
        assert_eq!(finding.fix().class(), FixClass::None);
        assert!(finding.evidence().is_empty());
        assert_eq!(fs::read(&doctor.config_path).unwrap(), config);
        assert_eq!(fs::read(&image).unwrap(), image_bytes);
        assert_eq!(fs::read_dir(&application).unwrap().count(), 1);
        assert!(!doctor.data_home.exists());
    };
    check(
        "browser.install_writable",
        "Chrome is installed in a folder that programs running as you can change. The Chrome program file is checked, but other files it loads from that folder are not.",
    );

    // Take both cleanup handles before restricting access. Once the install
    // directory is read-only, the synthetic image lacks the version information
    // needed to determine whether its version directory is writable.
    let directory_acl = InstallFixtureAcl::open(&application).unwrap();
    let file_acl = InstallFixtureAcl::open(&image).unwrap();
    directory_acl.read_execute().unwrap();
    file_acl.read_execute().unwrap();
    check(
        "browser.install_writability_unknown",
        "Couldn't check whether programs running as you can change your Chrome install.",
    );
}

#[test]
fn windows_doctor_reports_no_missing_browser_but_keeps_teardown_errors() {
    let scratch = Scratch::new();
    let doctor = scratch.doctor();
    fs::write(&doctor.config_path, br#"{"browser":{"mode":"automatic"}}"#).unwrap();
    let roots = || DiscoveryRoots::new(None, None, Some(scratch.0.clone()));
    assert!(doctor.check_with_roots(roots).unwrap().is_empty());

    let journal = launch_journal_dir(&doctor.data_home).join(LAUNCH_JOURNAL_FILE_NAME);
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    fs::write(&journal, b"invalid journal").unwrap();
    fs::write(&doctor.config_path, b"invalid user config").unwrap();
    assert_eq!(
        doctor
            .check_with_roots(|| panic!("invalid config read the install roots"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(fs::read(&journal).unwrap(), b"invalid journal");
}

#[test]
fn windows_doctor_reads_the_user_config_under_a_plain_config_home() {
    let scratch = Scratch::new();
    // `Scratch::new` canonicalizes to a `\\?\` path, and joining onto one
    // rewrites `/` as `\`. Production config homes are plain `C:\...` paths,
    // where a `/` kept inside one name makes the no-follow reader refuse it.
    let plain = PathBuf::from(scratch.0.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let doctor = Doctor::new(&plain.join("config"), &plain.join("data"));
    fs::create_dir_all(doctor.config_path.parent().unwrap()).unwrap();
    fs::write(&doctor.config_path, br#"{"browser":{"mode":"automatic"}}"#).unwrap();
    assert!(automatic_in_user_config(&doctor.config_path));
}
