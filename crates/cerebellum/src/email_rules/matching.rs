use std::{future::Future, sync::Arc};

use tokio::{sync::watch, time::Instant};

use super::shared::{Shared, SharedAllow};
use super::{random_id, ComputerId, Effect, Rule, State, Store};
use crate::agent_grants::shared_rows::ID_PREFIX;
use crate::grant_revokes::FirstDrain;

#[derive(Clone, Copy)]
pub(crate) struct SendScope<'a> {
    pub(crate) agent_id: &'a str,
    pub(crate) mail_account_id: &'a str,
    pub(crate) sender: &'a str,
    pub(crate) recipients: &'a [String],
}

/// The scope of one Send at its last permission check. A Block that matches it
/// governs the Send even if the person approved it once, so every Send carries
/// a scope; `allows` is empty when an approval, not a rule, let it go ahead.
/// `tied_to` is the permission that the person gave with that approval and that
/// couldn't let the email go by itself.
pub(crate) struct SendHandoff {
    agent_id: String,
    computer: ComputerId,
    mail_account_id: String,
    sender: String,
    recipients: Vec<String>,
    allows: Vec<String>,
    tied_to: Option<String>,
}

impl SendHandoff {
    #[cfg(all(test, mail_reviewed))]
    pub(crate) fn for_test(rule: &Rule, allows: &[&str]) -> Self {
        Self {
            agent_id: rule.agent_id.clone(),
            computer: rule.computer.clone(),
            mail_account_id: rule.account.mail_account_id.clone(),
            sender: rule.account.address.clone(),
            recipients: vec!["right@example.net".into()],
            allows: allows.iter().map(|id| (*id).into()).collect(),
            tied_to: None,
        }
    }

    pub(crate) fn covered(&self) -> bool {
        !self.allows.is_empty()
    }

    /// Whether the removal of this permission would have stopped the email.
    pub(crate) fn relies_on(&self, rule_id: &str) -> bool {
        let mut ids = self.allows.iter().chain(&self.tied_to);
        ids.any(|id| id == rule_id)
    }

    pub(super) fn tied_to(&self) -> Option<&str> {
        self.tied_to.as_deref()
    }

    pub(super) fn agent_id(&self) -> &str {
        &self.agent_id
    }

    pub(super) fn recipients(&self) -> &[String] {
        &self.recipients
    }

    /// The permissions from signed records among those it relies on.
    pub(super) fn shared_allows(&self) -> impl Iterator<Item = &str> {
        let allows = self.allows.iter().map(String::as_str);
        allows.filter(|id| id.starts_with(ID_PREFIX))
    }

    pub(crate) fn blocked_by(&self, rule: &Rule) -> bool {
        rule.effect == Effect::Block
            && rule.computer == self.computer
            && rule.account.mail_account_id == self.mail_account_id
            && rule.is_for_sender(&self.sender)
            && self.recipients.iter().any(|to| rule.is_for_recipient(to))
    }
}

#[derive(Debug)]
pub(crate) struct Evaluation {
    pub(crate) computer: ComputerId,
    pub(crate) path: Path,
    /// The card's answer that gave the permission in `path`. While the shared records pause,
    /// no permission lets an email go. A pause can begin after the permission was saved, and
    /// then this answer is enough for the one email that the person has read.
    pub(crate) answered: Option<Review>,
}

