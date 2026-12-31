use std::{collections::HashSet, sync::Mutex};

use cerebellum_ability::items::Address;
use sha2::{Digest, Sha256};

use super::{memory, *};
use crate::{
    ability_grants::mail_limit::{AssignedRefusal, CHECK_READ_BUDGET},
    mail_address::{
        assigned::{
            open::{Body, Opened},
            scan::{Continuation, Row},
            Failure,
        },
        assigned_rules::Rules,
        page::{Direction, PageQuery},
        LAST_MAIL_MS,
    },
};

use super::super::{
    checks::{self, Gate},
    progress::ProgressFile,
};
use subc_protocol::MachineId;

pub(crate) struct Question {
    pub(in crate::mail_address) machine: MachineId,
    pub(in crate::mail_address) address_id: String,
    pub(in crate::mail_address) address: String,
    pub(in crate::mail_address) revision: u64,
    pub(in crate::mail_address) rules: Arc<Rules>,
    pub(in crate::mail_address) open: Gate,
    pub(in crate::mail_address) authorize: Box<dyn Fn() -> bool + Send>,
    pub(in crate::mail_address) query: Query,
}

#[derive(Clone, Copy)]
pub(in crate::mail_address) struct Proof {
    pub(in crate::mail_address) number: u64,
    pub(in crate::mail_address) second: i64,
    pub(in crate::mail_address) identity: [u8; 32],
    pub(in crate::mail_address) evidence: [u8; 32],
}

pub(in crate::mail_address) enum Query {
    List {
        range: PageQuery,
        resume: Option<Arc<Continuation>>,
        batch: Option<Arc<HashSet<[u8; 32]>>>,
        memory: Arc<Mutex<Slot>>,
        seen: Arc<HashSet<[u8; 32]>>,
        now: u64,
    },
    Open(Proof),
}

pub(crate) enum Reading {
    Page(Vec<Row>, Option<Arc<Continuation>>, memory::Learned),
    Progress(memory::Learned),
    Open(Box<Opened>),
    AuthorityChanged,
}

pub(super) struct Call<'a> {
    pub(super) planes: &'a Planes,
    pub(super) config: &'a Config,
    pub(super) owner: &'a str,
    pub(super) gate: &'a Arc<TerminalArbiter>,
    pub(super) end: Instant,
}

