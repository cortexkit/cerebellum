//! The 30 minutes that a website choice counts on this computer while the permission that
//! the person signed for it can't count yet.
//!
//! The person has allowed the action that waits, so the choice counts at once, as an
//! ordinary row for 30 minutes. To the person that row and the signed permission are one
//! thing. So the row knows which signed permission it stands for, in memory as the row
//! itself, and the two are only ever removed together:
//!
//! - When the signed one can't count any more, because it was removed anywhere, by its id
//!   or by its row, or because another one replaced it, the row ends in the step that
//!   learned of it. A running action under it stops.
//! - When the row is removed, the signed one is removed on this computer, by its id. That
//!   reaches it also if it hasn't come yet. If the removal can't be saved, the row stays.

use cortexkit_fleet_guard::{Class, Scope};

use super::removal::{cancel, in_records, not_removed, Removed};
use super::store::{self, WishedRemoval};
use super::*;
use crate::agent_grants::{AgentGrant, GrantSubject};
use crate::browser_standing_grants::domain_covers;

/// A signed permission for websites that can't count yet.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct SignedPermission {
    pub(super) grant_id: String,
    pub(super) fleet_id: String,
    /// As it came. The records may lack it, for example because they couldn't be saved.
    pub(super) container: Vec<u8>,
    /// What each of its rows allows, and the key of that row.
    pub(super) rows: Vec<(GrantSubject, String)>,
}

/// The one row of a signed permission that a row for 30 minutes stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SignedRow {
    permission: Arc<SignedPermission>,
    row_key: String,
}

impl SignedPermission {
    /// The row that allows this for good. A card allows exactly its sites for 30 minutes,
    /// and for good often the whole domain of each.
    pub(crate) fn row_for(self: &Arc<Self>, subject: &GrantSubject) -> Option<SignedRow> {
        let covers = |signed: &GrantSubject| match (signed, subject) {
            (GrantSubject::Domain(domain), GrantSubject::Origin(site)) => {
                domain_covers(domain, site)
            }
            (signed, subject) => signed == subject,
        };
        let (_, row_key) = self.rows.iter().find(|(signed, _)| covers(signed))?;
        Some(SignedRow {
            permission: Arc::clone(self),
            row_key: row_key.clone(),
        })
    }
}

/// Whether the person has removed this row while the computer wasn't in its group. Nobody
/// can write that removal yet, but the permission never counts here again.
fn is_wished_away(wishes: &[WishedRemoval], permission: &SignedPermission, key: &str) -> bool {
    let SignedPermission {
        fleet_id, grant_id, ..
    } = permission;
    let given_at_ms = || issued_at_ms(&permission.container);
    let mut wishes = wishes.iter();
    wishes.any(|wish| wish.takes(fleet_id, grant_id, key, given_at_ms))
}

/// Whether this row of a signed permission counts, or can count later without being signed
/// again. Also `true` while that can't be known here, for example in another group of
/// computers than the permission's.
fn can_count(
    guard: &Guard<Known<'_>>,
    state: &State,
    env: &Env<'_>,
    random_failed: &Cell<bool>,
    permission: &SignedPermission,
    row_key: &str,
) -> bool {
    let id = &permission.grant_id;
    // Nothing of this is kept. It shows what would come of the permission.
    let mut state = state.clone();
    if guard.record(&state, id, env).is_none() {
        match guard.record_deliver(&state, &permission.container, env) {
            Ok(step) => state = step.state.unwrap_or(state),
            Err(refusal) => return refusal.class() != Class::Final,
        }
    }
    // The library says only of a whole permission whether it can still count. Without its
    // other rows, that is the answer for this one.
    let others: Vec<_> = permission
        .rows
        .iter()
        .filter(|(_, key)| key != row_key)
        .map(|(_, key)| cancel(id, key))
        .collect();
    if !others.is_empty() {
        let mut random = random(random_failed);
        if let Ok(step) = guard.remove(&state, others, Scope::ThisComputer, env, &mut random) {
            state = step.state.unwrap_or(state);
        }
    }
    let in_effect = guard.recheck(&state, env).in_effect.unwrap_or_default();
    let mut counting = in_effect.rows.iter().flat_map(|row| &row.grants);
    counting.any(|grant| grant.id == *id)
        || guard
            .waiting(&state, env)
            .iter()
            .any(|grant| grant.id == *id)
}

impl Work<'_> {
    /// Those of the rows for 30 minutes that end with this step.
    pub(super) fn ended_stand_ins(&self, stand_ins: Vec<(AgentGrant, SignedRow)>) -> Vec<String> {
        stand_ins
            .into_iter()
            .filter(|(row, signed)| {
                self.taken_back.contains(&row.id)
                    || is_wished_away(&self.wishes, &signed.permission, &signed.row_key)
                    || !can_count(
                        &self.guard,
                        &self.state,
                        &self.env,
                        self.random_failed,
                        &signed.permission,
                        &signed.row_key,
                    )
            })
            .map(|(row, _)| row.id)
            .collect()
    }
}