#[derive(Debug)]
pub(crate) enum Path {
    Blocked,
    Covered(Vec<String>),
    Review(Review),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    Blocked,
    DeviceUnavailable,
    RulesUnavailable,
    /// The permissions and refusals that count on several computers can't be
    /// read. The text is what the Fonso is told: why no email left, and what helps.
    SharedUnavailable(&'static str),
    Withdrawn,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReviewState {
    Open,
    Withdrawn,
    Approved,
    Consumed,
}

#[derive(Debug)]
pub(crate) struct Review {
    id: String,
    state: watch::Receiver<ReviewState>,
}

impl Review {
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn belongs_to(&self, pending: &PendingReview) -> bool {
        pending.state.subscribe().same_channel(&self.state)
    }

    pub(crate) async fn withdrawn(&mut self) {
        let _ = self
            .state
            .wait_for(|state| *state == ReviewState::Withdrawn)
            .await;
    }
}

pub(super) struct PendingReview {
    agent_id: String,
    computer: ComputerId,
    mail_account_id: String,
    sender: String,
    recipients: Vec<String>,
    pub(super) state: watch::Sender<ReviewState>,
    /// The permission that came with the approval, by its id on the Permissions page.
    /// The email goes by the approval, because the permission can't count yet, but only as
    /// long as the person doesn't take the permission back.
    tied_to: Option<String>,
}

impl PendingReview {
    fn withdraw(&self) {
        self.state.send_if_modified(|state| {
            if *state != ReviewState::Open {
                return false;
            }
            *state = ReviewState::Withdrawn;
            true
        });
    }
}

impl State {
    pub(super) fn withdraw_reviews(&mut self, changed: &Rule) {
        for review in self.reviews.values() {
            if review.agent_id == changed.agent_id
                && review.computer == changed.computer
                && review.mail_account_id == changed.account.mail_account_id
            {
                review.withdraw();
            }
        }
        self.end_tied(|id| id == changed.rule_id);
    }

    /// Let the approval of this review end with this permission.
    pub(super) fn tie(&mut self, review_id: &str, permission: String) {
        if let Some(review) = self.reviews.get_mut(review_id) {
            review.tied_to = Some(permission);
        }
    }

    /// The permissions that an approved email goes with, without counting themselves.
    pub(super) fn tied_to(&self) -> impl Iterator<Item = &str> {
        let reviews = self.reviews.values();
        reviews.filter_map(|review| review.tied_to.as_deref())
    }

    /// Stop the approved emails that go only as long as one of these permissions stays.
    pub(super) fn end_tied(&self, gone: impl Fn(&str) -> bool) {
        for review in self.reviews.values() {
            if review.tied_to.as_deref().is_some_and(&gone) {
                review.state.send_replace(ReviewState::Withdrawn);
            }
        }
    }

    /// Close the cards that the change of the signed records concerns: those about
    /// a sending address that lost a permission, and those about an email that is
    /// refused from now on.
    pub(super) fn withdraw_shared(&self, gone: &[SharedAllow], next: &Shared) {
        for review in self.reviews.values() {
            let lost = gone.iter().any(|allow| {
                allow.agent_id == review.agent_id
                    && allow.sender.eq_ignore_ascii_case(&review.sender)
            });
            if lost || next.denied(&review.agent_id, &review.recipients) {
                review.withdraw();
            }
        }
    }

    fn open_review(
        &mut self,
        scope: SendScope<'_>,
        computer: &ComputerId,
    ) -> Result<Review, Refusal> {
        let id = random_id("").map_err(|_| Refusal::RulesUnavailable)?;
        let std::collections::hash_map::Entry::Vacant(entry) = self.reviews.entry(id.clone())
        else {
            return Err(Refusal::RulesUnavailable);
        };
        let (state, receiver) = watch::channel(ReviewState::Open);
        entry.insert(PendingReview {
            agent_id: scope.agent_id.into(),
            computer: computer.clone(),
            mail_account_id: scope.mail_account_id.into(),
            sender: scope.sender.into(),
            recipients: scope.recipients.to_vec(),
            state,
            tied_to: None,
        });
        Ok(Review {
            id,
            state: receiver,
        })
    }
}

impl Rule {
    fn is_for_sender(&self, sender: &str) -> bool {
        self.from.iter().any(|from| self.effect.names(from, sender))
    }

    fn is_for_recipient(&self, recipient: &str) -> bool {
        self.recipients.covers(self.effect, recipient)
    }
}

impl State {
    /// The Allow rules that let this email go. Every permission check of a Send,
    /// the one right before it is handed over included, reads the rules here. An
    /// Allow of an agent that no longer exists counts as absent; its Block rules
    /// still refuse.
    ///
    /// A "Don't allow" that counts on several computers is asked about first, and
    /// for each recipient, also when the person has just approved the email. Only a
    /// device of the person can lift it.
    ///
    /// While one of those may be missing, no Allow counts, not even one of this
    /// computer: the person may have refused exactly this email since. An email that
    /// they approve on its card needs none.
    fn matching_allows(
        &self,
        rows: &[Rule],
        scope: SendScope<'_>,
        computer: &ComputerId,
    ) -> Result<Vec<String>, Refusal> {
        if let Some(why) = self.shared.unavailable() {
            return Err(Refusal::SharedUnavailable(why));
        }
        if self.shared.denied(scope.agent_id, scope.recipients) {
            return Err(Refusal::Blocked);
        }
        let asks = self.shared.paused();
        let mut allows = Vec::new();
        for row in rows.iter().filter(|row| {
            row.agent_id == scope.agent_id
                && row.computer == *computer
                && row.account.mail_account_id == scope.mail_account_id
                && row.is_for_sender(scope.sender)
        }) {
            match row.effect {
                Effect::Block if scope.recipients.iter().any(|to| row.is_for_recipient(to)) => {
                    return Err(Refusal::Blocked);
                }
                Effect::Allow
                    if !asks
                        && !self.ended.contains(&row.agent_id)
                        && !scope.recipients.is_empty()
                        && scope.recipients.iter().all(|to| row.is_for_recipient(to)) =>
                {
                    allows.push(row.rule_id.clone());
                }
                _ => {}
            }
        }
        allows.extend(
            self.shared
                .allows(scope)
                .filter(|allow| !asks && !self.ended.contains(&allow.agent_id))
                .map(|allow| allow.id.clone()),
        );
        Ok(allows)
    }
}

impl Store {
    #[cfg(test)]
    pub(crate) async fn open_review_count(&self) -> usize {
        self.state.lock().await.reviews.len()
    }

    #[cfg(test)]
    pub(crate) async fn evaluate<F, Fut>(
        &self,
        scope: SendScope<'_>,
        read_self: F,
        drain: &FirstDrain,
        cutoff: Instant,
    ) -> Result<Evaluation, Refusal>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Option<ComputerId>>,
    {
        self.evaluate_with(scope, read_self, drain, cutoff, true)
            .await
    }

    /// Evaluate rules and register an uncovered review in the same lock hold.
    /// A matching allow can wait once for revocations from other devices to
    /// be applied. Release the lock so the revoke consumer can remove rows.
    ///
    /// `allows_count` is false for an email that the person has to see in any
    /// case. A Block still refuses it, but no Allow covers it.
    pub(crate) async fn evaluate_with<F, Fut>(
        &self,
        scope: SendScope<'_>,
        read_self: F,
        drain: &FirstDrain,
        cutoff: Instant,
        allows_count: bool,
    ) -> Result<Evaluation, Refusal>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = Option<ComputerId>>,
    {
        for may_wait in [true, false] {
            let computer = tokio::time::timeout_at(cutoff, read_self())
                .await
                .map_err(|_| Refusal::Expired)?
                .ok_or(Refusal::DeviceUnavailable)?;
            {
                let mut state = tokio::time::timeout_at(cutoff, self.state.lock())
                    .await
                    .map_err(|_| Refusal::Expired)?;
                let (rows, _) = self
                    .storage
                    .load(&mut state, || true)
                    .map_err(|_| Refusal::RulesUnavailable)?;
                if Instant::now() >= cutoff {
                    return Err(Refusal::Expired);
                }
                let allows = match state.matching_allows(&rows, scope, &computer) {
                    Ok(allows) => allows,
                    Err(Refusal::Blocked) => {
                        return Ok(Evaluation {
                            computer,
                            path: Path::Blocked,
                            answered: None,
                        })
                    }
                    Err(other) => return Err(other),
                };
                let path = if allows.is_empty() || !allows_count {
                    Some(Path::Review(state.open_review(scope, &computer)?))
                } else if drain.ready() {
                    Some(Path::Covered(allows))
                } else if !may_wait || !drain.draining() {
                    Some(Path::Review(state.open_review(scope, &computer)?))
                } else {
                    None
                };
                if let Some(path) = path {
                    return Ok(Evaluation {
                        computer,
                        path,
                        answered: None,
                    });
                }
            }
            let _ = tokio::time::timeout_at(cutoff, drain.wait()).await;
        }
        unreachable!("the second evaluation cannot wait")
    }

    pub(crate) async fn approve(&self, review: &Review, cutoff: Instant) -> Result<(), Refusal> {
        let state = tokio::time::timeout_at(cutoff, self.state.lock())
            .await
            .map_err(|_| Refusal::Expired)?;
        if Instant::now() >= cutoff {
            return Err(Refusal::Expired);
        }
        let pending = state.reviews.get(review.id()).ok_or(Refusal::Withdrawn)?;
        if pending.state.send_if_modified(|state| {
            if *state != ReviewState::Open {
                return false;
            }
            *state = ReviewState::Approved;
            true
        }) {
            Ok(())
        } else {
            Err(Refusal::Withdrawn)
        }
    }

    /// Returns whether the person took back the permission that this approval was tied to.
    pub(crate) async fn remove_review(&self, review: &Review) -> bool {
        let removed = self.state.lock().await.reviews.remove(review.id());
        // Only [`State::end_tied`] withdraws an approved review.
        removed.is_some_and(|review| {
            review.tied_to.is_some() && *review.state.borrow() == ReviewState::Withdrawn
        })
    }

    /// Keep the email rules and review fixed while the worker checks the call
    /// and marks it ready to send.
    #[cfg(test)]
    pub(crate) async fn with_commit_rules<T>(
        &self,
        cutoff: Instant,
        commit: impl FnOnce(CommitRules<'_>) -> T,
    ) -> Result<T, Refusal> {
        Ok(commit(self.lock_commit_rules(cutoff).await?))
    }

    pub(crate) async fn lock_commit_rules(
        &self,
        cutoff: Instant,
    ) -> Result<CommitRules<'_>, Refusal> {
        let mut state = tokio::time::timeout_at(cutoff, self.state.lock())
            .await
            .map_err(|_| Refusal::Expired)?;
        let rows = self
            .storage
            .load(&mut state, || true)
            .map(|(rows, _)| rows)
            .map_err(|_| Refusal::RulesUnavailable);
        if Instant::now() >= cutoff {
            return Err(Refusal::Expired);
        }
        Ok(CommitRules { state, rows })
    }

    /// Keep the rule lock on the caller while a bounded worker reads the
    /// rows. A late read has no guard, message, or authority to issue.
    pub(crate) async fn lock_issue_rules<O: Send + Sync + 'static>(
        owner: &Arc<O>,
        store: fn(&O) -> &Self,
        cutoff: Instant,
    ) -> Result<CommitRules<'_>, Refusal> {
        let state = tokio::time::timeout_at(cutoff, store(owner).state.lock())
            .await
            .map_err(|_| Refusal::Expired)?;
        if Instant::now() >= cutoff {
            return Err(Refusal::Expired);
        }
        if state.recovery.is_some() || store(owner).storage.must_rewrite() {
            return Err(Refusal::RulesUnavailable);
        }
        let memory = state.memory.clone();
        let owner = Arc::clone(owner);
        let mut read =
            tokio::task::spawn_blocking(move || store(&owner).storage.read_for_issue(&memory));
        let rows = match tokio::time::timeout_at(cutoff, &mut read).await {
            Ok(result) => result
                .map_err(|_| Refusal::RulesUnavailable)?
                .map_err(|_| Refusal::RulesUnavailable),
            Err(_) => {
                read.abort();
                return Err(Refusal::Expired);
            }
        };
        if Instant::now() >= cutoff {
            return Err(Refusal::Expired);
        }
        Ok(CommitRules { state, rows })
    }
}

