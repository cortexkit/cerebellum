#![cfg(all(windows, windows_agent_browser_reviewed))]

use cerebellum::browser_launch::{
    AuthorizedLaunchIntent, DurableLaunchJournal, LaunchJournalPort, VerifiedLaunchVector,
};
use cerebellum::browser_launch_service::launch_journal_config;
use cerebellum::profile_custody::{
    current_supervisor_generation, ProfileCustodyAcquisition, ProfileCustodyKey,
    ProfileCustodyLocks,
};
use cerebellum::windows_launch::writability::{inspect_install, InstallWritability};
use cerebellum_core::journal::FilesystemJournalStorage;
use cerebellum_windows::identity::HeldExecutable;
use cerebellum_windows::profile_fs::{path_order, HeldRoot, OpenError};
use cerebellum_windows::spawn::capture_command;
use cortexkit_doctor::{CheckOutput, FixClass, Severity};
use std::collections::BTreeMap;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

#[allow(dead_code)]
mod support;

const PRODUCER_ROOT: &str = "CK_TEST_WINDOWS_DOCTOR_PRODUCER_ROOT";
type ExpectedFinding = (&'static str, &'static str);
const WRITABLE: ExpectedFinding = (
    "browser.install_writable",
    "Chrome is installed in a folder that programs running as you can change. The Chrome program file is checked, but other files it loads from that folder are not.",
);
const UNKNOWN: ExpectedFinding = (
    "browser.install_writability_unknown",
    "Couldn't check whether programs running as you can change your Chrome install.",
);
const PENDING: ExpectedFinding = (
    "browser.teardown_pending",
    "A Chrome window started for your Fonsos may still be open. Close it, or restart Browser and Computer Use with `ck module restart cerebellum`.",
);

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ck-doctor-{:016x}", u64::from_le_bytes(nonce)));
        cerebellum_core::private_fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("data")).unwrap();
        Self(root)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn doctor(home: &Path, args: &[&str]) -> Output {
    let binary = support::daemon_binary(
        "ckdev-cerebellum-doctor",
        cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum")),
    );
    let mut command = Command::new(&binary);
    // Only the child receives these roots; none resolve to the runner's
    // stores. Discovery must ignore the three folder variables: it reads the
    // shell's known folders, so the runner's Program Files Chrome stays visible.
    command
        .env_clear()
        .envs(std::env::var_os("SystemRoot").map(|value| ("SystemRoot", value)))
        .arg("doctor")
        .args(args)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("ProgramFiles", home.join("program-files"))
        .env("ProgramFiles(x86)", home.join("program-files-x86"))
        .env("LOCALAPPDATA", home.join("local-appdata"));
    capture_command(&mut command).unwrap()
}

/// How this process's token reads the Program Files Chrome that the Windows
/// browser workflow installs. The doctor child inherits this token.
fn machine_install() -> InstallWritability {
    let [program_files, ..] = cerebellum_windows::program_files_and_local_app_data_directories();
    let chrome = program_files
        .expect("read the Program Files known folder")
        .join(r"Google\Chrome\Application\chrome.exe");
    let held = HeldExecutable::open(&chrome)
        .unwrap_or_else(|error| panic!("the workflow installs Chrome at {chrome:?}: {error:?}"));
    inspect_install(&held)
}

fn check(home: &Path, expected: &[ExpectedFinding]) {
    let out = doctor(home, &["check", "--json"]);
    assert!(out.status.success(), "{out:?}");
    assert!(out.stderr.is_empty(), "{out:?}");
    let checked = CheckOutput::decode(&out.stdout).unwrap();
    let mut findings = Vec::new();
    for finding in checked.findings() {
        assert_eq!(finding.fix().class(), FixClass::None);
        assert_eq!(finding.severity(), Severity::Warning);
        assert!(finding.evidence().is_empty());
        findings.push((finding.id().as_str(), finding.summary()));
    }
    findings.sort_unstable();
    // Findings carry no evidence, so show the whole reply on a mismatch.
    assert_eq!(
        findings,
        expected,
        "doctor stdout: {}\nmachine install for this token: {:?}",
        String::from_utf8_lossy(&out.stdout),
        machine_install()
    );
}

fn snapshot(path: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            entries.extend(snapshot(&path));
            entries.insert(path, None);
        } else {
            entries.insert(path.clone(), Some(fs::read(path).unwrap()));
        }
    }
    entries
}

