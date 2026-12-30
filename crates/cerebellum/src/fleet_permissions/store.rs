//! `journal/fleet-permissions.json`, and the mark file outside `journal/`.
//!
//! The signed records have a file of their own instead of rows in
//! `agent-grants.json`. An older version of this program doesn't know the file,
//! so for it these permissions don't exist and the Fonso asks again. It raises no
//! format floor for the same reason: going back to that version stays possible.
//!
//! For a "Don't allow" that isn't the safe side: an older version would send what a
//! rule of this computer allows. So the first one raises the version of
//! `email-rules.json`, which every older version refuses then, and with it every
//! email.
//!
//! The first permission that a mere tap gave does something like it by itself. The
//! library stores it in a newer form, and an older version of this program that knows
//! this file then treats the whole file as one of a newer version.
//!
//! `journal/` is backed up as a whole. A journal that comes back from a backup
//! brings back permissions that the person has removed since, and nothing inside
//! it can tell. The mark file says which removals this computer knows. If it's missing or
//! doesn't fit, the shared permissions pause until every removal was delivered again.
//!
//! CortexKit's own backup and Time Machine leave the mark out. Every other program that
//! copies the home folder takes both files, and they fit. So the mark also says where it
//! was written: in this folder, in this very file and on this computer, see [`Bound`]. A
//! copy that comes back is another file, and mostly in another folder, so it's no mark.
//!
//! **What can't be noticed:** a whole disk or a whole virtual machine that is turned back,
//! or a snapshot of one, because everything in it is as it was. And a program that writes
//! the old content into the two files that are there, in place of making new ones.
//!
//! An older version reads a mark in this form as none and pauses once, as
//! this one does with a mark in the older form. This matters on undo: a
//! reader from before recovery could use a saved permission before hearing
//! about a pause that started while the program was off. An unrecognized
//! mark makes it wait for confirmation that every removal was delivered
//! again. Connected Devices withholds that confirmation during recovery.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use cerebellum_core::format_floor::DurableFormat;
use cortexkit_fleet_guard::cortexkit_fleet_records::{Cancel, Computers, Record};
use cortexkit_fleet_guard::{Mark, State, MARK_FILE};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::removal::RemovalRecord;
use crate::agent_grants::{save_private_atomic, save_private_atomic_with};
use crate::login_capture::BackupExclusion;

pub(crate) const FORMAT: DurableFormat = DurableFormat::new("fleet-permissions", 1);
pub(crate) const FILE: &str = "fleet-permissions.json";

/// Beside `journal/`. The backup catalog names it as left out.
pub(super) const MARK_FOLDER: &str = "fleet-guard";

const DENY_KIND: &str = "fleet-deny/v1";
const PERMISSION_KIND: &str = "fleet-grant/v1";

/// Which computer this is, and its group, as Connected Devices last said.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Computer {
    /// Its id in the records: 32 lowercase hex characters.
    pub(super) id: String,
    /// `None` when it's in no group.
    pub(super) fleet_id: Option<String>,
}

pub(super) fn is_computer_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A removal on all computers that the Permissions page asked for. The request
/// can arrive again long after it was carried out, and must then get the same
/// answer instead of a second removal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RequestedRemoval {
    pub(super) revoke_id: String,
    pub(super) record_id: String,
    pub(super) record_digest: String,
    pub(super) removed: bool,
    pub(super) at_ms: u64,
    /// The row that the request named, while nobody has been told yet that it was carried
    /// out. An older version that doesn't know this member refuses the whole file. That is
    /// the safe side: no shared permission counts there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) unconfirmed: Option<String>,
}

/// A removal that the person asked for while this computer wasn't in the group of the
/// permission. The library can write no removal for another group, so the wish waits here
/// and is carried out in the first step after the computer has come back.
///
/// Without it the permission would count again then, although the person was told that
/// it's removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WishedRemoval {
    pub(super) fleet_id: String,
    /// The permissions that gave the row when the person asked. A wish for this computer
    /// alone ends when the state holds none of them any more. One for all computers doesn't:
    /// the others can still have them.
    pub(super) grant_ids: Vec<String>,
    pub(super) row_key: String,
    /// Whether the row goes whichever permission gives it, and not only these.
    pub(super) whole_row: bool,
    /// On all of the person's computers, and not only on this one.
    pub(super) everywhere: bool,
    /// The request that is confirmed once this is carried out. It can come again before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) revoke_id: Option<String>,
    /// The row that the request named. For an older version, the same holds as for
    /// [`RequestedRemoval::unconfirmed`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) row_id: Option<String>,
    /// When the person asked. The removal gets this date, so that a permission which
    /// they gave afterwards stays.
    pub(super) at_ms: u64,
}

