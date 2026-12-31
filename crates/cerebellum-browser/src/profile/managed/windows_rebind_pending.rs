//! Windows rebind authority kept beside the raised-card registry, not in the card.

use super::{
    rebind_refusal_reply, PendingProfileRootRebind, Profiles,
    WINDOWS_REBIND_PENDING_FORMAT as FORMAT,
};
use crate::profile::windows_rebind::is_private_staging_name;
use crate::profile::RebindRefusal;
use crate::windows_launch::data_root::DataRootError;
use cerebellum_core::format_floor::FormatFloor;
use cerebellum_permissions::cingulate_client::card::CardKind;
use cerebellum_permissions::cingulate_client::desk::{Apply, Ending, RaisedCard};
use cerebellum_permissions::cingulate_client::live_call::{LiveCall, SessionKey};
use cerebellum_windows::profile_fs::{HeldRoot, OpenError};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

const DIRECTORY: &str = FORMAT.name;
const MAX_RECORD_BYTES: u64 = 64 * 1024;
const NO_DEADLINE: u64 = u64::MAX;
const PREVIEW_FILE: &str = "pending.json";
const QUARANTINE_FILE: &str = "pending.quarantined";
const ERROR_SHARING_VIOLATION: i32 = 32;
const READ_RETRIES: usize = 3;
const READ_RETRY_DELAY: Duration = Duration::from_millis(20);
static STORE_LOCK: Mutex<()> = Mutex::new(());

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

#[derive(Default)]
pub(super) struct Refusals(BTreeMap<RefusalScope, CachedRefusal>);

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct RefusalScope {
    conversation: String,
    session: SessionKey,
    agent_id: String,
}

struct CachedRefusal {
    ask_id: String,
    raise_sequence: Option<u64>,
    reply: Option<Value>,
}

impl Refusals {
    fn end_sessions(&mut self, ended: impl Fn(&SessionKey) -> bool) {
        self.0.retain(|scope, _| !ended(&scope.session));
    }

    fn record(&mut self, card: &RaisedCard, reply: Option<Value>) {
        // The saved profile preview may be missing or corrupt. Use the local
        // consent card to identify the session and agent that asked for it.
        let (Some(conversation), Some(agent_id), Some(_)) = (
            raised_conversation(card),
            card.lifecycle.agent_id.clone(),
            card.lifecycle.raised_at_ms,
        ) else {
            return;
        };
        let scope = RefusalScope {
            conversation,
            session: card.session.clone(),
            agent_id,
        };
        let raise_sequence = card.lifecycle.rebind_raise_sequence;
        // Two recovered cards have no known order, so keep the first settlement.
        if self.0.get(&scope).is_some_and(|cached| {
            cached.ask_id == card.elicitation_id || cached.raise_sequence >= raise_sequence
        }) {
            return;
        }
        self.0.insert(
            scope,
            CachedRefusal {
                ask_id: card.elicitation_id.clone(),
                raise_sequence,
                reply,
            },
        );
    }

    fn take(&mut self, conversation: &str, live: &LiveCall) -> Option<Value> {
        let scope = RefusalScope {
            conversation: conversation.into(),
            session: live.session().clone(),
            agent_id: live.agent_id()?.into(),
        };
        // Deliver the reply once, but remember its ask in case Cingulate
        // redelivers the answer after a failed save of the card's applied state.
        self.0.get_mut(&scope)?.reply.take()
    }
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
        card.kind
            == cerebellum_permissions::cingulate_client::card::CardKind::ProfileReidentification
            && self.ask_id == card.elicitation_id
            && self.pending.subject() == card.subject
            && Some(self.raised_at_ms) == card.lifecycle.raised_at_ms
    }
}

pub(super) fn subject(pending: &PendingProfileRootRebind) -> String {
    let conversation = cerebellum_permissions::cingulate_client::subject::profile_reidentification(
        &pending.conversation_key,
    );
    let bytes =
        serde_json::to_vec(&pending.preview).expect("Windows rebind preview is serializable");
    // A caller can join an existing card only for the same preview. Keep the
    // paths and per-profile IDs out of the card itself and the raised registry.
    format!("{conversation}:{}", crate::custody::sha256_hex(&bytes))
}

