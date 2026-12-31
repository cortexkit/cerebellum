use super::*;
use std::{
    cell::Cell,
    fs::{self, Permissions},
    io::Read,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

const VERSION_A: &[u8] = b"\x7fELFversion A";
const VERSION_B: &[u8] = b"\x7fELFversion B";
const SHA_A: &str = "9da5bd6c138b83ad85053c2d6e372e1303e603283e756314c81926fa555a4f71";
const SHA_B: &str = "0f31f01a40e7ebbcf0ae17efd4300ec284a5741eb724de36df169095069e875a";
const MD5_A: &str = "36da7d26fe6430ef0be6f3cae103b91b";
const MD5_B: &str = "aa4dfba2152912508af480c356e659f8";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ck-browser-package-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn allowance() -> ResolutionBudget {
    ResolutionBudget::until(Instant::now() + Duration::from_secs(10))
}

struct Fixture {
    product: BrowserProduct,
    path: &'static str,
    subject: &'static str,
    checksums: [&'static str; 2],
}

const DPKG_CHROME: Fixture = Fixture {
    product: BrowserProduct::ChromeStable,
    path: "/opt/google/chrome/chrome",
    subject: "dpkg:google-chrome-stable",
    checksums: [MD5_A, MD5_B],
};
const RPM_CHROME: Fixture = Fixture {
    product: BrowserProduct::ChromeStable,
    path: "/opt/google/chrome/chrome",
    subject: "rpm:google-chrome-stable",
    checksums: [SHA_A, SHA_B],
};
const DPKG_CHROMIUM: Fixture = Fixture {
    product: BrowserProduct::DebianChromium,
    path: "/usr/lib/chromium/chromium",
    subject: "dpkg:chromium",
    checksums: [MD5_A, MD5_B],
};

struct ImageEvidence<'a> {
    fixture: &'a Fixture,
    image: Cell<Option<io::Result<SystemHelperReading>>>,
}

impl PackageEvidence for ImageEvidence<'_> {
    fn image(&self, candidate: &Candidate, _deadline: Instant) -> io::Result<SystemHelperReading> {
        assert_eq!(candidate.path, Path::new(self.fixture.path));
        match self.fixture.product {
            BrowserProduct::ChromeStable => {
                assert!(matches!(candidate.packages, PackageSource::DpkgOrRpm))
            }
            BrowserProduct::DebianChromium => {
                assert!(matches!(candidate.packages, PackageSource::DpkgOnly))
            }
        }
        self.image
            .take()
            .expect("resolve reads the image exactly once")
    }

    fn dpkg_status(&self, _package: &str) -> Result<DpkgPackageStatus, Refusal> {
        panic!("no installed status query is needed for a present image");
    }

    fn rpm_chrome_status(&self, _deadline: Instant) -> Result<RpmChromeStableStatus, Refusal> {
        panic!("no absent-image rpm query is needed for a present image");
    }
}

impl Fixture {
    fn resolve(
        &self,
        image: io::Result<SystemHelperReading>,
    ) -> Result<HeldExecutable, ResolutionFailure> {
        let reader = ImageEvidence {
            fixture: self,
            image: Cell::new(Some(image)),
        };
        resolve_with(&reader, self.product.clone(), allowance())
    }

    fn reading(&self, path: &Path, installed: usize, observed: usize) -> SystemHelperReading {
        let mut file = File::open(path).unwrap();
        let before = file.metadata().unwrap();
        let mut magic = [0; 4];
        file.read_exact(&mut magic).unwrap();
        let after = file.metadata().unwrap();
        SystemHelperReading {
            file,
            resolved_path: self.path.into(),
            before,
            after,
            magic,
            package: Ok(Some(PackageReading {
                subject: self.subject.to_owned(),
                expected_checksum: self.checksums[installed].to_owned(),
                observed_checksum: self.checksums[observed].to_owned(),
            })),
        }
    }

