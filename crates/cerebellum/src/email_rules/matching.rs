use std::future::Future;

use cerebellum_ability::app_command::address_eq;
use tokio::{sync::watch, time::Instant};

use super::{random_id, ComputerId, Effect, Rule, State, Store};
use crate::grant_revokes::FirstDrain;

#[derive(Clone, Copy)]
pub(crate) struct SendScope<'a> {
    pub(crate) agent_id: &'a str,
    pub(crate) mail_account_id: &'a str,
    pub(crate) sender: &'a str,
    pub(crate) recipients: &'a [String],
}

#[derive(Debug)]
pub(crate) struct Evaluation {
    pub(crate) computer: ComputerId,
    pub(crate) path: Path,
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
    Withdrawn,
    Expired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewState {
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
    state: watch::Sender<ReviewState>,
}

impl State {
    pub(super) fn withdraw_reviews(&mut self, changed: &Rule) {
        for review in self.reviews.values() {
            if review.agent_id == changed.agent_id
                && review.computer == changed.computer
                && review.mail_account_id == changed.account.mail_account_id
            {
                review.state.send_if_modified(|state| {
                    if *state != ReviewState::Open {
                        return false;
                    }
                    *state = ReviewState::Withdrawn;
                    true
                });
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
            state,
        });
        Ok(Review {
            id,
            state: receiver,
        })
    }
}

fn matching_allows(
    rows: &[Rule],
    scope: SendScope<'_>,
    computer: &ComputerId,
) -> Result<Vec<String>, Refusal> {
    let mut allows = Vec::new();
    for row in rows.iter().filter(|row| {
        row.agent_id == scope.agent_id
            && row.computer == *computer
            && row.account.mail_account_id == scope.mail_account_id
            && row.from.iter().any(|from| address_eq(from, scope.sender))
    }) {
        match row.effect {
            Effect::Block if scope.recipients.iter().any(|to| row.recipients.covers(to)) => {
                return Err(Refusal::Blocked);
            }
            Effect::Allow
                if !scope.recipients.is_empty()
                    && scope.recipients.iter().all(|to| row.recipients.covers(to)) =>
            {
                allows.push(row.rule_id.clone());
            }
            _ => {}
        }
    }
    Ok(allows)
}

impl Store {
    #[cfg(test)]
    pub(crate) async fn open_review_count(&self) -> usize {
        self.state.lock().await.reviews.len()
    }

    /// Evaluate rules and register an uncovered review in the same lock hold.
    /// A matching allow can wait once for revocations from other devices to
    /// be applied. Release the lock so the revoke consumer can remove rows.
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
                    .read(&state.memory)
                    .map_err(|_| Refusal::RulesUnavailable)?;
                if Instant::now() >= cutoff {
                    return Err(Refusal::Expired);
                }
                let allows = match matching_allows(&rows, scope, &computer) {
                    Ok(allows) => allows,
                    Err(Refusal::Blocked) => {
                        return Ok(Evaluation {
                            computer,
                            path: Path::Blocked,
                        })
                    }
                    Err(other) => return Err(other),
                };
                let path = if allows.is_empty() {
                    Some(Path::Review(state.open_review(scope, &computer)?))
                } else if drain.ready() {
                    Some(Path::Covered(allows))
                } else if !may_wait || !drain.draining() {
                    Some(Path::Review(state.open_review(scope, &computer)?))
                } else {
                    None
                };
                if let Some(path) = path {
                    return Ok(Evaluation { computer, path });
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

    pub(crate) async fn remove_review(&self, review: &Review) {
        self.state.lock().await.reviews.remove(review.id());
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
        let state = tokio::time::timeout_at(cutoff, self.state.lock())
            .await
            .map_err(|_| Refusal::Expired)?;
        let rows = self
            .storage
            .read(&state.memory)
            .map(|(rows, _)| rows)
            .map_err(|_| Refusal::RulesUnavailable);
        if Instant::now() >= cutoff {
            return Err(Refusal::Expired);
        }
        Ok(CommitRules { state, rows })
    }
}

pub(crate) struct CommitRules<'a> {
    state: tokio::sync::MutexGuard<'a, State>,
    rows: Result<Vec<Rule>, Refusal>,
}

impl CommitRules<'_> {
    pub(crate) fn authorize(
        &self,
        scope: SendScope<'_>,
        evaluation: &Evaluation,
        current_self: Option<&ComputerId>,
        drain: &FirstDrain,
    ) -> Result<(), Refusal> {
        let computer = current_self.ok_or(Refusal::DeviceUnavailable)?;
        if *computer != evaluation.computer {
            return Err(Refusal::Withdrawn);
        }
        let allows = matching_allows(self.rows.as_ref().map_err(|error| *error)?, scope, computer)?;
        match &evaluation.path {
            Path::Blocked => Err(Refusal::Blocked),
            Path::Covered(before)
                if drain.ready() && allows.iter().any(|id| before.contains(id)) =>
            {
                Ok(())
            }
            Path::Covered(_) => Err(Refusal::Withdrawn),
            Path::Review(review) => {
                let pending = self
                    .state
                    .reviews
                    .get(review.id())
                    .ok_or(Refusal::Withdrawn)?;
                if pending.agent_id != scope.agent_id
                    || pending.computer != *computer
                    || pending.mail_account_id != scope.mail_account_id
                {
                    return Err(Refusal::Withdrawn);
                }
                if pending.state.send_if_modified(|state| {
                    if *state != ReviewState::Approved {
                        return false;
                    }
                    *state = ReviewState::Consumed;
                    true
                }) {
                    Ok(())
                } else {
                    Err(Refusal::Withdrawn)
                }
            }
        }
    }
}