struct Store(PathBuf);

enum TakePreviewError {
    Unusable,
    Superseded,
    Io(io::Error),
}

impl From<io::Error> for TakePreviewError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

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
        let bytes = serde_json::to_vec(entry)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        FormatFloor::governing(&self.path())
            .raise(FORMAT)
            .map_err(io::Error::other)?;
        let staged = held.stage_private_file(OsStr::new(PREVIEW_FILE), &bytes)?;
        staged.publish()
    }

    fn sweep(&self, now: u64, cards: Option<&[RaisedCard]>) {
        let _slot = STORE_LOCK.lock().unwrap();
        let Ok(held) = self.open(false) else {
            return;
        };
        if let Ok(entries) = held.entry_readings() {
            for entry in entries {
                if let Some(name) = entry.name.to_str() {
                    if !entry.is_directory()
                        && !entry.is_reparse_point()
                        && is_private_staging_name(name, PREVIEW_FILE)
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
    }

    fn has_live(&self, card: &RaisedCard, now: u64) -> bool {
        let _slot = STORE_LOCK.lock().unwrap();
        self.open(false)
            .and_then(|held| Self::read(&held))
            .is_ok_and(|entry| entry.is_some_and(|entry| entry.matches(card) && entry.is_live(now)))
    }

    fn take(&self, card: &RaisedCard, now: u64) -> Result<SavedPreview, TakePreviewError> {
        self.take_with_wait(card, now, || std::thread::sleep(READ_RETRY_DELAY))
    }

    fn take_with_wait(
        &self,
        card: &RaisedCard,
        now: u64,
        mut wait: impl FnMut(),
    ) -> Result<SavedPreview, TakePreviewError> {
        let _slot = STORE_LOCK.lock().unwrap();
        let held = match self.open(false) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(TakePreviewError::Unusable);
            }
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
        let entry = read?.ok_or(TakePreviewError::Unusable)?;
        if entry.ask_id != card.elicitation_id {
            return Err(TakePreviewError::Superseded);
        }
        if !entry.matches(card) {
            Self::quarantine(&held, name);
            return Err(TakePreviewError::Unusable);
        }
        // Consume the approval before changing the registry so normal process
        // recovery does not have to rely on the registry generation changing.
        held.remove_file_no_follow(name)?;
        if !entry.before_deadline(now) {
            return Err(TakePreviewError::Io(io::ErrorKind::TimedOut.into()));
        }
        if entry.raised_at_ms > now {
            return Err(TakePreviewError::Unusable);
        }
        Ok(entry)
    }

    fn quarantine(held: &HeldRoot, name: &OsStr) {
        let _ = held.rename_file_no_follow(name, OsStr::new(QUARANTINE_FILE));
    }
}

impl Profiles {
    #[doc(hidden)]
    pub fn uses_saved_windows_rebind(&self, kind: CardKind) -> bool {
        if kind != CardKind::ProfileReidentification {
            return false;
        }
        #[cfg(any(test, browser_fixtures))]
        if self.test_windows_rebind_store.is_some() {
            return true;
        }
        !self.isolated_storage
            && self.profile_lifecycle.is_none()
            && crate::browser_config::browser_build_admits()
    }

    fn saved_windows_rebind_store(&self) -> io::Result<Store> {
        #[cfg(any(test, browser_fixtures))]
        if let Some(path) = &self.test_windows_rebind_store {
            return Ok(Store(path.clone()));
        }
        Store::production()
    }

    pub(super) fn take_windows_rebind_refusal(
        &self,
        conversation: &str,
        live: &LiveCall,
    ) -> Option<Value> {
        self.refused_profile_root_rebinds
            .lock()
            .unwrap()
            .take(conversation, live)
    }

    fn refuse_windows_rebind(&self, card: &RaisedCard, reply: Value) -> Apply {
        self.refused_profile_root_rebinds
            .lock()
            .unwrap()
            .record(card, Some(reply));
        Apply::RefusedAtDispatch
    }

    #[doc(hidden)]
    pub fn has_windows_rebind_refusals(&self, session: &SessionKey) -> bool {
        self.refused_profile_root_rebinds
            .lock()
            .unwrap()
            .0
            .keys()
            .any(|scope| scope.session == *session)
    }

    #[doc(hidden)]
    pub fn end_windows_rebind_sessions(&self, ended: impl Fn(&SessionKey) -> bool) {
        self.refused_profile_root_rebinds
            .lock()
            .unwrap()
            .end_sessions(ended);
    }

    #[doc(hidden)]
    pub fn save_windows_rebind(
        &self,
        card: &RaisedCard,
        pending: Option<&PendingProfileRootRebind>,
        delivered_deadline_ms: Option<u64>,
    ) -> io::Result<()> {
        save_question(
            &self.saved_windows_rebind_store()?,
            card,
            pending,
            delivered_deadline_ms,
            cerebellum_core::runtime::clock::wall_clock_ms(),
        )
    }

    #[doc(hidden)]
    pub fn has_saved_windows_rebind(&self, card: &RaisedCard) -> bool {
        self.uses_saved_windows_rebind(card.kind)
            && self.saved_windows_rebind_store().is_ok_and(|store| {
                store.has_live(card, cerebellum_core::runtime::clock::wall_clock_ms())
            })
    }

    #[doc(hidden)]
    pub fn discard_saved_windows_rebind(&self, card: &RaisedCard) {
        if self.uses_saved_windows_rebind(card.kind) {
            if let Ok(store) = self.saved_windows_rebind_store() {
                let _ = store.take(card, cerebellum_core::runtime::clock::wall_clock_ms());
            }
        }
    }

    /// `browser_consent::BrowserEffects::apply` calls this from the consent drain
    /// with the saved profile-reidentification card and the operator's checked
    /// answer for that card. The drain must check the card, answer and consent
    /// deadline before using a grant; this operation also checks the stored
    /// preview's deadline and rechecks registry evidence before applying it.
    #[doc(hidden)]
    pub fn settle_saved_windows_rebind(&self, card: &RaisedCard, ending: &Ending) -> Apply {
        match self.saved_windows_rebind_store() {
            Ok(store) => self.settle_windows_rebind_at(
                &store,
                card,
                ending,
                cerebellum_core::runtime::clock::wall_clock_ms,
            ),
            Err(error) => self.refuse_unusable_preview(card, ending, error.into()),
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
            Ok(entry) => entry,
            Err(error) => return self.refuse_unusable_preview(card, ending, error),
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
            Ok(true) => {
                // Clear any older reply but keep the ordering marker so late
                // answers cannot reintroduce a refusal after a successful rebind.
                self.refused_profile_root_rebinds
                    .lock()
                    .unwrap()
                    .record(card, None);
                Apply::Applied
            }
            Ok(false) => Apply::NoRecord,
            Err(reply) => self.refuse_windows_rebind(card, reply),
        }
    }
    fn refuse_unusable_preview(
        &self,
        card: &RaisedCard,
        ending: &Ending,
        error: TakePreviewError,
    ) -> Apply {
        if !matches!(ending, Ending::Granted { choice_id } if choice_id == "allow") {
            return Apply::NoRecord;
        }
        let refusal = match error {
            TakePreviewError::Unusable => RebindRefusal::RootUnstable,
            // Reject this approval without caching a refusal. A retry should
            // see the other card's result or run preflight.
            TakePreviewError::Superseded => return Apply::RefusedAtDispatch,
            TakePreviewError::Io(error) => RebindRefusal::Io(error),
        };
        self.refuse_windows_rebind(card, rebind_refusal_reply(refusal))
    }
}

#[doc(hidden)]
pub fn sweep_at_startup(cards: Option<&[RaisedCard]>) {
    if let Ok(store) = Store::production() {
        store.sweep(cerebellum_core::runtime::clock::wall_clock_ms(), cards);
    }
    if let Ok(Some(lifecycle)) = crate::windows_launch::data_root::open_for_rebind() {
        let _ = lifecycle.registry().sweep_windows_rebind_staging();
    }
}

fn save_question(
    store: &Store,
    card: &RaisedCard,
    pending: Option<&PendingProfileRootRebind>,
    delivered_deadline_ms: Option<u64>,
    now: u64,
) -> io::Result<()> {
    let pending = pending.ok_or(io::ErrorKind::InvalidInput)?;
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

#[cfg(any(test, browser_fixtures))]
pub(crate) mod fixture {
    use super::*;
    use crate::profile::managed::RebindQuestion;
    use cerebellum_core::{
        clock::FakeClock,
        dispatch::{DispatchTimingState, InFlightGuard},
    };
    #[cfg(test)]
    use cerebellum_permissions::cingulate_client::{
        card::CardRequest,
        desk::{ApplyFailed, ConsentDesk, DrainReport},
        wire::{self, Record},
        Reply, ScriptedCingulate,
    };
    use cerebellum_permissions::cingulate_client::{
        desk::{CardLifecycle, FileRegistryStore, RegistryStore, CINGULATE_RAISED_FILE},
        live_call::LiveCall,
    };
    use cerebellum_permissions::computer_grants::AlwaysOpenRoute;
    #[cfg(test)]
    use cerebellum_permissions::consent_drain::{AppliedSettlement, ConsentDrain, ConsentEffects};
    #[cfg(test)]
    use serde_json::json;
    #[cfg(test)]
    use std::fs;
    use std::{path::Path, sync::Arc};
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
    use subc_protocol::Principal;

    #[cfg(test)]
    pub(crate) struct ManagementPlane {
        pub(crate) profiles: Profiles,
    }

    pub fn with_store(profiles: &mut Profiles, directory: &Path) {
        profiles.test_windows_rebind_store = Some(directory.join(DIRECTORY));
    }

    pub fn preview_exists(directory: &Path) -> bool {
        Store(directory.join(DIRECTORY)).path().exists()
    }

    #[cfg(test)]
    pub(crate) fn block_store_with_file(directory: &Path) {
        let store = Store(directory.join(DIRECTORY));
        fs::write(&store.0, b"not a directory").unwrap();
        let error = store
            .open(false)
            .expect_err("the pending store must not open");
        assert_ne!(error.kind(), io::ErrorKind::NotFound);
    }

    pub fn stamp(epoch: u64, agent_id: &str) -> ScopeStamp {
        ScopeStamp::new(
            Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "test-ref",
            epoch,
            ScopeKind::Head,
        )
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(agent_id.into())))
    }

    pub type InboundCallFixture = (LiveCall, Arc<InFlightGuard>);

    pub fn live_for(stamp: &ScopeStamp) -> InboundCallFixture {
        let clock = FakeClock::default();
        let timing = Arc::new(DispatchTimingState::new(&clock));
        let guard = Arc::new(timing.enter(&clock));
        let live = LiveCall::from_inbound(Some(stamp), &guard, Arc::new(AlwaysOpenRoute)).unwrap();
        (live, guard)
    }

    pub fn live() -> InboundCallFixture {
        live_for(&stamp(1, "test-project"))
    }

    pub fn save(directory: &Path, question: &RebindQuestion, now: u64) {
        let expires = now + u64::try_from(question.card.deadline.as_millis()).unwrap();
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
        question: &RebindQuestion,
        ask_id: &str,
        now: u64,
        expires: Option<u64>,
    ) {
        let (live, _guard) = live();
        save_for(directory, question, ask_id, now, expires, &live);
    }

    pub(crate) fn save_for(
        directory: &Path,
        question: &RebindQuestion,
        ask_id: &str,
        now: u64,
        expires: Option<u64>,
        live: &LiveCall,
    ) {
        let card = RaisedCard {
            elicitation_id: ask_id.into(),
            session: live.session().clone(),
            kind: CardKind::ProfileReidentification,
            subject: question.pending.subject(),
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
            Some(&question.pending),
            expires,
            now,
        )
        .unwrap();
    }

    #[cfg(test)]
    pub(crate) fn allow(directory: &Path, plane: &ManagementPlane, now: u64) -> Apply {
        let applied = allow_id(directory, plane, "assigned-by-cingulate", now);
        assert!(
            !Store(directory.join(DIRECTORY)).path().exists(),
            "settlement consumes the saved preview"
        );
        applied
    }

    #[cfg(test)]
    pub(crate) fn allow_id(
        directory: &Path,
        plane: &ManagementPlane,
        ask_id: &str,
        now: u64,
    ) -> Apply {
        let cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        let card = cards
            .iter()
            .find(|card| card.elicitation_id == ask_id)
            .unwrap();
        allow_raised(directory, plane, card, now)
    }

    pub async fn seed_deadline_refusal(
        directory: &Path,
        profiles: &Profiles,
        conversation: &str,
        live: &LiveCall,
        ask_id: &str,
    ) {
        let (_, question) = profiles
            .open_profile_root_rebind(conversation, true, Some(live))
            .await;
        save_for(
            directory,
            &question.unwrap(),
            ask_id,
            1000,
            Some(2000),
            live,
        );
        let cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        let card = cards
            .iter()
            .find(|card| card.elicitation_id == ask_id)
            .unwrap();
        let store = Store(directory.join(DIRECTORY));
        let ending = Ending::Granted {
            choice_id: "allow".into(),
        };
        assert_eq!(
            profiles.settle_windows_rebind_at(&store, card, &ending, || 2000),
            Apply::RefusedAtDispatch
        );
    }

    #[cfg(test)]
    pub(crate) async fn raise_at(
        directory: &Path,
        question: &RebindQuestion,
        ask_id: &str,
        now: u64,
    ) -> RaisedCard {
        let peer = ScriptedCingulate::new();
        peer.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": ask_id})),
        );
        let desk = ConsentDesk::new(Arc::new(peer)).with_clock(Arc::new(move || now));
        let (live, _guard) = live();
        let mut session = desk.session(&live).await.unwrap();
        let request = CardRequest::profile_reidentification(
            &question.card.body,
            question.card.deadline,
            None,
            None,
        )
        .unwrap();
        let raised_id = session
            .raise(request, &question.pending.subject())
            .await
            .unwrap();
        assert_eq!(raised_id, ask_id);
        let card = desk.raised(ask_id).unwrap();
        assert_eq!(card.lifecycle.raised_at_ms, Some(now));
        save_question(
            &Store(directory.join(DIRECTORY)),
            &card,
            Some(&question.pending),
            None,
            now,
        )
        .unwrap();
        card
    }

    #[cfg(test)]
    pub(crate) fn allow_raised(
        directory: &Path,
        plane: &ManagementPlane,
        card: &RaisedCard,
        now: u64,
    ) -> Apply {
        plane.profiles.settle_windows_rebind_at(
            &Store(directory.join(DIRECTORY)),
            card,
            &Ending::Granted {
                choice_id: "allow".into(),
            },
            || now,
        )
    }

    #[cfg(test)]
    pub(crate) fn edit_saved(directory: &Path, edit: impl FnOnce(Vec<u8>) -> Vec<u8>) {
        let path = Store(directory.join(DIRECTORY)).path();
        let bytes = fs::read(&path).unwrap();
        fs::write(path, edit(bytes)).unwrap();
    }

    #[cfg(test)]
    pub(crate) fn assert_quarantined(directory: &Path) {
        let slot = Store(directory.join(DIRECTORY));
        assert!(!slot.path().exists());
        assert!(slot.0.join(QUARANTINE_FILE).is_file());
    }

    #[cfg(test)]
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

    #[cfg(test)]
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
            matches!(result, Err(TakePreviewError::Io(error)) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION))
        );
        assert_eq!(waits, 3);
        assert!(slot.path().exists());
        waits = 0;
        let result = slot.take_with_wait(&cards[0], now, || {
            waits += 1;
            drop(locked.take());
        });
        assert!(
            result.is_ok(),
            "a sharing violation must not cost the approval"
        );
        assert_eq!(waits, 1);
        assert!(!slot.path().exists());
    }

    #[cfg(test)]
    pub(crate) fn assert_startup_sweep(directory: &Path, deadline: u64) {
        let slot = Store(directory.join(DIRECTORY));
        let cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        let temp = slot
            .0
            .join(format!(".{PREVIEW_FILE}.ck-{}.tmp", "a".repeat(32)));
        fs::write(&temp, b"unfinished preview").unwrap();
        let unrelated = [
            slot.0.join(".preview-orphan.tmp"),
            slot.0
                .join(format!(".{PREVIEW_FILE}.ck-operator-notes.tmp")),
            slot.0
                .join(format!(".{PREVIEW_FILE}.ck-{}.tmp", "B".repeat(32))),
        ];
        for path in &unrelated {
            fs::write(path, b"not a staging file").unwrap();
        }
        slot.sweep(deadline - 1, None);
        assert!(!temp.exists());
        for path in &unrelated {
            assert_eq!(fs::read(path).unwrap(), b"not a staging file");
        }
        assert!(
            slot.path().exists(),
            "unknown registry state must not discard a live preview"
        );
        slot.sweep(deadline, Some(&cards));
        assert!(!slot.path().exists());
    }

    #[cfg(test)]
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

    #[cfg(test)]
    pub(crate) async fn drain(
        directory: &Path,
        plane: Arc<ManagementPlane>,
        now: u64,
    ) -> (DrainReport, Vec<(String, serde_json::Value)>) {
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
        peer.report_features(Some(
            cerebellum_permissions::cingulate_client::features::CingulateFeatures {
                no_expiry: true,
                ..Default::default()
            },
        ));
        peer.then(wire::CONSENT_ANSWERS, Reply::Result(json!({"cursor": 1, "records": [
            {"elicitation_id":"assigned-by-cingulate", "state":"answered", "answered_choice_id":"allow"},
            {"elicitation_id":"next-answer", "state":"answered", "answered_choice_id":"allow"}
        ]}))).then(wire::CONSENT_ACK, Reply::Result(json!({})));
        let desk = ConsentDesk::with_store(Arc::new(peer.clone()), registry);
        let drain = drain_at(directory, plane, now);
        let (live, _guard) = live();
        let result = drain.run(&desk, &live).await.unwrap();
        (result, peer.calls())
    }

    #[cfg(test)]
    fn drain_at(directory: &Path, plane: Arc<ManagementPlane>, now: u64) -> ConsentDrain {
        struct SavedEffects(Arc<ManagementPlane>, Store, u64);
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
                let effect =
                    self.0
                        .profiles
                        .settle_windows_rebind_at(&self.1, card, ending, || self.2);
                Ok(AppliedSettlement {
                    effect,
                    completion: None,
                })
            }
        }

        let drain = ConsentDrain::default();
        drain.register(
            CardKind::ProfileReidentification,
            Arc::new(SavedEffects(plane, Store(directory.join(DIRECTORY)), now)),
        );
        drain
    }

    #[cfg(test)]
    pub(crate) async fn replay_after_failed_mark_save(
        directory: &Path,
        plane: Arc<ManagementPlane>,
        deadline: u64,
    ) {
        use std::sync::atomic::{AtomicBool, Ordering};

        struct FailAppliedSaveOnce(FileRegistryStore, AtomicBool);
        impl RegistryStore for FailAppliedSaveOnce {
            fn load(&self) -> Result<Vec<RaisedCard>, String> {
                self.0.load()
            }

            fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
                if cards.iter().any(|card| card.applied) && self.1.swap(false, Ordering::SeqCst) {
                    return Err("injected failure saving the applied mark".into());
                }
                self.0.save(cards)
            }
        }

        let id = "assigned-by-cingulate";
        let registry = Arc::new(FailAppliedSaveOnce(
            FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE)),
            AtomicBool::new(true),
        ));
        let peer = ScriptedCingulate::new().accept_execution_reports();
        let answer = json!({"cursor": 1, "records": [
            {"elicitation_id": id, "state": "answered", "answered_choice_id": "allow"}
        ]});
        peer.then(wire::CONSENT_ANSWERS, Reply::Result(answer.clone()))
            .then(wire::CONSENT_ANSWERS, Reply::Result(answer))
            .then(wire::CONSENT_ACK, Reply::Result(json!({})));
        let desk = ConsentDesk::with_store(Arc::new(peer.clone()), registry.clone());
        let drain = drain_at(directory, plane, deadline);
        let (live, _guard) = live();

        let first = drain.run(&desk, &live).await.unwrap();
        assert_eq!(first.acked, None);
        assert!(!registry.1.load(Ordering::SeqCst));
        assert!(!desk.raised(id).unwrap().applied);
        assert!(!Store(directory.join(DIRECTORY)).path().exists());

        let replay = drain.run(&desk, &live).await.unwrap();
        assert_eq!(replay.without_effect, [id]);
        assert_eq!(replay.acked, Some(1));
    }
}