impl WishedRemoval {
    /// Whether both take the same thing away, so that one of them is enough. Each request
    /// needs a confirmation of its own.
    fn is_the_same_as(&self, other: &Self) -> bool {
        self.fleet_id == other.fleet_id
            && self.row_key == other.row_key
            && self.whole_row == other.whole_row
            && self.everywhere == other.everywhere
            && self.revoke_id == other.revoke_id
            && (self.whole_row || self.grant_ids == other.grant_ids)
    }

    /// Whether this row of this permission is to go. `given_at_ms` says when the person gave
    /// the permission, if that can be read.
    ///
    /// It's what the removal itself would take away: the named permissions, and with the whole
    /// row also every other one of the group that was given before.
    pub(super) fn takes(
        &self,
        fleet_id: &str,
        grant_id: &str,
        row_key: &str,
        given_at_ms: impl FnOnce() -> Option<u64>,
    ) -> bool {
        let named = || self.grant_ids.iter().any(|id| id == grant_id);
        let given_before = || given_at_ms().is_none_or(|given| given < self.at_ms);
        self.row_key == row_key
            && self.fleet_id == fleet_id
            && (named() || (self.whole_row && given_before()))
    }
}

/// Add a wish.
///
/// Nothing limits their number, because a wish that found no room would be lost. But one
/// is made only for a row of a permission that the state holds, and a second one for the
/// same row joins the first, unless a request of its own waits for each. Such a request comes
/// from a person, and Approvals has only one at a time for a row. So the library's limit for
/// the permissions limits the wishes as well.
pub(super) fn add_wish(wishes: &mut Vec<WishedRemoval>, wish: WishedRemoval) {
    let known = wishes.iter_mut().find(|known| known.is_the_same_as(&wish));
    let Some(known) = known else {
        wishes.push(wish);
        return;
    };
    for id in wish.grant_ids {
        if !known.grant_ids.contains(&id) {
            known.grant_ids.push(id);
        }
    }
    known.at_ms = known.at_ms.max(wish.at_ms);
}

/// Approvals repeats a request daily until it's confirmed, and forgets a
/// confirmed one after 30 days.
const REQUESTS_KEPT_MS: u64 = 60 * 24 * 60 * 60 * 1_000;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Saved {
    version: u64,
    pub(super) computer: Computer,
    pub(super) state: State,
    /// What the records allow, for a person or a tool that looks into the file.
    /// Never read back: it follows from `state` and from the rules of the running
    /// version, which an update can change, so each start works it out anew.
    pub(super) in_effect: serde_json::Value,
    pub(super) requested_removals: Vec<RequestedRemoval>,
    /// Removals that are carried out once this computer is back in their group.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) wished_removals: Vec<WishedRemoval>,
}

impl Saved {
    pub(super) fn new(computer: Computer) -> Self {
        Self {
            version: FORMAT.version,
            computer,
            state: State::default(),
            in_effect: serde_json::Value::Null,
            requested_removals: Vec::new(),
            wished_removals: Vec::new(),
        }
    }

    pub(super) fn forget_old_requests(&mut self, now_ms: u64) {
        self.requested_removals
            .retain(|request| now_ms.saturating_sub(request.at_ms) < REQUESTS_KEPT_MS);
    }
}

/// Why no shared permission counts, although there may be some.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// The file can't be read or is damaged.
    Damaged,
    /// A newer version of this program wrote it.
    Newer,
}

/// `Ok(None)` when nothing was ever saved.
pub(super) fn decode(bytes: &[u8]) -> Result<Saved, Unusable> {
    let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| Unusable::Damaged)?;
    match value["version"].as_u64() {
        Some(version) if version > FORMAT.version => Err(Unusable::Newer),
        Some(version) if version == FORMAT.version => {
            // The state has a format number of its own, which the library checks.
            let newer_state = value["state"]["format"]
                .as_u64()
                .is_some_and(|format| format > cortexkit_fleet_guard::STATE_FORMAT);
            serde_json::from_value(value).map_err(|_| {
                if newer_state {
                    Unusable::Newer
                } else {
                    Unusable::Damaged
                }
            })
        }
        _ => Err(Unusable::Damaged),
    }
}

