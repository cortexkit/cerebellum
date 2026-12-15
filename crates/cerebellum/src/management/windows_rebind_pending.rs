//! Windows rebind authority kept beside the raised-card registry, not in the card.

use super::{
    rebind_refusal_reply, ManagementPlane, PendingProfileRootRebind, PreparedConsent, Question,
};
use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::{Apply, Ending, RaisedCard};
use crate::profile::RebindRefusal;
use crate::windows_launch::data_root::DataRootError;
use cerebellum_core::format_floor::{DurableFormat, FormatFloor};
use cerebellum_windows::profile_fs::{HeldRoot, OpenError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

const DIRECTORY: &str = "windows-profile-root-rebind-pending";
pub(crate) const FORMAT: DurableFormat = DurableFormat::new(DIRECTORY, 2);
const MAX_RECORD_BYTES: u64 = 64 * 1024;
const NO_DEADLINE: u64 = u64::MAX;
const PREVIEW_FILE: &str = "pending.json";
const QUARANTINE_FILE: &str = "pending.quarantined";
const ERROR_SHARING_VIOLATION: i32 = 32;
const READ_RETRIES: usize = 3;
const READ_RETRY_DELAY: Duration = Duration::from_millis(20);
static STORE_LOCK: Mutex<()> = Mutex::new(());

mod refusals;

fn is_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn raised_conversation(card: &RaisedCard) -> Option<String> {
    let (tuple, digest) = card.subject.rsplit_once(':')?;
    if card.kind != CardKind::ProfileReidentification || !is_digest(digest) {
        return None;
    }
    let (kind, conversation): (String, String) = serde_json::from_str(tuple).ok()?;
    (kind == "profile_reidentification").then_some(conversation)
}

pub(super) fn open_refusal(error: DataRootError) -> RebindRefusal {
    match error {
        DataRootError::Registry(error) => crate::profile::rebind_registry_error(error),
        DataRootError::MissingDataHome => RebindRefusal::Io(io::ErrorKind::NotFound.into()),
    }
}

pub(super) fn commit_refusal(refusal: RebindRefusal) -> RebindRefusal {
    match refusal {
        RebindRefusal::Io(_) => refusal,
        _ => RebindRefusal::RootUnstable,
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedPreview {
    version: u64,
    ask_id: String,
    raised_at_ms: u64,
    expires_at_ms: u64,
    pending: PendingProfileRootRebind,
}

impl SavedPreview {
    fn is_live(&self, now: u64) -> bool {
        self.raised_at_ms <= now && self.before_deadline(now)
    }

    fn before_deadline(&self, now: u64) -> bool {
        self.expires_at_ms == NO_DEADLINE || now < self.expires_at_ms
    }

    fn matches(&self, card: &RaisedCard) -> bool {
        card.kind == crate::cingulate_client::card::CardKind::ProfileReidentification
            && self.ask_id == card.elicitation_id
            && self.pending.subject() == card.subject
            && Some(self.raised_at_ms) == card.lifecycle.raised_at_ms
    }
}

pub(super) fn subject(pending: &PendingProfileRootRebind) -> String {
    let conversation =
        crate::cingulate_client::subject::profile_reidentification(&pending.conversation_key);
    let bytes =
        serde_json::to_vec(&pending.preview).expect("Windows rebind preview is serializable");
    // A caller can join an existing card only for the same preview. Keep the
    // paths and per-profile IDs out of the card itself and the raised registry.
    format!("{conversation}:{}", crate::custody::sha256_hex(&bytes))
}

struct Store(PathBuf);

impl Store {
    fn production() -> io::Result<Self> {
        cerebellum_core::journal::journal_data_path(DIRECTORY)
            .map(Self)
            .map_err(|error| io::Error::other(format!("{error:?}")))
    }

    fn path(&self) -> PathBuf {
        // Production has one configured browser root. A newly delivered card
        // replaces its one slot even when raised from a different conversation.
        self.0.join(PREVIEW_FILE)
    }

    fn open(&self, create_missing: bool) -> io::Result<HeldRoot> {
        HeldRoot::open_for_entry_access(&self.0, create_missing).map_err(|error| match error {
            OpenError::Io(error) => error,
            other => io::Error::other(format!("pending rebind directory: {other:?}")),
        })
    }

    fn read(held: &HeldRoot) -> io::Result<Option<SavedPreview>> {
        let name = OsStr::new(PREVIEW_FILE);
        let read = (|| {
            let bytes = held.read_bounded_file(name, MAX_RECORD_BYTES)?;
            let entry: SavedPreview = serde_json::from_slice(&bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            if entry.version != FORMAT.version {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unsupported pending rebind version",
                ));
            }
            Ok(entry)
        })();
        match read {
            Ok(entry) => Ok(Some(entry)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => {
                if error.kind() == io::ErrorKind::InvalidData {
                    Self::quarantine(held, name);
                }
                Err(error)
            }
        }
    }

    fn save(&self, entry: &SavedPreview, now: u64) -> io::Result<()> {
        if !entry.is_live(now) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let _slot = STORE_LOCK.lock().unwrap();
        let held = self.open(true)?;
        self.write(&held, OsStr::new(PREVIEW_FILE), entry)
    }

    fn write(&self, held: &HeldRoot, name: &OsStr, entry: &impl Serialize) -> io::Result<()> {
        let bytes = serde_json::to_vec(entry)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        FormatFloor::governing(&self.path())
            .raise(FORMAT)
            .map_err(io::Error::other)?;
        held.stage_private_file(name, &bytes)?.publish()
    }

    fn sweep(&self, now: u64, cards: Option<&[RaisedCard]>) {
        let _slot = STORE_LOCK.lock().unwrap();
        let Ok(held) = self.open(false) else {
            return;
        };
        if let Ok(entries) = held.entry_readings() {
            for entry in entries {
                if let Some(name) = entry.name.to_str() {
                    if (name.starts_with(".preview-") || name.starts_with(".pending.json.ck-"))
                        && name.ends_with(".tmp")
                    {
                        let _ = held.remove_file_no_follow(&entry.name);
                    } else if name.strip_suffix(".json").is_some_and(is_digest) {
                        // Former per-card files are not live once the root has one slot.
                        Self::quarantine(&held, &entry.name);
                    }
                }
            }
        }
        if let Ok(Some(entry)) = Self::read(&held) {
            let orphaned = cards.is_some_and(|cards| {
                !cards
                    .iter()
                    .any(|card| entry.matches(card) && !card.applied && !card.lifecycle.ended)
            });
            if !entry.before_deadline(now) || orphaned {
                let _ = held.remove_file_no_follow(OsStr::new(PREVIEW_FILE));
            }
        }
        refusals::sweep(&held, now);
    }

    fn has_live(&self, card: &RaisedCard, now: u64) -> bool {
        let _slot = STORE_LOCK.lock().unwrap();
        self.open(false)
            .and_then(|held| Self::read(&held))
            .is_ok_and(|entry| entry.is_some_and(|entry| entry.matches(card) && entry.is_live(now)))
    }

    fn take(&self, card: &RaisedCard, now: u64) -> io::Result<Option<SavedPreview>> {
        self.take_with_wait(card, now, || std::thread::sleep(READ_RETRY_DELAY))
    }

    fn take_with_wait(
        &self,
        card: &RaisedCard,
        now: u64,
        mut wait: impl FnMut(),
    ) -> io::Result<Option<SavedPreview>> {
        let _slot = STORE_LOCK.lock().unwrap();
        let held = match self.open(false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            result => result?,
        };
        let name = OsStr::new(PREVIEW_FILE);
        let mut read = Self::read(&held);
        // A scanner can briefly deny sharing. Never retry malformed records
        // or other I/O failures, and bound the time spent holding the slot.
        for _ in 0..READ_RETRIES {
            if !matches!(&read, Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
            {
                break;
            }
            wait();
            read = Self::read(&held);
        }
        let Some(entry) = read?.filter(|entry| entry.ask_id == card.elicitation_id) else {
            return Ok(None);
        };
        if !entry.matches(card) {
            Self::quarantine(&held, name);
            return Ok(None);
        }
        // Consume the approval before changing the registry so normal process
        // recovery does not have to rely on the registry generation changing.
        held.remove_file_no_follow(name)?;
        if !entry.before_deadline(now) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok((entry.raised_at_ms <= now).then_some(entry))
    }

    fn quarantine(held: &HeldRoot, name: &OsStr) {
        let _ = held.rename_file_no_follow(name, OsStr::new(QUARANTINE_FILE));
    }
}

impl ManagementPlane {
    pub(crate) fn uses_saved_windows_rebind(&self, kind: CardKind) -> bool {
        if kind != CardKind::ProfileReidentification {
            return false;
        }
        #[cfg(test)]
        if self.test_windows_rebind_store.is_some() {
            return true;
        }
        !self.isolated_storage && self.profile_lifecycle.is_none() && crate::browser_build_admits()
    }

    fn saved_windows_rebind_store(&self) -> io::Result<Store> {
        #[cfg(test)]
        if let Some(path) = &self.test_windows_rebind_store {
            return Ok(Store(path.clone()));
        }
        Store::production()
    }

    pub(super) fn take_windows_rebind_refusal(&self, conversation: &str) -> Option<Value> {
        if let Some(reply) = self
            .refused_profile_root_rebinds
            .lock()
            .unwrap()
            .remove(conversation)
        {
            return Some(reply);
        }
        if !self.uses_saved_windows_rebind(CardKind::ProfileReidentification) {
            return None;
        }
        self.saved_windows_rebind_store()
            .and_then(|store| store.take_refusal(conversation, crate::wall_clock_ms()))
            .unwrap_or_else(|error| Some(rebind_refusal_reply(RebindRefusal::Io(error))))
    }

    fn refuse_windows_rebind(
        &self,
        store: Option<&Store>,
        card: &RaisedCard,
        reply: Value,
    ) -> Apply {
        // The stored preview may be corrupt or missing. Attribute the refusal
        // using the raised card, not unverified bytes from the preview slot.
        if let Some(conversation) = raised_conversation(card) {
            if !store.is_some_and(|store| {
                store
                    .save_refusal(&conversation, card, &reply, crate::wall_clock_ms())
                    .is_ok()
            }) {
                self.refused_profile_root_rebinds
                    .lock()
                    .unwrap()
                    .insert(conversation, reply);
            }
        }
        Apply::RefusedAtDispatch
    }

    pub(crate) fn save_windows_rebind(
        &self,
        card: &RaisedCard,
        question: &Question,
        delivered_deadline_ms: Option<u64>,
    ) -> io::Result<()> {
        save_question(
            &self.saved_windows_rebind_store()?,
            card,
            question,
            delivered_deadline_ms,
            crate::wall_clock_ms(),
        )
    }

    pub(crate) fn has_saved_windows_rebind(&self, card: &RaisedCard) -> bool {
        self.uses_saved_windows_rebind(card.kind)
            && self
                .saved_windows_rebind_store()
                .is_ok_and(|store| store.has_live(card, crate::wall_clock_ms()))
    }

    pub(crate) fn discard_saved_windows_rebind(&self, card: &RaisedCard) {
        if self.uses_saved_windows_rebind(card.kind) {
            if let Ok(store) = self.saved_windows_rebind_store() {
                let _ = store.take(card, crate::wall_clock_ms());
            }
        }
    }

    pub(crate) fn settle_saved_windows_rebind(&self, card: &RaisedCard, ending: &Ending) -> Apply {
        match self.saved_windows_rebind_store() {
            Ok(store) => self.settle_windows_rebind_at(&store, card, ending, crate::wall_clock_ms),
            Err(error) => self.refuse_unusable(None, card, ending, RebindRefusal::Io(error)),
        }
    }

    fn settle_windows_rebind_at(
        &self,
        store: &Store,
        card: &RaisedCard,
        ending: &Ending,
        now: impl Fn() -> u64,
    ) -> Apply {
        let pending = store.take(card, now());
        self.pending_profile_root_rebinds
            .lock()
            .unwrap()
            .remove(&card.elicitation_id);
        let entry = match pending {
            Ok(Some(entry)) => entry,
            Ok(None) => {
                return self.refuse_unusable(Some(store), card, ending, RebindRefusal::RootUnstable)
            }
            Err(error) => {
                return self.refuse_unusable(Some(store), card, ending, RebindRefusal::Io(error))
            }
        };
        let expires_at_ms = entry.expires_at_ms;
        let before_deadline = || expires_at_ms == NO_DEADLINE || now() < expires_at_ms;
        let pending = entry.pending;
        match self.apply_profile_root_rebind_answer(
            &card.elicitation_id,
            pending,
            Some(ending),
            before_deadline,
        ) {
            Ok(true) => Apply::Applied,
            Ok(false) => Apply::NoRecord,
            Err(reply) => self.refuse_windows_rebind(Some(store), card, reply),
        }
    }
    fn refuse_unusable(
        &self,
        store: Option<&Store>,
        card: &RaisedCard,
        ending: &Ending,
        refusal: RebindRefusal,
    ) -> Apply {
        if matches!(ending, Ending::Granted { choice_id } if choice_id == "allow") {
            self.refuse_windows_rebind(store, card, rebind_refusal_reply(refusal))
        } else {
            Apply::NoRecord
        }
    }
}

pub(crate) fn sweep_at_startup(cards: Option<&[RaisedCard]>) {
    if let Ok(store) = Store::production() {
        store.sweep(crate::wall_clock_ms(), cards);
    }
    if let Ok(Some(lifecycle)) = crate::windows_launch::data_root::open_for_rebind() {
        let _ = lifecycle.registry().sweep_windows_rebind_staging();
    }
}

fn save_question(
    store: &Store,
    card: &RaisedCard,
    question: &Question,
    delivered_deadline_ms: Option<u64>,
    now: u64,
) -> io::Result<()> {
    let PreparedConsent::Rebind(pending) = &question.prepared else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let raised_at_ms = card
        .lifecycle
        .raised_at_ms
        .ok_or(io::ErrorKind::InvalidData)?;
    // NO_DEADLINE means the request was delivered without an expiry.
    let expires_at_ms = delivered_deadline_ms.unwrap_or(NO_DEADLINE);
    if card.subject != pending.subject() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    store.save(
        &SavedPreview {
            version: FORMAT.version,
            ask_id: card.elicitation_id.clone(),
            raised_at_ms,
            expires_at_ms,
            pending: pending.clone(),
        },
        now,
    )
}

#[cfg(test)]
pub(crate) mod fixture {
    use super::*;
    use crate::cingulate_client::{
        card::CardKind,
        desk::{
            ApplyFailed, CardLifecycle, ConsentDesk, DrainReport, FileRegistryStore, RegistryStore,
            CINGULATE_RAISED_FILE,
        },
        live_call::{CallHold, LiveCall},
        wire::{self, Record},
        Reply, ScriptedCingulate,
    };
    use crate::consent_drain::{AppliedSettlement, ConsentDrain, ConsentEffects};
    use serde_json::json;
    use std::{fs, path::Path, sync::Arc};
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
    use subc_protocol::Principal;

    pub(crate) fn with_store(mut plane: ManagementPlane, directory: &Path) -> ManagementPlane {
        plane.test_windows_rebind_store = Some(directory.join(DIRECTORY));
        plane
    }

    fn live() -> LiveCall {
        struct Held;
        impl CallHold for Held {
            fn held(&self) -> bool {
                true
            }
        }
        let stamp = ScopeStamp::new(
            Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "test-ref",
            1,
            ScopeKind::Head,
        )
        .with_attributes(ScopeAttributes::new().with_agent_id(Some("test-project".into())));
        LiveCall::new(Some(&stamp), Arc::new(Held)).unwrap()
    }

    pub(crate) fn save(directory: &Path, question: &Question, now: u64) {
        let expires = now + u64::try_from(question.deadline.as_millis()).unwrap();
        save_as(
            directory,
            question,
            "assigned-by-cingulate",
            now,
            Some(expires),
        );
    }

    pub(crate) fn save_as(
        directory: &Path,
        question: &Question,
        ask_id: &str,
        now: u64,
        expires: Option<u64>,
    ) {
        let live = live();
        let card = RaisedCard {
            elicitation_id: ask_id.into(),
            session: live.session().clone(),
            kind: CardKind::ProfileReidentification,
            subject: question.subject(),
            grant_ids: vec!["allow".into()],
            decline_id: "deny".into(),
            next_steps: Default::default(),
            applied: false,
            lifecycle: CardLifecycle {
                raised_at_ms: Some(now),
                agent_id: live.agent_id().map(str::to_owned),
                ..Default::default()
            },
        };
        let registry = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE));
        let mut cards = registry.load().unwrap();
        cards.push(card);
        registry.save(&cards).unwrap();
        save_question(
            &Store(directory.join(DIRECTORY)),
            cards.last().unwrap(),
            question,
            expires,
            now,
        )
        .unwrap();
    }

    pub(crate) fn allow(directory: &Path, plane: &ManagementPlane, now: u64) -> Apply {
        let applied = allow_id(directory, plane, "assigned-by-cingulate", now);
        assert!(
            !Store(directory.join(DIRECTORY)).path().exists(),
            "settlement consumes the saved preview"
        );
        applied
    }

    pub(crate) fn allow_id(
        directory: &Path,
        plane: &ManagementPlane,
        ask_id: &str,
        now: u64,
    ) -> Apply {
        let cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        let store = Store(directory.join(DIRECTORY));
        let card = cards
            .iter()
            .find(|card| card.elicitation_id == ask_id)
            .unwrap();
        plane.settle_windows_rebind_at(
            &store,
            card,
            &Ending::Granted {
                choice_id: "allow".into(),
            },
            || now,
        )
    }

    pub(crate) fn edit_saved(directory: &Path, edit: impl FnOnce(Vec<u8>) -> Vec<u8>) {
        let path = Store(directory.join(DIRECTORY)).path();
        let bytes = fs::read(&path).unwrap();
        fs::write(path, edit(bytes)).unwrap();
    }

    pub(crate) fn assert_quarantined(directory: &Path) {
        let slot = Store(directory.join(DIRECTORY));
        assert!(!slot.path().exists());
        assert!(slot.0.join(QUARANTINE_FILE).is_file());
    }

    pub(crate) fn assert_ancestor_link_is_untouched(directory: &Path) {
        let target = directory.join("unrelated");
        fs::create_dir_all(target.join(DIRECTORY)).unwrap();
        let preview = target.join(DIRECTORY).join(PREVIEW_FILE);
        fs::write(&preview, b"unrelated").unwrap();
        let alias = directory.join("alias");
        std::os::windows::fs::symlink_dir(&target, &alias).unwrap();

        let slot = Store(alias.join(DIRECTORY));
        assert!(slot
            .open(false)
            .and_then(|held| Store::read(&held))
            .is_err());
        slot.sweep(0, Some(&[]));
        assert_eq!(fs::read(&preview).unwrap(), b"unrelated");
        assert!(!target.join(DIRECTORY).join(QUARANTINE_FILE).exists());
    }

    pub(crate) fn assert_transient_read_retry(directory: &Path, now: u64) {
        use std::os::windows::fs::OpenOptionsExt;

        let slot = Store(directory.join(DIRECTORY));
        let cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        let exclusive_reader = || {
            fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(slot.path())
                .unwrap()
        };
        let mut locked = Some(exclusive_reader());
        let mut waits = 0;
        let result = slot.take_with_wait(&cards[0], now, || waits += 1);
        assert!(
            matches!(result, Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
        );
        assert_eq!(waits, 3);
        assert!(slot.path().exists());
        waits = 0;
        let result = slot.take_with_wait(&cards[0], now, || {
            waits += 1;
            drop(locked.take());
        });
        assert!(
            matches!(result, Ok(Some(_))),
            "a sharing violation must not cost the approval"
        );
        assert_eq!(waits, 1);
        assert!(!slot.path().exists());
    }

    pub(crate) fn assert_startup_sweep(directory: &Path, deadline: u64) {
        let slot = Store(directory.join(DIRECTORY));
        let cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        let temp = slot.0.join(".preview-orphan.tmp");
        fs::write(&temp, b"unfinished preview").unwrap();
        slot.sweep(deadline - 1, None);
        assert!(!temp.exists());
        assert!(
            slot.path().exists(),
            "unknown registry state must not discard a live preview"
        );
        slot.sweep(deadline, Some(&cards));
        assert!(!slot.path().exists());
    }

    pub(crate) fn assert_orphan_sweep(directory: &Path, deadline: u64) {
        let slot = Store(directory.join(DIRECTORY));
        let mut cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        slot.sweep(deadline - 1, Some(&cards));
        assert!(
            slot.path().exists(),
            "a live matching card protects its preview"
        );
        cards[0].applied = true;
        slot.sweep(deadline - 1, Some(&cards));
        assert!(
            !slot.path().exists(),
            "an applied card no longer protects its preview"
        );
    }

    pub(crate) async fn assert_remote_cleanup(
        directory: &Path,
        plane: ManagementPlane,
        reply: Reply,
        keep_preview: bool,
        keep_card: bool,
    ) {
        let registry = Arc::new(FileRegistryStore::new(
            directory.join(CINGULATE_RAISED_FILE),
        ));
        let peer = ScriptedCingulate::new();
        peer.report_features(Some(crate::cingulate_client::features::CingulateFeatures {
            no_expiry: true,
            ..Default::default()
        }));
        peer.then(wire::CONSENT_GET, reply)
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"cursor": 1, "records": []})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({})));
        let desk = ConsentDesk::with_store(Arc::new(peer.clone()), registry);
        let drain = ConsentDrain::default();
        let plane = Arc::new(plane);
        crate::browser_consent::register_rebind_fixture(&drain, &plane);
        assert_eq!(drain.run(&desk, &live()).await.unwrap().acked, Some(1));
        assert_eq!(
            peer.methods(),
            [wire::CONSENT_GET, wire::CONSENT_ANSWERS, wire::CONSENT_ACK]
        );
        assert_eq!(
            Store(directory.join(DIRECTORY)).path().exists(),
            keep_preview
        );
        assert_eq!(desk.raised("assigned-by-cingulate").is_some(), keep_card);
    }

    pub(crate) fn assert_refusal_retention(directory: &Path, now: u64) {
        use super::refusals::{MAX_REFUSALS, RETENTION_MS};

        let slot = Store(directory.join(DIRECTORY));
        let cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        for index in 0..=MAX_REFUSALS {
            let reply = json!({"outcome":"refused", "reason":"io", "detail": index});
            slot.save_refusal(&index.to_string(), &cards[0], &reply, now + index as u64)
                .unwrap();
        }
        let refusal_files = || {
            fs::read_dir(&slot.0)
                .unwrap()
                .filter(|entry| {
                    entry.as_ref().unwrap().path().extension() == Some(OsStr::new("refusal"))
                })
                .count()
        };
        assert_eq!(refusal_files(), MAX_REFUSALS);
        assert!(slot.take_refusal("0", now + 33).unwrap().is_none());
        let reply = slot.take_refusal("1", now + 33).unwrap().unwrap();
        assert_eq!(reply["detail"], 1);
        assert!(slot.take_refusal("1", now + 33).unwrap().is_none());
        slot.sweep(now + RETENTION_MS + MAX_REFUSALS as u64, None);
        assert_eq!(refusal_files(), 0);
    }

    pub(crate) async fn drain(
        directory: &Path,
        plane: ManagementPlane,
        now: u64,
    ) -> (DrainReport, Vec<(String, serde_json::Value)>) {
        struct SavedEffects(ManagementPlane, Store, u64);
        impl ConsentEffects for SavedEffects {
            fn has_pending(&self, _: &RaisedCard) -> bool {
                true
            }
            fn apply(
                &self,
                card: &RaisedCard,
                _: &Record,
                ending: &Ending,
            ) -> Result<AppliedSettlement, ApplyFailed> {
                let effect = self
                    .0
                    .settle_windows_rebind_at(&self.1, card, ending, || self.2);
                Ok(AppliedSettlement {
                    effect,
                    completion: None,
                })
            }
        }

        let registry = Arc::new(FileRegistryStore::new(
            directory.join(CINGULATE_RAISED_FILE),
        ));
        let mut cards = registry.load().unwrap();
        cards.push(RaisedCard {
            elicitation_id: "next-answer".into(),
            kind: CardKind::LoginImport,
            subject: "next-subject".into(),
            ..cards[0].clone()
        });
        registry.save(&cards).unwrap();
        let peer = ScriptedCingulate::new().accept_execution_reports();
        peer.report_features(Some(crate::cingulate_client::features::CingulateFeatures {
            no_expiry: true,
            ..Default::default()
        }));
        peer.then(wire::CONSENT_ANSWERS, Reply::Result(json!({"cursor": 1, "records": [
            {"elicitation_id":"assigned-by-cingulate", "state":"answered", "answered_choice_id":"allow"},
            {"elicitation_id":"next-answer", "state":"answered", "answered_choice_id":"allow"}
        ]}))).then(wire::CONSENT_ACK, Reply::Result(json!({})));
        let desk = ConsentDesk::with_store(Arc::new(peer.clone()), registry);
        let drain = ConsentDrain::default();
        drain.register(
            CardKind::ProfileReidentification,
            Arc::new(SavedEffects(plane, Store(directory.join(DIRECTORY)), now)),
        );
        let result = drain.run(&desk, &live()).await.unwrap();
        (result, peer.calls())
    }
}