    fn assert_identity(&self, proof: HeldExecutable, index: usize, bytes: &[u8], sha256: &str) {
        assert_eq!(proof.path, Path::new(self.path));
        assert_eq!(proof.package.subject, self.subject);
        assert_eq!(proof.package.expected_checksum, self.checksums[index]);
        assert_eq!(
            proof.identity,
            VerifiedExecutableIdentity::ImageDigest {
                sha256: sha256.into()
            }
        );
        let mut file = proof.file;
        assert_eq!(proof.metadata.ino(), file.metadata().unwrap().ino());
        file.rewind().unwrap();
        let mut held = Vec::new();
        file.read_to_end(&mut held).unwrap();
        assert_eq!(held, bytes);
    }
}

fn package_matrix(fixture: Fixture) {
    let scratch = Scratch::new();
    let path = scratch.0.join("image");
    fs::write(&path, VERSION_A).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
    let approved = fixture.resolve(Ok(fixture.reading(&path, 0, 0))).unwrap();
    fixture.assert_identity(approved, 0, VERSION_A, SHA_A);

    fs::write(&path, VERSION_B).unwrap();
    let refused = ResolutionFailure::Unverified;
    assert_eq!(
        fixture
            .resolve(Ok(fixture.reading(&path, 0, 1)))
            .unwrap_err(),
        refused,
        "stale record"
    );
    let updated = fixture.resolve(Ok(fixture.reading(&path, 1, 1))).unwrap();
    fixture.assert_identity(updated, 1, VERSION_B, SHA_B);

    let mut wrong_owner = fixture.reading(&path, 1, 1);
    wrong_owner
        .package
        .as_mut()
        .unwrap()
        .as_mut()
        .unwrap()
        .subject
        .push_str("-other");
    assert_eq!(
        fixture.resolve(Ok(wrong_owner)).unwrap_err(),
        refused,
        "wrong owner"
    );
    for (reading, scenario) in [
        (
            Err(Refusal::PackageChecksumUnavailable),
            "incomplete package checksum",
        ),
        (Ok(None), "image not owned by a package"),
        (Err(Refusal::AppIdentityUnproven), "inventory lookup error"),
    ] {
        let mut candidate = fixture.reading(&path, 1, 1);
        candidate.package = reading;
        assert_eq!(
            fixture.resolve(Ok(candidate)).unwrap_err(),
            refused,
            "{scenario}"
        );
    }
    for location in [
        "/snap/chromium/current/chromium",
        "/var/lib/flatpak/browser",
        "/usr/bin/chromium",
    ] {
        let mut relocated = fixture.reading(&path, 1, 1);
        relocated.resolved_path = location.into();
        assert_eq!(
            fixture.resolve(Ok(relocated)).unwrap_err(),
            refused,
            "unapproved layout: {location}"
        );
    }
    let mut wrapper = fixture.reading(&path, 1, 1);
    wrapper.magic = *b"#!/b";
    assert_eq!(
        fixture.resolve(Ok(wrapper)).unwrap_err(),
        refused,
        "wrapper image"
    );
    assert_eq!(
        fixture
            .resolve(Err(io::ErrorKind::PermissionDenied.into()))
            .unwrap_err(),
        refused,
        "unsafe path ownership"
    );

    fs::set_permissions(&path, Permissions::from_mode(0o777)).unwrap();
    assert_eq!(
        fixture
            .resolve(Ok(fixture.reading(&path, 1, 1)))
            .unwrap_err(),
        refused,
        "user-writable image"
    );
}

#[test]
fn dpkg_chrome_package_evidence_matrix() {
    package_matrix(DPKG_CHROME);
}

#[test]
fn rpm_chrome_package_evidence_matrix() {
    package_matrix(RPM_CHROME);
}

#[test]
fn debian_chromium_package_evidence_matrix() {
    package_matrix(DPKG_CHROMIUM);
}

