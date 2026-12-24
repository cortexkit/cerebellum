//! Which bridge peers this program accepts, and for how long.
//!
//! A program without a root key accepts the one key that it carries, and none of
//! the following applies to it. With a root key, every new peer's program is
//! checked against the newest key list on this computer. While a peer is connected, the list is read again about once a
//! minute, and all open peers are checked again whenever a newer list turns up,
//! whichever peer or recheck found it. Nothing here fetches a list.
//!
//! The age of a list isn't checked: a computer that was offline for months must
//! keep working. So a withdrawn key is refused only once a list that withdraws it
//! has reached this computer. The number of a list only stops an older one from
//! replacing a newer one that is stored here. If the stored list is deleted while
//! no program is running, the newest list shipped inside the program counts again.
//! That is why a release that withdraws a key must ship the list that does so.
//!
//! The rechecks run on a thread that exists only while a peer is open. The bridge
//! itself exchanges nothing at regular intervals that they could use instead.

use crate::peer_trailer_v2::{self, KeyId, LookupRefusal, PeerRole, VerifyError};
use crate::trust_root::{self, KeySource};
use cortexkit_trust::{
    FileStore, KeyListState, RefusalKind, Reloaded, TrustError, TrustRoot, VerifiedKeyList,
};
use ed25519_dalek::VerifyingKey;
use std::collections::BTreeMap;
use std::io::{self, Read, Seek};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

/// How long a withdrawn key can stay in use on an open connection.
const RECHECK_INTERVAL: Duration = Duration::from_secs(60);
/// Checking a peer has a deadline of one second in total, so waiting for another
/// program to finish writing the list may take only a part of that.
const LOCK_TIMEOUT: Duration = Duration::from_millis(250);
/// Production lists shipped inside the program, tried when the stored one is older.
#[cfg(not(feature = "bridge-test-identities"))]
pub const BUNDLED_LISTS: &[&[u8]] = &[
    // When the first production list is available, add:
    // include_bytes!("../resources/cortexkit-keys.json"),
];
/// The lowest list number a release may use, both for the list it downloads and
/// for the newest one in [`BUNDLED_LISTS`]. Raise it to the number of the list
/// that withdraws a key, in the release that ships that list. A build machine
/// remembers no earlier list, so without this number it would accept an old list
/// in which a stolen key still counts. Lists are numbered from 1; 0 means that no
/// list exists yet.
pub const MINIMUM_RELEASE_LIST_NUMBER: u64 = 0;

/// Look up a peer that is already installed: retired keys still count.
pub fn installed_peer_key(
    list: &VerifiedKeyList,
    key_id: &KeyId,
) -> Result<VerifyingKey, LookupRefusal> {
    list.for_installed_peer(key_id.as_str())
        .map_err(|refusal| match refusal.kind {
            RefusalKind::Compromised => LookupRefusal::CompromisedKey,
            RefusalKind::LocalStateDamaged => LookupRefusal::LocalStateUnusable,
            _ => LookupRefusal::UnknownKey,
        })
}

/// The key list of this computer and the open peers that depend on it. Clones
/// share both.
#[derive(Clone)]
pub struct PeerTrust(Arc<Shared>);

type Folder = Box<dyn Fn() -> io::Result<PathBuf> + Send + Sync>;

struct Shared {
    source: KeySource,
    bundled: &'static [&'static [u8]],
    data_dir: Folder,
    #[cfg(any(target_os = "linux", windows))]
    install_folder: Folder,
    interval: Duration,
    enter_thread: fn(),
    /// Held while reading files. Taken before `open` when both are needed.
    keys: Mutex<Keys>,
    /// Held only briefly, so that dropping an [`OpenPeer`] never waits for a file.
    open: Mutex<Open>,
    peer_left: Condvar,
}

#[derive(Default)]
struct Keys {
    state: Option<KeyListState<FileStore>>,
    /// The last recheck found the list locked by a writer.
    was_busy: bool,
}

#[derive(Default)]
struct Open {
    next_id: u64,
    peers: BTreeMap<u64, Entry>,
    rechecking: bool,
}

struct Entry {
    signer: KeyId,
    closing: Closing,
}

type Close = Box<dyn FnOnce() + Send>;

enum Closing {
    /// The owner of the connection hasn't said yet how to close it.
    Unset,
    Ready(Close),
    Closed,
}

enum Reading {
    Unchanged,
    Advanced,
    Busy,
    Unusable,
}

impl PeerTrust {
    /// The trust of this build: its built-in key, or its root key and the key list
    /// in the CortexKit data folder, and peers that run from the install folder.
    /// `enter_thread` runs first on every thread started here.
    pub fn for_build(enter_thread: fn()) -> Self {
        Self::new(
            trust_root::key_source(),
            #[cfg(not(feature = "bridge-test-identities"))]
            BUNDLED_LISTS,
            #[cfg(feature = "bridge-test-identities")]
            &[],
            Box::new(trust_root::key_list_data_dir),
            #[cfg(any(target_os = "linux", windows))]
            Box::new(crate::install_place::own_folder),
            RECHECK_INTERVAL,
            enter_thread,
        )
    }