#[test]
#[ignore = "helper: records a fixture reservation in a child of the Windows doctor test"]
fn windows_doctor_producer() {
    let home = PathBuf::from(std::env::var_os(PRODUCER_ROOT).expect("parent fixture root"));
    let data = home.join("data");
    let lifecycle = cerebellum::windows_launch::data_root::open_at_data_home(&data)
        .unwrap()
        .unwrap();
    let root = lifecycle.registry().root().canonical_path();
    let mut locks = ProfileCustodyLocks::open_filesystem(root).unwrap();
    let holder = locks.mint_holder().unwrap();
    let mut intent: AuthorizedLaunchIntent =
        serde_json::from_str(include_str!("fixtures/launch-intent-v4.json")).unwrap();
    let key = ProfileCustodyKey::durable(&intent.route.agent_project_id);
    let ProfileCustodyAcquisition::Acquired(mut claim) = locks.acquire(key, holder).unwrap() else {
        panic!("new fixture profile was already held");
    };
    let held = HeldRoot::open(root, false, |expected, actual| {
        (path_order(expected, actual) == Some(std::cmp::Ordering::Equal))
            .then_some(())
            .ok_or(OpenError::Unstable)
    })
    .unwrap();
    let profile = held.create_profile(Path::new("fixture-profile")).unwrap();
    locks
        .bind_profile_directory(&mut claim, profile.path())
        .unwrap();

    let exe = home.join("local-appdata/Google/Chrome/Application/chrome.exe");
    intent.format_version = "ck-browser-launch-attestation/v6".into();
    intent.holder_id = claim.holder_id().as_str().into();
    intent.supervisor_generation = Some(current_supervisor_generation().unwrap());
    intent.profile.canonical_profile_path = profile
        .path()
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    intent.launch_vector = VerifiedLaunchVector::new(&exe, &[], &[]);
    intent.launch_vector.lp_command_line = Some(intent.launch_vector.executable.clone());

    let storage = FilesystemJournalStorage::prepare(
        data.join("cortexkit/cerebellum/journal/browser-launch.json"),
    )
    .unwrap();
    let mut journal = DurableLaunchJournal::open(launch_journal_config(), storage).unwrap();
    journal.record_intent(&intent).unwrap();
    check(&home, &[]);
    // Exit with the real durable reservation still held. No recovery is run here.
}

/// The Windows browser workflow installs Chrome under Program Files. Only
/// Automatic should inspect that install; teardown must be checked regardless.
#[test]
fn windows_doctor_rechecks_install_and_reports_pending_without_writing() {
    let home = Home::new();
    let machine = machine_install();
    let config = home.0.join("config/cortexkit/cerebellum.jsonc");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, br#"{"browser":{"mode":"off"}}"#).unwrap();

    let binary = cortexkit_test_support::ckdev_binary(std::env::current_exe().unwrap());
    let mut command = Command::new(&binary);
    command
        .env_clear()
        .envs(std::env::var_os("SystemRoot").map(|value| ("SystemRoot", value)))
        .args(["--exact", "windows_doctor_producer", "--ignored"])
        .env(PRODUCER_ROOT, &home.0)
        .env("XDG_DATA_HOME", home.0.join("data"));
    let out = capture_command(&mut command).unwrap();
    assert!(out.status.success(), "{out:?}");
    let data = home.0.join("data");
    let before = snapshot(&data);
    assert!(before
        .keys()
        .any(|path| path.ends_with("browser-launch.json")));
    assert!(before
        .keys()
        .any(|path| path.ends_with("custody-events.jsonl")));
    for text in [
        r#"{"browser":{"mode":"off"}}"#,
        r#"{"browser":{}}"#,
        r#"{"browser":{"executable_path":""}}"#,
        r#"{"browser": [}"#,
        r#"{"browser":[]}"#,
        r#"{"browser":{"mode":"auto"}}"#,
    ] {
        fs::write(&config, text).unwrap();
        check(&home.0, &[PENDING]);
        assert_eq!(fs::read(&config).unwrap(), text.as_bytes());
        assert_eq!(snapshot(&data), before);
    }

    // Automatic uses the Program Files known folder even with an empty legacy path.
    let automatic = br#"{"browser":{"mode":"automatic","executable_path":""}}"#;
    fs::write(&config, automatic).unwrap();
    let mut expected = match machine {
        InstallWritability::Writable => vec![WRITABLE],
        InstallWritability::Unknown => vec![UNKNOWN],
        InstallWritability::NotWritable => vec![],
    };
    expected.push(PENDING);
    expected.sort_unstable();
    check(&home.0, &expected);
    assert_eq!(fs::read(&config).unwrap(), automatic);
    assert_eq!(snapshot(&data), before);

    fs::remove_file(&config).unwrap();
    check(&home.0, &[PENDING]);
    // A directory in place of the user file also must not mask teardown.
    fs::create_dir(&config).unwrap();
    check(&home.0, &[PENDING]);
    assert_eq!(snapshot(&data), before);

    let manifest = doctor(&home.0, &["manifest"]);
    assert!(manifest.status.success(), "{manifest:?}");
    assert_eq!(manifest.stdout, include_bytes!("../doctor-manifest.json"));
}
