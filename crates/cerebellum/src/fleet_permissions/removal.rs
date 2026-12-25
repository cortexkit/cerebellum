//! Taking shared permissions away again.
//!
//! A removal counts here at once, before anybody has signed it. It's kept until
//! its signed form comes back, and [`super::outbox`] hands it to Connected
//! Devices, which signs it for this computer. A computer may take a permission
//! away; it can never give one.

use std::collections::BTreeSet;

use cortexkit_fleet_guard::cortexkit_fleet_records::fingerprint;
use cortexkit_fleet_guard::{Cancel, Class, Env, OwnKind, Refusal, Scope, Tap, Waiting};

use super::rules::Website;
use super::store::{self, RequestedRemoval, WishedRemoval};
use super::{random, rules, Problem, Work};
use crate::agent_grants::shared_rows::row_id;
use crate::agent_grants::{AgentGrants, GrantHolder, GrantSubject};
use crate::email_rules::shared::{is_about_mail, record_of};
use crate::mail_handoffs::Settlement;

/// The most rows that one removal record can name.
const MAX_CANCELS: usize = 64;

/// The most bytes that the named rows of one removal record may have together. The
/// whole record may have 16 KiB, and the rest of it needs less than 1 KiB.
const MAX_CANCEL_BYTES: usize = 15 * 1024;

/// "On all computers", as the Permissions page asks for it.
pub(crate) struct EverywhereRequest<'a> {
    pub(crate) revoke_id: &'a str,
    pub(crate) grant_id: &'a str,
    pub(crate) row_key: &'a str,
}

/// The record that takes the permission away on the other computers.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct RemovalRecord {
    pub(crate) id: String,
    pub(crate) digest: String,
}

pub(super) fn cancel(grant_id: &str, row_key: &str) -> Cancel {
    Cancel::Grant {
        grant_id: grant_id.to_owned(),
        row_key: Some(row_key.to_owned()),
        action_id: None,
    }
}

/// The row itself, from whichever permission that was given before the removal.
fn cancel_row(row_key: &str) -> Option<Cancel> {
    rules::subject_of(row_key).map(|subject| Cancel::Subject {
        subject,
        row_key: Some(row_key.to_owned()),
        action_id: None,
    })
}

fn length(cancel: &Cancel) -> usize {
    serde_json::to_vec(cancel).map_or(MAX_CANCEL_BYTES, |json| json.len()) + 1
}

/// Add as many as still fit into the same record.
fn fill(record: &mut Vec<Cancel>, more: impl Iterator<Item = Cancel>) {
    let mut bytes: usize = record.iter().map(length).sum();
    for cancel in more {
        bytes += length(&cancel);
        if record.len() == MAX_CANCELS || bytes > MAX_CANCEL_BYTES {
            return;
        }
        record.push(cancel);
    }
}

/// As few removals as these rows fit into. A row's key can be so long that far
/// fewer than [`MAX_CANCELS`] of them fit into one record.
pub(super) fn in_records(cancels: impl Iterator<Item = Cancel>) -> Vec<Vec<Cancel>> {
    let mut records: Vec<Vec<Cancel>> = Vec::new();
    let mut bytes = 0;
    for cancel in cancels {
        let length = length(&cancel);
        bytes += length;
        match records.last_mut() {
            Some(last) if last.len() < MAX_CANCELS && bytes <= MAX_CANCEL_BYTES => {
                last.push(cancel);
            }
            _ => {
                bytes = length;
                records.push(vec![cancel]);
            }
        }
    }
    records
}

/// A refusal of a removal means that the permission still counts.
pub(super) fn not_removed(problem: Problem) -> Problem {
    match problem {
        Problem::Refused(refusal) => Problem::NotRemoved(refusal),
        problem => problem,
    }
}

/// One row of a permission that counts or still can.
pub(super) struct Kept {
    /// The group of the permission, which this computer need not be in now.
    pub(super) fleet_id: String,
    pub(super) grant_id: String,
    pub(super) row_key: String,
    /// The place of the row in the permission.
    index: usize,
    website: Option<Website>,
}

