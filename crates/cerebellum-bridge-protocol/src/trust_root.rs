//! The one key that this program trusts without looking it up: CortexKit's root
//! key, which signs the list of all other keys, or the signing key of bridge peers
//! itself in a release that has no root key yet.

use crate::peer_trailer_v2::LookupRefusal;
use cortexkit_trust::TrustRoot;
use ed25519_dalek::VerifyingKey;
use std::io;
use std::path::PathBuf;

#[cfg(feature = "bridge-test-identities")]
mod release_guard;

/// CortexKit's root key. It doesn't exist yet. Until it does, no key list can be
/// checked, and [`BUILT_IN_PEER_KEY`] decides alone.
pub fn production_root() -> Option<TrustRoot> {
    None
}

/// The key that signs the Linux and Windows programs of a release without a root
/// key. A computer accepts it until it gets a newer release, so replacing a stolen
/// key takes a release, too. The change that adds the root key removes this one.
/// Both programs come in one package, so none ever needs both ways.
///
/// Its SHA-256 is `8651c569c921d918fc96f5300152304bf6e2c0746b1bcd9ce543498b900fb5fa`.
#[cfg(not(feature = "bridge-test-identities"))]
pub static BUILT_IN_PEER_KEY: BuiltInKey = BuiltInKey {
    key_id: "cerebellum-peer-1",
    public_key: [
        0x10, 0xff, 0x80, 0x37, 0xf9, 0x0f, 0xef, 0x8b, 0x03, 0x23, 0xec, 0x91, 0x2e, 0x89, 0x78,
        0x88, 0x2d, 0xb8, 0x06, 0x77, 0x77, 0x6d, 0x52, 0xd0, 0x01, 0x38, 0x4f, 0xf6, 0xf8, 0x20,
        0xf6, 0xb4,
    ],
};

/// A signing key for bridge peers, and for nothing else, that is part of a program.
#[derive(Clone, Copy)]
pub struct BuiltInKey {
    pub key_id: &'static str,
    pub public_key: [u8; 32],
}

impl BuiltInKey {
    pub fn look_up(&self, key_id: &str) -> Result<VerifyingKey, LookupRefusal> {
        if key_id != self.key_id {
            return Err(LookupRefusal::UnknownKey);
        }
        VerifyingKey::from_bytes(&self.public_key).map_err(|_| LookupRefusal::UnknownKey)
    }
}

/// Where the keys come from that bridge peers must be signed with.
pub(crate) enum KeySource {
    /// Only this key counts. No key list is read.
    BuiltIn(BuiltInKey),
    /// The keys of the newest list that this root has signed.
    List(TrustRoot),
}

#[cfg(not(feature = "bridge-test-identities"))]
pub(crate) fn key_source() -> KeySource {
    production_root().map_or(KeySource::BuiltIn(BUILT_IN_PEER_KEY), KeySource::List)
}

/// Test builds trust only test keys, in one way or the other.
#[cfg(feature = "bridge-test-identities")]
pub(crate) fn key_source() -> KeySource {
    use crate::test_identities;
    if std::env::var_os(test_identities::BUILT_IN_KEY_ENV).is_some() {
        KeySource::BuiltIn(test_identities::built_in_key())
    } else {
        KeySource::List(test_identities::root())
    }
}

/// The CortexKit data folder. It holds the key list, which other CortexKit
/// programs keep up to date.
#[cfg(not(feature = "bridge-test-identities"))]
pub fn key_list_data_dir() -> io::Result<PathBuf> {
    cortexkit_paths::cortexkit_data_dir().map_err(io::Error::other)
}

/// Test builds never fall back to the person's CortexKit data folder.
#[cfg(feature = "bridge-test-identities")]
pub fn key_list_data_dir() -> io::Result<PathBuf> {
    crate::test_identities::data_dir()
}