    fn new(
        source: KeySource,
        bundled: &'static [&'static [u8]],
        data_dir: Folder,
        #[cfg(any(target_os = "linux", windows))] install_folder: Folder,
        interval: Duration,
        enter_thread: fn(),
    ) -> Self {
        Self(Arc::new(Shared {
            source,
            bundled,
            data_dir,
            #[cfg(any(target_os = "linux", windows))]
            install_folder,
            interval,
            enter_thread,
            keys: Mutex::default(),
            open: Mutex::default(),
            peer_left: Condvar::new(),
        }))
    }

    /// Trust the test root, the key list in `data_dir` and peers that run from
    /// `install_folder`, and recheck open peers at `interval`.
    #[cfg(any(test, feature = "bridge-test-identities"))]
    pub fn for_test(
        data_dir: PathBuf,
        #[cfg(any(target_os = "linux", windows))] install_folder: PathBuf,
        interval: Duration,
    ) -> Self {
        Self::new(
            KeySource::List(crate::test_identities::root()),
            &[],
            Box::new(move || Ok(data_dir.clone())),
            #[cfg(any(target_os = "linux", windows))]
            Box::new(move || Ok(install_folder.clone())),
            interval,
            || (),
        )
    }

    /// The resolved path that a peer in this role must run from.
    #[cfg(any(target_os = "linux", windows))]
    pub(crate) fn installed_program(&self, role: PeerRole) -> io::Result<PathBuf> {
        crate::install_place::installed_program(&(self.0.install_folder)()?, role)
    }

    /// Check the program behind `image`, which the caller has already identified
    /// as the peer's. The peer counts as open until the result is dropped.
    pub fn verify(
        &self,
        image: &mut (impl Read + Seek),
        role: PeerRole,
        target: &str,
    ) -> Result<OpenPeer, VerifyError> {
        let signer = self.verify_signer(image, role, target)?;
        self.open(signer)
    }

    /// Check a program that isn't the peer itself, such as the stand-in for
    /// Chrome in tests.
    #[cfg(any(test, feature = "bridge-test-identities"))]
    pub fn verify_test_parent(
        &self,
        image: &mut (impl Read + Seek),
        target: &str,
    ) -> Result<(), VerifyError> {
        self.verify_signer(image, PeerRole::TestParent, target)
            .map(drop)
    }

    fn verify_signer(
        &self,
        image: &mut (impl Read + Seek),
        role: PeerRole,
        target: &str,
    ) -> Result<KeyId, VerifyError> {
        peer_trailer_v2::verify(image, role, target, |key_id| self.0.look_up(key_id))
    }

    fn open(&self, signer: KeyId) -> Result<OpenPeer, VerifyError> {
        // The key was looked up before the image was hashed. A newer list may have
        // arrived since then and closed the peers that were open at that moment,
        // so look again. Holding `keys` keeps a newer list out until this peer is
        // on the list of peers to close.
        // A built-in key can't be withdrawn while the program runs.
        let withdrawable = matches!(self.0.source, KeySource::List(_));
        let keys = lock(&self.0.keys);
        if withdrawable {
            keys.look_up(&signer)
                .map_err(peer_trailer_v2::Refusal::from)?;
        }
        let mut open = lock(&self.0.open);
        if withdrawable && !open.rechecking {
            let shared = self.0.clone();
            std::thread::Builder::new()
                .name("bridge-peer-recheck".into())
                .spawn(move || {
                    (shared.enter_thread)();
                    shared.recheck_while_open();
                })
                // A peer that can't be rechecked must not be used.
                .map_err(|_| peer_trailer_v2::Refusal::LocalStateUnusable)?;
            open.rechecking = true;
        }
        let id = open.next_id;
        open.next_id += 1;
        open.peers.insert(
            id,
            Entry {
                signer,
                closing: Closing::Unset,
            },
        );
        Ok(OpenPeer {
            id,
            shared: self.0.clone(),
        })
    }
}

impl std::fmt::Debug for PeerTrust {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerTrust").finish_non_exhaustive()
    }
}

impl Shared {
    /// The key lookup for a new peer.
    fn look_up(&self, key_id: &KeyId) -> Result<VerifyingKey, LookupRefusal> {
        if let KeySource::BuiltIn(key) = &self.source {
            return key.look_up(key_id.as_str());
        }
        let mut keys = lock(&self.keys);
        let reading = keys.reload(self);
        if !matches!(reading, Reading::Busy) {
            keys.was_busy = false;
        }
        let (found, closes) = match reading {
            Reading::Unchanged => (keys.look_up(key_id), Vec::new()),
            Reading::Advanced => (keys.look_up(key_id), self.withdraw(|id| keys.refuses(id))),
            // An open peer has its own rechecks, which allow for one busy list.
            Reading::Busy => (Err(LookupRefusal::LocalStateUnusable), Vec::new()),
            Reading::Unusable => (
                Err(LookupRefusal::LocalStateUnusable),
                self.withdraw(|_| true),
            ),
        };
        drop(keys);
        run(closes);
        found
    }

