use super::*;
use crate::browser_choice::detection::{self, Detection, DetectionChoice, DetectionHooks};
use crate::browser_choice::resolution::ResolutionWorkers;
use crate::browser_choice::BrowserTiming;
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::{symlink, DirBuilderExt, MetadataExt, PermissionsExt},
    sync::{Arc, Mutex},
    time::SystemTime,
};

const VERSION_A: &str = "11223344556677889900aabbccddeeff00112233";
const VERSION_B: &str = "223344556677889900aabbccddeeff0011223344";
const OWN_UID: u32 = 501;
const OTHER_UID: u32 = 502;

// Keep the synthetic installations in Cargo's private output directory.
// These tests share that directory and serialize changes to their fixtures.
static INSTALLATIONS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn budget() -> ResolutionBudget {
    ResolutionBudget::until(Instant::now() + Duration::from_secs(10))
}

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = Path::new(env!("OUT_DIR"))
            .canonicalize()
            .unwrap()
            .join(format!(
                "ck-mac-resolution-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        Self(root)
    }

    fn machine(&self) -> PathBuf {
        self.0.join("machine/Applications")
    }

    fn home(&self) -> PathBuf {
        self.0.join("user")
    }

    fn open(&self, bundle: &Path) -> io::Result<Option<InstalledFile>> {
        InstalledFile::open_with_trusted_fixture_root(bundle, &self.0)
    }

    fn bundle(applications: &Path) -> PathBuf {
        applications.join(BUNDLE_NAME)
    }

    fn install(applications: &Path) -> PathBuf {
        let bundle = Self::bundle(applications);
        let executable = bundle.join(EXECUTABLE);
        fs::create_dir_all(executable.parent().unwrap()).unwrap();
        fs::write(
            bundle.join("Contents/Info.plist"),
            "not used by fake signer",
        )
        .unwrap();
        write_executable(&executable);
        bundle
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn write_executable(path: &Path) {
    fs::write(path, "not a runnable program").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[derive(Clone, Copy)]
enum Reading {
    Approved(&'static str),
    WrongDeveloper,
    WrongIdentifier,
    WrongExecutable,
    Unreadable,
    ReplacedDuringRequirement,
    ReplacedDuringSlices,
}

#[derive(Clone)]
struct FakeEvidence {
    home: PathBuf,
    console: Result<Option<u32>, io::ErrorKind>,
    effective: u32,
    trusted_fixture_root: Option<PathBuf>,
    reading: Reading,
    calls: Arc<Mutex<Vec<Call>>>,
}

#[derive(Debug, PartialEq, Eq)]
enum Call {
    ConsoleUid,
    EffectiveUid,
    Home(u32),
    Open(PathBuf),
    Requirement(PathBuf),
    Slices(PathBuf),
}

impl BundleEvidence for FakeEvidence {
    fn console_user_id(&self) -> io::Result<Option<u32>> {
        self.calls.lock().unwrap().push(Call::ConsoleUid);
        self.console.map_err(io::Error::from)
    }

    fn effective_user_id(&self) -> u32 {
        self.calls.lock().unwrap().push(Call::EffectiveUid);
        self.effective
    }

    fn home_for_uid(&self, uid: u32) -> io::Result<PathBuf> {
        self.calls.lock().unwrap().push(Call::Home(uid));
        Ok(self.home.clone())
    }

    fn open_candidate(&self, bundle: &Path) -> io::Result<Option<InstalledFile>> {
        self.calls
            .lock()
            .unwrap()
            .push(Call::Open(bundle.to_owned()));
        if let Some(root) = &self.trusted_fixture_root {
            InstalledFile::open_with_trusted_fixture_root(bundle, root)
        } else {
            Ok(None)
        }
    }

    fn requirement(&self, bundle: &Path, requirement: &str) -> Result<BundleCodeReading, ()> {
        assert_eq!(requirement, CHROME_PARENT_REQUIREMENT);
        assert!(requirement.contains("identifier \"com.google.Chrome\""));
        assert!(requirement.contains("subject.OU] = \"EQHXZ8M8AV\""));
        self.calls
            .lock()
            .unwrap()
            .push(Call::Requirement(bundle.to_owned()));
        let executable = bundle.join(EXECUTABLE);
        match self.reading {
            Reading::WrongDeveloper => Ok(BundleCodeReading::NotSatisfied(-67050)),
            Reading::Unreadable => Err(()),
            Reading::WrongExecutable => Ok(BundleCodeReading::Satisfied {
                main_executable: bundle.join("Contents/MacOS/Another Program"),
            }),
            Reading::ReplacedDuringRequirement => {
                // Replace a directory, retaining the old file and inode;
                // agreeing slice output must not make the new app acceptable.
                fs::rename(bundle, bundle.with_extension("old")).unwrap();
                Fixture::install(bundle.parent().unwrap());
                Ok(BundleCodeReading::Satisfied {
                    main_executable: executable,
                })
            }
            _ => Ok(BundleCodeReading::Satisfied {
                main_executable: executable,
            }),
        }
    }

    fn slice_identity(
        &self,
        path: &Path,
        budget: ResolutionBudget,
    ) -> Result<VerifiedExecutableIdentity, ()> {
        assert!(check_budget(budget).is_ok());
        self.calls
            .lock()
            .unwrap()
            .push(Call::Slices(path.to_owned()));
        if matches!(self.reading, Reading::ReplacedDuringSlices) {
            fs::rename(path, path.with_extension("old")).unwrap();
            write_executable(path);
        }
        let (identifier, hash) = match self.reading {
            Reading::Approved(hash) => ("com.google.Chrome", hash),
            Reading::WrongIdentifier => ("com.example.Chrome", VERSION_A),
            _ => ("com.google.Chrome", VERSION_A),
        };
        Ok(VerifiedExecutableIdentity::CodeSignedFile {
            signing_identifier: identifier.to_owned(),
            slice_code_hashes: BTreeSet::from([hash.to_owned()]),
        })
    }
}

#[tokio::test]
async fn alternate_chrome_bundles_do_not_mask_an_unreadable_stable_bundle() {
    let _exclusive = INSTALLATIONS.lock().await;
    for channel in ["Beta", "Dev"] {
        let fixture = Fixture::new();
        let machine = fixture.machine();
        let stable = Fixture::install(&machine);
        fs::rename(
            &stable,
            machine.join(format!("Google Chrome {channel}.app")),
        )
        .unwrap();
        let fake = FakeEvidence {
            home: fixture.home(),
            console: Ok(Some(OWN_UID)),
            effective: OWN_UID,
            trusted_fixture_root: Some(fixture.0.clone()),
            reading: Reading::Approved(VERSION_A),
            calls: Arc::default(),
        };
        assert_eq!(
            resolve_with(&fake, &machine, budget()).unwrap_err(),
            ResolutionFailure::NotInstalled
        );
        // A loop makes the Stable source unreadable without relying on the
        // fixture runner's permissions or whether it runs as root.
        symlink(&stable, &stable).unwrap();
        assert_eq!(
            resolve_with(&fake, &machine, budget()).unwrap_err(),
            ResolutionFailure::Unverified
        );
    }
}

#[tokio::test]
async fn installed_bundle_selection_detection_and_preflight_share_the_same_evidence() {
    let _exclusive = INSTALLATIONS.lock().await;
    let fixture = Fixture::new();
    let machine = fixture.machine();
    let user_bundle = Fixture::install(&fixture.home().join("Applications"));
    let mut fake = FakeEvidence {
        home: fixture.home(),
        console: Ok(Some(OWN_UID)),
        effective: OWN_UID,
        trusted_fixture_root: Some(fixture.0.clone()),
        reading: Reading::Approved(VERSION_A),
        calls: Arc::default(),
    };
    let calls = fake.calls.clone();
    let take_calls = || std::mem::take(&mut *calls.lock().unwrap());
    let expected_reads = |bundle: &Path| {
        vec![
            Call::Open(bundle.to_owned()),
            Call::Requirement(bundle.to_owned()),
            Call::Slices(bundle.join(EXECUTABLE)),
        ]
    };

    let user = resolve_with(&fake, &machine, budget()).unwrap();
    assert_eq!(user.bundle, user_bundle);
    let expected_user_lookup = [
        Call::Open(Fixture::bundle(&machine)),
        Call::ConsoleUid,
        Call::EffectiveUid,
        Call::Home(OWN_UID),
    ];
    let mut expected = Vec::from(expected_user_lookup);
    expected.extend(expected_reads(&user_bundle));
    assert_eq!(take_calls(), expected);

    let machine_bundle = Fixture::install(&machine);
    let detection_machine = machine.clone();
    let detector = fake.clone();
    static WORKERS: ResolutionWorkers = ResolutionWorkers::new();
    let found = detection::detect(
        DetectionChoice::Automatic {
            product: BrowserProduct::ChromeStable,
        },
        &BrowserTiming::default().into_pathless_config(),
        move |_, budget| resolve_with(&detector, &detection_machine, budget),
        Some(DetectionHooks {
            supported: true,
            workers: &WORKERS,
        }),
    )
    .await;
    assert!(matches!(found, Detection::Detected { name } if name.as_str() == "Google Chrome"));
    assert_eq!(take_calls(), expected_reads(&machine_bundle));

    for version in [VERSION_A, VERSION_B] {
        if version == VERSION_B {
            fs::rename(&machine_bundle, machine_bundle.with_extension("previous")).unwrap();
            Fixture::install(&machine);
        }
        fake.reading = Reading::Approved(version);
        let proof = resolve_with(&fake, &machine, budget()).unwrap();
        assert_eq!(proof.bundle, machine_bundle);
        assert_eq!(proof.image.path, machine_bundle.join(EXECUTABLE));
        assert_eq!(
            proof.identity,
            VerifiedExecutableIdentity::CodeSignedFile {
                signing_identifier: "com.google.Chrome".to_owned(),
                slice_code_hashes: BTreeSet::from([version.to_owned()]),
            }
        );
        assert_eq!(take_calls(), expected_reads(&machine_bundle));
    }

    for (reading, reads_slices) in [
        (Reading::WrongDeveloper, false),
        (Reading::WrongIdentifier, true),
        (Reading::WrongExecutable, false),
        (Reading::Unreadable, false),
        (Reading::ReplacedDuringRequirement, false),
        (Reading::ReplacedDuringSlices, true),
    ] {
        fake.reading = reading;
        assert_eq!(
            resolve_with(&fake, &machine, budget()).unwrap_err(),
            ResolutionFailure::Unverified
        );
        let mut expected = expected_reads(&machine_bundle);
        if !reads_slices {
            expected.pop();
        }
        assert_eq!(take_calls(), expected);
    }

    fs::remove_dir_all(&machine_bundle).unwrap();
    symlink(&user_bundle, &machine_bundle).unwrap();
    assert_eq!(
        resolve_with(&fake, &machine, budget()).unwrap_err(),
        ResolutionFailure::Unverified
    );
    assert_eq!(take_calls(), [Call::Open(machine_bundle.clone())]);
    fs::remove_file(&machine_bundle).unwrap();
    fs::create_dir(&machine_bundle).unwrap();
    assert_eq!(
        resolve_with(&fake, &machine, budget()).unwrap_err(),
        ResolutionFailure::Unverified
    );
    assert_eq!(take_calls(), [Call::Open(machine_bundle.clone())]);

    fs::remove_dir(&machine_bundle).unwrap();
    fs::remove_dir_all(&user_bundle).unwrap();
    assert_eq!(
        resolve_with(&fake, &machine, budget()).unwrap_err(),
        ResolutionFailure::NotInstalled
    );
    assert_eq!(
        take_calls(),
        [
            Call::Open(machine_bundle),
            Call::ConsoleUid,
            Call::EffectiveUid,
            Call::Home(OWN_UID),
            Call::Open(user_bundle),
        ]
    );
    assert_eq!(
        resolve_with(&fake, &machine, ResolutionBudget::until(Instant::now())).unwrap_err(),
        ResolutionFailure::Expired
    );
    assert!(take_calls().is_empty());
}

#[tokio::test]
async fn creating_an_unrelated_sibling_during_verification_keeps_the_install_valid() {
    use std::{fs::FileTimes, time::UNIX_EPOCH};

    let _exclusive = INSTALLATIONS.lock().await;
    let fixture = Fixture::new();
    let bundle = Fixture::install(&fixture.machine());
    fs::File::open(&fixture.0)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH))
        .unwrap();
    let image = fixture.open(&bundle).unwrap().unwrap();
    image.unchanged().unwrap();
    fs::create_dir(fixture.0.join("sibling")).unwrap();
    assert_ne!(
        fs::metadata(&fixture.0).unwrap().modified().unwrap(),
        UNIX_EPOCH
    );
    image.unchanged().unwrap();
}

#[tokio::test]
async fn replacing_an_ancestor_during_verification_invalidates_the_install() {
    let _exclusive = INSTALLATIONS.lock().await;
    let fixture = Fixture::new();
    let applications = fixture.machine();
    let machine = applications.parent().unwrap();
    let bundle = Fixture::install(&applications);
    let image = fixture.open(&bundle).unwrap().unwrap();

    let retired = fixture.0.join("retired");
    fs::rename(machine, &retired).unwrap();
    fs::create_dir(machine).unwrap();
    // Put the same bundle and executable back at the original path.
    fs::rename(retired.join("Applications"), &applications).unwrap();

    assert!(image.unchanged().is_err());
}

#[tokio::test]
async fn redirecting_an_ancestor_to_the_same_install_is_rejected() {
    let _exclusive = INSTALLATIONS.lock().await;
    let fixture = Fixture::new();
    let applications = fixture.machine();
    let machine = applications.parent().unwrap();
    let bundle = Fixture::install(&applications);
    let image = fixture.open(&bundle).unwrap().unwrap();

    let retired = fixture.0.join("retired");
    fs::rename(machine, &retired).unwrap();
    symlink(&retired, machine).unwrap();

    assert!(image.unchanged().is_err());
    assert!(fixture.open(&bundle).is_err());
}

#[tokio::test]
async fn changing_an_ancestors_mode_during_verification_invalidates_the_install() {
    let _exclusive = INSTALLATIONS.lock().await;
    let fixture = Fixture::new();
    let applications = fixture.machine();
    let bundle = Fixture::install(&applications);
    let image = fixture.open(&bundle).unwrap().unwrap();

    let mode = fs::metadata(&applications).unwrap().permissions().mode();
    fs::set_permissions(&applications, fs::Permissions::from_mode(mode ^ 0o020)).unwrap();

    assert!(image.unchanged().is_err());
}

#[tokio::test]
async fn changing_an_ancestors_owner_or_group_during_verification_invalidates_the_install() {
    let _exclusive = INSTALLATIONS.lock().await;
    let fixture = Fixture::new();
    let applications = fixture.machine();
    let bundle = Fixture::install(&applications);
    let metadata = fs::metadata(&applications).unwrap();
    let (uid, gid) = (metadata.uid(), metadata.gid());
    // Change one recorded value at a time without requiring chown privileges.
    for (recorded_uid, recorded_gid) in [(uid ^ 1, gid), (uid, gid ^ 1)] {
        let mut image = fixture.open(&bundle).unwrap().unwrap();
        image.set_recorded_ancestor_owner(&applications, recorded_uid, recorded_gid);
        assert!(image.unchanged().is_err());
    }
}

#[tokio::test]
async fn creating_an_entry_inside_a_checked_bundle_directory_invalidates_the_install() {
    use std::{fs::FileTimes, time::UNIX_EPOCH};

    let _exclusive = INSTALLATIONS.lock().await;
    let fixture = Fixture::new();
    let bundle = Fixture::install(&fixture.machine());
    for directory in [
        bundle.clone(),
        bundle.join("Contents"),
        bundle.join("Contents/MacOS"),
    ] {
        fs::File::open(&directory)
            .unwrap()
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH))
            .unwrap();
        let image = fixture.open(&bundle).unwrap().unwrap();

        fs::create_dir(directory.join("new-entry")).unwrap();

        assert!(
            image.unchanged().is_err(),
            "changed {}",
            directory.display()
        );
    }
}

