use super::*;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::os::windows::ffi::OsStrExt;

use cerebellum_core::identity::{ProfileDisposition, SessionKind};
use cerebellum_core::journal::{FilesystemJournalStorage, InMemoryJournalStorage};
use cerebellum_windows::profile_fs::{HeldRoot, OpenError};
use cerebellum_windows::spawn::read_command_line_arguments;

use crate::browser_config::short_test_browser_config;
use crate::browser_launch::{
    AuthorizedLaunchIntent, DurableLaunchJournal, LaunchGenerationRecord, LaunchProfile,
    LAUNCH_JOURNAL_FILE_NAME,
};
use crate::browser_launch_service::ProductionLaunchService;
use crate::browser_launch_shared::launch_journal_config;
use crate::launch_recovery::ClearRefusal;
use crate::profile_custody::current_supervisor_generation;
use crate::windows_launch::discovery::DiscoveryRoots;

mod teardown;

struct TestHome(PathBuf);

impl TestHome {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::getrandom(&mut nonce).unwrap();
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ck launch ä {:016x}", u64::from_le_bytes(nonce)));
        cerebellum_core::private_fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestHome {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn journal_path(home: &Path) -> PathBuf {
    home.join("cortexkit")
        .join("cerebellum")
        .join("journal")
        .join(LAUNCH_JOURNAL_FILE_NAME)
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(path: &Path, result: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                result.insert(path.clone(), None);
                walk(&path, result);
            } else {
                result.insert(path.clone(), Some(fs::read(path).unwrap()));
            }
        }
    }
    let mut result = BTreeMap::new();
    walk(root, &mut result);
    result
}

#[test]
fn windows_launch_fixture_does_not_fall_back_from_an_invalid_root() {
    let absent = TestHome::new();
    let absent = absent.0.join("absent");
    assert!(ProductionLaunchService::open_test_root(
        short_test_browser_config(),
        &absent,
        DiscoveryRoots::new(None, None, None),
        Vec::new(),
    )
    .is_err());
    assert!(!absent.exists());
}

#[test]
fn windows_launch_refuses_profile_directory_different_from_journalled_profile() {
    let canonical = Path::new(r"\\?\C:\fixture path\ä");
    let stripped = Path::new(r"C:\fixture path\ä");
    assert!(check_profile_directory(canonical, stripped).is_ok());
    assert!(check_profile_directory(canonical, Path::new(r"C:\fixture path\other")).is_err());
    assert!(check_profile_directory(canonical, canonical).is_err());
    assert!(check_profile_directory(stripped, stripped).is_err());
}

fn installed_chrome() -> PathBuf {
    std::env::var_os("CK_WINDOWS_BROWSER_CHROME")
        .expect("installed Chrome fixture")
        .into()
}

type PreparedReal = (
    PreparedWindowsLaunch,
    HeldRoot,
    cerebellum_windows::profile_fs::HeldProfile,
);

fn prepare_real(root: &TestHome) -> PreparedReal {
    prepare_real_image(root, installed_chrome())
}

fn prepare_real_image(root: &TestHome, image: PathBuf) -> PreparedReal {
    let mut config = short_test_browser_config();
    config.executable_path = Some(image);
    let service = ProductionLaunchService::open_test_root(
        config,
        &root.0,
        DiscoveryRoots::new(None, None, None),
        std::env::var_os("SystemRoot")
            .map(|value| ("SystemRoot".into(), value))
            .into_iter()
            .chain([("CK_LAUNCH_SECRET".into(), "not-for-chrome".into())])
            .collect(),
    )
    .unwrap();
    let executable = service.prepare_executable().unwrap();
    let held_root = HeldRoot::open(&root.0, false, |expected, actual| {
        if expected.eq_ignore_ascii_case(actual) {
            Ok(())
        } else {
            Err(OpenError::Unstable)
        }
    })
    .unwrap();
    let profile = held_root
        .create_profile(Path::new("browser profile"))
        .unwrap();
    let forms = checked_path_forms(profile.path().as_os_str()).unwrap();
    let prepared = service
        .prepare_barred(
            executable,
            ProfileLaunchInput {
                route: LaunchRouteIdentity {
                    principal: "fixture".into(),
                    conversation_key: "fixture-conversation".into(),
                    agent_project_id: "fixture-project".into(),
                    session_kind: SessionKind::Primary,
                },
                profile: LaunchProfileIdentity {
                    profile_uuid: "fixture-profile".into(),
                    canonical_profile_path: Vec::new(),
                    disposition: LaunchProfile::Registry(ProfileDisposition::Durable),
                },
                canonical_directory: profile.path().to_path_buf(),
                profile_directory: PathBuf::from(forms.spawn()),
                attempt_id: "fixture-attempt".into(),
                holder_id: "fixture-holder".into(),
                supervisor: current_supervisor_generation().unwrap(),
            },
        )
        .unwrap();
    (prepared, held_root, profile)
}