impl AgentGrants {
    /// Write the rows that stand for this permission, unless one of its rows can't count
    /// any more. Then nothing is written, and the answer is `None`.
    ///
    /// The removal of a permission is a step under the same lock. So it either comes before
    /// this look, or it finds the rows that were written.
    pub(crate) fn while_it_can_count<T>(
        &self,
        permission: &SignedPermission,
        write: impl FnOnce() -> T,
    ) -> Option<T> {
        crate::blocking_permits::block_in_place_if_supported(|| {
            let records = self.fleet.records();
            let can_count = match records.computer() {
                Some(computer) if records.unusable.is_none() => {
                    let state = match &records.saved {
                        Some(saved) => saved.state.clone(),
                        None => Saved::new(computer.clone()).state,
                    };
                    let mut env = records.book.env(&computer.id, self.now_ms());
                    env.tap = records.tap;
                    let guard = Guard::new(Known::new(&self.ended));
                    let failed = Cell::new(false);
                    let mut keys = permission.rows.iter().map(|(_, key)| key);
                    let saved = records.saved.as_ref();
                    let wishes = saved.map_or(&[][..], |saved| &saved.wished_removals);
                    keys.all(|key| {
                        !is_wished_away(wishes, permission, key)
                            && can_count(&guard, &state, &env, &failed, permission, key)
                    })
                }
                // Nobody can say it, and no removal can be saved here either.
                _ => true,
            };
            can_count.then(write)
        })
    }

    /// Remove these rows for 30 minutes, and on this computer the signed permissions that
    /// they stand for. Both or neither: after an error every one of them still stands.
    ///
    /// The signed permission of a group that this computer isn't in is removed when it comes
    /// back. **One exception:** if that permission never came here, nothing can remember
    /// it. Its row goes alone, because what counts now has to be removable now. If the
    /// computer comes back while the permission can still be delivered, it can begin to
    /// count. It's listed then.
    pub(crate) async fn remove_stand_ins(
        &self,
        pick: impl Fn(&AgentGrant) -> bool,
    ) -> Result<Removed, Problem> {
        let mut picked = self.stand_ins();
        picked.retain(|(row, _)| pick(row));
        let ids: Vec<_> = picked.iter().map(|(row, _)| row.id.clone()).collect();
        if ids.is_empty() {
            return Ok(Removed {
                count: 0,
                stopping: false,
            });
        }
        let step = self.fleet_step(|work| {
            let signed = picked.iter().map(|(_, signed)| signed);
            let (here, elsewhere): (Vec<_>, Vec<_>) = signed
                .partition(|signed| work.env.fleet_id == Some(signed.permission.fleet_id.as_str()));
            // Two sites of one domain have the same row.
            let rows: BTreeSet<_> = here
                .into_iter()
                .map(|signed| (&signed.permission.grant_id, &signed.row_key))
                .collect();
            for what in in_records(rows.into_iter().map(|(id, key)| cancel(id, key))) {
                work.remove(what, Scope::ThisComputer)?;
            }
            let held = store::permissions(&work.state);
            for signed in elsewhere {
                let grant_id = &signed.permission.grant_id;
                if held.contains_key(grant_id) {
                    let wish = WishedRemoval {
                        fleet_id: signed.permission.fleet_id.clone(),
                        grant_ids: vec![grant_id.clone()],
                        row_key: signed.row_key.clone(),
                        whole_row: false,
                        everywhere: false,
                        revoke_id: None,
                        row_id: None,
                        at_ms: work.env.now_ms,
                    };
                    store::add_wish(&mut work.wishes, wish);
                }
            }
            let keys = picked.iter().map(|(_, signed)| signed.row_key.clone());
            work.removed_rows.extend(keys);
            work.taken_back.extend(ids.iter().cloned());
            Ok(())
        });
        let stopped = match step.await {
            Ok(done) => {
                self.fleet.work.notify_one();
                done.stopped
            }
            // It never held a record, and it's in no group.
            Err(Problem::Refused(Refusal::NoCurrentFleet)) => {
                self.note_removed(self.shared_taken_away(None, &ids))
                    .map_err(|_| not_removed(Problem::NotSaved))?;
                self.publish_shared(None, &ids)
            }
            Err(problem) => return Err(not_removed(problem)),
        };
        Ok(Removed {
            count: ids.len(),
            stopping: !stopped.is_empty(),
        })
    }
}