#[test]
fn ancestor_admission_requires_a_trusted_owner_and_restricted_writes() {
    use super::installed_file::trusted_ancestor_owner_and_mode;

    for (uid, gid, mode, accepted) in [
        (0, 80, 0o775, true), // /Applications: root and admin
        (0, 0, 0o775, true),
        (0, 20, 0o775, false),
        (0, 20, 0o755, true),
        (0, 80, 0o777, false),
        (0, 0, 0o1777, false),
        (OWN_UID, 20, 0o755, true),
        (OWN_UID, 20, 0o775, false),
        (OWN_UID, 80, 0o775, false),
        (OWN_UID, 0, 0o775, false),
        (OTHER_UID, 20, 0o755, false),
    ] {
        assert_eq!(
            trusted_ancestor_owner_and_mode(uid, gid, mode, OWN_UID),
            accepted,
            "owner {uid}, group {gid}, mode {mode:o}"
        );
    }
}

#[tokio::test]
async fn only_the_parents_of_an_explicit_private_fixture_root_bypass_admission() {
    let _exclusive = INSTALLATIONS.lock().await;
    let fixture = Fixture::new();
    let shared = fixture.0.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
    let private = shared.join("private");
    fs::DirBuilder::new().mode(0o700).create(&private).unwrap();
    let applications = private.join("Applications");
    let bundle = Fixture::install(&applications);
    assert!(InstalledFile::open(&bundle).is_err());

    let open_fixture = || InstalledFile::open_with_trusted_fixture_root(&bundle, &private);
    assert!(open_fixture().unwrap().is_some());
    fs::set_permissions(&private, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(open_fixture().is_err());
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&applications, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(open_fixture().is_err());
    fs::set_permissions(&applications, fs::Permissions::from_mode(0o755)).unwrap();

    let image = open_fixture().unwrap().unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o1755)).unwrap();
    assert!(image.unchanged().is_err());
}