#[test]
fn debian_chromium_rejects_an_rpm_owner_even_if_name_and_checksum_match() {
    let scratch = Scratch::new();
    let path = scratch.0.join("image");
    fs::write(&path, VERSION_A).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
    let mut image = DPKG_CHROMIUM.reading(&path, 0, 0);
    image.package.as_mut().unwrap().as_mut().unwrap().subject = "rpm:chromium".into();
    assert_eq!(
        DPKG_CHROMIUM.resolve(Ok(image)).unwrap_err(),
        ResolutionFailure::Unverified
    );
}

#[test]
fn a_missing_program_below_a_folder_that_anyone_may_change_is_absent_not_unverified() {
    let scratch = Scratch::new();
    fs::set_permissions(&scratch.0, Permissions::from_mode(0o777)).unwrap();
    let path: &'static Path = Box::leak(scratch.0.join("chrome").into_boxed_path());
    let candidate = Candidate {
        path,
        package: "google-chrome-stable",
        packages: PackageSource::DpkgOrRpm,
    };
    let kind = || {
        IdentityReader::new()
            .unwrap()
            .image(&candidate, Instant::now() + Duration::from_secs(10))
            .err()
            .map(|error| error.kind())
    };

    assert_eq!(kind(), Some(io::ErrorKind::NotFound));
    // A program that is there stays refused: anyone could have replaced it.
    fs::write(path, VERSION_A).unwrap();
    assert_eq!(kind(), Some(io::ErrorKind::PermissionDenied));
}

#[test]
fn held_image_changed_after_package_readings_is_unverified() {
    let scratch = Scratch::new();
    let path = scratch.0.join("image");
    fs::write(&path, VERSION_A).unwrap();
    fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
    let image = DPKG_CHROME.reading(&path, 0, 0);
    fs::write(&path, b"\x7fELFrewritten version A").unwrap();
    assert_eq!(
        DPKG_CHROME.resolve(Ok(image)).unwrap_err(),
        ResolutionFailure::Unverified
    );
}

struct MissingEvidence<'a> {
    root: &'a Path,
    fixture: Fixture,
    dpkg: Result<DpkgPackageStatus, Refusal>,
    rpm: Option<Result<RpmChromeStableStatus, Refusal>>,
    deadline: Instant,
    dpkg_reads: Cell<usize>,
    rpm_reads: Cell<usize>,
}

impl PackageEvidence for MissingEvidence<'_> {
    fn image(&self, candidate: &Candidate, deadline: Instant) -> io::Result<SystemHelperReading> {
        assert_eq!(candidate.path, Path::new(self.fixture.path));
        assert_eq!(deadline, self.deadline);
        assert!(!self
            .root
            .join(candidate.path.strip_prefix("/").unwrap())
            .exists());
        Err(io::ErrorKind::NotFound.into())
    }

    fn dpkg_status(&self, package: &str) -> Result<DpkgPackageStatus, Refusal> {
        assert_eq!(package, self.fixture.subject.strip_prefix("dpkg:").unwrap());
        self.dpkg_reads.set(self.dpkg_reads.get() + 1);
        self.dpkg
    }

    fn rpm_chrome_status(&self, deadline: Instant) -> Result<RpmChromeStableStatus, Refusal> {
        assert_eq!(self.fixture.product, BrowserProduct::ChromeStable);
        assert_eq!(deadline, self.deadline);
        self.rpm_reads.set(self.rpm_reads.get() + 1);
        self.rpm.expect("an rpm query is not applicable")
    }
}

fn assert_missing(
    root: &Path,
    fixture: Fixture,
    dpkg: Result<DpkgPackageStatus, Refusal>,
    rpm: Option<Result<RpmChromeStableStatus, Refusal>>,
    expected: ResolutionFailure,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let reader = MissingEvidence {
        root,
        fixture,
        dpkg,
        rpm,
        deadline,
        dpkg_reads: Cell::new(0),
        rpm_reads: Cell::new(0),
    };
    let result = resolve_with(
        &reader,
        reader.fixture.product.clone(),
        ResolutionBudget::until(deadline),
    );
    assert_eq!(result.unwrap_err(), expected, "dpkg {dpkg:?}, rpm {rpm:?}");
    assert_eq!(reader.dpkg_reads.get(), 1);
    assert_eq!(reader.rpm_reads.get(), usize::from(rpm.is_some()));
}