fn bytes(arg: &std::ffi::OsStr) -> Vec<u8> {
    arg.encode_wide().flat_map(u16::to_le_bytes).collect()
}

#[test]
fn windows_image_record_without_a_bypass_keeps_its_earlier_encoding() {
    let record = WindowsVerifiedExecutable {
        canonical_image_path: PathBuf::from(r"C:\Chrome\chrome.exe"),
        publisher: "Google LLC".into(),
        root_certificate_sha256: [1; 32],
        image_sha256: [2; 32],
        volume_serial_number: 3,
        file_id: [4; 16],
        revocation_checked: true,
        token_elevated: false,
        skipped_candidates: Vec::new(),
        install_writable_by_user: Some(false),
        machine_install_bypassed: false,
    };
    let array = |value: &str, len| vec![value; len].join(",");
    // The encoding launch records had before the bypass fact existed.
    let earlier = format!(
        r#"{{"canonical_image_path":"C:\\Chrome\\chrome.exe","publisher":"Google LLC","root_certificate_sha256":[{}],"image_sha256":[{}],"volume_serial_number":3,"file_id":[{}],"revocation_checked":true,"token_elevated":false,"skipped_candidates":[],"install_writable_by_user":false}}"#,
        array("1", 32),
        array("2", 32),
        array("4", 16),
    );
    assert_eq!(serde_json::to_string(&record).unwrap(), earlier);
    assert_eq!(
        serde_json::from_str::<WindowsVerifiedExecutable>(&earlier).unwrap(),
        record
    );
    let bypassed = WindowsVerifiedExecutable {
        machine_install_bypassed: true,
        ..record
    };
    let encoded = serde_json::to_string(&bypassed).unwrap();
    assert_eq!(
        encoded,
        format!(
            "{},\"machine_install_bypassed\":true}}",
            &earlier[..earlier.len() - 1]
        )
    );
    assert_eq!(
        serde_json::from_str::<WindowsVerifiedExecutable>(&encoded).unwrap(),
        bypassed
    );
}

