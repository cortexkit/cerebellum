use super::discovery::DiscoveryRoots;
pub fn wrong_machine_publisher(
    image: &cerebellum_windows::identity::HeldExecutable,
) -> SignatureStatus {
    let path = Path::new(image.paths().stored());
    let publisher = if path.ancestors().any(|parent| parent.ends_with("machine")) {
        "Another Publisher"
    } else {
        "Google LLC"
    };
    signature_reading(publisher)
}

use cerebellum_windows::identity::{SignatureSigner, SignatureStatus};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

pub struct Fixture(pub PathBuf);

impl Fixture {
    #[expect(
        clippy::new_without_default,
        reason = "creating native discovery directories should be explicit"
    )]
    pub fn new() -> Self {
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

    pub fn roots(&self) -> DiscoveryRoots {
        DiscoveryRoots::new(
            Some(self.0.join("machine")),
            Some(self.0.join("machine-x86")),
            Some(self.0.join("test-account")),
        )
    }

    pub fn machine_image(&self) -> PathBuf {
        self.0.join(r"machine\Google\Chrome\Application\chrome.exe")
    }

    pub fn user_image(&self) -> PathBuf {
        self.0
            .join(r"test-account\Google\Chrome\Application\chrome.exe")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn install_header(path: &Path, machine: u16) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = [0; 512];
    bytes[..2].copy_from_slice(b"MZ");
    bytes[60] = 64;
    bytes[64..68].copy_from_slice(b"PE\0\0");
    bytes[68..70].copy_from_slice(&machine.to_le_bytes());
    fs::write(path, bytes).unwrap();
}

pub fn signature_reading(publisher: &str) -> SignatureStatus {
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
