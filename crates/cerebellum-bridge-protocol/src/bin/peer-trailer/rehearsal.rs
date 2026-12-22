//! What only a test build of the signing tool can do. A release rehearsal signs
//! with a key made on the spot, which can't be in a list signed by the production
//! root. So the rehearsal makes its own root and list too, and then runs the same
//! signing and checking commands as a release. The programs it signs are ordinary
//! release builds: they don't know that root and refuse each other.

use super::{field, input_error, read_private_key};
use cerebellum_bridge_protocol::test_identities::{self, KeyState};
use cortexkit_trust::TrustRoot;
use ed25519_dalek::{pkcs8::DecodePublicKey, VerifyingKey};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

/// Names the PEM file with the public half of the throwaway root.
const ROOT_ENV: &str = "CK_BRIDGE_REHEARSAL_ROOT";
const ROOT_ID: &str = "rehearsal-root";

pub(super) fn root() -> io::Result<TrustRoot> {
    let file = env::var_os(ROOT_ENV)
        .ok_or_else(|| input_error("test builds need CK_BRIDGE_REHEARSAL_ROOT"))?;
    let public_key = VerifyingKey::from_public_key_pem(&fs::read_to_string(file)?)
        .map_err(|_| input_error("expected an Ed25519 public key in CK_BRIDGE_REHEARSAL_ROOT"))?;
    Ok(TrustRoot {
        key_id: ROOT_ID.into(),
        public_key,
    })
}

/// `None` for a command that every build of the tool has.
pub(super) fn run(args: &[OsString]) -> Option<io::Result<()>> {
    let [cmd, args @ ..] = args else {
        return None;
    };
    match (cmd.to_str(), args) {
        // Write a list that holds one active signing key to standard output.
        (Some("rehearsal-key-list"), [key_id, root_pem, key_pem]) => Some((|| {
            let root = read_private_key(File::open(root_pem)?)?;
            let key = read_private_key(File::open(key_pem)?)?.verifying_key();
            let keys = [(field(key_id)?, key, KeyState::Active)];
            io::stdout().write_all(&test_identities::sign_key_list(ROOT_ID, &root, 1, &keys))
        })()),
        // For fixtures that aren't written in Rust: the list and signer that
        // programs built with the test root trust.
        (Some("test-key-list"), [data_dir]) => Some(test_identities::install_default_key_list(
            Path::new(data_dir),
        )),
        (Some("test-sign"), [path, role, target]) => Some((|| {
            test_identities::sign_image(
                Path::new(path),
                test_identities::TEST_SIGNER,
                field(role)?.parse()?,
                field(target)?,
            )
        })()),
        _ => None,
    }
}