fn check_barred_vector(headful: bool) {
    assert_eq!(
        crate::test_browser::windows_headful_ci(),
        headful,
        "only the CI headful phase may enable CK_WINDOWS_BROWSER_HEADFUL_CI"
    );
    let root = TestHome::new();
    let (prepared, _held, profile) = prepare_real(&root);
    assert_eq!(prepared.launcher.headful_ci, headful);
    let quarantined: Vec<_> = prepared
        .launcher
        .quarantined
        .iter()
        .map(OsString::from)
        .collect();
    let prepared_pair = prepared
        .launcher
        .prepared
        .as_ref()
        .unwrap()
        .pipe
        .handle_argument();
    let profile_forms = checked_path_forms(profile.path().as_os_str()).unwrap();
    let working_dir = Path::new(profile_forms.spawn());
    let mut production = browser_launch_arguments(working_dir, &working_dir.join("crash-dumps"));
    production.push(prepared_pair);
    if !headful {
        production.push("--headless=new".into());
    }
    assert_eq!(quarantined, production);
    let storage = FilesystemJournalStorage::new(journal_path(&root.0));
    let mut journal = DurableLaunchJournal::open(launch_journal_config(), storage.clone()).unwrap();
    let (barred, attestation) = prepared.commit_barred(&mut journal).unwrap();
    assert_eq!(barred.process.wait(0).unwrap(), None);
    assert_eq!(
        barred.process.token_integrity_and_administrators().unwrap(),
        (0x2000, false)
    );
    barred.terminate_and_reap().unwrap();
    drop(journal);
    let journal = DurableLaunchJournal::open(launch_journal_config(), storage).unwrap();
    let audit = journal.read_attempt(1).unwrap();
    let intent: AuthorizedLaunchIntent = serde_json::from_slice(&audit.descriptor_bytes).unwrap();
    let generation: LaunchGenerationRecord = serde_json::from_slice(
        &audit
            .attachment_slots
            .iter()
            .find(|slot| slot.slot == "browser.launch.generation")
            .unwrap()
            .opaque_bytes,
    )
    .unwrap();
    let persisted: LaunchAttestationRecord = serde_json::from_slice(
        &audit
            .attachment_slots
            .iter()
            .find(|slot| slot.slot == "browser.launch.attestation")
            .unwrap()
            .opaque_bytes,
    )
    .unwrap();
    assert_eq!(generation.intent, intent);
    assert_eq!(persisted.generation, generation);
    assert_eq!(persisted, attestation);
    assert_eq!(
        intent.profile.canonical_profile_path,
        bytes(profile.path().as_os_str())
    );
    assert_eq!(
        intent.launch_vector.arguments,
        quarantined.iter().map(|arg| bytes(arg)).collect::<Vec<_>>()
    );
    let line = intent.launch_vector.lp_command_line.unwrap();
    let (pairs, remainder) = line.as_chunks::<2>();
    assert!(remainder.is_empty());
    let line = pairs
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect::<Vec<_>>();
    let parsed = read_command_line_arguments(&line).unwrap();
    let VerifiedExecutableIdentity::WindowsImage(identity) = intent.verified_executable_identity
    else {
        panic!("expected a Windows image")
    };
    let image = checked_path_forms(identity.canonical_image_path.as_os_str()).unwrap();
    assert_eq!(
        intent.launch_vector.executable,
        bytes(identity.canonical_image_path.as_os_str())
    );
    assert_eq!(parsed[0], image.spawn());
    assert_eq!(parsed[1..], quarantined);
    assert_eq!(
        intent.launch_vector.environment,
        vec![(
            bytes(std::ffi::OsStr::new("SystemRoot")),
            bytes(&std::env::var_os("SystemRoot").expect("Windows fixture must have SystemRoot")),
        )]
    );
}

#[test]
#[ignore = "ci: requires installed native Chrome; creates a suspended process without resuming it"]
fn windows_browser_real_barred_vector_is_quarantined_and_journalled_byte_for_byte() {
    check_barred_vector(false);
}

#[test]
#[ignore = "ci: requires the CI headful gate and native Chrome; never resumes the child"]
fn windows_browser_headful_barred_launch_preserves_the_production_vector() {
    check_barred_vector(true);
}

#[test]
#[ignore = "ci: requires installed native Chrome; creates a suspended process without resuming it"]
fn windows_browser_real_barred_image_mismatch_refuses_before_attestation() {
    let root = TestHome::new();
    let (mut prepared, _held, _profile) = prepare_real(&root);
    let unrelated = File::create(root.0.join("not-the-image")).unwrap();
    let wrong_id = cerebellum_windows::file_identity(&unrelated).unwrap();
    prepared
        .launcher
        .prepared
        .as_mut()
        .unwrap()
        .executable
        .image_id = wrong_id;
    let VerifiedExecutableIdentity::WindowsImage(expected) =
        &mut prepared.request.verified_executable_identity
    else {
        panic!("Windows fixture must have a Windows image identity");
    };
    // Keep the journal claim in agreement with the held claim. Only a fresh
    // read of the child's actual image should detect the different file ID.
    expected.volume_serial_number = wrong_id.volume_serial_number();
    expected.file_id = wrong_id.file_id();
    let mut journal =
        DurableLaunchJournal::open(launch_journal_config(), InMemoryJournalStorage::new()).unwrap();
    assert!(matches!(
        prepared.commit_barred(&mut journal),
        Err(AttestedLaunchError::ImageAttestationFailed { .. })
    ));
    assert!(journal.read_attempt(1).unwrap().attachment_slots.is_empty());
}