impl Call<'_> {
    pub(super) async fn read(
        &self,
        request: assigned_tool::Request<'_>,
    ) -> Result<Answer, Refusal> {
        let store = self
            .planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .ok_or(Refusal::SourceUnavailable)?;
        let worker = self
            .planes
            .mail_address
            .as_ref()
            .ok_or(Refusal::SourceUnavailable)?;
        let assignment = request.assignment_id;
        let before = Arc::new(
            store
                .assigned_mail(self.owner, cutoff(self.end))
                .await
                .map_err(initial_refusal)?,
        );
        let row = before
            .assignment(assignment, request.revision)
            .map_err(initial_refusal)?;
        let (rules, activation) = Rules::for_check(row).ok_or(Refusal::SourceUnavailable)?;
        let rules = Arc::new(rules);
        let now = self
            .config
            .now()
            .filter(|now| *now >= row.effective_ms().unwrap_or(u64::MAX))
            .ok_or(Refusal::SourceUnavailable)?;
        let address: [u8; 32] = Sha256::digest(row.address_id()).into();
        let mut authority = Arc::clone(&before);
        let slot = loop {
            if let Ok(slot) = authority.check(store, || {
                worker
                    .assigned_reads
                    .slot(self.owner, assignment, request.revision, address)
            }) {
                break slot;
            }
            authority =
                Arc::new(unchanged(store, self.owner, assignment, self.end, &before).await?);
        };
        let question = |query, authority: Arc<AssignedMail>| {
            let gate = Arc::clone(self.gate);
            let cutoff = self.end;
            let store = Arc::clone(store);
            Question {
                machine: self.config.machine.clone(),
                address_id: row.address_id().to_owned(),
                address: row.address().to_owned(),
                revision: row.revision(),
                rules: Arc::clone(&rules),
                open: Arc::new(move || !gate.gate.stopped() && Instant::now() < cutoff),
                authorize: Box::new(move || authority.check(&store, || ()).is_ok()),
                query,
            }
        };
        let mut learned = None;
        let (result, count, references) = match request.action {
            Action::Open { message_ref } => {
                let proof = slot
                    .lock()
                    .unwrap()
                    .message(message_ref)
                    .ok_or(Refusal::MessageUnavailable)?;
                let opened = loop {
                    let answer = worker
                        .assigned_read(question(Query::Open(proof), authority), self.end.into_std())
                        .await;
                    match answer.map_err(open_refusal)? {
                        Reading::Open(opened) => break opened,
                        Reading::AuthorityChanged => {
                            authority = Arc::new(
                                unchanged(store, self.owner, assignment, self.end, &before).await?,
                            );
                        }
                        _ => return Err(Refusal::SourceUnavailable),
                    }
                };
                let sender = sender(&opened.row);
                let header = header(message_ref, &opened.row, sender.as_ref())?;
                let (body, shortened) = match &opened.body {
                    Body::Text(body) => (body.as_str(), false),
                    Body::NoText => ("", false),
                    Body::Undecodable => return Err(Refusal::MessageUnavailable),
                };
                (
                    assigned_tool::open(header, body, shortened)?,
                    1,
                    memory::Pending::default(),
                )
            }
            Action::List { batch_ref, cursor } => {
                let saved = cursor
                    .map(|key| {
                        slot.lock()
                            .unwrap()
                            .cursor(key, batch_ref)
                            .ok_or(Refusal::InvalidCursor)
                    })
                    .transpose()?;
                let newest = saved.as_ref().map_or((now / 1_000) as i64, |c| c.newest);
                if newest > (now / 1_000) as i64 {
                    return Err(Refusal::SourceUnavailable);
                }
                let range = PageQuery {
                    direction: Direction::NewestFirst,
                    oldest_second: Some(activation as i64 + 1),
                    newest_second: Some(newest),
                    after: None,
                };
                let batch = match batch_ref {
                    Some(batch) => Some(Arc::new(
                        self.members(assignment, address, row.revision(), batch, now)
                            .await?,
                    )),
                    None => None,
                };
                let (rows, more) = if batch.as_ref().is_some_and(|members| members.is_empty()) {
                    (Vec::new(), None)
                } else {
                    let mut seen = Arc::new(HashSet::new());
                    let mut full_slice = false;
                    loop {
                        if self.gate.gate.stopped() || Instant::now() >= self.end {
                            return Err(Refusal::SourceUnavailable);
                        }
                        let input = Query::List {
                            range,
                            resume: saved.as_ref().map(|c| c.continuation.clone()),
                            batch: batch.clone(),
                            memory: Arc::clone(&slot),
                            seen: Arc::clone(&seen),
                            now,
                        };
                        // The scanner reserves two seconds for the last listing
                        // as well as time to read and recheck all 26 candidates.
                        let slice = if full_slice {
                            self.end
                        } else {
                            self.end.min(Instant::now() + Duration::from_secs(8))
                        };
                        let answer = worker
                            .assigned_read(question(input, authority), slice.into_std())
                            .await;
                        match answer {
                            Ok(Reading::Page(rows, more, excluded)) => {
                                learned = Some((Arc::clone(&slot), excluded));
                                break (rows, more);
                            }
                            Ok(Reading::Progress(excluded)) if !excluded.is_empty() => {
                                let after =
                                    unchanged(store, self.owner, assignment, self.end, &before)
                                        .await?;
                                let seen = Arc::make_mut(&mut seen);
                                seen.extend(excluded.iter().map(|(id, _)| *id));
                                slot.lock().unwrap().learn(excluded, now);
                                if seen.len() >= checks::MEMORY_LIMIT {
                                    return Err(Refusal::SourceUnavailable);
                                }
                                authority = Arc::new(after);
                            }
                            Ok(Reading::Progress(_)) if slice < self.end => {
                                // Giving the next slice the same budget would stop at the same place.
                                full_slice = true;
                                authority = Arc::new(
                                    unchanged(store, self.owner, assignment, self.end, &before)
                                        .await?,
                                );
                            }
                            Ok(Reading::AuthorityChanged) => {
                                authority = Arc::new(
                                    unchanged(store, self.owner, assignment, self.end, &before)
                                        .await?,
                                );
                            }
                            _ => return Err(Refusal::SourceUnavailable),
                        }
                    }
                };
                list(slot, rows, more, batch_ref, newest)?
            }
        };
        let after = unchanged(store, self.owner, assignment, self.end, &before).await?;
        if let Some((slot, excluded)) = learned {
            slot.lock().unwrap().learn(excluded, now);
        }
        Ok(Answer {
            result,
            count,
            store: Arc::clone(store),
            before,
            after,
            assignment: assignment.to_owned(),
            end: self.end,
            references,
        })
    }

    async fn members(
        &self,
        assignment: &str,
        address: [u8; 32],
        revision: u64,
        batch: &str,
        now: u64,
    ) -> Result<HashSet<[u8; 32]>, Refusal> {
        let digest = checks::binding(&self.config.machine, self.owner, address);
        let file = ProgressFile::new(&self.config.data_home, assignment, digest)
            .map_err(|_| Refusal::SourceUnavailable)?;
        let batch = batch.to_owned();
        tokio::time::timeout_at(
            self.end,
            tokio::task::spawn_blocking(move || {
                let read = file.read().map_err(|_| Refusal::SourceUnavailable)?;
                let Some(progress) = read.filter(|progress| progress.revision() == revision) else {
                    return Ok(HashSet::new());
                };
                if !progress.time_current(now) {
                    return Err(Refusal::SourceUnavailable);
                }
                progress
                    .warning(file.scope(revision))
                    .map_err(|_| Refusal::SourceUnavailable)?;
                Ok(progress
                    .members(&batch, now)
                    .unwrap_or_default()
                    .into_iter()
                    .collect())
            }),
        )
        .await
        .map_err(|_| Refusal::SourceUnavailable)?
        .map_err(|_| Refusal::SourceUnavailable)?
    }
}

