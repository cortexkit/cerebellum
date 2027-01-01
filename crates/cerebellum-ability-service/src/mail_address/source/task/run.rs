use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

use crate::{
    ability_grants::mail_limit::{AssignedMail, AssignedRefusal, CHECK_READ_BUDGET},
    mail_address::{
        assigned::{
            accounts::{RowReason, SelectionError},
            Failure,
        },
        assigned_rules::Rules,
    },
};

use super::{
    super::{
        checks::{Fact, Key, Known, Piece, Question, Retry, MEMORY_LIMIT},
        index::Route,
    },
    *,
};

pub(in crate::mail_address::source) const UNKNOWN: NotChecked =
    NotChecked::Unavailable(State::Unknown);

#[derive(Clone, Default)]
pub(super) struct Memory {
    known: Arc<Known>,
    retries: Arc<HashMap<Key, Retry>>,
    moment: Option<u64>,
    offered: HashMap<[u8; 32], u64>,
    lost: Option<u64>,
    loss_offered: bool,
}

impl Memory {
    pub(super) fn revise(&mut self) {
        self.known = Arc::default();
        self.retries = Arc::default();
        self.offered.clear();
    }

    pub(super) fn offer(&mut self, found: &Found) {
        if found.complete.proof_lost {
            self.loss_offered = true;
        } else {
            self.offered.extend(found.new.iter().copied());
        }
    }

    fn bound_retries(&mut self) {
        if self.retries.len() > MEMORY_LIMIT {
            let retries = Arc::make_mut(&mut self.retries);
            let mut keys: Vec<_> = retries.keys().copied().collect();
            // Keep the oldest receipts, which would otherwise fall out of the window first.
            keys.select_nth_unstable_by_key(MEMORY_LIMIT, |&(number, second)| (second, number));
            for key in &keys[MEMORY_LIMIT..] {
                retries.remove(key);
            }
        }
    }
}

pub(super) struct Found {
    pub(super) complete: Arc<Complete>,
    pub(super) authority: Arc<AssignedMail>,
    pub(super) new: Vec<([u8; 32], u64)>,
    pub(super) hint: bool,
}

pub(super) struct Answer {
    pub(super) result: Result<Found, NotChecked>,
    pub(super) memory: Memory,
}

pub(super) async fn check(
    services: Arc<Services>,
    assignment: String,
    route: Route,
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
    mut memory: Memory,
) -> Answer {
    let result = observe(
        &services,
        &assignment,
        &route,
        cancelled,
        deadline,
        &mut memory,
    )
    .await;
    memory.bound_retries();
    Answer { result, memory }
}

