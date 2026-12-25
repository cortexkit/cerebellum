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
//! it can tell. The mark file says which removals this computer knows. It's kept
//! out of every backup, so after a restore the two don't match, and the shared
//! permissions pause until every removal was delivered again.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use cerebellum_core::format_floor::DurableFormat;
use cortexkit_fleet_guard::{Mark, State, MARK_FILE};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::agent_grants::save_private_atomic;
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

/// A "Don't allow" that a person said on this computer and that now counts here alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SaidHere {
    pub(super) deny_id: String,
    /// The vault refused to sign it, so no other computer gets it.
    #[serde(default)]
    pub(super) never_signed: bool,
    /// The person removed it on this computer.
    #[serde(default)]
    pub(super) lifted: bool,
}

impl SaidHere {
    pub(super) fn new(deny_id: &str) -> Self {
        Self {
            deny_id: deny_id.to_owned(),
            never_signed: false,
            lifted: false,
        }
    }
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
    /// What the library can't know about a "Don't allow" of this computer. `lifted` counts
    /// only while that one counts here alone, see [`super::said_here`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) said_here: Vec<SaidHere>,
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
            said_here: Vec::new(),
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

/// A record as it stands in the state.
struct Held {
    record: Value,
    /// Whoever signed it, by the container's own word. `Null` for the text to sign of one
    /// that this computer made.
    signer: Value,
}

/// Every record of this kind in this state.
///
/// The library keeps each one that was delivered as the signed text that came, and each
/// one that this computer made and nobody has signed yet as the text to sign. Both texts
/// have a public form. Where they stand in the state is the library's own business, so
/// this looks through all of it.
fn records_of(state: &State, kind: &str) -> Vec<Held> {
    fn look(value: &Value, kind: &str, found: &mut Vec<Held>) {
        match value {
            Value::Array(values) => values.iter().for_each(|value| look(value, kind, found)),
            Value::Object(members) => members.values().for_each(|value| look(value, kind, found)),
            Value::String(text) if text.contains(kind) => {
                let read: Value = serde_json::from_str(text).unwrap_or_default();
                let records = [&read["record"], &read].into_iter();
                let records = records.filter(|one| one["kind"] == kind);
                found.extend(records.map(|record| Held {
                    record: record.clone(),
                    signer: read["signer"].clone(),
                }));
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
        .filter_map(|held| Some((text(&held.record["id"])?, text(&held.record["fleet_id"])?)))
        .collect()
}

/// Whether this state holds the permission or the "Don't allow" with this id. Also one that
/// ended or that nobody has checked.
pub(super) fn holds(state: &State, id: &str) -> bool {
    [PERMISSION_KIND, DENY_KIND].into_iter().any(|kind| {
        let records = records_of(state, kind);
        records.iter().any(|held| held.record["id"] == id)
    })
}

/// The groups of computers whose "Don't allow" this state holds.
pub(super) fn groups_of_denies(state: &State) -> BTreeSet<String> {
    let denies = records_of(state, DENY_KIND).into_iter();
    denies
        .filter_map(|deny| text(&deny.record["fleet_id"]))
        .collect()
}

/// The ids of each "Don't allow" that a person said on this computer: those that nobody has
/// signed yet, and those with the signature of this computer.
///
/// A signature isn't checked here. So this says something only about one that the library
/// lets count: of that one, the state holds no container that turned out to be false.
pub(super) fn denies_said_on(state: &State, computer_id: &str) -> BTreeSet<String> {
    let denies = records_of(state, DENY_KIND).into_iter();
    denies
        .filter(|deny| {
            let by_computer = deny.signer["key"] == "computer";
            deny.signer.is_null() || (by_computer && deny.signer["box_id"] == computer_id)
        })
        .filter_map(|deny| text(&deny.record["id"]))
        .collect()
}

/// When the person said this "Don't allow" on this computer.
pub(super) fn denied_here_at_ms(state: &State, id: &str) -> Option<u64> {
    let denies = records_of(state, DENY_KIND).into_iter();
    let mut same = denies.filter(|deny| deny.record["id"] == id);
    same.find_map(|deny| deny.record["issued_at_ms"].as_u64())
}

/// Where both files are.
pub(super) struct Place {
    file: PathBuf,
    mark: PathBuf,
    /// Keeps a folder out of the backups that the operating system makes.
    /// `None` where it makes none.
    exclusion: Option<Box<dyn BackupExclusion>>,
    /// Whether the operating system said since this start that it leaves the
    /// mark's folder out.
    known_left_out: Cell<bool>,
}

impl Place {
    pub(super) fn new(module: &Path, exclusion: Option<Box<dyn BackupExclusion>>) -> Self {
        Self {
            file: module.join("journal").join(FILE),
            mark: module.join(MARK_FOLDER).join(MARK_FILE),
            exclusion,
            known_left_out: Cell::new(false),
        }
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

    /// `None` when the file is missing, damaged, or could have been written by
    /// another account. Each of these pauses the shared permissions once.
    pub(super) fn load_mark(&self) -> Option<Mark> {
        let bytes = crate::permission_files::read(&self.mark).ok()?;
        Mark::parse(std::str::from_utf8(&bytes).ok()?)
    }

    /// Write the mark, but only into a folder that is known to stay out of
    /// backups. Without a mark the next start pauses until the removals were
    /// delivered again. That is the safe side: a mark that came back together
    /// with an old journal would hide the removals that are missing.
    pub(super) fn save_mark(&self, mark: &Mark) -> io::Result<()> {
        let saved = self
            .leave_folder_out_of_backups()
            .and_then(|()| save_private_atomic(&self.mark, mark.as_str().as_bytes()));
        if saved.is_err() {
            // The old one belongs to a state that is gone.
            let _ = std::fs::remove_file(&self.mark);
        }
        saved
    }

    /// The proof starts a program up to three times and can take half a minute, and
    /// the records are locked meanwhile. So it's done once for each start. That is
    /// enough, because the exclusion is a property of the folder and survives when
    /// the file in it is written again. A folder that has disappeared is made anew
    /// without that property, so it needs a new proof. A proof that failed isn't
    /// remembered, and the next mark tries again.
    fn leave_folder_out_of_backups(&self) -> io::Result<()> {
        let folder = self.mark.parent().unwrap_or(Path::new("."));
        if self.known_left_out.get() && folder.is_dir() {
            return Ok(());
        }
        self.known_left_out.set(false);
        cerebellum_core::private_fs::create_dir_all_durable(folder)?;
        let Some(exclusion) = &self.exclusion else {
            return Ok(());
        };
        let excluded = || matches!(exclusion.is_excluded(folder), Ok(true));
        if excluded() || (exclusion.add_exclusion(folder).is_ok() && excluded()) {
            self.known_left_out.set(true);
            return Ok(());
        }
        Err(io::Error::other("the folder would be backed up"))
    }
}
