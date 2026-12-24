//! Signs the released Linux and Windows programs and checks the result.

#![forbid(unsafe_code)]

use cerebellum_bridge_protocol::peer_trailer_v2::{self, KeyId, LookupRefusal, PeerRole};
use cerebellum_bridge_protocol::{key_list_data_dir, peer_trust, BuiltInKey};
use cortexkit_trust::{
    check_successor, verify, FileStore, KeyListState, Purpose, TrustError, TrustRoot,
    VerifiedKeyList, MAX_ENVELOPE_BYTES,
};
use ed25519_dalek::{pkcs8::DecodePrivateKey, SigningKey, VerifyingKey};
use std::{
    collections::{btree_map::Entry, BTreeMap},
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
const USAGE: &str = "usage: peer-trailer trust-root | check-bundled-list | newest-key-list OUT FILE... | check-key --key-list FILE KEY_ID | check-private-key --key-list FILE KEY_ID | sign --key-list FILE KEY_ID PATH ROLE TRIPLE VERSION | verify --key-list FILE PATH ROLE TRIPLE | assert-unsigned PATH";
/// Stands in place of a key list's file for the key inside a tool without a root key.
const BUILT_IN: &str = "built-in";

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    #[cfg(feature = "bridge-test-identities")]
    if let Some(result) = rehearsal::run(&args) {
        return finish(result);
    }
    finish(run(
        &args,
        &root(),
        io::stdin().lock(),
        io::stdout(),
        io::stderr().lock(),
    ))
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
struct Root<'a> {
    /// The release scripts compare this word, so that a tool that trusts another
    /// root can't sign or check a release.
    name: &'static str,
    /// Without a root key, a release is signed and checked with this key alone.
    built_in: Option<BuiltInKey>,
    key: io::Result<TrustRoot>,
    bundled: &'a [&'a [u8]],
    /// The lowest list number a release may use.
    minimum_list: u64,
}

impl Root<'_> {
    fn trusted_key(&self) -> io::Result<&TrustRoot> {
        self.key
            .as_ref()
            .map_err(|error| io::Error::other(error.to_string()))
    }

    /// The keys behind `--key-list`.
    fn keys(&self, list: &OsStr) -> io::Result<Keys> {
        match self.built_in {
            Some(key) if list == BUILT_IN => Ok(Keys::BuiltIn(key)),
            Some(_) => Err(input_error(
                "this build has no CortexKit root key to check a key list with; use --key-list built-in",
            )),
            None => Ok(Keys::Listed(Box::new(read_list(self, list)?))),
        }
    }

    fn require_minimum(&self, list: &str, number: u64) -> io::Result<()> {
        if number < self.minimum_list {
            return Err(io::Error::other(format!(
                "{list} has number {number}, but this release needs number {} or newer",
                self.minimum_list
            )));
        }
        Ok(())
    }
}

enum Keys {
    BuiltIn(BuiltInKey),
    Listed(Box<VerifiedKeyList>),
}

impl Keys {
    /// The key that may sign something new. A retired one only vouches for programs
    /// that are already installed.
    fn active(&self, key_id: &str) -> io::Result<VerifyingKey> {
        match self {
            Self::BuiltIn(key) => key
                .look_up(key_id)
                .map_err(|_| input_error("the signing key isn't the one inside this build")),
            Self::Listed(list) => list.for_new(&Purpose::PeerCheck, key_id).map_err(|error| {
                io::Error::other(format!(
                    "the signing key isn't active in the key list: {error}"
                ))
            }),
        }
    }

    fn installed_peer(&self, key_id: &KeyId) -> Result<VerifyingKey, LookupRefusal> {
        match self {
            Self::BuiltIn(key) => key.look_up(key_id.as_str()),
            Self::Listed(list) => peer_trust::installed_peer_key(list, key_id),
        }
    }
}

#[cfg(not(feature = "bridge-test-identities"))]
fn root() -> Root<'static> {
    let key = cerebellum_bridge_protocol::production_root();
    Root {
        name: "production",
        built_in: key
            .is_none()
            .then_some(cerebellum_bridge_protocol::BUILT_IN_PEER_KEY),
        key: key.ok_or_else(|| {
            io::Error::other("this build has no CortexKit root key, so it can't check a key list")
        }),
        bundled: peer_trust::BUNDLED_LISTS,
        minimum_list: peer_trust::MINIMUM_RELEASE_LIST_NUMBER,
    }
}

#[cfg(feature = "bridge-test-identities")]
fn root() -> Root<'static> {
    Root {
        name: "throwaway",
        built_in: None,
        key: rehearsal::root(),
        bundled: &[],
        minimum_list: 0,
    }
}

