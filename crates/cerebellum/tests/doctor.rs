#![cfg(unix)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use cortexkit_doctor::{runner, FindingId, Mode};
use cortexkit_doctor_conformance::{Adapter, Liveness, Outcome};

#[allow(dead_code)]
mod support;

fn program() -> &'static Path {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(|| {
        let binary = cortexkit_test_support::ckdev_binary(env!("CARGO_BIN_EXE_ck-cerebellum"));
        support::daemon_binary("ckdev-cerebellum-doctor", binary)
    })
}

fn seed_missing(config: &Path) -> io::Result<()> {
    fs::create_dir_all(config.join("cortexkit"))?;
    let path = serde_json::to_string(&config.join("missing-chrome"))?;
    fs::write(
        config.join("cortexkit/cerebellum.jsonc"),
        format!("// Agent browser settings\n{{\"browser\": {{\"executable_path\": {path},}},}}\n"),
    )
}

struct Homes(PathBuf);

impl Homes {
    fn new() -> Self {
        let mut nonce = [0; 16];
        getrandom::getrandom(&mut nonce).unwrap();
        let path = PathBuf::from(format!(
            "/tmp/cerebellum-doctor-homes-{:032x}",
            u128::from_ne_bytes(nonce)
        ));
        cerebellum_core::private_fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Homes {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn doctor_ignores_legacy_browser_path_without_starting_module() {
    let home = Homes::new();
    let config = home.0.join("config");
    let data = home.0.join("data");
    seed_missing(&config).unwrap();
    let user_file = config.join("cortexkit/cerebellum.jsonc");
    let before = fs::read(&user_file).unwrap();
    let output = runner::check(
        program(),
        Mode::Quick,
        &runner::Options::new()
            .with_config_home(&config)
            .with_data_home(&data),
    )
    .unwrap();
    assert!(
        output.findings().is_empty(),
        "doctor must not report a legacy browser path"
    );
    assert_eq!(fs::read(user_file).unwrap(), before);
    assert!(!config.join("missing-chrome").exists());
    assert!(!data.exists(), "doctor created a module data directory");
}

#[test]
fn doctor_manifest_and_usage_do_not_require_homes() {
    let command = |args: &[&str]| {
        let binary = support::daemon_binary("ckdev-cerebellum-doctor", program());
        Command::new(&binary)
            .env_clear()
            .args(args)
            .output()
            .unwrap()
    };
    let manifest = command(&["doctor", "manifest"]);
    assert!(manifest.status.success());
    assert_eq!(manifest.stdout, include_bytes!("../doctor-manifest.json"));
    assert!(manifest.stderr.is_empty());
    let invalid = command(&["doctor", "check", "--manifest"]);
    assert_eq!(invalid.status.code(), Some(2));
    assert!(invalid.stdout.is_empty());
    // `ck doctor` reads exit 2 with empty stdout as an older or refusing
    // helper; stderr carries one line naming the bad argument for a person.
    let stderr = String::from_utf8(invalid.stderr).unwrap();
    assert!(
        stderr.contains("--manifest"),
        "usage error hid the argument: {stderr:?}"
    );
}

struct Cerebellum;

fn finding_id(id: &'static str) -> &'static FindingId {
    static PERMISSIONS: OnceLock<FindingId> = OnceLock::new();
    static PROFILE: OnceLock<FindingId> = OnceLock::new();
    match id {
        "data.permissions_open" => PERMISSIONS.get_or_init(|| FindingId::new(id).unwrap()),
        "profile_folder.not_identified" => PROFILE.get_or_init(|| FindingId::new(id).unwrap()),
        _ => panic!("unknown fixture finding"),
    }
}

fn liveness() -> &'static Liveness {
    static LIVENESS: OnceLock<Liveness> = OnceLock::new();
    LIVENESS.get_or_init(|| {
        Liveness::FlockFile(PathBuf::from(
            "cortexkit/cerebellum/browser/.ck-cerebellum-module.flock",
        ))
    })
}

fn seed_profile_mismatch(data: &Path) {
    use cerebellum::profile::{
        stamped_bind_context, BindFacts, InvocationToken, JournalReservationHandle, PrepareResult,
        ProfileLifecycle, RegistryConfig,
    };
    let module = data.join("cortexkit/cerebellum");
    let root = module.join("browser");
    fs::create_dir_all(&root).unwrap();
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
    let invocation = InvocationToken::for_test("doctor-conformance");
    let reservation = JournalReservationHandle::for_test(&invocation, "doctor-conformance");
    let context = stamped_bind_context(BindFacts {
        principal: "direct:agent".into(),
        conversation_key: "doctor-conformance".into(),
        agent_project_id: "doctor-conformance".into(),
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

    let displaced = module.join("browser-old");
    fs::rename(&root, &displaced).unwrap();
    fs::create_dir(&root).unwrap();
    for entry in fs::read_dir(&displaced).unwrap() {
        let entry = entry.unwrap();
        fs::rename(entry.path(), root.join(entry.file_name())).unwrap();
    }
    fs::remove_dir(displaced).unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&module, fs::Permissions::from_mode(0o755)).unwrap();
}

impl Adapter for Cerebellum {
    fn program(&self) -> &Path {
        program()
    }

    fn seed(&mut self, data: &Path, config: &Path) -> io::Result<()> {
        seed_missing(config)?;
        seed_profile_mismatch(data);
        Ok(())
    }

    fn fixable_id(&self) -> Option<&FindingId> {
        Some(finding_id("data.permissions_open"))
    }

    fn needs_stop_id(&self) -> Option<&FindingId> {
        Some(finding_id("profile_folder.not_identified"))
    }

    fn liveness(&self) -> Option<&Liveness> {
        Some(liveness())
    }

    fn non_prompting(&self) -> bool {
        true
    }
}

#[test]
fn production_doctor_passes_read_only_conformance() {
    let rules = cortexkit_doctor_conformance::run(&mut Cerebellum);
    let mut passed = Vec::new();
    let mut skipped = Vec::new();
    for rule in rules {
        match rule.outcome {
            Outcome::Passed => passed.push(rule.name),
            Outcome::Skipped { .. } => skipped.push(rule.name),
            outcome => panic!("{}: {outcome:?}", rule.name),
        }
    }
    passed.sort_unstable();
    skipped.sort_unstable();
    assert_eq!(
        passed,
        [
            "check.full",
            "check.read_only",
            "cli.help",
            "fix.module_running",
            "fix.no_change_on_refusal",
            "fix.no_terminal",
            "fix.stale_digest",
            "manifest.digest",
            "manifest.valid",
            "output.valid"
        ]
    );
    // No full-only finding has an automatic fix: deep journal damage is restored
    // from backup rather than rewritten by the doctor.
    assert_eq!(skipped, ["fix.full_recheck"]);
}
