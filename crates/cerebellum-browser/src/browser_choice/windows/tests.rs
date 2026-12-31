use super::*;
use crate::browser_choice::{
    detection::{self, Detection, DetectionChoice, DetectionHooks},
    resolution::ResolutionWorkers,
};
use crate::windows_launch::discovery_fixture::{
    install_header, signature_reading, wrong_machine_publisher, Fixture,
};
use cerebellum_windows::identity::native_pe_machine;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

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

#[test]
fn alternate_chrome_channels_do_not_mask_an_unreadable_stable_image() {
    use std::os::windows::fs::OpenOptionsExt;

    for channel in ["Beta", "Dev"] {
        let fixture = Fixture::new();
        let native = native_pe_machine().unwrap();
        install_header(
            &fixture.0.join(format!(
                r"machine\Google\Chrome {channel}\Application\chrome.exe"
            )),
            native,
        );
        let roots = fixture
            .roots()
            .with_signature_reading(|_| signature_reading("Google LLC"));
        assert!(matches!(
            resolve(&roots, BrowserProduct::ChromeStable),
            Err(ResolutionFailure::NotInstalled)
        ));
        let stable = fixture.machine_image();
        install_header(&stable, native);
        let _held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(stable)
            .unwrap();
        assert!(matches!(
            resolve(&roots, BrowserProduct::ChromeStable),
            Err(ResolutionFailure::Unverified)
        ));
    }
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
