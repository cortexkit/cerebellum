//! Taking shared permissions away again.
//!
//! A removal counts here at once, before anybody has signed it. It's kept until
//! its signed form comes back, and [`super::outbox`] hands it to Connected
//! Devices, which signs it for this computer. A computer may take a permission
//! away; it can never give one.

use std::collections::{BTreeMap, BTreeSet};

use cortexkit_fleet_guard::cortexkit_fleet_records::fingerprint;
use cortexkit_fleet_guard::{Cancel, Class, Env, OwnKind, Refusal, Scope, Tap, Waiting};

use super::rules::Website;
use super::store::{self, RequestedRemoval, WishedRemoval};
use super::{random, rules, Problem, Records, State, Work};
use crate::agent_grants::shared_rows::row_id;
use crate::agent_grants::Removed as Gone;
use crate::agent_grants::{
    overlap, AgentGrantStoreError, AgentGrants, BrowserTarget, GrantHolder, GrantSubject,
};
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
    /// The row on the Permissions page. A confirmation names it, too.
    pub(crate) row_id: &'a str,
}

/// A removal on all computers that was carried out only after its request had been put
/// aside, so nobody has been told yet.
pub(crate) struct Unconfirmed {
    pub(crate) revoke_id: String,
    pub(crate) row_id: String,
    pub(crate) record: RemovalRecord,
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

/// A website that a shared permission is about. Such a one is always for the browser that
/// the Fonso has for itself.
pub(super) fn in_own_browser((agent_id, site): Website) -> Gone {
    let holder = GrantHolder::Head { agent_id };
    (holder, Some(BrowserTarget::AgentProfile), site)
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
    /// Whether this one gives back a part of what `gone` allowed.
    fn takes_the_place_of(&self, gone: &Self) -> bool {
        match (&self.website, &gone.website) {
            (Some((agent, site)), Some((of, old))) => agent == of && overlap(site, old),
            (None, None) => {
                rules::sender_of_key(&self.row_key) == rules::sender_of_key(&gone.row_key)
            }
            _ => false,
        }
    }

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
            row_id: None,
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
        self.kept_in(&self.state, which)
    }