/// Every record of this kind in this state.
///
/// The library keeps each one as the signed text that was delivered, and that text has a
/// public form. Where it stands in the state is the library's own business, so this looks
/// through all of it.
fn records_of(state: &State, kind: &str) -> Vec<Value> {
    fn look(value: &Value, kind: &str, found: &mut Vec<Value>) {
        match value {
            Value::Array(values) => values.iter().for_each(|value| look(value, kind, found)),
            Value::Object(members) => members.values().for_each(|value| look(value, kind, found)),
            Value::String(text) if text.contains(kind) => {
                let read: Value = serde_json::from_str(text).unwrap_or_default();
                let record = &read["record"];
                if record["kind"] == kind {
                    found.push(record.clone());
                }
            }
            _ => {}
        }
    }
    let state = serde_json::to_value(state).unwrap_or_default();
    let mut found = Vec::new();
    look(&state, kind, &mut found);
    found
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// Every permission that this state holds, by its id, and the group that it's of. Also
/// one that ended or that nobody has checked.
pub(super) fn permissions(state: &State) -> BTreeMap<String, String> {
    let permissions = records_of(state, PERMISSION_KIND).into_iter();
    permissions
        .filter_map(|record| Some((text(&record["id"])?, text(&record["fleet_id"])?)))
        .collect()
}

/// Whether this state holds the permission or the "Don't allow" with this id. Also one that
/// ended or that nobody has checked.
pub(super) fn holds(state: &State, id: &str) -> bool {
    [PERMISSION_KIND, DENY_KIND].into_iter().any(|kind| {
        let records = records_of(state, kind);
        records.iter().any(|record| record["id"] == id)
    })
}

/// A removal on all computers that was written earlier.
pub(super) struct EarlierRemoval {
    /// Its group, which this computer need not be in now.
    pub(super) fleet_id: String,
    pub(super) record: RemovalRecord,
}

/// The earliest removal on all computers in this state that names this row of this
/// permission. It was made here, or a device of the person signed it.
///
/// The library answers about removals only for the group that the computer is in now, so
/// this reads its saved form. One whose signature nobody has checked could be anybody's and
/// is left out.
pub(super) fn removal_everywhere(
    state: &State,
    grant_id: &str,
    row_key: &str,
) -> Option<EarlierRemoval> {
    let state = serde_json::to_value(state).unwrap_or_default();
    let list = |value: &Value| value.as_array().cloned().unwrap_or_default();
    let own = list(&state["own_removals"]).into_iter();
    let own = own.filter_map(|own| Record::decode(own["record"].as_str()?.as_bytes()).ok());
    let delivered = list(&state["records"]).into_iter();
    let delivered = delivered
        .filter(|entry| entry["phase"] == "accepted")
        .filter_map(|entry| {
            let container = entry["containers"][0]["container"].as_str()?;
            let container: Value = serde_json::from_str(container).ok()?;
            Record::decode(container["record"].to_string().as_bytes()).ok()
        });
    let names_it = |cancel: &Cancel| match cancel {
        Cancel::Grant {
            grant_id: id,
            row_key: row,
            action_id: None,
        } => id == grant_id && row.as_deref().is_none_or(|row| row == row_key),
        _ => false,
    };
    let removals = own.chain(delivered).filter_map(|record| match &record {
        Record::Revoke(revoke)
            if revoke.computers == Computers::Fleet && revoke.cancels.iter().any(names_it) =>
        {
            let earlier = EarlierRemoval {
                fleet_id: revoke.fleet_id.clone(),
                record: RemovalRecord {
                    id: revoke.id.clone(),
                    digest: record.canonical_digest().ok()?,
                },
            };
            Some(((revoke.issued_at_ms, revoke.id.clone()), earlier))
        }
        _ => None,
    });
    // The same one each time, also when a later one has been delivered since.
    let earliest = removals.min_by(|(one, _), (other, _)| one.cmp(other));
    earliest.map(|(_, earlier)| earlier)
}

/// The groups of computers whose "Don't allow" this state holds.
pub(super) fn groups_of_denies(state: &State) -> BTreeSet<String> {
    let denies = records_of(state, DENY_KIND).into_iter();
    denies.filter_map(|deny| text(&deny["fleet_id"])).collect()
}

/// Where both files are.
pub(super) struct Place {
    file: PathBuf,
    mark: PathBuf,
    mark_folder: Arc<MarkFolder>,
    /// The id of this computer's hardware. Without it no mark is written or believed.
    machine: Option<String>,
}

impl Place {
    pub(super) fn new(
        module: &Path,
        exclusion: Option<Box<dyn BackupExclusion>>,
        machine: Option<String>,
    ) -> Self {
        let folder = module.join(MARK_FOLDER);
        Self {
            file: module.join("journal").join(FILE),
            mark: folder.join(MARK_FILE),
            mark_folder: Arc::new(MarkFolder {
                folder,
                exclusion,
                proven: Mutex::default(),
            }),
            machine,
        }
    }

    pub(super) fn mark_folder(&self) -> Arc<MarkFolder> {
        Arc::clone(&self.mark_folder)
    }

    pub(super) fn load(&self) -> Result<Option<Saved>, Unusable> {
        match crate::permission_files::read(&self.file) {
            Ok(bytes) => decode(&bytes).map(Some),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err(Unusable::Damaged),
        }
    }

    pub(super) fn save(&self, saved: &Saved) -> io::Result<()> {
        save_private_atomic(&self.file, &serde_json::to_vec(saved)?)
    }

    /// `None` when the file is missing, damaged, a copy, or could have been written by
    /// another account. Each of these pauses the shared permissions once.
    pub(super) fn load_mark(&self) -> Option<Mark> {
        let bytes = crate::permission_files::read(&self.mark).ok()?;
        let (mark, bound) = std::str::from_utf8(&bytes).ok()?.split_once(' ')?;
        let here = self.bound(&Bound::of_file_at(&self.mark).ok()?).ok()?;
        (bound == here).then(|| Mark::parse(mark))?
    }

    /// Where a mark in this file was written, as it stands beside it.
    fn bound(&self, file: &Bound) -> io::Result<String> {
        let machine = self.machine.as_deref();
        let machine = machine.ok_or_else(|| io::Error::other("this computer has no id"))?;
        let folder = Bound::of_folder_at(&self.mark_folder.folder)?;
        let mut hash = Sha256::new();
        for part in [machine, &folder.0, &file.0] {
            // With its length, so that no two places give the same text.
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part);
        }
        Ok(format!("v2:{:x}", hash.finalize()))
    }

    /// Write the mark, but only into a folder that is known to stay out of
    /// backups. Without a mark the next start pauses until the removals were
    /// delivered again. That is the safe side: a mark that came back together
    /// with an old journal would hide the removals that are missing.
    ///
    /// The records are locked meanwhile, so this never asks the operating system about
    /// the folder. It fails until [`MarkFolder::prove`] has done that.
    ///
    /// The mark is read back under its real name. If a file system gives the file another
    /// number with the new name, no mark is left.
    pub(super) fn save_mark(&self, mark: &Mark) -> io::Result<()> {
        let folder = &self.mark_folder;
        let saved = folder.is_left_out().and_then(|()| {
            save_private_atomic_with(&self.mark, |file| {
                let bound = self.bound(&Bound::of_open_file(file)?)?;
                Ok(format!("{} {bound}", mark.as_str()).into_bytes())
            })?;
            // Saving makes the folder anew if it has just disappeared.
            folder.is_left_out()?;
            if self.load_mark().as_ref() != Some(mark) {
                return Err(io::Error::other(
                    "the mark isn't in the file it was written to",
                ));
            }
            Ok(())
        });
        if saved.is_err() {
            // The old one belongs to a state that is gone.
            let _ = std::fs::remove_file(&self.mark);
        }
        saved
    }
}