async fn observe(
    services: &Services,
    assignment: &str,
    route: &Route,
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
    memory: &mut Memory,
) -> Result<Found, NotChecked> {
    let ended = Arc::clone(&services.ended);
    let open =
        Arc::new(move || !ended.load(Ordering::Acquire) && !cancelled.load(Ordering::Acquire));
    let mut anchor: Option<Arc<AssignedMail>> = None;
    let mut prepared = None;
    let previous = Arc::clone(&memory.known);
    let previous_retries = Arc::clone(&memory.retries);
    let mut attempted = Arc::new(HashSet::new());
    loop {
        if !open() {
            return Err(UNKNOWN);
        }
        let before = fresh(services, &route.owner, deadline).await?;
        let row = before
            .assignment(assignment, route.revision)
            .map_err(refusal)?;
        if <[u8; 32]>::from(Sha256::digest(row.address_id())) != route.address {
            return Err(NotChecked::NotCurrent);
        }
        if anchor
            .as_ref()
            .is_some_and(|anchor| !anchor.unchanged(&before, assignment))
        {
            return Err(UNKNOWN);
        }
        let effective_ms = row.effective_ms().ok_or(UNKNOWN)?;
        if effective_ms > crate::mail_address::LAST_MAIL_MS {
            return Err(NotChecked::Unavailable(State::ClockWrong));
        }
        let Some(now) = (services.wall)().filter(|&ms| ms >= effective_ms) else {
            return Err(NotChecked::Unavailable(State::ClockWrong));
        };
        if memory
            .moment
            .is_some_and(|previous| batches::clock_ahead(previous, now))
        {
            return Err(NotChecked::ClockReset);
        }

        let (_file, progress, rules, activation) = match &prepared {
            Some(data) => data,
            None => {
                let (rules, activation) = Rules::for_check(row).ok_or(UNKNOWN)?;
                let file = Arc::new(services.file(assignment, route).map_err(|_| UNKNOWN)?);
                let read = Arc::clone(&file);
                let scope = file.scope(row.revision());
                let progress = tokio::task::spawn_blocking(move || read.read())
                    .await
                    .map_err(|_| UNKNOWN)?
                    .map_err(|_| UNKNOWN)?
                    .unwrap_or_else(|| batches::Progress::new(scope));
                if progress.revision() > route.revision {
                    return Err(NotChecked::NotCurrent);
                }
                if progress.needs_baseline()
                    || memory.lost.is_some_and(|second| {
                        progress
                            .saved_cutoff_second()
                            .is_some_and(|edge| edge >= second)
                    })
                {
                    memory.lost = None;
                    memory.loss_offered = false;
                }
                prepared.insert((file, Arc::new(progress), Arc::new(rules), activation))
            }
        };
        let question = Question {
            machine: Arc::clone(&services.machine),
            address_id: row.address_id().to_owned(),
            address: row.address().to_owned(),
            rules: Arc::clone(rules),
            effective_ms,
            activation: *activation,
            progress: Arc::clone(progress),
            known: Arc::clone(&memory.known),
            previous: Arc::clone(&previous),
            previous_retries: Arc::clone(&previous_retries),
            retries: Arc::clone(&memory.retries),
            attempted: Arc::clone(&attempted),
            wall: Arc::clone(&services.wall),
            not_before_ms: memory.moment,
            open: open.clone(),
        };
        let permit = Arc::clone(&before);
        let grants = Arc::clone(&services.grants);
        let queue = cap(deadline, CHECK_READ_BUDGET);
        let by = std::time::Instant::now() + queue.saturating_duration_since(Instant::now());
        let piece = services
            .mail
            .source_piece(question, by, move || permit.check(&grants, || ()).is_ok())
            .await;
        if !open() {
            return Err(UNKNOWN);
        }
        let after = unchanged(services, &route.owner, assignment, deadline, &before).await?;
        if !open() {
            return Err(UNKNOWN);
        }
        if anchor.is_none() {
            anchor = Some(before);
        }
        match piece {
            Ok(None) => continue,
            Ok(Some(Piece::Learned {
                moment,
                edge,
                facts,
            })) => {
                memory.moment = Some(moment);
                let known = Arc::make_mut(&mut memory.known);
                known.retain(|&(_, second), _| second > edge);
                let retries = Arc::make_mut(&mut memory.retries);
                retries.retain(|&(_, second), _| second > edge);
                for (key, fact) in facts {
                    match fact {
                        Fact::Unreadable => {
                            Arc::make_mut(&mut attempted).insert(key);
                            let retry = Retry::attempted(retries.get(&key).copied(), moment);
                            retries.insert(key, retry);
                        }
                        _ => {
                            retries.remove(&key);
                            known.insert(key, fact);
                        }
                    }
                }
            }
            Ok(Some(Piece::Complete {
                moment,
                edge,
                eligible,
                lost_at_second,
                oldest_undecided,
            })) => {
                memory.moment = Some(moment);
                Arc::make_mut(&mut memory.known).retain(|&(_, second), _| second > edge);
                memory.offered.retain(|_, second| *second > edge);
                let retries = Arc::make_mut(&mut memory.retries);
                retries.retain(|&(_, second), retry| {
                    second > edge && retry.holds_edge(second, moment)
                });
                if !progress.needs_baseline() {
                    memory.lost = memory.lost.max(lost_at_second);
                }
                let proof_lost = memory.lost.is_some();
                let new = if proof_lost || progress.needs_baseline() {
                    Vec::new()
                } else {
                    let admitted = progress
                        .admissions()
                        .map(|(id, _)| id)
                        .collect::<HashSet<_>>();
                    eligible
                        .iter()
                        .filter(|item| {
                            !admitted.contains(&item.identity)
                                && !memory.offered.contains_key(&item.identity)
                        })
                        .map(|item| (item.identity, item.received_at_ms / 1_000))
                        .collect()
                };
                return Ok(Found {
                    hint: if proof_lost {
                        !memory.loss_offered
                    } else {
                        !new.is_empty()
                    },
                    new,
                    authority: after,
                    complete: Arc::new(Complete {
                        #[cfg(any(test, ability_fixtures))]
                        file: Arc::clone(_file),
                        checked_at_ms: moment,
                        proof_lost,
                        eligible,
                        oldest_undecided,
                    }),
                });
            }
            Ok(Some(Piece::ClockWrong)) => return Err(NotChecked::Unavailable(State::ClockWrong)),
            Err(reason) => return Err(NotChecked::Unavailable(mail_state(reason))),
        }
    }
}

