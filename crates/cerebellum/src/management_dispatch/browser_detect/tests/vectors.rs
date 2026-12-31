use super::*;
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
use cerebellum_browser::for_tests::resolution::ResolutionFailure;
use sha2::{Digest, Sha256};

const VECTORS: &[(&str, &[u8])] = &[
    (
        "detected.json",
        include_bytes!("../../../../tests/vectors/browser-detection-v1/detected.json"),
    ),
    (
        "not_installed.json",
        include_bytes!("../../../../tests/vectors/browser-detection-v1/not_installed.json"),
    ),
    (
        "off.json",
        include_bytes!("../../../../tests/vectors/browser-detection-v1/off.json"),
    ),
    (
        "request.json",
        include_bytes!("../../../../tests/vectors/browser-detection-v1/request.json"),
    ),
    (
        "unsupported.json",
        include_bytes!("../../../../tests/vectors/browser-detection-v1/unsupported.json"),
    ),
    (
        "unverified.json",
        include_bytes!("../../../../tests/vectors/browser-detection-v1/unverified.json"),
    ),
];

fn assert_vector(name: &str, bytes: &[u8]) {
    let (_, expected) = VECTORS.iter().find(|(file, _)| *file == name).unwrap();
    assert_eq!(bytes, *expected, "{name}");
}

fn applied_planes(mode: &str) -> Planes {
    let startup =
        crate::settings::StartupSettings::from_view(&view(Some(mode), ConfigStatus::Active))
            .unwrap();
    planes(startup.browser)
}

async fn expect_reply(planes: &Planes, expected: &str) {
    let reply = query_reply(planes).await;
    ResolutionWorkers::shared().wait_until_idle().await;
    // Check the public fields independently of the serializer's member order.
    assert_eq!(body(&reply), status(expected));
    assert_vector(&format!("{expected}.json"), &reply.body);
}

#[tokio::test]
async fn browser_detection_matches_frozen_wire_vectors() {
    let _serial = TEST_LOCK.lock().await;
    let checksums: String = VECTORS
        .iter()
        .map(|(name, bytes)| format!("{:x}  {name}\n", Sha256::digest(bytes)))
        .collect();
    assert_eq!(
        checksums.as_bytes(),
        include_bytes!("../../../../tests/vectors/browser-detection-v1/SHA256SUMS")
    );
    assert_vector("request.json", &query(7).body);
    let off = applied_planes("off");
    assert!(off.launch_service.is_none());
    platform_vectors(off, applied_planes("automatic")).await;
}

#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
async fn platform_vectors(mut off: Planes, mut automatic: Planes) {
    let unexpected_reads = Arc::new(AtomicUsize::new(0));
    let unexpected_read = {
        let reads = Arc::clone(&unexpected_reads);
        move |_, _| {
            reads.fetch_add(1, SeqCst);
            Err(ResolutionFailure::Unverified)
        }
    };
    for supported in [true, false] {
        inject(&mut off, supported, unexpected_read.clone());
        expect_reply(&off, "off").await;
    }
    inject(&mut automatic, false, unexpected_read.clone());
    expect_reply(&automatic, "unsupported").await;

    let mut explicit = planes(BrowserSettings {
        choice: BrowserChoice::Explicit(crate::BrowserSurface::Available(
            Planes::short_test_browser_config(),
        )),
        ..Default::default()
    });
    inject(&mut explicit, true, unexpected_read);
    expect_reply(&explicit, "off").await;
    assert_eq!(unexpected_reads.load(SeqCst), 0);

    for (outcome, expected) in [
        (Ok(()), "detected"),
        (Err(ResolutionFailure::NotInstalled), "not_installed"),
        (Err(ResolutionFailure::Unverified), "unverified"),
        (Err(ResolutionFailure::Expired), "unverified"),
    ] {
        let (entered, reads) = std::sync::mpsc::channel();
        inject(&mut automatic, true, move |product, _| {
            entered.send(product).unwrap();
            outcome
        });
        expect_reply(&automatic, expected).await;
        // An unverified response alone cannot show that a resolver ran.
        assert!(reads.try_iter().eq([BrowserProduct::ChromeStable]));
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
)))]
async fn platform_vectors(off: Planes, automatic: Planes) {
    // No injection: on unreviewed Windows this reaches detect_windows.
    assert!(automatic.launch_service.is_none());
    expect_reply(&off, "off").await;
    expect_reply(&automatic, "unsupported").await;
}