/// The folder of the mark, and whether it's known to stay out of backups.
///
/// The proof starts a program up to three times and can take half a minute. An email or a
/// website would wait that long for the locks of the records, so it's done without them, by
/// [`super::AgentGrants::run_mark_folder_proof`].
pub(super) struct MarkFolder {
    folder: PathBuf,
    /// Keeps a folder out of the backups that the operating system makes.
    /// `None` where it makes none.
    exclusion: Option<Box<dyn BackupExclusion>>,
    /// The folder that the operating system said since this start that it leaves out. The
    /// exclusion is a property of the folder itself, so one proof is enough for each
    /// start, and one that was made anew under the same name needs its own.
    proven: Mutex<Option<FolderId>>,
}

/// What tells a file or a folder from a copy of it: its number in the file system, and on
/// macOS and Linux also when it was made. A few file systems on Linux don't know that.
///
/// The number of the device isn't in it, because that can be another one after each start
/// of the computer. On Windows the time isn't either: a new file gets the time of the one
/// that had its name just before.
///
/// Some file systems, mostly in a network, number their files anew each time. There the
/// shared permissions pause at each start, until Connected Devices has answered.
struct Bound(String);

impl Bound {
    #[cfg(unix)]
    fn of(metadata: &std::fs::Metadata) -> Self {
        use std::os::unix::fs::MetadataExt;
        let made = metadata.created().ok();
        let made = made.and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok());
        let made = made.map_or_else(String::new, |at| at.as_nanos().to_string());
        Self(format!("{}:{made}", metadata.ino()))
    }

    #[cfg(unix)]
    fn of_open_file(file: &File) -> io::Result<Self> {
        Ok(Self::of(&file.metadata()?))
    }

    #[cfg(windows)]
    fn of_open_file(file: &File) -> io::Result<Self> {
        let id = cerebellum_windows::file_identity(file)?.file_id();
        Ok(Self(u128::from_be_bytes(id).to_string()))
    }

    #[cfg(unix)]
    fn of_file_at(path: &Path) -> io::Result<Self> {
        Ok(Self::of(&std::fs::symlink_metadata(path)?))
    }

    #[cfg(windows)]
    fn of_file_at(path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        // The first opens a folder as well, the second a link and not what it leads to.
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        Self::of_open_file(&file)
    }

    fn of_folder_at(folder: &Path) -> io::Result<Self> {
        if !std::fs::symlink_metadata(folder)?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Self::of_file_at(folder)
    }
}