#[test]
fn machine_miss_does_not_consult_an_unavailable_or_other_accounts_home() {
    let machine = Path::new("/fixture/Applications");
    for (console, effective, reads_effective_uid) in [
        (Ok(Some(OTHER_UID)), OWN_UID, true),
        (Ok(None), OWN_UID, false),
        (Err(io::ErrorKind::PermissionDenied), OWN_UID, false),
        (Ok(Some(0)), 0, false),
    ] {
        let fake = FakeEvidence {
            home: PathBuf::from("/fixture/Users/console"),
            console,
            effective,
            trusted_fixture_root: None,
            reading: Reading::Approved(VERSION_A),
            calls: Arc::default(),
        };
        assert_eq!(
            resolve_with(&fake, machine, budget()).unwrap_err(),
            ResolutionFailure::Unverified
        );
        let mut expected = vec![Call::Open(Fixture::bundle(machine)), Call::ConsoleUid];
        if reads_effective_uid {
            expected.push(Call::EffectiveUid);
        }
        assert_eq!(*fake.calls.lock().unwrap(), expected);
    }
}

#[tokio::test]
async fn disabled_detection_does_not_read_the_native_install() {
    assert_eq!(
        detection::detect_macos(
            DetectionChoice::Disabled,
            &BrowserTiming::default().into_pathless_config()
        )
        .await,
        Detection::Off
    );
}
