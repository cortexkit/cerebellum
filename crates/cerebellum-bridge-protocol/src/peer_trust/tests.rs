use super::*;
use crate::peer_trailer_v2::Refusal;
use crate::test_identities::{
    built_in_key, install_key_list, key, root, sign_key_list, KeyState, TEST_SIGNER,
};
use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const TARGET: &str = "x86_64-unknown-linux-gnu";
const NEVER: Duration = Duration::from_secs(3600);
const OTHER: &str = "other-peer";
use KeyState::{Active, Compromised, Retired};

struct DataDir(PathBuf);

impl DataDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "ck-peer-trust-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn list(&self, seq: u64, keys: &[(&str, KeyState)]) {
        install_key_list(&self.0, seq, keys).unwrap();
    }

    fn trust(&self, interval: Duration) -> PeerTrust {
        PeerTrust::for_test(
            self.0.clone(),
            #[cfg(any(target_os = "linux", windows))]
            self.0.clone(),
            interval,
        )
    }

    fn store(&self) -> PathBuf {
        self.0
            .join("trust")
            .join(crate::test_identities::root().key_id)
    }

    /// Hold the lock that a program takes while it replaces the list.
    fn lock_store(&self) -> File {
        let lock = File::options()
            .read(true)
            .write(true)
            .open(self.store().join("lock"))
            .unwrap();
        lock.lock().unwrap();
        lock
    }
}

impl Drop for DataDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn image(signer: &str) -> Cursor<Vec<u8>> {
    let mut image = Cursor::new(b"image".to_vec());
    peer_trailer_v2::append(
        &mut image,
        &key(signer),
        signer,
        PeerRole::Host,
        TARGET,
        "1",
    )
    .unwrap();
    image
}

fn connect(trust: &PeerTrust, signer: &str) -> Result<OpenPeer, Refusal> {
    trust
        .verify(&mut image(signer), PeerRole::Host, TARGET)
        .map_err(|error| match error {
            VerifyError::Refused(refusal) => refusal,
            VerifyError::Read(error) => panic!("{error}"),
        })
}

/// An open connection that records whether it was told to close.
struct Connection {
    _peer: OpenPeer,
    closed: Arc<AtomicBool>,
}

impl Connection {
    fn open(trust: &PeerTrust, signer: &str) -> Self {
        let peer = connect(trust, signer).unwrap();
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        peer.on_withdrawn(move || assert!(!flag.swap(true, Ordering::SeqCst)));
        Self {
            _peer: peer,
            closed,
        }
    }

    fn closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }
}