    /// The same of another state than the current one.
    fn kept_in(&self, state: &State, which: impl Fn(&Kept) -> bool) -> Vec<Kept> {
        let groups: BTreeSet<_> = store::permissions(state).into_values().collect();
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
            let counting = self.guard.recheck(state, &env).in_effect;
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
            for waiting in self.guard.waiting(state, &env) {
                for (index, of) in waiting.payload.rows().iter().enumerate() {
                    let row = row(&waiting.id, of.row_key(), index, rules::website_of(of));
                    if which(&row) && self.still_has(state, &waiting, of.row_key(), &env) {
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
    fn still_has(&self, state: &State, waiting: &Waiting, row_key: &str, env: &Env<'_>) -> bool {
        let rows = waiting.payload.rows().iter().map(|row| row.row_key());
        let others = rows.filter(|key| *key != row_key);
        let mut state = state.clone();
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

    /// The keys of the rows that didn't count in the state `before`, because the records
    /// paused or the permission waited, and that are gone now without another one in their
    /// place. Somebody removed them, here or on another computer.
    ///
    /// The rows that counted are compared where they are put in force. This costs a look at
    /// every record, so it's done only if there can be such a row.
    pub(super) fn removed_uncounted(&self, before: &State) -> Vec<String> {
        if *before == self.state
            || (!self.guard.paused(before, &self.env)
                && self.guard.waiting(before, &self.env).is_empty())
        {
            return Vec::new();
        }
        let (old, new) = (self.kept_in(before, |_| true), self.kept(|_| true));
        let is_in = |rows: &[Kept], row: &Kept| {
            let mut rows = rows.iter();
            rows.any(|other| other.grant_id == row.grant_id && other.row_key == row.row_key)
        };
        let came: Vec<_> = new.iter().filter(|row| !is_in(&old, row)).collect();
        let gone = old.iter().filter(|row| {
            !is_in(&new, row) && !came.iter().any(|other| other.takes_the_place_of(row))
        });
        gone.map(|row| row.row_key.clone()).collect()
    }

    /// Carry out what the person removed while this computer wasn't in the group that
    /// it's in now, and forget what nothing is left of.
    ///
    /// Call it before anything of this step is published. A wish that can't be carried
    /// out, because there is no room, stays, and what it would take away is withheld.
    pub(super) fn carry_out_wishes(&mut self) {
        if self.wishes.is_empty() {
            return;
        }
        let held = store::permissions(&self.state);
        for wish in std::mem::take(&mut self.wishes) {
            let is_held = wish.grant_ids.iter().any(|id| held.contains_key(id));
            if !is_held && !wish.everywhere {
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
                        unconfirmed: wish.row_id.clone(),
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
        let keys = picked.iter().map(|row| &row.row_key).chain(&unseen);
        self.removed_rows.extend(keys.cloned());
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

    /// Remember what this request takes away in groups that this computer isn't in. `there` is
    /// every row here that it takes away.
    ///
    /// Returns whether the request has to wait for one of these wishes: the reviewed
    /// permission is of such a group. The others then hear of the removal only later. If it's
    /// of the current group, or was never here, the removal for that group answers for it.
    fn wish_everywhere(
        &mut self,
        request: &EverywhereRequest<'_>,
        there: Vec<Kept>,
    ) -> Result<bool, Refusal> {
        let current = self.env.fleet_id;
        let reviewed = store::permissions(&self.state).remove(request.grant_id);
        let mut wishes: BTreeMap<String, Vec<String>> = BTreeMap::new();
        // Also if this computer alone has removed it before: the others still have it. The key
        // must be one that a removal can name.
        if let Some(group) = &reviewed {
            if current != Some(group) && cancel_row(request.row_key).is_some() {
                wishes.insert(group.clone(), vec![request.grant_id.to_owned()]);
            }
        }
        let (here, elsewhere): (Vec<_>, Vec<_>) =
            there.into_iter().partition(|row| self.is_here(row));
        for row in elsewhere {
            let ids = wishes.entry(row.fleet_id).or_default();
            if !ids.contains(&row.grant_id) {
                ids.push(row.grant_id);
            }
        }
        let waits_for = match (reviewed, current) {
            (None, None) => wishes.keys().next().cloned(),
            (reviewed, _) => reviewed.filter(|group| wishes.contains_key(group)),
        };
        for (fleet_id, grant_ids) in wishes {
            let waits = waits_for.as_ref() == Some(&fleet_id);
            let wish = WishedRemoval {
                fleet_id,
                grant_ids,
                row_key: request.row_key.to_owned(),
                whole_row: true,
                everywhere: true,
                revoke_id: waits.then(|| request.revoke_id.to_owned()),
                row_id: waits.then(|| request.row_id.to_owned()),
                at_ms: self.env.now_ms,
            };
            store::add_wish(&mut self.wishes, wish);
        }
        if waits_for.is_some() && !here.is_empty() {
            // The current group has the same row from another permission. The person removed
            // the row, so that one goes at once.
            let what = here.iter().map(Kept::cancel);
            for what in in_records(what.chain(cancel_row(request.row_key))) {
                self.remove(what, Scope::Fleet)?;
            }
        }
        Ok(waits_for.is_some())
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
    /// Take away what older answers wrote on this computer since the person asked, at
    /// `asked_ms`, to remove the shared permission of the row `id` or with the key
    /// `row_key`. Call it before that permission goes. Returns the ids of the rows that
    /// went.
    pub(crate) fn remove_answers_older_than_shared(
        &self,
        id: &str,
        row_key: Option<&str>,
        asked_ms: u64,
    ) -> Result<Vec<String>, AgentGrantStoreError> {
        let named = match row_key {
            Some(key) => rules::website_of_key(key).map(in_own_browser),
            None => {
                let stand_ins = self.stand_ins().into_iter().map(|(row, _)| row);
                let shared = self.shared_rows().into_iter().chain(self.waiting_rows());
                shared
                    .map(|row| row.terms().clone())
                    .chain(stand_ins)
                    .find(|row| row.id == id)
                    .map(|row| (row.holder, row.browser_target, row.subject))
            }
        };
        match named {
            Some(named) => {
                crate::journal::off_worker(|| self.remove_older_answers(vec![named], asked_ms))
            }
            None => Ok(Vec::new()),
        }
    }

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
    /// `LiftRequired` for the id of a "Don't allow", also of a group that this computer isn't
    /// in now, and an error while it isn't known which permissions there are.
    pub(crate) async fn remove_shared_row(&self, id: &str) -> Result<Removed, Problem> {
        let mail = self.fleet.mail();
        if mail.listed().await.denies.iter().any(|deny| deny.id == id) {
            return Err(Problem::LiftRequired);
        }
        let record = record_of(id).unwrap_or_default();
        let removed = self.remove_here(|work| {
            if work.is_no_of_another_group(record) {
                return Ok((0, Some(Problem::LiftRequired)));
            }
            let picked = work.kept(|row| row_id(&row.grant_id, row.index) == id);
            let count = work.take_away_here(picked, false, None)?;
            let unknown = work.is_paused() && !store::holds(&work.state, record);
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
    /// Returns whether the row was still here, from whichever record, and the removal that
    /// tells the other computers. `(false, None)` says that there is none and that this
    /// computer can't write one. `(true, None)` says that this computer isn't in the group of the
    /// permission: it's removed here, and the wish is kept until the computer is back there
    /// and can write the removal for the others. **Don't confirm the request then.** Once
    /// that is done, [`Self::unconfirmed_removal`] returns it.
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
                return Ok(Ok((done.removed, Some(record))));
            }
            if work.is_no_of_another_group(request.grant_id) {
                return Ok(Err(Problem::LiftRequired));
            }
            // It came again while it waits. The wish keeps its date: what the person has
            // allowed since then is a new answer.
            let waits = |wish: &WishedRemoval| wish.revoke_id.as_deref() == Some(request.revoke_id);
            if work.wishes.iter().any(waits) {
                return Ok(Ok((true, None)));
            }
            work.removed_rows.insert(request.row_key.to_owned());
            let there = work.kept(|row| row.row_key == request.row_key);
            let removed = !there.is_empty();
            // If nothing is left here, an earlier removal may have told the other computers
            // already. In its group a new one is still written, because that one also reaches
            // the permissions that were given since. Where none can be written, the earlier one
            // answers for this request.
            let earlier = if removed {
                None
            } else {
                store::removal_everywhere(&work.state, request.grant_id, request.row_key)
            };
            let of_another_group = earlier
                .as_ref()
                .is_some_and(|earlier| work.env.fleet_id != Some(&*earlier.fleet_id));
            let record = if let (true, Some(earlier)) = (of_another_group, &earlier) {
                earlier.record.clone()
            } else {
                if work.wish_everywhere(&request, there)? {
                    return Ok(Ok((true, None)));
                }
                let mut later = work.given_from_now_on(request.row_key);
                later.retain(|id| id != request.grant_id);
                let later = later.iter().map(|id| cancel(id, request.row_key));
                fill(&mut what, later);
                let named = what.clone();
                let record = match (work.remove(what, Scope::Fleet), earlier) {
                    (Ok(record), _) => record,
                    (Err(Refusal::StateFull), Some(earlier)) => earlier.record,
                    (Err(refusal), _) => return Err(refusal),
                };
                let left = |row: &Kept| {
                    row.row_key == request.row_key
                        && work.is_here(row)
                        && !named.contains(&row.cancel())
                };
                if !work.kept(left).is_empty() {
                    return Ok(Err(Problem::StillCounts));
                }
                record
            };
            work.requested.push(RequestedRemoval {
                revoke_id: request.revoke_id.to_owned(),
                record_id: record.id.clone(),
                record_digest: record.digest.clone(),
                removed,
                at_ms: now,
                unconfirmed: None,
            });
            Ok(Ok((removed, Some(record))))
        });
        match step.await {
            Ok(done) => {
                self.fleet.work.notify_one();
                if is_about_mail(request.row_key) && !self.withdrawn_sends_ended().await {
                    return Err(Problem::SendOutstanding);
                }
                done.reply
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

    /// A removal that was carried out and that has to be confirmed now.
    pub(crate) fn unconfirmed_removal(&self) -> Option<Unconfirmed> {
        let records = self.fleet.records();
        let mut requests = records
            .saved
            .iter()
            .flat_map(|saved| &saved.requested_removals);
        requests.find_map(|request| {
            Some(Unconfirmed {
                row_id: request.unconfirmed.clone()?,
                revoke_id: request.revoke_id.clone(),
                record: RemovalRecord {
                    id: request.record_id.clone(),
                    digest: request.record_digest.clone(),
                },
            })
        })
    }

    /// Wait until [`Self::unconfirmed_removal`] may have a new one.
    pub(crate) async fn removal_carried_out(&self) {
        self.fleet.carried_out.notified().await;
    }

    /// The confirmation of this request was sent. If that can't be saved, the next start sends
    /// it once more, which does no harm.
    pub(crate) fn removal_confirmed(&self, revoke_id: &str) {
        crate::journal::off_worker(|| {
            let mut records = self.fleet.records();
            let Records { saved, place, .. } = &mut *records;
            let Some(saved) = saved else {
                return;
            };
            let requests = saved.requested_removals.iter_mut();
            let mut sent = false;
            for request in requests.filter(|request| request.revoke_id == revoke_id) {
                sent |= request.unconfirmed.take().is_some();
            }
            if let (true, Some(place)) = (sent, place) {
                let _ = place.save(saved);
            }
        });
    }
}
