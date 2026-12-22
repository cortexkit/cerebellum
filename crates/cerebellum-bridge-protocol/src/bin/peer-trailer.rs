//! Signs the released Linux and Windows programs and checks the result.

#![forbid(unsafe_code)]

use cerebellum_bridge_protocol::peer_trailer_v2::{self, PeerRole};
use cerebellum_bridge_protocol::{key_list_data_dir, peer_trust};
use cortexkit_trust::{FileStore, KeyListState, Purpose, TrustRoot, VerifiedKeyList};
use ed25519_dalek::{pkcs8::DecodePrivateKey, SigningKey, VerifyingKey};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::ExitCode,
    time::Duration,
};
use zeroize::Zeroizing;

#[cfg(feature = "bridge-test-identities")]
#[path = "peer-trailer/rehearsal.rs"]
mod rehearsal;
#[cfg(all(test, feature = "bridge-test-identities"))]
#[path = "peer-trailer/tests.rs"]
mod tests;

const MAX_PEM_LEN: usize = 4096;
const USAGE: &str = "usage: peer-trailer trust-root | check-key --key-list FILE KEY_ID | check-private-key --key-list FILE KEY_ID | sign --key-list FILE KEY_ID PATH ROLE TRIPLE VERSION | verify --key-list FILE PATH ROLE TRIPLE | assert-unsigned PATH";

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    #[cfg(feature = "bridge-test-identities")]
    if let Some(result) = rehearsal::run(&args) {
        return finish(result);
    }
    finish(run(&args, &root(), io::stdin().lock(), io::stdout()))
}

fn finish(result: io::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("peer-trailer: {error}");
            ExitCode::FAILURE
        }
    }
}

/// A key list, and with it every signing key, counts only under this root.
struct Root {
    /// The release scripts compare this word, so that a tool that trusts another
    /// root can't sign or check a release.
    name: &'static str,
    key: io::Result<TrustRoot>,
}

#[cfg(not(feature = "bridge-test-identities"))]
fn root() -> Root {
    Root {
        name: "production",
        key: cerebellum_bridge_protocol::production_root().ok_or_else(|| {
            io::Error::other(
                "this build has no CortexKit root key, so Linux and Windows releases can't be signed or checked",
            )
        }),
    }
}

#[cfg(feature = "bridge-test-identities")]
fn root() -> Root {
    Root {
        name: "throwaway",
        key: rehearsal::root(),
    }
}

fn run(args: &[OsString], root: &Root, stdin: impl Read, mut stdout: impl Write) -> io::Result<()> {
    let [cmd, args @ ..] = args else {
        return Err(input_error(USAGE));
    };
    match (cmd.to_str(), args) {
        (Some("trust-root"), []) => writeln!(stdout, "{}", root.name),
        (Some("check-key"), [flag, list, key_id]) if flag == "--key-list" => {
            active_key(&read_list(root, list)?, field(key_id)?).map(drop)
        }
        (Some("check-private-key"), [flag, list, key_id]) if flag == "--key-list" => {
            signing_key(root, list, field(key_id)?, stdin).map(drop)
        }
        (Some("sign"), [flag, list, key_id, path, role, target, version])
            if flag == "--key-list" =>
        {
            let role = parse_release_role(role)?;
            let key_id = field(key_id)?;
            let key = signing_key(root, list, key_id, stdin)?;
            let mut image = File::options().read(true).write(true).open(path)?;
            peer_trailer_v2::append(
                &mut image,
                &key,
                key_id,
                role,
                field(target)?,
                field(version)?,
            )
            .map_err(io::Error::other)
        }
        (Some("verify"), [flag, list, path, role, target]) if flag == "--key-list" => {
            let role = parse_release_role(role)?;
            let list = read_list(root, list)?;
            peer_trailer_v2::verify(&mut File::open(path)?, role, field(target)?, |key_id| {
                peer_trust::installed_peer_key(&list, key_id)
            })?;
            Ok(())
        }
        (Some("assert-unsigned"), [path]) => {
            if peer_trailer_v2::has_trailer_marker(&mut File::open(path)?)? {
                return Err(input_error("image ends in peer trailer magic"));
            }
            Ok(())
        }
        _ => Err(input_error(USAGE)),
    }
}

/// Check the list in `file` and remember it in this computer's key list store, so
/// that an older list is refused from then on. On a new build runner the store is
/// empty, and nothing here can tell whether `file` is the newest list.
fn read_list(root: &Root, file: &OsStr) -> io::Result<VerifiedKeyList> {
    let root = root
        .key
        .as_ref()
        .map_err(|error| io::Error::other(error.to_string()))?;
    let list = fs::read(Path::new(file))
        .map_err(|_| input_error("could not read the file with the signed key list"))?;
    let refused = |error: &dyn std::fmt::Display| {
        io::Error::other(format!("the signed key list is refused: {error}"))
    };
    let data_dir = key_list_data_dir()?;
    fs::create_dir_all(&data_dir)?;
    let store = FileStore::new(data_dir, root.clone(), Duration::from_secs(5))
        .map_err(|error| refused(&error))?;
    let mut state =
        KeyListState::open(root.clone(), store, &[]).map_err(|error| refused(&error))?;
    state.accept(&list).map_err(|error| refused(&error))?;
    let current = state.current().map_err(|error| refused(&error))?;
    current
        .cloned()
        .ok_or_else(|| input_error("the signed key list is refused"))
}

/// Only an active key signs something new. A retired one still vouches for
/// programs that are already installed.
fn active_key(list: &VerifiedKeyList, key_id: &str) -> io::Result<VerifyingKey> {
    list.for_new(&Purpose::PeerCheck, key_id).map_err(|error| {
        io::Error::other(format!(
            "the signing key isn't active in the key list: {error}"
        ))
    })
}

fn signing_key(
    root: &Root,
    list: &OsStr,
    key_id: &str,
    stdin: impl Read,
) -> io::Result<SigningKey> {
    let listed = active_key(&read_list(root, list)?, key_id)?;
    let key = read_private_key(stdin)?;
    if key.verifying_key() != listed {
        return Err(input_error(
            "the private key doesn't belong to this ID in the key list",
        ));
    }
    Ok(key)
}

fn read_private_key(mut stdin: impl Read) -> io::Result<SigningKey> {
    let mut pem = Zeroizing::new([0; MAX_PEM_LEN + 1]);
    let mut len = 0;
    while len < pem.len() {
        let read = stdin.read(&mut pem[len..])?;
        if read == 0 {
            break;
        }
        len += read;
    }
    let invalid_key = || input_error("expected a PKCS#8 Ed25519 private key in PEM on stdin");
    if len > MAX_PEM_LEN {
        return Err(invalid_key());
    }
    let text = std::str::from_utf8(&pem[..len]).map_err(|_| invalid_key())?;
    SigningKey::from_pkcs8_pem(text).map_err(|_| invalid_key())
}

fn parse_release_role(value: &OsStr) -> io::Result<PeerRole> {
    let role = field(value)?.parse()?;
    if role == PeerRole::TestParent {
        return Err(input_error("test-parent is forbidden for releases"));
    }
    Ok(role)
}

fn field(value: &OsStr) -> io::Result<&str> {
    value
        .to_str()
        .ok_or_else(|| input_error("non-UTF-8 trailer field"))
}

fn input_error(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
