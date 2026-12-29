use cerebellum_computer::capture::{EnumeratedWindow, WindowFrame};

// Point-action fixtures capture fake windows, whose visibility cannot be read
// from the real desktop. Certify only the fixture's fully visible window.
struct VisibleFixture;
impl cerebellum::computer_capability::image_freshness::ImageFreshnessSource for VisibleFixture {
    fn inspect(
        &self,
        _: &cerebellum_computer::platform::ProcessGrant,
        _: Option<&str>,
    ) -> (
        bool,
        cerebellum::computer_capability::image_freshness::WindowVisibility,
    ) {
        (
            false,
            cerebellum::computer_capability::image_freshness::WindowVisibility::FullyVisible,
        )
    }
}

/// A minimal JPEG: start of image, one frame header, end of image.
fn jpeg(width: u16, height: u16) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00, 0xFF, 0xD9]);
    bytes
}

/// One window of the fixture application at (100, 50), 1000 by 600 points,
/// captured at 2000 by 1200 and scaled to 1250 by 750.
fn capturing() -> InMemoryCaptureBackend {
    let mut backend = InMemoryCaptureBackend::default();
    backend.set_windows(vec![EnumeratedWindow {
        window_id: "77".into(),
        owner_identity: grant(),
        owner_identity_verified: true,
        frame: WindowFrame {
            x: 100,
            y: 50,
            width: 1000,
            height: 600,
        },
        accessibility_root: None,
    }]);
    backend.set_frontmost_window(Some("77".into()));
    backend.set_vision_frame("77", 2000, 1200, jpeg(1250, 750));
    backend
}
