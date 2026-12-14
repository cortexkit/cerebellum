//! Windows rebind authority kept beside the raised-card registry, not in the card.

use super::{ManagementPlane, PendingProfileRootRebind, PreparedConsent, Question};
use crate::cingulate_client::desk::{Apply, ApplyFailed, Ending, RaisedCard};
use crate::profile::RebindRefusal;
use crate::windows_launch::data_root::DataRootError;
use cerebellum_core::format_floor::{DurableFormat, FormatFloor};
use cerebellum_core::private_fs;
use cerebellum_windows::profile_fs::{read_bounded_no_follow, rename_write_through};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const DIRECTORY: &str = "windows-profile-root-rebind-pending";
pub(crate) const FORMAT: DurableFormat = DurableFormat::new(DIRECTORY, 1);
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

pub(super) fn open_refusal(error: DataRootError) -> RebindRefusal {
    match error {
        DataRootError::Registry(error) => crate::profile::rebind_registry_error(error),
        DataRootError::MissingDataHome => RebindRefusal::Io(io::Error::new(
            io::ErrorKind::NotFound,
            "browser data home is unavailable",
        )),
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
        self.raised_at_ms <= now && now < self.expires_at_ms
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

    fn path(&self, ask_id: &str) -> PathBuf {
        // Elicitation IDs are opaque and are not filesystem names.
        self.0.join(format!(
            "{}.json",
            crate::custody::sha256_hex(ask_id.as_bytes())
        ))
    }

    fn read(path: &Path) -> io::Result<Option<SavedPreview>> {
        let bytes = match read_bounded_no_follow(path, u64::MAX - 1) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let entry: SavedPreview = serde_json::from_slice(&bytes)?;
        if entry.version != FORMAT.version {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unsupported pending rebind version",
            ));
        }
        Ok(Some(entry))
    }

    fn save(&self, entry: &SavedPreview, now: u64) -> io::Result<()> {
        if !entry.is_live(now) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        private_fs::create_dir_all(&self.0)?;
        self.prune_expired(now)?;
        let path = self.path(&entry.ask_id);
        FormatFloor::governing(&path)
            .raise(FORMAT)
            .map_err(io::Error::other)?;
        let temporary = self.0.join(format!(
            ".preview-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = private_fs::create_new_file(&temporary)?;
        let result = serde_json::to_writer(&mut file, entry)
            .map_err(io::Error::from)
            .and_then(|()| file.sync_all());
        drop(file);
        let result = result.and_then(|()| rename_write_through(&temporary, &path, false));
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }

    fn prune_expired(&self, now: u64) -> io::Result<()> {
        for item in fs::read_dir(&self.0)? {
            let path = item?.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            // A corrupt or newer preview must not be used, but should not
            // prevent another card from saving an independent preview.
            if let Ok(Some(entry)) = Self::read(&path) {
                if path == self.path(&entry.ask_id) && now >= entry.expires_at_ms {
                    self.remove(&entry.ask_id)?;
                }
            }
        }
        Ok(())
    }

    fn load(&self, card: &RaisedCard, now: u64) -> io::Result<Option<PendingProfileRootRebind>> {
        Ok(
            Self::read(&self.path(&card.elicitation_id))?.and_then(|entry| {
                (entry.ask_id == card.elicitation_id
                    && entry.is_live(now)
                    && entry.pending.subject() == card.subject
                    && Some(entry.raised_at_ms) == card.lifecycle.raised_at_ms)
                    .then_some(entry.pending)
            }),
        )
    }

    fn remove(&self, ask_id: &str) -> io::Result<()> {
        match fs::remove_file(self.path(ask_id)) {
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
    ) -> io::Result<()> {
        save_question(
            &Store::production()?,
            card,
            question,
            crate::wall_clock_ms(),
        )
    }

    pub(crate) fn has_saved_windows_rebind(&self, card: &RaisedCard) -> bool {
        self.uses_saved_windows_rebind(card.kind)
            && Store::production()
                .and_then(|store| store.load(card, crate::wall_clock_ms()))
                .is_ok_and(|pending| pending.is_some())
    }

    pub(crate) fn settle_saved_windows_rebind(
        &self,
        card: &RaisedCard,
        ending: &Ending,
    ) -> Result<Apply, ApplyFailed> {
        let store = Store::production().map_err(|error| ApplyFailed(error.to_string()))?;
        self.settle_windows_rebind_at(&store, card, ending, crate::wall_clock_ms())
            .map_err(|error| ApplyFailed(error.to_string()))
    }

    fn settle_windows_rebind_at(
        &self,
        store: &Store,
        card: &RaisedCard,
        ending: &Ending,
        now: u64,
    ) -> io::Result<Apply> {
        let pending = store.load(card, now)?;
        store.remove(&card.elicitation_id)?;
        self.pending_profile_root_rebinds
            .lock()
            .unwrap()
            .remove(&card.elicitation_id);
        let Some(pending) = pending else {
            return Ok(Apply::NoRecord);
        };
        let conversation = pending.conversation_key.clone();
        Ok(
            match self.apply_profile_root_rebind_answer(&card.elicitation_id, pending, Some(ending))
            {
                Ok(true) => Apply::Applied,
                Ok(false) => Apply::NoRecord,
                Err(reply) => {
                    self.refused_profile_root_rebinds
                        .lock()
                        .unwrap()
                        .insert(conversation, reply);
                    Apply::RefusedAtDispatch
                }
            },
        )
    }
}

fn save_question(
    store: &Store,
    card: &RaisedCard,
    question: &Question,
    now: u64,
) -> io::Result<()> {
    let PreparedConsent::Rebind(pending) = &question.prepared else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let raised_at_ms = card
        .lifecycle
        .raised_at_ms
        .ok_or(io::ErrorKind::InvalidData)?;
    let wait: u64 = question
        .deadline
        .as_millis()
        .try_into()
        .map_err(io::Error::other)?;
    let expires_at_ms = raised_at_ms
        .checked_add(wait)
        .ok_or(io::ErrorKind::InvalidData)?;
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
        desk::{CardLifecycle, FileRegistryStore, RegistryStore, CINGULATE_RAISED_FILE},
        live_call::SessionKey,
    };

    pub(crate) fn save(directory: &Path, question: &Question, now: u64) {
        let card = RaisedCard {
            elicitation_id: "assigned-by-cingulate".into(),
            session: SessionKey {
                owner: "test-owner".into(),
                scope_ref: "test-ref".into(),
                scope_epoch: 1,
            },
            kind: CardKind::ProfileReidentification,
            subject: question.subject(),
            grant_ids: vec!["allow".into()],
            decline_id: "deny".into(),
            next_steps: Default::default(),
            applied: false,
            lifecycle: CardLifecycle {
                raised_at_ms: Some(now),
                ..Default::default()
            },
        };
        FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .save(std::slice::from_ref(&card))
            .unwrap();
        save_question(&Store(directory.join(DIRECTORY)), &card, question, now).unwrap();
    }

    pub(crate) fn allow(directory: &Path, plane: &ManagementPlane, now: u64) -> Apply {
        let cards = FileRegistryStore::new(directory.join(CINGULATE_RAISED_FILE))
            .load()
            .unwrap();
        let store = Store(directory.join(DIRECTORY));
        let card = &cards[0];
        let applied = plane
            .settle_windows_rebind_at(
                &store,
                card,
                &Ending::Granted {
                    choice_id: "allow".into(),
                },
                now,
            )
            .unwrap();
        assert!(
            !store.path(&card.elicitation_id).exists(),
            "settlement consumes the saved preview"
        );
        applied
    }
}
