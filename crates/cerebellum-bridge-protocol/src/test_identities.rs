//! Keys, key lists and signed programs for tests. The private keys are public
//! knowledge, so this module exists only in test builds, and
//! `trust_root/release_guard.rs` keeps it out of releases.

use crate::peer_trailer_v2::{self, PeerRole};
use crate::trust_root::BuiltInKey;
pub use cortexkit_trust::KeyState;
use cortexkit_trust::{issuer, FileStore, KeyListState, TrustRoot};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Names the folder that holds the key list in test builds. They have no default,
/// so that no test can read the person's own CortexKit data folder.
pub const DATA_DIR_ENV: &str = "CK_BRIDGE_TEST_DATA_DIR";
/// When set, test builds on Linux act as if the kernel had no `SO_PEERPIDFD`, like
/// every kernel before 6.5.
pub const NO_PEER_PIDFD_ENV: &str = "CK_BRIDGE_TEST_NO_PEER_PIDFD";
/// What test builds on Linux write into their checkpoint file, below the step, when
/// the kernel has handed them the connected process.
pub const PEER_FROM_PIDFD: &str = "peer from SO_PEERPIDFD";
/// The same, when they opened the process by the ID that the socket reports.
pub const PEER_FROM_PROCESS_ID: &str = "peer from its process ID";
/// When set, test builds accept only [`built_in_key`] and read no key list, the way a
/// release without a root key does.
pub const BUILT_IN_KEY_ENV: &str = "CK_BRIDGE_TEST_BUILT_IN_KEY";
/// The signer of ordinary test programs.
pub const TEST_SIGNER: &str = "bridge-test-peer-1";
const ROOT_ID: &str = "bridge-test-root";

/// The root that test builds trust.
pub fn root() -> TrustRoot {
    TrustRoot {
        key_id: ROOT_ID.into(),
        public_key: root_key().verifying_key(),
    }
}

fn root_key() -> SigningKey {
    key(ROOT_ID)
}

/// The key pair that test key lists contain under this ID.
pub fn key(key_id: &str) -> SigningKey {
    let seed = Sha256::digest(format!("cerebellum bridge test key {key_id}"));
    SigningKey::from_bytes(&seed.into())
}

/// The key of [`TEST_SIGNER`] as a program without a root key carries it.
pub fn built_in_key() -> BuiltInKey {
    BuiltInKey {
        key_id: TEST_SIGNER,
        public_key: key(TEST_SIGNER).verifying_key().to_bytes(),
    }
}

pub fn data_dir() -> io::Result<PathBuf> {
    std::env::var_os(DATA_DIR_ENV)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "test builds need CK_BRIDGE_TEST_DATA_DIR, an absolute path",
            )
        })
}

/// Store a list of peer keys signed by the test root, as the program that
/// fetches lists would. `seq` must be higher than that of the stored list.
pub fn install_key_list(data_dir: &Path, seq: u64, keys: &[(&str, KeyState)]) -> io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let keys: Vec<_> = keys
        .iter()
        .map(|&(id, state)| (id, key(id).verifying_key(), state))
        .collect();
    let list = sign_key_list(ROOT_ID, &root_key(), seq, &keys);
    let store =
        FileStore::new(data_dir, root(), Duration::from_secs(5)).map_err(io::Error::other)?;
    KeyListState::open(root(), store, &[])
        .and_then(|mut state| state.accept(&list))
        .map(drop)
        .map_err(io::Error::other)
}

/// Store the list that most tests need: only [`TEST_SIGNER`], active.
pub fn install_default_key_list(data_dir: &Path) -> io::Result<()> {
    install_key_list(data_dir, 1, &[(TEST_SIGNER, KeyState::Active)])
}

/// A signed list of peer keys in the form that CortexKit publishes.
pub fn sign_key_list(
    root_id: &str,
    root_key: &SigningKey,
    seq: u64,
    keys: &[(&str, VerifyingKey, KeyState)],
) -> Vec<u8> {
    let keys: Vec<_> = keys
        .iter()
        .map(|(key_id, key, state)| {
            serde_json::json!({
                "purpose": "peer-check",
                "key_id": key_id,
                "public_key": hex(key.as_bytes()),
                "state": match state {
                    KeyState::Active => "active",
                    KeyState::Retired => "retired",
                    KeyState::Compromised => "compromised",
                },
            })
        })
        .collect();
    let document = serde_json::json!({
        "format": cortexkit_trust::FORMAT,
        "seq": seq,
        "issued_at": "2026-12-01T00:00:00Z",
        "keys": keys,
    })
    .to_string();
    let signature = root_key.sign(&issuer::signing_input(document.as_bytes()));
    serde_json::json!({
        "document": document,
        "key_id": root_id,
        "signature": hex(&signature.to_bytes()),
    })
    .to_string()
    .into_bytes()
}

/// Sign a program in place with the test key of this ID.
pub fn sign_image(path: &Path, key_id: &str, role: PeerRole, target: &str) -> io::Result<()> {
    let mut image = File::options().read(true).write(true).open(path)?;
    peer_trailer_v2::append(&mut image, &key(key_id), key_id, role, target, "0.0.0-test")
        .map_err(io::Error::other)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