/// Tells a folder from another one that has its name later, while this module runs.
type FolderId = (u64, u64, Option<SystemTime>);

fn folder_id(folder: &Path) -> io::Result<FolderId> {
    let metadata = std::fs::symlink_metadata(folder)?;
    if !metadata.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    #[cfg(unix)]
    let (device, number) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), metadata.ino())
    };
    // Nothing has to be proven there, see `Fleet::production`.
    #[cfg(not(unix))]
    let (device, number) = (0, 0);
    Ok((device, number, metadata.created().ok()))
}

impl MarkFolder {
    fn proven(&self) -> MutexGuard<'_, Option<FolderId>> {
        self.proven.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether no mark can be written before [`Self::prove`] has worked.
    pub(super) fn needs_proof(&self) -> bool {
        self.is_left_out().is_err()
    }

    /// Never waits for the operating system's program.
    fn is_left_out(&self) -> io::Result<()> {
        if self.exclusion.is_none() {
            return Ok(());
        }
        let proven = *self.proven();
        if proven.is_some() && proven == folder_id(&self.folder).ok() {
            return Ok(());
        }
        Err(io::Error::other("nobody has proven that no backup has it"))
    }

    /// Make sure that the folder stays out of backups, and prove it. It can take half a
    /// minute, so hold none of the locks. A proof that failed isn't remembered.
    pub(super) fn prove(&self) -> io::Result<()> {
        let Some(exclusion) = &self.exclusion else {
            return Ok(());
        };
        cerebellum_core::private_fs::create_dir_all_durable(&self.folder)?;
        let before = folder_id(&self.folder)?;
        let excluded = || matches!(exclusion.is_excluded(&self.folder), Ok(true));
        if !excluded() && !(exclusion.add_exclusion(&self.folder).is_ok() && excluded()) {
            return Err(io::Error::other("the folder would be backed up"));
        }
        // The answer is about the folder that was there all the time.
        if folder_id(&self.folder)? != before {
            return Err(io::Error::other("the folder was replaced meanwhile"));
        }
        *self.proven() = Some(before);
        Ok(())
    }
}