fn wait_until(what: &str, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_new_peer_is_judged_by_the_state_of_its_key() {
    let data = DataDir::new();
    data.list(
        1,
        &[
            (TEST_SIGNER, Active),
            ("retired", Retired),
            ("compromised", Compromised),
        ],
    );
    let trust = data.trust(NEVER);
    for (signer, refusal) in [
        (TEST_SIGNER, None),
        ("retired", None),
        ("compromised", Some(Refusal::CompromisedKey)),
        ("unlisted", Some(Refusal::UnknownKey)),
    ] {
        assert_eq!(connect(&trust, signer).err(), refusal, "{signer}");
    }
}

#[test]
fn a_bundled_list_starts_an_empty_store_but_never_replaces_a_newer_list() {
    let data = DataDir::new();
    let root = root();
    let bundled = sign_key_list(
        &root.key_id,
        &key(&root.key_id),
        1,
        &[(TEST_SIGNER, key(TEST_SIGNER).verifying_key(), Active)],
    );
    let open = || open_store(&root, || Ok(data.0.clone()), &[&bundled]).unwrap();
    assert_eq!(open().current().unwrap().unwrap().seq(), 1);

    data.list(2, &[(TEST_SIGNER, Compromised)]);
    let reopened = open();
    let newest = reopened.current().unwrap().unwrap();
    assert_eq!(newest.seq(), 2);
    assert_eq!(
        newest.for_installed_peer(TEST_SIGNER).unwrap_err().kind,
        RefusalKind::Compromised
    );
}

#[test]
fn a_missing_damaged_or_foreign_list_refuses_every_peer() {
    let data = DataDir::new();
    let refused = |trust: &PeerTrust| connect(trust, TEST_SIGNER).err();
    let unusable = Some(Refusal::LocalStateUnusable);
    let trust = data.trust(NEVER);
    assert_eq!(refused(&trust), unusable, "no list was ever stored");
    assert_eq!(refused(&data_dir_missing()), unusable);

    // The same running program accepts peers as soon as a list exists.
    data.list(1, &[(TEST_SIGNER, Active)]);
    assert_eq!(refused(&trust), None);

    let keys = data.store().join("keys.json");
    let good = fs::read(&keys).unwrap();
    fs::write(&keys, b"{}").unwrap();
    assert_eq!(refused(&data.trust(NEVER)), unusable, "a damaged list");
    fs::write(&keys, good).unwrap();
    assert_eq!(refused(&data.trust(NEVER)), None);
}

fn data_dir_missing() -> PeerTrust {
    let missing = Path::new("/no/such/ck-folder");
    PeerTrust::for_test(
        missing.into(),
        #[cfg(any(target_os = "linux", windows))]
        missing.into(),
        NEVER,
    )
}

/// A program without a root key, with a test key in place of the real one.
fn with_built_in_key() -> PeerTrust {
    PeerTrust::new(
        KeySource::BuiltIn(built_in_key()),
        &[],
        Box::new(|| panic!("a program without a root key looks for no key list")),
        #[cfg(any(target_os = "linux", windows))]
        Box::new(|| panic!("the test names no install folder")),
        Duration::ZERO,
        || panic!("a key that can't be withdrawn needs no recheck"),
    )
}

#[test]
fn without_a_root_key_only_the_built_in_key_counts() {
    let trust = with_built_in_key();
    let connection = Connection::open(&trust, TEST_SIGNER);
    assert_eq!(connect(&trust, OTHER).err(), Some(Refusal::UnknownKey));
    assert!(!connection.closed());
    assert!(!lock(&trust.0.open).rechecking);

    // The right name on another key's signature.
    let mut forged = Cursor::new(b"image".to_vec());
    let role = PeerRole::Host;
    peer_trailer_v2::append(&mut forged, &key(OTHER), TEST_SIGNER, role, TARGET, "1").unwrap();
    assert!(matches!(
        trust.verify(&mut forged, role, TARGET),
        Err(VerifyError::Refused(Refusal::BadSignature))
    ));
    // The role and the system count as they do with a key list.
    for (role, target) in [
        (PeerRole::Cerebellum, TARGET),
        (PeerRole::Host, "aarch64-unknown-linux-gnu"),
    ] {
        assert!(trust.verify(&mut image(TEST_SIGNER), role, target).is_err());
    }
}

/// The key signs programs and nothing else: what it signed for another purpose
/// doesn't count here, even over the same content.
#[test]
fn a_signature_of_the_built_in_key_for_another_purpose_is_refused() {
    use cortexkit_trust::issuer;
    use ed25519_dalek::Signer;

    let trust = with_built_in_key();
    let genuine = image(TEST_SIGNER).into_inner();
    // The file ends in the signed fields, the signature, their length and the format's name.
    let signature = genuine.len() - 12 - 64..genuine.len() - 12;
    let fields = &genuine[b"image".len()..signature.start];
    for other in [fields.to_vec(), issuer::signing_input(fields).to_vec()] {
        let mut changed = genuine.clone();
        changed[signature.clone()].copy_from_slice(&key(TEST_SIGNER).sign(&other).to_bytes());
        assert!(matches!(
            trust.verify(&mut Cursor::new(changed), PeerRole::Host, TARGET),
            Err(VerifyError::Refused(Refusal::BadSignature))
        ));
    }
}

#[cfg(not(feature = "bridge-test-identities"))]
#[test]
fn a_release_carries_cortexkits_signing_key_and_no_test_key() {
    use sha2::{Digest, Sha256};

    let built_in = crate::BUILT_IN_PEER_KEY;
    assert_eq!(built_in.key_id, "cerebellum-peer-1");
    assert_eq!(
        format!("{:x}", Sha256::digest(built_in.public_key)),
        "8651c569c921d918fc96f5300152304bf6e2c0746b1bcd9ce543498b900fb5fa"
    );
    built_in.look_up(built_in.key_id).unwrap();

    let trust = PeerTrust::for_build(|| ());
    assert_eq!(
        connect(&trust, TEST_SIGNER).err(),
        Some(Refusal::UnknownKey)
    );
    let mut forged = Cursor::new(b"image".to_vec());
    let (role, signer) = (PeerRole::Host, key(TEST_SIGNER));
    peer_trailer_v2::append(&mut forged, &signer, built_in.key_id, role, TARGET, "1").unwrap();
    assert!(matches!(
        trust.verify(&mut forged, role, TARGET),
        Err(VerifyError::Refused(Refusal::BadSignature))
    ));
}

#[test]
fn an_image_that_cannot_be_read_is_not_accepted() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::ErrorKind::PermissionDenied.into())
        }
    }
    impl Seek for Broken {
        fn seek(&mut self, _: std::io::SeekFrom) -> io::Result<u64> {
            Ok(1000)
        }
    }
    let data = DataDir::new();
    let result = data
        .trust(NEVER)
        .verify(&mut Broken, PeerRole::Host, TARGET);
    let error = io::Error::from(result.unwrap_err());
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(error.to_string(), "could not read the peer image");
}