#[test]
#[ignore = "ci: requires installed native Chrome; creates a suspended process without resuming it"]
fn windows_browser_real_barred_image_through_a_hard_link_refuses_before_attestation() {
    // A test-owned copy of signed Chrome's whole Application folder, and a
    // hard link to its chrome.exe beside it: the same file id under a
    // different path, as a planted name for the same image gives. The link
    // sits in the same folder so the version manifest and version folder that
    // chrome.exe's side-by-side manifest names are found for both names;
    // without them CreateProcessW itself fails before any image check.
    fn copy_tree(source: &Path, destination: &Path) {
        fs::create_dir_all(destination).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let target = destination.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    let images = TestHome::new();
    let application = images.0.join("Application");
    copy_tree(installed_chrome().parent().unwrap(), &application);
    let original = application.join("chrome.exe");
    let link = application.join("linked-chrome.exe");
    fs::hard_link(&original, &link).unwrap();
    let (root, other_root) = (TestHome::new(), TestHome::new());
    let (mut through_link, _held, _profile) = prepare_real_image(&root, link);
    let (mut held_original, _other_held, _other_profile) =
        prepare_real_image(&other_root, original);
    // Spawn through the link while the launch holds and compares against the
    // original name. Everything the file id check sees still agrees.
    std::mem::swap(
        &mut through_link.launcher.prepared.as_mut().unwrap().executable,
        &mut held_original.launcher.prepared.as_mut().unwrap().executable,
    );
    let executable = &through_link.launcher.prepared.as_ref().unwrap().executable;
    let VerifiedExecutableIdentity::WindowsImage(claim) =
        &through_link.request.verified_executable_identity
    else {
        panic!("Windows fixture must have a Windows image identity");
    };
    assert_eq!(executable.image_id.file_id(), claim.file_id);
    assert_eq!(
        executable.image_id.volume_serial_number(),
        claim.volume_serial_number
    );
    // Both NT paths the comparison sees on the held side: the name the
    // launch holds, and the name the process is created through.
    let held_path = executable.held.read_native_image_path();
    let link_path = held_original
        .launcher
        .prepared
        .as_ref()
        .unwrap()
        .executable
        .held
        .read_native_image_path();
    let mut journal =
        DurableLaunchJournal::open(launch_journal_config(), InMemoryJournalStorage::new()).unwrap();
    match through_link.commit_barred(&mut journal) {
        Err(AttestedLaunchError::ImageAttestationFailed { .. }) => {}
        Err(other) => panic!(
            "expected ImageAttestationFailed, got {other:?}; spawn error {:?}; held {held_path:?}; link {link_path:?}",
            LAST_SPAWN_ERROR.take()
        ),
        Ok((barred, _)) => {
            let reading = cerebellum_windows::identity::read_process_image(
                barred.process.process().as_handle(),
            );
            let reaped = barred.terminate_and_reap();
            panic!(
                "the launch committed; process image {reading:?}; held {held_path:?}; \
                 link {link_path:?}; reap {reaped:?}"
            );
        }
    }
    assert!(journal.read_attempt(1).unwrap().attachment_slots.is_empty());
}

#[test]
fn windows_launch_startup_recovers_only_the_exact_dead_holder() {
    use crate::browser_launch::{
        ExecutableIdentityCheckpoints, LaunchGenerationRecord, VerifiedLaunchVector,
        WindowsRecoveryBasis,
    };
    use crate::browser_launch_service::STARTUP_RECOVERIES;
    use crate::profile_custody::{
        FilesystemProfileCustodyJournal, KernelSupervisorLiveness, ProfileCustodyAcquisition,
        ProfileCustodyKey, ProfileCustodyLocks,
    };

    let home = TestHome::new();
    let lifecycle = crate::windows_launch::data_root::open_at_data_home(&home.0)
        .unwrap()
        .unwrap();
    let root = lifecycle.registry().root().canonical_path();
    let custody_root = root.join(".ck-browser-profile-custody");
    let journal_path = journal_path(&home.0);
    let mut journal = DurableLaunchJournal::open(
        launch_journal_config(),
        FilesystemJournalStorage::prepare(&journal_path).unwrap(),
    )
    .unwrap();
    let current = current_supervisor_generation().unwrap();
    let dead = SupervisorGeneration::from_windows_filetime(current.pid, current.start_time + 1);
    let owner = |generation| {
        ProfileCustodyLocks::open(
            root,
            generation,
            FilesystemProfileCustodyJournal::open(&custody_root).unwrap(),
            KernelSupervisorLiveness,
        )
        .unwrap()
    };
    let (_helper, helper_pid) = teardown::start_helper(&home.0, "orphan-control");
    let helper = cerebellum_windows::retain_process_handle_for_image(helper_pid).unwrap();
    let ProcessStartTime::Started(helper_ticks) = helper.creation_time() else {
        panic!("the helper generation must be readable");
    };
    let helper_image =
        cerebellum_windows::identity::read_process_image_identity(helper.as_handle())
            .expect("the helper image must be readable");
    let mut wrong_file_id = helper_image.file_id();
    wrong_file_id[0] ^= 1;

    let mut record = |generation, name: &str, process_generation| {
        let mut owner = owner(generation);
        let key = ProfileCustodyKey::durable(name);
        let holder = owner.mint_holder().unwrap();
        let ProfileCustodyAcquisition::Acquired(mut claim) =
            owner.acquire(key, holder.clone()).unwrap()
        else {
            panic!("new profile must be available")
        };
        let profile = root.join(name);
        fs::create_dir(&profile).unwrap();
        owner.bind_profile_directory(&mut claim, &profile).unwrap();
        let image = PathBuf::from(r"\\?\C:\fixture\chrome.exe");
        let mut vector = VerifiedLaunchVector::new(&image, &[], &[]);
        vector.lp_command_line = Some(bytes(std::ffi::OsStr::new(r"C:\fixture\chrome.exe")));
        let intent = AuthorizedLaunchIntent {
            format_version: "ck-browser-launch-attestation/v6".into(),
            launch_attempt_id: format!("attempt-{name}"),
            holder_id: holder.as_str().into(),
            route: LaunchRouteIdentity {
                principal: "fixture".into(),
                conversation_key: name.into(),
                agent_project_id: name.into(),
                session_kind: SessionKind::Primary,
            },
            profile: LaunchProfileIdentity {
                profile_uuid: name.into(),
                canonical_profile_path: bytes(claim.profile_directory().unwrap().as_os_str()),
                disposition: LaunchProfile::Registry(ProfileDisposition::Durable),
            },
            verified_executable_identity: VerifiedExecutableIdentity::WindowsImage(
                WindowsVerifiedExecutable {
                    canonical_image_path: image,
                    publisher: "Google LLC".into(),
                    root_certificate_sha256: [1; 32],
                    image_sha256: [2; 32],
                    volume_serial_number: helper_image.volume_serial_number(),
                    file_id: wrong_file_id,
                    revocation_checked: true,
                    token_elevated: false,
                    skipped_candidates: Vec::new(),
                    install_writable_by_user: Some(false),
                    machine_install_bypassed: false,
                },
            ),
            launch_vector: vector,
            supervisor_generation: Some(generation),
        };
        let mut handle = journal.record_intent(&intent).unwrap();
        if let Some(process_generation) = process_generation {
            let generation = LaunchGenerationRecord {
                intent,
                process_generation,
            };
            let claim = ExecutableIdentityClaim::WindowsImage {
                publisher: "Google LLC".into(),
                image_sha256: [2; 32],
                volume_serial_number: helper_image.volume_serial_number(),
                file_id: wrong_file_id,
            };
            journal.record_generation(&mut handle, &generation).unwrap();
            journal
                .commit_attestation(
                    &mut handle,
                    &LaunchAttestationRecord {
                        generation,
                        observed_executable_identity: claim.clone(),
                        executable_identity_chain: ExecutableIdentityChain::NoWalkPerformed {
                            attestation: ExecutableIdentityRecord { claim, path: None },
                        },
                        executable_identity_checkpoints:
                            ExecutableIdentityCheckpoints::BeforeSpawnAndAfterExec,
                    },
                )
                .unwrap();
        }
        let sequence = handle.sequence();
        (sequence, claim)
    };
    let (dead_attempt, dead_claim) = record(dead, "dead", None);
    let (live_attempt, live_claim) = record(current, "live", None);
    let (mismatch_attempt, mismatch_claim) = record(
        dead,
        "image-mismatch",
        Some(BrowserProcessGeneration::from_windows_filetime(
            helper_pid,
            helper_ticks,
        )),
    );
    let before = journal.read_attempt(live_attempt).unwrap();
    let mismatch_before = journal.read_attempt(mismatch_attempt).unwrap();
    drop(journal);
    let count = STARTUP_RECOVERIES.with(std::cell::Cell::get);
    let config = short_test_browser_config();
    let service = std::sync::Arc::new(
        ProductionLaunchService::open_test_root(
            config.clone(),
            &home.0,
            DiscoveryRoots::new(None, None, None),
            Vec::new(),
        )
        .unwrap(),
    );
    let registry = crate::launch_recovery::LaunchRecoveryRegistry::new();
    let mut input = crate::browser_choice::PlaneInputs::new(
        crate::browser_choice::BrowserSettings {
            timing: crate::browser_choice::BrowserTiming::from_config(&config),
            choice: crate::browser_choice::BrowserChoice::Explicit(
                crate::browser_config::BrowserSurface::Available(config),
            ),
        },
        false,
    );
    crate::for_tests::set_hooks(
        &mut input,
        crate::for_tests::ConstructionHooks {
            open_launch: Some(Box::new({
                let service = service.clone();
                move |_, _, registry| {
                    service.publish_recovery(registry);
                    service
                }
            })),
            ..Default::default()
        },
    );
    let construction = input.build(crate::browser_choice::SessionInputs {
        journal: cerebellum_core::journal::JournalPersistence::Isolated,
        signed_in: None,
        recovery: &registry,
    });
    assert_eq!(STARTUP_RECOVERIES.with(std::cell::Cell::get), count + 1);
    assert!(
        !helper.exit_signaled().unwrap(),
        "recovery killed a process with a mismatched image"
    );
    let pending = service.pending_recovery();
    assert_eq!(pending.len(), 2);
    assert!(pending
        .iter()
        .any(|intent| intent.holder_id == live_claim.holder_id().as_str()));
    assert!(pending
        .iter()
        .any(|intent| intent.holder_id == mismatch_claim.holder_id().as_str()));
    let journal = DurableLaunchJournal::open(
        launch_journal_config(),
        FilesystemJournalStorage::new(journal_path),
    )
    .unwrap();
    assert!(journal
        .active_launch_record(dead_attempt)
        .unwrap()
        .is_none());
    assert_eq!(journal.read_attempt(live_attempt).unwrap(), before);
    assert_eq!(
        journal.read_attempt(mismatch_attempt).unwrap(),
        mismatch_before
    );
    let recovered = journal.read_attempt(dead_attempt).unwrap();
    let proof = recovered
        .attachment_slots
        .iter()
        .find(|slot| slot.slot == "browser.launch.recovery_clear")
        .unwrap();
    let proof: serde_json::Value = serde_json::from_slice(&proof.opaque_bytes).unwrap();
    assert_eq!(
        proof["basis"],
        serde_json::to_value(WindowsRecoveryBasis::NeverResumedHolderGone).unwrap()
    );
    let owner = owner(current);
    assert!(owner.verify_exact_holder(&dead_claim).is_err());
    owner.verify_exact_holder(&live_claim).unwrap();
    owner.verify_exact_holder(&mismatch_claim).unwrap();
    assert!(construction
        .attach_launcher(&construction.capture())
        .is_some());
}
