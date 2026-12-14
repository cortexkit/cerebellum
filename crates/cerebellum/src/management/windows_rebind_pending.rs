//! Windows rebind authority kept beside the raised-card registry, not in the card.

use super::{ManagementPlane, PendingProfileRootRebind, PreparedConsent, Question};
use crate::cingulate_client::desk::{Apply, Ending, RaisedCard};
use crate::profile::RebindRefusal;
use crate::windows_launch::data_root::DataRootError;
use cerebellum_core::format_floor::{DurableFormat, FormatFloor};
use cerebellum_core::private_fs;
use cerebellum_windows::profile_fs::{read_bounded_no_follow, rename_write_through};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

const DIRECTORY: &str = "windows-profile-root-rebind-pending";
pub(crate) const FORMAT: DurableFormat = DurableFormat::new(DIRECTORY, 1);
const MAX_PREVIEW_BYTES: u64 = 64 * 1024;
const NO_DEADLINE: u64 = u64::MAX;
const PREVIEW_FILE: &str = "pending.json";
const QUARANTINE_FILE: &str = "pending.quarantined";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
static STORE_LOCK: Mutex<()> = Mutex::new(());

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

    fn read(&self) -> io::Result<Option<SavedPreview>> {
        let path = self.path();
        let read = (|| {
            let bytes = read_bounded_no_follow(&path, MAX_PREVIEW_BYTES)?;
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
                    self.quarantine(&path);
                }
                Err(error)
            }
        }
    }

    fn save(&self, entry: &SavedPreview, now: u64) -> io::Result<()> {
        if !entry.is_live(now) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let bytes = serde_json::to_vec(entry)?;
        if bytes.len() as u64 > MAX_PREVIEW_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let _slot = STORE_LOCK.lock().unwrap();
        private_fs::create_dir_all(&self.0)?;
        let path = self.path();
        FormatFloor::governing(&path)
            .raise(FORMAT)
            .map_err(io::Error::other)?;
        let temporary = self.0.join(format!(
            ".preview-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = private_fs::create_new_file(&temporary)?;
        let result = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| rename_write_through(&temporary, &path, true));
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }

    fn sweep(&self, now: u64, cards: Option<&[RaisedCard]>) {
        let _slot = STORE_LOCK.lock().unwrap();
        if let Ok(entries) = cerebellum_windows::profile_fs::read_directory_entries(&self.0) {
            for entry in entries {
                if let Some(name) = entry.name.to_str() {
                    let path = self.0.join(&entry.name);
                    if name.starts_with(".preview-") && name.ends_with(".tmp") {
                        let _ = fs::remove_file(path);
                    } else if name.strip_suffix(".json").is_some_and(|stem| {
                        stem.len() == 64 && stem.bytes().all(|byte| byte.is_ascii_hexdigit())
                    }) {
                        // Former per-card files are not live once the root has one slot.
                        self.quarantine(&path);
                    }
                }
            }
        }
        if let Ok(Some(entry)) = self.read() {
            let orphaned = cards.is_some_and(|cards| {
                !cards
                    .iter()
                    .any(|card| entry.matches(card) && !card.applied && !card.lifecycle.ended)
            });
            if !entry.before_deadline(now) || orphaned {
                let _ = self.remove();
            }
        }
    }

    fn has_live(&self, card: &RaisedCard, now: u64) -> bool {
        let _slot = STORE_LOCK.lock().unwrap();
        self.read()
            .is_ok_and(|entry| entry.is_some_and(|entry| entry.matches(card) && entry.is_live(now)))
    }

    fn take(&self, card: &RaisedCard, now: u64) -> io::Result<Option<SavedPreview>> {
        let _slot = STORE_LOCK.lock().unwrap();
        let Some(entry) = self
            .read()?
            .filter(|entry| entry.ask_id == card.elicitation_id)
        else {
            return Ok(None);
        };
        if !entry.matches(card) {
            self.quarantine(&self.path());
            return Ok(None);
        }
        // Consume the approval before changing the registry so normal process
        // recovery does not have to rely on the registry generation changing.
        self.remove()?;
        Ok(entry.is_live(now).then_some(entry))
    }

    fn quarantine(&self, path: &Path) {
        let _ = rename_write_through(path, &self.0.join(QUARANTINE_FILE), true);
    }

    fn remove(&self) -> io::Result<()> {
        match fs::remove_file(self.path()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

impl ManagementPlane {
    pub(crate) fn uses_saved_windows_rebind(
        &self,
        kind: crate::cingulate_client::card::CardKind,
    ) -> bool {
        kind == crate::cingulate_client::card::CardKind::ProfileReidentification
            && !self.isolated_storage
            && self.profile_lifecycle.is_none()
            && crate::browser_build_admits()
    }

    pub(crate) fn save_windows_rebind(
        &self,
        card: &RaisedCard,
        question: &Question,
        delivered_deadline_ms: Option<u64>,
    ) -> io::Result<()> {
        save_question(
            &Store::production()?,
            card,
            question,
            delivered_deadline_ms,
            crate::wall_clock_ms(),
        )
    }

    pub(crate) fn has_saved_windows_rebind(&self, card: &RaisedCard) -> bool {
        self.uses_saved_windows_rebind(card.kind)
            && Store::production().is_ok_and(|store| store.has_live(card, crate::wall_clock_ms()))
    }

    pub(crate) fn discard_saved_windows_rebind(&self, card: &RaisedCard) {
        if self.uses_saved_windows_rebind(card.kind) {
            if let Ok(store) = Store::production() {
                let _ = store.take(card, crate::wall_clock_ms());
            }
        }
    }

    pub(crate) fn settle_saved_windows_rebind(&self, card: &RaisedCard, ending: &Ending) -> Apply {
        match Store::production() {
            Ok(store) => self.settle_windows_rebind_at(&store, card, ending, crate::wall_clock_ms),
            Err(_) => refused_unusable(ending),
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
        let Ok(Some(entry)) = pending else {
            return refused_unusable(ending);
        };
        let expires_at_ms = entry.expires_at_ms;
        let before_deadline = || expires_at_ms == NO_DEADLINE || now() < expires_at_ms;
        let pending = entry.pending;
        let conversation = pending.conversation_key.clone();
        match self.apply_profile_root_rebind_answer(
            &card.elicitation_id,
            pending,
            Some(ending),
            before_deadline,
        ) {
            Ok(true) => Apply::Applied,
            Ok(false) => Apply::NoRecord,
            Err(reply) => {
                if before_deadline() {
                    self.refused_profile_root_rebinds
                        .lock()
                        .unwrap()
                        .insert(conversation, reply);
                }
                Apply::RefusedAtDispatch
            }
        }
    }
}

fn refused_unusable(ending: &Ending) -> Apply {
    if matches!(ending, Ending::Granted { .. }) {
        Apply::RefusedAtDispatch
    } else {
        Apply::NoRecord
    }
}

pub(crate) fn sweep_at_startup(cards: Option<&[RaisedCard]>) {
    if let Ok(store) = Store::production() {
        store.sweep(crate::wall_clock_ms(), cards);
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
    // Keep the numeric v1 field. MAX means the request was delivered without
    // an expiry, not a local timeout hidden from the person.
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
    use std::sync::Arc;
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
    use subc_protocol::Principal;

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
