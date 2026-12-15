use super::*;
use crate::browser_choice::{
    detection::{self, Detection, DetectionChoice, DetectionHooks},
    resolution::ResolutionWorkers,
};
use cerebellum_windows::identity::{
    native_pe_machine, HeldExecutable, SignatureSigner, SignatureStatus,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "ck-detection-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        for root in ["machine", "machine-x86", "test-account"] {
            fs::create_dir(path.join(root)).unwrap();
        }
        Self(fs::canonicalize(path).unwrap())
    }

    fn roots(&self) -> DiscoveryRoots {
        DiscoveryRoots::new(
            Some(self.0.join("machine")),
            Some(self.0.join("machine-x86")),
            Some(self.0.join("test-account")),
        )
    }

    fn machine_image(&self) -> PathBuf {
        self.0.join(r"machine\Google\Chrome\Application\chrome.exe")
    }

    fn user_image(&self) -> PathBuf {
        self.0
            .join(r"test-account\Google\Chrome\Application\chrome.exe")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn install_header(path: &Path, machine: u16) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = [0; 512];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60] = 64;
    bytes[64..68].copy_from_slice(b"PE\0\0");
    bytes[68..70].copy_from_slice(&machine.to_le_bytes());
    fs::write(path, bytes).unwrap();
}

fn signature_reading(publisher: &str) -> SignatureStatus {
    SignatureStatus {
        provider_status: 0,
        chain_errors: Some(0),
        signer: Some(SignatureSigner {
            common_name: Some(publisher.into()),
            organization: Some(publisher.into()),
            code_signing_eku: true,
            root_sha256: Some([
                0x3e, 0x90, 0x99, 0xb5, 0x01, 0x5e, 0x8f, 0x48, 0x6c, 0x00, 0xbc, 0xea, 0x9d, 0x11,
                0x1e, 0xe7, 0x21, 0xfa, 0xba, 0x35, 0x5a, 0x89, 0xbc, 0xf1, 0xdf, 0x69, 0x56, 0x1e,
                0x3d, 0xc6, 0x32, 0x5c,
            ]),
        }),
    }
}

#[tokio::test]
async fn windows_detection_finds_machine_then_user_and_does_not_cache_absence() {
    static WORKERS: ResolutionWorkers = ResolutionWorkers::new();
    let fixture = Fixture::new();
    let roots = Arc::new(
        fixture
            .roots()
            .with_signature_reading(|_| signature_reading("Google LLC")),
    );
    let config = BrowserTiming::default().into_pathless_config();
    let observe = |expected: Option<PathBuf>| {
        let roots = Arc::clone(&roots);
        detection::detect(
            DetectionChoice::Automatic {
                product: BrowserProduct::ChromeStable,
            },
            &config,
            move |product, _| {
                let image = resolve(&roots, product)?;
                assert_eq!(
                    Some(Path::new(image.held.paths().stored())),
                    expected.as_deref()
                );
                Ok(image)
            },
            Some(DetectionHooks {
                supported: true,
                workers: &WORKERS,
            }),
        )
    };
    let assert_detected = |result| match result {
        Detection::Detected { name } => assert_eq!(name.as_str(), "Google Chrome"),
        other => panic!("expected a closed product name, got {other:?}"),
    };

    let machine = fixture.machine_image();
    let user = fixture.user_image();
    let native = native_pe_machine().unwrap();
    assert_eq!(observe(None).await, Detection::NotInstalled);
    WORKERS.wait_until_idle().await;
    install_header(&machine, native);
    assert_detected(observe(Some(machine.clone())).await);
    WORKERS.wait_until_idle().await;
    install_header(&user, native);
    assert_detected(observe(Some(machine.clone())).await);
    WORKERS.wait_until_idle().await;
    fs::remove_file(machine).unwrap();
    assert_detected(observe(Some(user.clone())).await);
    WORKERS.wait_until_idle().await;
    fs::remove_file(user).unwrap();
    assert_eq!(observe(None).await, Detection::NotInstalled);
    WORKERS.wait_until_idle().await;
}

fn wrong_machine_publisher(image: &HeldExecutable) -> SignatureStatus {
    let path = Path::new(image.paths().stored());
    let publisher = if path.ancestors().any(|parent| parent.ends_with("machine")) {
        "Another Publisher"
    } else {
        "Google LLC"
    };
    signature_reading(publisher)
}

#[test]
fn windows_wrong_signer_and_unsigned_images_are_unverified_without_fallthrough() {
    let fixture = Fixture::new();
    let machine = fixture.machine_image();
    let user = fixture.user_image();
    let native = native_pe_machine().unwrap();
    install_header(&machine, native);
    install_header(&user, native);

    let roots = fixture
        .roots()
        .with_signature_reading(wrong_machine_publisher);
    assert_eq!(
        resolve(&roots, BrowserProduct::ChromeStable).unwrap_err(),
        ResolutionFailure::Unverified
    );
    // The test headers really are unsigned when the native reader is used.
    assert_eq!(
        resolve(&fixture.roots(), BrowserProduct::ChromeStable).unwrap_err(),
        ResolutionFailure::Unverified
    );
    fs::remove_file(machine).unwrap();
    let image = resolve(&roots, BrowserProduct::ChromeStable).unwrap();
    assert_eq!(Path::new(image.held.paths().stored()), user);
}

#[test]
fn windows_exhaustion_with_incomplete_roots_or_wrong_machine_is_not_absence() {
    let fixture = Fixture::new();
    let incomplete = DiscoveryRoots::new(Some(fixture.0.join("machine")), None, None);
    assert_eq!(
        resolve(&incomplete, BrowserProduct::ChromeStable).unwrap_err(),
        ResolutionFailure::Unverified
    );

    let machine = fixture.machine_image();
    let user = fixture.user_image();
    install_header(&machine, 0x014c);
    let roots = fixture
        .roots()
        .with_signature_reading(|_| signature_reading("Google LLC"));
    assert_eq!(
        resolve(&roots, BrowserProduct::ChromeStable).unwrap_err(),
        ResolutionFailure::Unverified
    );
    install_header(&user, native_pe_machine().unwrap());
    let image = resolve(&roots, BrowserProduct::ChromeStable).unwrap();
    assert_eq!(Path::new(image.held.paths().stored()), user);
}