impl Kept {
    fn cancel(&self) -> Cancel {
        cancel(&self.grant_id, &self.row_key)
    }

    /// The wish to take this row away, for a computer that isn't in its group.
    fn wish(self, at_ms: u64) -> WishedRemoval {
        WishedRemoval {
            fleet_id: self.fleet_id,
            grant_ids: vec![self.grant_id],
            row_key: self.row_key,
            whole_row: true,
            everywhere: false,
            revoke_id: None,
            at_ms,
        }
    }
}

impl Work<'_> {
    fn is_here(&self, row: &Kept) -> bool {
        self.env.fleet_id == Some(&*row.fleet_id)
    }

    /// The rows that `which` picks out of all that count here or still can.
    ///
    /// A list doesn't have all of them. One is missing while Approvals hasn't said
    /// whether a tap is enough, while nobody can check who signed the permission, and
    /// while this computer isn't in the group of the permission. Each of these can count
    /// later without another answer of the person.
    pub(super) fn kept(&self, which: impl Fn(&Kept) -> bool) -> Vec<Kept> {
        let groups: BTreeSet<_> = store::permissions(&self.state).into_values().collect();
        let mut kept = Vec::new();
        for group in &groups {
            // The library answers only about the group that the computer is in, so it's
            // asked as if that were this one. It's also asked as if nobody knew whether a
            // tap is enough: a permission that waits for a check then goes on waiting. If it
            // counted in this look, the one that it takes the place of would be missing, and
            // that one still counts. Nothing of this look is used otherwise.
            let mut env = if self.env.fleet_id == Some(group) {
                self.env
            } else {
                Env::new(Some(group), self.env.machine_id, None, self.env.now_ms)
            };
            env.tap = Tap::Unknown;
            let row = |grant_id: &str, row_key: &str, index, website| Kept {
                fleet_id: group.clone(),
                grant_id: grant_id.to_owned(),
                row_key: row_key.to_owned(),
                index,
                website,
            };
            let counting = self.guard.recheck(&self.state, &env).in_effect;
            for counts in counting.iter().flat_map(|in_effect| &in_effect.rows) {
                for grant in &counts.grants {
                    let placed = self.guard.rules().place_of(&grant.id, &counts.row_key);
                    kept.extend(
                        placed
                            .map(|(index, website)| row(&grant.id, &counts.row_key, index, website))
                            .filter(|row| which(row)),
                    );
                }
            }
            for waiting in self.guard.waiting(&self.state, &env) {
                for (index, of) in waiting.payload.rows().iter().enumerate() {
                    let row = row(&waiting.id, of.row_key(), index, rules::website_of(of));
                    if which(&row) && self.still_has(&waiting, of.row_key(), &env) {
                        kept.push(row);
                    }
                }
            }
        }
        kept
    }

    /// Whether no removal has taken this row of a waiting permission yet. The library
    /// names only the whole permission. So this takes all of its other rows away, only
    /// to see whether the permission still waits.
    fn still_has(&self, waiting: &Waiting, row_key: &str, env: &Env<'_>) -> bool {
        let rows = waiting.payload.rows().iter().map(|row| row.row_key());
        let others = rows.filter(|key| *key != row_key);
        let mut state = self.state.clone();
        for what in in_records(others.map(|key| cancel(&waiting.id, key))) {
            let mut random = random(self.random_failed);
            let step = self
                .guard
                .remove(&state, what, Scope::ThisComputer, env, &mut random);
            match step {
                Ok(step) => state = step.state.unwrap_or(state),
                Err(_) => return true,
            }
        }
        let still = self.guard.waiting(&state, env);
        still.iter().any(|grant| grant.id == waiting.id)
    }

    /// Carry out what the person removed while this computer wasn't in the group that
    /// it's in now, and forget what nothing is left of.
    ///
    /// Call it before anything of this step is published. A wish that can't be carried
    /// out, because there is no room, stays, and what it names is withheld.
    pub(super) fn carry_out_wishes(&mut self) {
        if self.wishes.is_empty() {
            return;
        }
        let held = store::permissions(&self.state);
        for wish in std::mem::take(&mut self.wishes) {
            if !wish.grant_ids.iter().any(|id| held.contains_key(id)) {
                continue;
            }
            let back = self.env.fleet_id == Some(&*wish.fleet_id);
            if !back || self.carry_out(&wish).is_err() {
                self.wishes.push(wish);
            }
        }
    }

    /// All of it or nothing.
    fn carry_out(&mut self, wish: &WishedRemoval) -> Result<(), Refusal> {
        let ids = wish.grant_ids.iter().map(|id| cancel(id, &wish.row_key));
        let mut what: Vec<_> = ids.collect();
        if wish.whole_row {
            // Near the front, so that it's in the record that answers for the request.
            what.splice(1..1, cancel_row(&wish.row_key));
        }
        let scope = if wish.everywhere {
            Scope::Fleet
        } else {
            Scope::ThisComputer
        };
        let before = (
            self.state.clone(),
            self.in_effect.clone(),
            self.answers.clone(),
        );
        let now_ms = self.env.now_ms;
        self.env.now_ms = now_ms.min(wish.at_ms);
        let records = in_records(what.into_iter()).into_iter();
        let done: Result<Vec<_>, _> = records.map(|what| self.remove(what, scope)).collect();
        self.env.now_ms = now_ms;
        match done {
            Ok(records) => {
                self.recheck();
                let first = records.into_iter().next();
                self.requested.extend(wish.revoke_id.clone().zip(first).map(
                    |(revoke_id, record)| RequestedRemoval {
                        revoke_id,
                        record_id: record.id,
                        record_digest: record.digest,
                        removed: true,
                        at_ms: now_ms,
                    },
                ));
                Ok(())
            }
            Err(refusal) => {
                (self.state, self.in_effect, self.answers) = before;
                Err(refusal)
            }
        }
    }

    /// Whether the state may lack records until Connected Devices has delivered everything
    /// again.
    fn is_paused(&self) -> bool {
        self.guard.paused(&self.state, &self.env)
    }

    /// Take these rows away on this computer, and return how many there were. A row of a
    /// group that this computer isn't in becomes a wish.
    ///
    /// `whole_rows` also takes what gives the same row and never came here. `unseen` is the
    /// key of such a row of which nothing is here.
    fn take_away_here(
        &mut self,
        picked: Vec<Kept>,
        whole_rows: bool,
        unseen: Option<String>,
    ) -> Result<usize, Refusal> {
        let count = picked.len();
        let (here, elsewhere): (Vec<_>, Vec<_>) =
            picked.into_iter().partition(|row| self.is_here(row));
        let mut what: Vec<_> = here.iter().map(Kept::cancel).collect();
        if whole_rows {
            let mut keys: BTreeSet<_> = here.iter().map(|row| &row.row_key).collect();
            keys.extend(&unseen);
            what.extend(keys.into_iter().filter_map(|key| cancel_row(key)));
        }
        for what in in_records(what.into_iter()) {
            self.remove(what, Scope::ThisComputer)?;
        }
        for row in elsewhere {
            let mut wish = row.wish(self.env.now_ms);
            wish.whole_row = whole_rows;
            store::add_wish(&mut self.wishes, wish);
        }
        Ok(count)
    }

    pub(super) fn remove(
        &mut self,
        what: Vec<Cancel>,
        scope: Scope,
    ) -> Result<RemovalRecord, Refusal> {
        let step = self.guard.remove(
            &self.state,
            what,
            scope,
            &self.env,
            &mut random(self.random_failed),
        )?;
        let id = self.take(step);
        let digest = self
            .guard
            .records_to_sign(&self.state, &self.env)
            .iter()
            .find(|own| own.kind == OwnKind::Removal && own.id == id)
            .map(|own| fingerprint(&own.record))
            .ok_or(Refusal::RemovalInvalid)?;
        Ok(RemovalRecord { id, digest })
    }
}