fn run(
    args: &[OsString],
    root: &Root<'_>,
    stdin: impl Read,
    mut stdout: impl Write,
    stderr: impl Write,
) -> io::Result<()> {
    let [cmd, args @ ..] = args else {
        return Err(input_error(USAGE));
    };
    match (cmd.to_str(), args) {
        (Some("trust-root"), []) => writeln!(stdout, "{}", root.name),
        (Some("check-bundled-list"), []) => check_bundled_list(root),
        (Some("newest-key-list"), [out, files @ ..]) if !files.is_empty() => {
            newest_key_list(root, Path::new(out), files, stderr)
        }
        (Some("check-key"), [flag, list, key_id]) if flag == "--key-list" => {
            root.keys(list)?.active(field(key_id)?).map(drop)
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
            let keys = root.keys(list)?;
            peer_trailer_v2::verify(&mut File::open(path)?, role, field(target)?, |key_id| {
                keys.installed_peer(key_id)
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

/// Refuse a program whose own list is older than this release allows. That list
/// is the one a computer starts from, so it would accept a key withdrawn since.
fn check_bundled_list(root: &Root<'_>) -> io::Result<()> {
    let mut newest = 0;
    for bytes in root.bundled {
        let list = verify(bytes, root.trusted_key()?)
            .map_err(|error| io::Error::other(format!("bundled key list check failed: {error}")))?;
        newest = newest.max(list.seq());
    }
    if newest == 0 && root.minimum_list > 0 {
        return Err(io::Error::other(format!(
            "this program has no built-in key list, but this release needs number {} or newer",
            root.minimum_list
        )));
    }
    root.require_minimum("the built-in key list", newest)
}

fn newest_key_list(
    root: &Root<'_>,
    out: &Path,
    files: &[OsString],
    mut stderr: impl Write,
) -> io::Result<()> {
    let trusted_key = root.trusted_key()?;
    let mut verified = BTreeMap::new();
    for file in files {
        let path = Path::new(file);
        let candidate = read_candidate(path)
            .and_then(|bytes| verify(&bytes, trusted_key).map_err(io::Error::other));
        let list = match candidate {
            Ok(list) => list,
            Err(error) => {
                writeln!(stderr, "peer-trailer: skipping {path:?}: {error}")?;
                continue;
            }
        };
        let seq = list.seq();
        match verified.entry(seq) {
            Entry::Vacant(slot) => {
                slot.insert(list);
            }
            Entry::Occupied(slot) if slot.get().envelope_bytes() != list.envelope_bytes() => {
                return Err(io::Error::other(format!(
                    "downloaded key lists disagree at number {seq}: {} ({path:?})",
                    TrustError::ConflictingList
                )));
            }
            Entry::Occupied(_) => (),
        }
    }
    let (_, newest) = verified
        .last_key_value()
        .ok_or_else(|| input_error("no downloaded key list verified"))?;
    root.require_minimum("the newest downloaded key list", newest.seq())?;
    // Installed programs must be able to advance from the list shipped with them.
    for bytes in root.bundled {
        verify(bytes, trusted_key)
            .and_then(|bundled| check_successor(&bundled, newest))
            .map_err(|error| io::Error::other(format!("bundled key list check failed: {error}")))?;
    }
    fs::write(out, newest.envelope_bytes())
}

fn read_candidate(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_ENVELOPE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Remember an accepted list so that an older list is refused from then on.
fn read_list(root: &Root<'_>, file: &OsStr) -> io::Result<VerifiedKeyList> {
    let trusted_key = root.trusted_key()?;
    let list = fs::read(Path::new(file))
        .map_err(|_| input_error("could not read the file with the signed key list"))?;
    let refused = |error: &dyn std::fmt::Display| {
        io::Error::other(format!("the signed key list is refused: {error}"))
    };
    let data_dir = key_list_data_dir()?;
    fs::create_dir_all(&data_dir)?;
    let store = FileStore::new(data_dir, trusted_key.clone(), Duration::from_secs(5))
        .map_err(|error| refused(&error))?;
    let mut state = KeyListState::open(trusted_key.clone(), store, root.bundled)
        .map_err(|error| refused(&error))?;
    state.accept(&list).map_err(|error| refused(&error))?;
    let current = state.current().map_err(|error| refused(&error))?;
    current
        .cloned()
        .ok_or_else(|| input_error("the signed key list is refused"))
}

fn signing_key(
    root: &Root<'_>,
    list: &OsStr,
    key_id: &str,
    stdin: impl Read,
) -> io::Result<SigningKey> {
    let active = root.keys(list)?.active(key_id)?;
    let key = read_private_key(stdin)?;
    if key.verifying_key() != active {
        return Err(input_error("the private key doesn't belong to this ID"));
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