#[test]
fn missing_debian_chromium_needs_affirmative_dpkg_absence_even_with_snap_present() {
    let scratch = Scratch::new();
    let snap_image = scratch.0.join("snap/chromium/current/chromium");
    fs::create_dir_all(snap_image.parent().unwrap()).unwrap();
    fs::write(snap_image, VERSION_A).unwrap();
    for (status, expected) in [
        (
            Ok(DpkgPackageStatus::NotInstalled),
            ResolutionFailure::NotInstalled,
        ),
        (
            Ok(DpkgPackageStatus::Installed),
            ResolutionFailure::Unverified,
        ),
        (
            Ok(DpkgPackageStatus::NoDatabase),
            ResolutionFailure::Unverified,
        ),
        (
            Err(Refusal::AppIdentityUnproven),
            ResolutionFailure::Unverified,
        ),
    ] {
        assert_missing(&scratch.0, DPKG_CHROMIUM, status, None, expected);
    }
}

#[test]
fn missing_chrome_needs_absence_in_every_applicable_inventory() {
    use DpkgPackageStatus::{Installed, NoDatabase as NoDpkg, NotInstalled};
    use ResolutionFailure::{NotInstalled as Absent, Unverified};
    use RpmChromeStableStatus::{
        Installed as RpmInstalled, NoDatabase as NoRpm, NotInstalled as RpmAbsent,
    };
    let scratch = Scratch::new();
    for (dpkg, rpm, expected) in [
        (Ok(NotInstalled), Some(Ok(NoRpm)), Absent),
        (Ok(NotInstalled), Some(Ok(RpmAbsent)), Absent),
        (Ok(NotInstalled), Some(Ok(RpmInstalled)), Unverified),
        (Ok(NoDpkg), Some(Ok(RpmAbsent)), Absent),
        (Ok(NoDpkg), Some(Ok(NoRpm)), Unverified),
        (Ok(NoDpkg), Some(Ok(RpmInstalled)), Unverified),
        (
            Ok(NotInstalled),
            Some(Err(Refusal::AppIdentityUnproven)),
            Unverified,
        ),
        (Ok(Installed), None, Unverified),
        (Err(Refusal::AppIdentityUnproven), None, Unverified),
    ] {
        assert_missing(&scratch.0, DPKG_CHROME, dpkg, rpm, expected);
    }
}

#[tokio::test]
async fn linux_detection_keeps_disabled_off_without_needing_a_reader() {
    use super::super::{detection, BrowserTiming};
    assert_eq!(
        detection::detect_linux(
            detection::DetectionChoice::Disabled,
            &BrowserTiming::default().into_pathless_config(),
        )
        .await,
        detection::Detection::Off,
    );
}

#[test]
fn alternate_chrome_channels_do_not_turn_failed_stable_inspection_into_absence() {
    for channel in ["beta", "unstable"] {
        let scratch = Scratch::new();
        let image = scratch
            .0
            .join(format!("opt/google/chrome-{channel}/chrome"));
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::write(&image, VERSION_A).unwrap();
        fs::set_permissions(&image, Permissions::from_mode(0o755)).unwrap();
        for (rpm, expected) in [
            (
                Ok(RpmChromeStableStatus::NotInstalled),
                ResolutionFailure::NotInstalled,
            ),
            (
                Err(Refusal::AppIdentityUnproven),
                ResolutionFailure::Unverified,
            ),
        ] {
            assert_missing(
                &scratch.0,
                DPKG_CHROME,
                Ok(DpkgPackageStatus::NotInstalled),
                Some(rpm),
                expected,
            );
        }
    }
}