/// What a removal on this computer did.
pub(crate) struct Removed {
    pub(crate) count: usize,
    /// Whether an action was running under one of them. It ends now.
    pub(crate) stopping: bool,
}

impl AgentGrants {
    /// Remove these websites on this computer, from whichever shared permission they
    /// come. The person's other computers keep them. `pick` gets the Fonso and the site.
    ///
    /// `only` names the Fonso and the site if it's about one site. While the records pause,
    /// a permission for it may be on its way that nobody can find here. So the site is then
    /// removed whether or not something allows it. Without `only` such a removal can't be
    /// written, and the answer is [`Problem::CatchingUp`] after what is here was removed.
    ///
    /// An error while it isn't known which ones there are. "None" would be taken
    /// for a removal, and the permission would count again later.
    pub(crate) async fn remove_shared_here(
        &self,
        pick: impl Fn(&GrantHolder, &GrantSubject) -> bool,
        only: Option<(&str, &GrantSubject)>,
    ) -> Result<Removed, Problem> {
        let pick = |row: &Kept| {
            row.website
                .clone()
                .is_some_and(|(agent_id, site)| pick(&GrantHolder::Head { agent_id }, &site))
        };
        self.remove_here(|work| {
            let picked = work.kept(pick);
            let paused = work.is_paused();
            let unseen = only.filter(|_| paused);
            // Nobody can share a site that has no key, so nothing about it is on its way.
            let unseen = unseen.and_then(|(agent_id, site)| rules::row_key_of(agent_id, site));
            let count = work.take_away_here(picked, true, unseen)?;
            let problem = (paused && only.is_none()).then_some(Problem::CatchingUp);
            Ok((count, problem))
        })
        .await
    }