fn list(
    slot: Arc<Mutex<Slot>>,
    rows: Vec<Row>,
    more: Option<Arc<Continuation>>,
    batch: Option<&str>,
    newest: i64,
) -> Result<(ToolResult, usize, memory::Pending), Refusal> {
    let messages: Vec<_> = rows
        .iter()
        .map(|row| {
            let checked = &row.reference.checked;
            let identity = checks::identity(
                row.reference.binding.account_id(),
                (checked.number, checked.second as u64),
            );
            Ok((
                memory::nonce()?,
                Proof {
                    number: checked.number,
                    second: checked.second,
                    identity,
                    evidence: checked.source_evidence(),
                },
            ))
        })
        .collect::<Result<_, Refusal>>()?;
    let senders: Vec<_> = rows.iter().map(sender).collect();
    let headers: Vec<_> = rows
        .iter()
        .zip(&messages)
        .zip(&senders)
        .map(|((row, (key, _)), from)| header(key, row, from.as_ref()))
        .collect::<Result<_, _>>()?;
    let cursor = more
        .map(|continuation| {
            Ok((
                memory::nonce()?,
                memory::Cursor {
                    batch: batch.map(str::to_owned),
                    newest,
                    continuation,
                },
            ))
        })
        .transpose()?;
    let result = assigned_tool::list(&headers, cursor.as_ref().map(|(key, _)| key.as_str()))?;
    Ok((
        result,
        rows.len(),
        memory::Pending {
            slot: Some(slot),
            messages,
            cursor,
        },
    ))
}

fn sender(row: &Row) -> Option<Address> {
    row.sender().map(|address| Address {
        address: address.to_owned(),
        name: None,
    })
}

fn header<'a>(
    key: &'a str,
    row: &'a Row,
    from: Option<&'a Address>,
) -> Result<assigned_tool::Header<'a>, Refusal> {
    let received_at_ms = u64::try_from(row.received_second())
        .ok()
        .and_then(|second| second.checked_mul(1_000))
        .ok_or(Refusal::SourceUnavailable)?;
    Ok(assigned_tool::Header {
        message_ref: key,
        from,
        subject: row.subject(),
        received_at_ms,
    })
}

fn cutoff(end: Instant) -> Instant {
    end.min(Instant::now() + CHECK_READ_BUDGET)
}

pub(super) async fn unchanged(
    store: &AbilityGrants,
    owner: &str,
    assignment: &str,
    end: Instant,
    before: &AssignedMail,
) -> Result<AssignedMail, Refusal> {
    let end = cutoff(end);
    loop {
        let after = store
            .assigned_mail(owner, end)
            .await
            .map_err(|_| Refusal::SourceUnavailable)?;
        if !before.unchanged(&after, assignment) {
            return Err(Refusal::SourceUnavailable);
        }
        if after.check(store, || ()).is_ok() {
            return Ok(after);
        }
        tokio::task::yield_now().await;
    }
}

fn initial_refusal(reason: AssignedRefusal) -> Refusal {
    match reason {
        AssignedRefusal::NotCurrent => Refusal::AssignmentNotCurrent,
        _ => Refusal::SourceUnavailable,
    }
}

fn open_refusal(reason: Failure) -> Refusal {
    match reason {
        #[cfg(test)]
        Failure::Undecidable => Refusal::MessageUnavailable,
        Failure::MessageGone | Failure::MessageChanged | Failure::Fact => {
            Refusal::MessageUnavailable
        }
        _ => Refusal::SourceUnavailable,
    }
}

impl Config {
    fn now(&self) -> Option<u64> {
        #[cfg(test)]
        if let Some(now) = self.clock {
            return Some(now);
        }
        checks::clock().filter(|now| *now <= LAST_MAIL_MS)
    }
}