pub(in crate::mail_address::source) fn warning(
    file: &ProgressFile,
    progress: &batches::Progress,
) -> Result<Option<Gap>, batches::Refusal> {
    progress
        .warning(file.scope(progress.revision()))
        .map(|warning| {
            warning.map(|gap| Gap {
                id: gap.gap_id,
                from_ms: gap.from_ms,
                to_ms: gap.to_ms,
            })
        })
}

pub(super) fn cap(deadline: Option<Instant>, budget: Duration) -> Instant {
    let by = Instant::now() + budget;
    deadline.map_or(by, |end| end.min(by))
}

async fn fresh(
    services: &Services,
    owner: &str,
    deadline: Option<Instant>,
) -> Result<Arc<AssignedMail>, NotChecked> {
    services
        .grants
        .assigned_mail(owner, cap(deadline, CHECK_READ_BUDGET))
        .await
        .map(Arc::new)
        .map_err(refusal)
}

pub(super) async fn unchanged(
    services: &Services,
    owner: &str,
    assignment: &str,
    deadline: Option<Instant>,
    before: &AssignedMail,
) -> Result<Arc<AssignedMail>, NotChecked> {
    let end = cap(deadline, CHECK_READ_BUDGET);
    while Instant::now() < end {
        let after = match services.grants.assigned_mail(owner, end).await {
            Ok(after) => Arc::new(after),
            Err(AssignedRefusal::Unknown { retryable: true }) => {
                tokio::task::yield_now().await;
                continue;
            }
            Err(reason) => return Err(refusal(reason)),
        };
        if !before.unchanged(&after, assignment) {
            return Err(UNKNOWN);
        }
        if after.check(&services.grants, || ()).is_ok() {
            return Ok(after);
        }
        tokio::task::yield_now().await;
    }
    Err(UNKNOWN)
}

pub(in crate::mail_address::source) fn refusal(reason: AssignedRefusal) -> NotChecked {
    match reason {
        AssignedRefusal::NotCurrent => NotChecked::NotCurrent,
        AssignedRefusal::Elsewhere => NotChecked::Unavailable(State::FonsoElsewhere),
        AssignedRefusal::Pending => NotChecked::Unavailable(State::Pending),
        AssignedRefusal::Unknown { .. } => UNKNOWN,
    }
}

pub(in crate::mail_address::source) fn mail_state(failure: Failure) -> State {
    match failure {
        Failure::NotRunning | Failure::ProcessChanged => State::MailClosed,
        Failure::NotPermitted(permission) => State::PermissionMissing(permission),
        Failure::Selection(
            SelectionError::Stale
            | SelectionError::Unavailable(
                RowReason::Disabled
                | RowReason::Ambiguous
                | RowReason::NoConfirmedServer
                | RowReason::UnsupportedKind
                | RowReason::Google,
            ),
        ) => State::SignInNeeded,
        _ => State::Unknown,
    }
}