    /// Remove the row with this id on this computer, whether or not a list shows it. The
    /// removal counts at once, but it's reported only when no email that relied on
    /// the permission is still being handed to Mail.
    ///
    /// `LiftRequired` for the id of a "Don't allow", and an error while it isn't
    /// known which permissions there are.
    pub(crate) async fn remove_shared_row(&self, id: &str) -> Result<Removed, Problem> {
        let mail = self.fleet.mail();
        if mail.listed().await.denies.iter().any(|deny| deny.id == id) {
            return Err(Problem::LiftRequired);
        }
        let removed = self.remove_here(|work| {
            let picked = work.kept(|row| row_id(&row.grant_id, row.index) == id);
            let count = work.take_away_here(picked, false, None)?;
            let held = || record_of(id).is_some_and(|record| store::holds(&work.state, record));
            let unknown = work.is_paused() && !held();
            Ok((count, unknown.then_some(Problem::CatchingUp)))
        });
        let removed = removed.await?;
        if mail.sends_under(id).wait().await == Settlement::Unsettled {
            return Err(Problem::SendOutstanding);
        }
        Ok(removed)
    }

    /// Remove something on this computer. `run` returns how much it was, and what has to be
    /// answered in place of that once it's saved.
    async fn remove_here(
        &self,
        run: impl FnOnce(&mut Work<'_>) -> Result<(usize, Option<Problem>), Refusal>,
    ) -> Result<Removed, Problem> {
        if let Some(problem) = self.fleet.unknown() {
            return Err(problem);
        }
        if self.fleet.nothing_saved() {
            return Ok(Removed {
                count: 0,
                stopping: false,
            });
        }
        let done = self.fleet_step(run).await.map_err(not_removed)?;
        self.fleet.work.notify_one();
        match done.reply {
            (_, Some(problem)) => Err(problem),
            (count, None) => Ok(Removed {
                count,
                stopping: !done.stopped.is_empty(),
            }),
        }
    }

    /// Remove one reviewed permission on every computer.
    ///
    /// The person removed the row, not one record. Another permission with the
    /// same Fonso and site would keep it, also one that only the other computers
    /// know or that still waits here for its check. So the removal names the reviewed
    /// record by its id, and the row itself, for every record that was given before
    /// the removal. A permission given between the person's request and now goes, too.
    /// That is the safe side.
    ///
    /// If this computer's clock was set back, a record that is already here can bear a
    /// later date than the removal. Naming the row doesn't reach it, so such records
    /// are named by their ids as well: these reach a record whatever the clocks say.
    ///
    /// Returns whether the row was still here, from whichever record, and the removal,
    /// if there could be one. There is none while this computer isn't in the group of the
    /// permission. Then the wish is kept, and carried out when it's back there.
    ///
    /// `StillCounts` when more records need their ids named than one removal can hold.
    /// The same request then has to come again, and it gets another removal for the rest.
    ///
    /// `SendOutstanding` when the removal is saved but can't be confirmed yet. The
    /// same request then has to come again, and it gets the same record.
    pub(crate) async fn remove_shared_everywhere(
        &self,
        request: EverywhereRequest<'_>,
    ) -> Result<(bool, Option<RemovalRecord>), Problem> {
        let mail = self.fleet.mail();
        let denies = mail.listed().await.denies;
        if denies.iter().any(|deny| deny.deny_id == request.grant_id) {
            return Err(Problem::LiftRequired);
        }
        let mut what = vec![cancel(request.grant_id, request.row_key)];
        what.extend(cancel_row(request.row_key));
        let now = self.now_ms();
        let step = self.fleet_step(|work| {
            if let Some(done) = work
                .earlier_requests
                .iter()
                .chain(&work.requested)
                .find(|done| done.revoke_id == request.revoke_id)
            {
                let record = RemovalRecord {
                    id: done.record_id.clone(),
                    digest: done.record_digest.clone(),
                };
                return Ok(Some((done.removed, Some(record))));
            }
            let there = work.kept(|row| row.row_key == request.row_key);
            let removed = !there.is_empty();
            let elsewhere: Vec<_> = there.into_iter().filter(|row| !work.is_here(row)).collect();
            let wished = !elsewhere.is_empty();
            for row in elsewhere {
                let mut wish = row.wish(now);
                wish.everywhere = true;
                wish.revoke_id = Some(request.revoke_id.to_owned());
                store::add_wish(&mut work.wishes, wish);
            }
            if wished && work.env.fleet_id.is_none() {
                return Ok(Some((true, None)));
            }
            let mut later = work.given_from_now_on(request.row_key);
            later.retain(|id| id != request.grant_id);
            let later = later.iter().map(|id| cancel(id, request.row_key));
            fill(&mut what, later);
            let named = what.clone();
            let record = work.remove(what, Scope::Fleet)?;
            let left = |row: &Kept| {
                row.row_key == request.row_key
                    && work.is_here(row)
                    && !named.contains(&row.cancel())
            };
            if !work.kept(left).is_empty() {
                return Ok(None);
            }
            work.requested.push(RequestedRemoval {
                revoke_id: request.revoke_id.to_owned(),
                record_id: record.id.clone(),
                record_digest: record.digest.clone(),
                removed,
                at_ms: now,
            });
            Ok(Some((removed, Some(record))))
        });
        match step.await {
            Ok(done) => {
                self.fleet.work.notify_one();
                if is_about_mail(request.row_key) && !self.withdrawn_sends_ended().await {
                    return Err(Problem::SendOutstanding);
                }
                done.reply.ok_or(Problem::StillCounts)
            }
            // No other computer has the permission through this one's group, and
            // here nothing is kept that gives the row.
            Err(Problem::Refused(Refusal::NoCurrentFleet)) => Ok((false, None)),
            // Ids that no record can have name no permission either. The request
            // would come again for ever if it weren't confirmed.
            Err(Problem::Refused(refusal)) if refusal.class() == Class::Final => Ok((false, None)),
            Err(problem) => Err(not_removed(problem)),
        }
    }
}