pub(crate) struct CommitRules<'a> {
    pub(super) state: tokio::sync::MutexGuard<'a, State>,
    pub(super) rows: Result<Vec<Rule>, Refusal>,
}

pub(crate) struct MarkedRules {
    computer: ComputerId,
    path: MarkedPath,
}

enum MarkedPath {
    Covered {
        allows: Vec<String>,
        /// The id of [`Evaluation::answered`].
        answered: Option<String>,
    },
    Consumed {
        id: String,
        state: watch::Sender<ReviewState>,
    },
}

impl MarkedRules {
    pub(crate) fn covered(&self) -> bool {
        matches!(&self.path, MarkedPath::Covered { .. })
    }
}

impl CommitRules<'_> {
    pub(crate) fn authorize(
        &self,
        scope: SendScope<'_>,
        evaluation: &Evaluation,
        current_self: Option<&ComputerId>,
        drain: &FirstDrain,
    ) -> Result<MarkedRules, Refusal> {
        let computer = &evaluation.computer;
        let allows = self.live_allows(scope, computer, current_self)?;
        let answered = evaluation.answered.as_ref().map(Review::id);
        let path = match &evaluation.path {
            Path::Blocked => Err(Refusal::Blocked),
            Path::Covered(before)
                if drain.ready()
                    && (allows.iter().any(|id| before.contains(id))
                        || self.answer_is_enough(scope, computer, answered).is_some()) =>
            {
                Ok(MarkedPath::Covered {
                    allows: before.clone(),
                    answered: answered.map(str::to_owned),
                })
            }
            Path::Covered(_) => Err(Refusal::Withdrawn),
            Path::Review(review) => {
                let pending = self.pending_review(scope, computer, review.id())?;
                if !review.belongs_to(pending) {
                    return Err(Refusal::Withdrawn);
                }
                if pending.state.send_if_modified(|state| {
                    if *state != ReviewState::Approved {
                        return false;
                    }
                    *state = ReviewState::Consumed;
                    true
                }) {
                    Ok(MarkedPath::Consumed {
                        id: review.id().to_owned(),
                        state: pending.state.clone(),
                    })
                } else {
                    Err(Refusal::Withdrawn)
                }
            }
        }?;
        Ok(MarkedRules {
            computer: computer.clone(),
            path,
        })
    }

    /// Whether what `evaluation` found still holds: the rule that covers the
    /// email, or a review that nobody withdrew. Nothing is used up, so
    /// [`Self::authorize`] has to follow before the email leaves.
    pub(crate) fn still_holds(
        &self,
        scope: SendScope<'_>,
        evaluation: &Evaluation,
        current_self: Option<&ComputerId>,
        drain: &FirstDrain,
    ) -> Result<(), Refusal> {
        let computer = &evaluation.computer;
        let allows = self.live_allows(scope, computer, current_self)?;
        let holds = match &evaluation.path {
            Path::Blocked => return Err(Refusal::Blocked),
            Path::Covered(before) => {
                let answered = evaluation.answered.as_ref().map(Review::id);
                drain.ready()
                    && (allows.iter().any(|id| before.contains(id))
                        || self.answer_is_enough(scope, computer, answered).is_some())
            }
            Path::Review(review) => {
                let pending = self.pending_review(scope, computer, review.id())?;
                let state = *pending.state.borrow();
                review.belongs_to(pending)
                    && matches!(state, ReviewState::Open | ReviewState::Approved)
            }
        };
        holds.then_some(()).ok_or(Refusal::Withdrawn)
    }

    pub(crate) fn authorize_issue(
        &self,
        scope: SendScope<'_>,
        marked: &MarkedRules,
        current_self: Option<&ComputerId>,
    ) -> Result<SendHandoff, Refusal> {
        let allows = self.live_allows(scope, &marked.computer, current_self)?;
        let mut tied_to = None;
        let allows = match &marked.path {
            MarkedPath::Covered {
                allows: before,
                answered,
            } => {
                let allows: Vec<_> = allows
                    .into_iter()
                    .filter(|id| before.contains(id))
                    .collect();
                if allows.is_empty() {
                    let answer =
                        self.answer_is_enough(scope, &marked.computer, answered.as_deref());
                    tied_to.clone_from(&answer.ok_or(Refusal::Withdrawn)?.tied_to);
                }
                allows
            }
            MarkedPath::Consumed { id, state } => {
                let pending = self.pending_review(scope, &marked.computer, id)?;
                if !pending.state.same_channel(state)
                    || *pending.state.borrow() != ReviewState::Consumed
                {
                    return Err(Refusal::Withdrawn);
                }
                tied_to.clone_from(&pending.tied_to);
                Vec::new()
            }
        };
        Ok(SendHandoff {
            agent_id: scope.agent_id.into(),
            computer: marked.computer.clone(),
            mail_account_id: scope.mail_account_id.into(),
            sender: scope.sender.into(),
            recipients: scope.recipients.to_vec(),
            allows,
            tied_to,
        })
    }

    /// The answer with this id, if it lets its email go although no permission does: the
    /// shared records pause, and the person hasn't taken back the permission that came with
    /// it. The caller has already asked whether something forbids the email.
    fn answer_is_enough(
        &self,
        scope: SendScope<'_>,
        computer: &ComputerId,
        answered: Option<&str>,
    ) -> Option<&PendingReview> {
        let pending = self.pending_review(scope, computer, answered?).ok()?;
        let stands = *pending.state.borrow() == ReviewState::Approved;
        (self.state.shared.paused() && stands).then_some(pending)
    }

    pub(super) fn live_allows(
        &self,
        scope: SendScope<'_>,
        expected: &ComputerId,
        current_self: Option<&ComputerId>,
    ) -> Result<Vec<String>, Refusal> {
        let computer = current_self.ok_or(Refusal::DeviceUnavailable)?;
        if computer != expected {
            return Err(Refusal::Withdrawn);
        }
        let rows = self.rows.as_ref().map_err(|error| *error)?;
        self.state.matching_allows(rows, scope, computer)
    }

    pub(super) fn pending_review(
        &self,
        scope: SendScope<'_>,
        computer: &ComputerId,
        id: &str,
    ) -> Result<&PendingReview, Refusal> {
        self.state
            .reviews
            .get(id)
            .filter(|pending| {
                pending.agent_id == scope.agent_id
                    && pending.computer == *computer
                    && pending.mail_account_id == scope.mail_account_id
            })
            .ok_or(Refusal::Withdrawn)
    }
}