    fn recheck_while_open(&self) {
        let mut open = lock(&self.open);
        let mut due = Instant::now() + self.interval;
        while !open.peers.is_empty() {
            let wait = due.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                open = self
                    .peer_left
                    .wait_timeout(open, wait)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
                continue;
            }
            drop(open);
            self.recheck();
            due = Instant::now() + self.interval;
            open = lock(&self.open);
        }
        open.rechecking = false;
    }

    fn recheck(&self) {
        let mut keys = lock(&self.keys);
        let reading = keys.reload(self);
        let busy = matches!(reading, Reading::Busy);
        let twice_busy = busy && keys.was_busy;
        keys.was_busy = busy && !twice_busy;
        let closes = match reading {
            Reading::Advanced => self.withdraw(|signer| keys.refuses(signer)),
            Reading::Unusable => self.withdraw(|_| true),
            Reading::Busy if twice_busy => self.withdraw(|_| true),
            Reading::Busy | Reading::Unchanged => Vec::new(),
        };
        drop(keys);
        run(closes);
    }

    /// Mark the open peers whose signer is no longer accepted, and return how to
    /// close them. The caller runs that after it has released its locks.
    fn withdraw(&self, refused: impl Fn(&KeyId) -> bool) -> Vec<Close> {
        lock(&self.open)
            .peers
            .values_mut()
            .filter(|entry| refused(&entry.signer))
            .filter_map(
                |entry| match std::mem::replace(&mut entry.closing, Closing::Closed) {
                    Closing::Ready(close) => Some(close),
                    Closing::Unset | Closing::Closed => None,
                },
            )
            .collect()
    }
}

impl Keys {
    /// Read the newest stored list. A list that was already read and is still the
    /// newest costs one small file.
    fn reload(&mut self, shared: &Shared) -> Reading {
        let KeySource::List(root) = &shared.source else {
            return Reading::Unusable;
        };
        let read = match &mut self.state {
            Some(state) => state
                .reload()
                .map(|reloaded| matches!(reloaded, Reloaded::Advanced { .. })),
            None => open_store(root, &shared.data_dir, shared.bundled).map(|state| {
                self.state = Some(state);
                true
            }),
        };
        match read {
            // An empty store is not an error, but it can't vouch for a peer.
            Ok(_) if self.list().is_none() => Reading::Unusable,
            Ok(true) => Reading::Advanced,
            Ok(false) => Reading::Unchanged,
            Err(TrustError::Busy) => Reading::Busy,
            Err(_) => Reading::Unusable,
        }
    }

    fn list(&self) -> Option<&VerifiedKeyList> {
        self.state.as_ref()?.current().ok()?
    }

    fn look_up(&self, key_id: &KeyId) -> Result<VerifyingKey, LookupRefusal> {
        let list = self.list().ok_or(LookupRefusal::LocalStateUnusable)?;
        installed_peer_key(list, key_id)
    }

    fn refuses(&self, signer: &KeyId) -> bool {
        self.look_up(signer).is_err()
    }
}

fn open_store(
    root: &TrustRoot,
    data_dir: impl Fn() -> io::Result<PathBuf>,
    bundled: &[&[u8]],
) -> Result<KeyListState<FileStore>, TrustError> {
    let store = data_dir()
        .map_err(|_| TrustError::LocalStateDamaged)
        .and_then(|dir| {
            FileStore::new(dir, root.clone(), LOCK_TIMEOUT)
                .map_err(|_| TrustError::LocalStateDamaged)
        })?;
    KeyListState::open(root.clone(), store, bundled)
}

/// A checked peer. Keep it for as long as the connection is open.
pub struct OpenPeer {
    id: u64,
    shared: Arc<Shared>,
}

impl OpenPeer {
    /// Say how to end the connection in both directions if the peer's key is
    /// withdrawn. If that has already happened, `close` runs at once. It must not
    /// block, because the other peers wait for it.
    pub fn on_withdrawn(&self, close: impl FnOnce() + Send + 'static) {
        {
            let mut open = lock(&self.shared.open);
            let entry = open.peers.get_mut(&self.id);
            if let Some(entry) = entry.filter(|entry| !matches!(entry.closing, Closing::Closed)) {
                entry.closing = Closing::Ready(Box::new(close));
                return;
            }
        }
        close();
    }
}

impl std::fmt::Debug for OpenPeer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenPeer").finish_non_exhaustive()
    }
}

impl Drop for OpenPeer {
    fn drop(&mut self) {
        // The callback may own the connection, so drop it outside the lock.
        let removed = lock(&self.shared.open).peers.remove(&self.id);
        self.shared.peer_left.notify_all();
        drop(removed);
    }
}

fn run(closes: Vec<Close>) {
    for close in closes {
        close();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