#[test]
fn a_recheck_closes_every_peer_of_a_compromised_signer() {
    let data = DataDir::new();
    data.list(1, &[(TEST_SIGNER, Active), (OTHER, Active)]);
    let trust = data.trust(Duration::from_millis(20));
    let first = Connection::open(&trust, TEST_SIGNER);
    let second = Connection::open(&trust, TEST_SIGNER);
    let other = Connection::open(&trust, OTHER);
    data.list(2, &[(TEST_SIGNER, Compromised), (OTHER, Retired)]);
    wait_until("both peers close", || first.closed() && second.closed());
    std::thread::sleep(Duration::from_millis(60));
    assert!(!other.closed(), "a retired key keeps its peers");
}

#[test]
fn a_newer_list_found_by_one_connection_rechecks_the_others() {
    let data = DataDir::new();
    data.list(1, &[(TEST_SIGNER, Active), (OTHER, Active)]);
    let trust = data.trust(NEVER);
    let first = Connection::open(&trust, TEST_SIGNER);
    let second = Connection::open(&trust, OTHER);
    data.list(2, &[(TEST_SIGNER, Compromised), (OTHER, Active)]);
    assert!(!first.closed());
    drop(Connection::open(&trust, OTHER));
    assert!(first.closed());
    assert!(!second.closed());
}

#[test]
fn one_busy_recheck_keeps_the_peers_and_the_second_closes_them() {
    let data = DataDir::new();
    data.list(1, &[(TEST_SIGNER, Active), (OTHER, Active)]);
    let trust = data.trust(NEVER);
    let peers = [TEST_SIGNER, OTHER].map(|signer| Connection::open(&trust, signer));
    let closed = || peers.each_ref().map(Connection::closed);

    // A newer list makes the reader want the lock that the writer still holds.
    let list = |seq| data.list(seq, &[(TEST_SIGNER, Active), (OTHER, Active)]);
    list(2);
    let writer = data.lock_store();
    trust.0.recheck();
    assert_eq!(closed(), [false; 2]);
    // A new peer needs a current list at once, but its refusal doesn't count as
    // the second busy recheck of the open peers.
    assert_eq!(
        connect(&trust, TEST_SIGNER).err(),
        Some(Refusal::LocalStateUnusable)
    );
    assert_eq!(closed(), [false; 2]);
    drop(writer);

    // A successful read in between starts the count again.
    trust.0.recheck();
    list(3);
    let writer = data.lock_store();
    trust.0.recheck();
    assert_eq!(closed(), [false; 2]);
    trust.0.recheck();
    assert_eq!(closed(), [true; 2]);
    drop(writer);
}

#[test]
fn a_damaged_store_closes_every_peer() {
    let data = DataDir::new();
    data.list(1, &[(TEST_SIGNER, Active), (OTHER, Active)]);
    for by_new_peer in [false, true] {
        let trust = data.trust(NEVER);
        let peers = [TEST_SIGNER, OTHER].map(|signer| Connection::open(&trust, signer));
        let floor = data.store().join("floor");
        let good = fs::read(&floor).unwrap();
        fs::write(&floor, b"damaged").unwrap();
        if by_new_peer {
            assert!(connect(&trust, OTHER).is_err());
        } else {
            trust.0.recheck();
        }
        assert!(peers.iter().all(Connection::closed));
        fs::write(&floor, good).unwrap();
    }
}

#[test]
fn a_key_withdrawn_while_the_peer_is_still_being_checked_is_not_missed() {
    let data = DataDir::new();
    data.list(1, &[(TEST_SIGNER, Active), (OTHER, Active)]);
    let trust = data.trust(NEVER);
    // This peer has passed all checks but isn't registered as open yet.
    let signer = trust
        .verify_signer(&mut image(TEST_SIGNER), PeerRole::Host, TARGET)
        .unwrap();
    let registered = connect(&trust, TEST_SIGNER).unwrap();
    data.list(2, &[(TEST_SIGNER, Compromised), (OTHER, Active)]);
    drop(connect(&trust, OTHER).unwrap());
    assert!(matches!(
        trust.open(signer),
        Err(VerifyError::Refused(Refusal::CompromisedKey))
    ));

    // The key was withdrawn before the connection's owner said how to close it.
    let closed = Arc::new(AtomicBool::new(false));
    let flag = closed.clone();
    registered.on_withdrawn(move || flag.store(true, Ordering::SeqCst));
    assert!(closed.load(Ordering::SeqCst));
}

#[test]
fn rechecks_run_only_while_a_peer_is_connected() {
    let data = DataDir::new();
    data.list(1, &[(TEST_SIGNER, Active)]);
    let trust = data.trust(Duration::from_millis(5));
    let rechecking = || lock(&trust.0.open).rechecking;
    assert!(!rechecking());
    for _ in 0..2 {
        let first = connect(&trust, TEST_SIGNER).unwrap();
        let second = connect(&trust, TEST_SIGNER).unwrap();
        drop(first);
        std::thread::sleep(Duration::from_millis(30));
        assert!(rechecking());
        drop(second);
        wait_until("the recheck thread ends", || !rechecking());
    }
    // Only this test and the list of peers still hold the trust: no thread does.
    wait_until("the thread lets go", || Arc::strong_count(&trust.0) == 1);
}
