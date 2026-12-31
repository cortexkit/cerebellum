use serde_json::Value;

use super::{task::NotChecked, *};
use crate::{
    ability_grants::mail_limit::{AssignedMail, AssignedRefusal},
    mail_address::{
        assigned::Failure,
        assigned_notice,
        assigned_rules::Rules,
        batches::{self, Handoff, NotNow, Observation, Progress, Refusal, Reply, Scan, Selection},
        source::progress::{Fault, Loaded},
        LAST_MAIL_MS,
    },
};

pub(crate) struct Notice<'a>(assigned_notice::Query<'a>);

impl<'a> Notice<'a> {
    pub(crate) fn parse(params: &'a Value) -> Option<Self> {
        assigned_notice::parse(params).map(Self)
    }
}

pub(crate) struct NoticeResponse {
    body: Vec<u8>,
    proof: Option<Proof>,
    _serial: Option<Serial>,
}

struct Proof {
    authority: AssignedMail,
    id: String,
    owner: String,
}

pub(crate) enum Queue {
    SentOrClosed,
    Busy,
}

impl NoticeResponse {
    pub(crate) fn plain(body: Vec<u8>) -> Self {
        Self {
            body,
            proof: None,
            _serial: None,
        }
    }

    /// The caller reserves a queue slot first. `send` must enqueue without
    /// waiting, and must verify the route under its own binding lock.
    pub(crate) async fn enqueue(
        self,
        source: &Service,
        end: Instant,
        mut send: impl FnMut(&[u8]) -> Queue,
    ) {
        let Self {
            body,
            proof,
            _serial,
        } = self;
        let Some(Proof {
            mut authority,
            id,
            owner,
        }) = proof
        else {
            send_before(end, &body, &mut send).await;
            return;
        };
        while source.open() && Instant::now() < end {
            match authority.check(&source.grants, || send(&body)) {
                Ok(Queue::SentOrClosed) => return,
                Ok(Queue::Busy) => tokio::task::yield_now().await,
                Err(AssignedRefusal::Unknown { retryable: true }) => {
                    let Ok(later) = source.unchanged(&authority, &owner, &id, end).await else {
                        break;
                    };
                    authority = later;
                }
                Err(_) => break,
            }
        }
        send_before(end, &wire::avoided(), &mut send).await;
    }
}

async fn send_before(end: Instant, body: &[u8], send: &mut impl FnMut(&[u8]) -> Queue) {
    while matches!(send(body), Queue::Busy) && Instant::now() < end {
        tokio::task::yield_now().await;
    }
}

impl Service {
    pub(crate) async fn next_batch(
        self: &Arc<Self>,
        notice: Notice<'_>,
        end: Instant,
        open: Gate,
    ) -> NoticeResponse {
        let assigned_notice::Query {
            assignment_id: id,
            request,
        } = notice.0;
        let serial = self.serial(id).await;
        match self.draw(id, request, end, open, &serial).await {
            Ok((body, proof)) => NoticeResponse {
                body,
                proof: Some(proof),
                _serial: Some(serial),
            },
            Err(error) => NoticeResponse {
                body: error,
                proof: None,
                _serial: Some(serial),
            },
        }
    }

    async fn draw(
        self: &Arc<Self>,
        id: &str,
        request: batches::Request<'_>,
        end: Instant,
        open: Gate,
        serial: &Serial,
    ) -> Result<(Vec<u8>, Proof), Vec<u8>> {
        if !open() {
            return Err(wire::avoided());
        }
        let (_, route) = self
            .routed(id, request.revision, end)
            .await
            .map_err(initial_refusal)?;
        let before = self
            .fresh(&route.owner, end)
            .await
            .map_err(|reason| initial_refusal(task::run::refusal(reason)))?;
        let row = before
            .assignment(id, request.revision)
            .map_err(|reason| initial_refusal(task::run::refusal(reason)))?;
        if <[u8; 32]>::from(Sha256::digest(row.address_id())) != route.address {
            return Err(initial_refusal(NotChecked::NotCurrent));
        }
        let now = self
            .time()
            .ok_or_else(|| wire::not_now(State::ClockWrong))?;
        if row.effective_ms().is_none_or(|effective| now < effective) {
            return Err(wire::not_now(State::ClockWrong));
        }
        let before = Arc::new(before);
        let row = before
            .assignment(id, request.revision)
            .map_err(|_| wire::avoided())?;
        let file = self.file(id, &route).map_err(initial_refusal)?;
        let scope = file.scope(request.revision);
        let key = request.accepted_position.is_some() || request.settle_previous.is_some();
        let load = Arc::clone(&file);
        let loaded = tokio::task::spawn_blocking(move || load.load(scope.revision, key, now))
            .await
            .map_err(|_| wire::avoided())?
            .map_err(|_| wire::avoided())?;
        let mut draw = Draw {
            source: self,
            end,
            id,
            route: &route,
            before: &before,
            open,
            serial,
            file,
            wrote: false,
        };
        let mut progress = match loaded {
            Loaded::LostPosition(proposal) => {
                draw.commit(proposal).await?;
                self.task.progress_changed(id, scope.revision).await;
                return draw.finish(Ok(Reply::NotNow(NotNow::PositionReset))).await;
            }
            Loaded::Ready(progress) => progress,
        };
        if progress.revision() > scope.revision {
            return Err(initial_refusal(NotChecked::NotCurrent));
        }
        // Even a revision-only write must not run while a small clock reversal
        // is still unresolved. The old image is valid again once time catches up.
        let reset_clock = progress.clock_reset_due(now);
        if !reset_clock && !progress.time_current(now) {
            return Err(wire::not_now(State::ClockWrong));
        }
        if progress.revision() < scope.revision {
            let proposal = progress
                .revise(scope)
                .map_err(|reason| wire::notice(Err(reason)))?;
            progress = draw.commit(proposal).await?.0;
        }
        let lost_position = if progress.needs_baseline() {
            !request.is_null()
        } else {
            progress.expired_pending(now)
        };
        if lost_position && !reset_clock {
            // These losses are already proved by the saved progress. A Mail
            // outage cannot turn a lost range into a settlement refusal.
            let transition = progress.next_batch(scope, request, Observation::Unavailable, now);
            let reply = draw.persist(transition).await?;
            self.task.progress_changed(id, scope.revision).await;
            return draw.finish(reply).await;
        }
        if !(draw.open)() {
            return Err(wire::avoided());
        }
        let check = if reset_clock {
            Err(NotChecked::ClockReset)
        } else {
            self.task.check_now(id, scope.revision, end).await
        };
        let complete = match check {
            Ok(complete) => complete,
            Err(NotChecked::ClockReset) => {
                let now = self
                    .time()
                    .ok_or_else(|| wire::not_now(State::ClockWrong))?;
                let transition = progress.next_batch(
                    scope,
                    request,
                    Observation::ClockUncertain {
                        far_in_memory: !reset_clock,
                    },
                    now,
                );
                let reply = draw.persist(transition).await?;
                self.task.recheck(id, scope.revision, true).await;
                self.task.progress_changed(id, scope.revision).await;
                return draw.finish(reply).await;
            }
            Err(NotChecked::Unavailable(state)) => return Err(wire::not_now(state)),
            Err(NotChecked::NotCurrent) => return Err(wire::avoided()),
        };
        let now = self
            .time()
            .ok_or_else(|| wire::not_now(State::ClockWrong))?;
        if !progress.time_current(now) || now < complete.checked_at_ms {
            return Err(wire::not_now(State::ClockWrong));
        }
        let mut changed_evidence = false;
        let mut checked = Vec::new();
        let observation = match complete.observation() {
            Observation::Complete(scan) if progress.needs_baseline() && request.is_null() => {
                Observation::Reconciled(scan)
            }
            Observation::Complete(scan) => match progress.selection(request, &scan, now) {
                Ok(Selection::Frozen(members)) => {
                    let eligible = &mut checked;
                    let verified = draw.reread(row, &members).await?;
                    changed_evidence = members.iter().any(|member| !has(&verified, member));
                    eligible.extend(scan.eligible.iter().copied().filter(|item| {
                        !members
                            .iter()
                            .any(|member| member.identity == item.identity)
                            || (has(&verified, item) && has(&members, item))
                    }));
                    Observation::Complete(Scan { eligible, ..scan })
                }
                Ok(Selection::Fresh(members)) if !members.is_empty() => {
                    let verified = draw.reread(row, &members).await?;
                    if !members.iter().all(|member| has(&verified, member)) {
                        self.task.recheck(id, scope.revision, false).await;
                        return Err(wire::avoided());
                    }
                    Observation::Complete(scan)
                }
                Ok(_) => Observation::Complete(scan),
                Err(reason) => return draw.finish(Err(reason)).await,
            },
            observation => observation,
        };
        let wall = self
            .time()
            .filter(|wall| *wall >= now)
            .ok_or_else(|| wire::not_now(State::ClockWrong))?;
        let transition = progress.next_batch(scope, request, observation, wall);
        let reply = draw.persist(transition).await?;
        if changed_evidence {
            self.task.recheck(id, scope.revision, false).await;
        }
        if progress.needs_baseline() || matches!(reply, Ok(Reply::NotNow(NotNow::PositionReset))) {
            self.task.progress_changed(id, scope.revision).await;
        }
        draw.finish(reply).await
    }

    async fn fresh(&self, owner: &str, end: Instant) -> Result<AssignedMail, AssignedRefusal> {
        self.grants
            .assigned_mail(owner, end.min(Instant::now() + CHECK_READ_BUDGET))
            .await
    }

    async fn unchanged(
        &self,
        before: &AssignedMail,
        owner: &str,
        id: &str,
        end: Instant,
    ) -> Result<AssignedMail, Vec<u8>> {
        let end = end.min(Instant::now() + CHECK_READ_BUDGET);
        while self.open() && Instant::now() < end {
            match self.fresh(owner, end).await {
                Ok(later) if before.unchanged(&later, id) => match later.check(&self.grants, || ())
                {
                    Ok(()) => return Ok(later),
                    Err(AssignedRefusal::Unknown { retryable: true }) => (),
                    Err(_) => break,
                },
                Err(AssignedRefusal::Unknown { retryable: true }) => (),
                _ => break,
            }
            tokio::task::yield_now().await;
        }
        Err(wire::avoided())
    }

    pub(super) fn time(&self) -> Option<u64> {
        (self.wall)().filter(|now| *now <= LAST_MAIL_MS)
    }
}

fn has(items: &[batches::Item], member: &batches::Item) -> bool {
    items.iter().any(|item| {
        item.identity == member.identity
            && item.evidence == member.evidence
            && item.received_at_ms == member.received_at_ms
    })
}

fn initial_refusal(reason: NotChecked) -> Vec<u8> {
    match reason {
        NotChecked::NotCurrent => wire::notice(Err(Refusal::StaleRevision)),
        NotChecked::Unavailable(state) => wire::not_now(state),
        NotChecked::ClockReset => wire::not_now(State::ClockWrong),
    }
}

struct Draw<'a> {
    source: &'a Arc<Service>,
    end: Instant,
    id: &'a str,
    route: &'a Route,
    before: &'a Arc<AssignedMail>,
    open: Gate,
    serial: &'a Serial,
    file: Arc<ProgressFile>,
    wrote: bool,
}

impl Draw<'_> {
    async fn reread(
        &self,
        row: &crate::ability_grants::mail_limit::replies::Assignment,
        members: &[batches::Item],
    ) -> Result<Vec<batches::Item>, Vec<u8>> {
        loop {
            if !(self.open)() {
                return Err(wire::avoided());
            }
            let permit = self.refreshed().await?;
            let Some((rules, _)) = Rules::for_check(row) else {
                return Err(wire::avoided());
            };
            let question = checks::Reread {
                machine: Arc::clone(&self.source.machine),
                address_id: row.address_id().into(),
                address: row.address().into(),
                rules,
                members: members.to_vec(),
                open: Arc::clone(&self.open),
            };
            let grants = Arc::clone(&self.source.grants);
            match self
                .source
                .mail
                .source_reread(question, self.end.into_std(), move || {
                    permit.check(&grants, || ()).is_ok()
                })
                .await
            {
                Ok(Some(items)) => return Ok(items),
                Ok(None) => continue,
                Err(Failure::MessageChanged) => {
                    self.source
                        .task
                        .recheck(self.id, self.route.revision, false)
                        .await;
                    return Err(wire::avoided());
                }
                Err(reason) => return Err(wire::not_now(task::run::mail_state(reason))),
            }
        }
    }

    async fn refreshed(&self) -> Result<Arc<AssignedMail>, Vec<u8>> {
        if self.before.check(&self.source.grants, || ()).is_ok() {
            Ok(Arc::clone(self.before))
        } else {
            self.source
                .unchanged(self.before, &self.route.owner, self.id, self.end)
                .await
                .map(Arc::new)
        }
    }

    async fn commit<T: Send + 'static>(
        &mut self,
        mut proposal: batches::Proposal<T>,
    ) -> Result<(Progress, T), Vec<u8>> {
        while (self.open)() {
            let permit = self.refreshed().await?;
            let file = Arc::clone(&self.file);
            let open = Arc::clone(&self.open);
            let grants = Arc::clone(&self.source.grants);
            let serial = Arc::clone(self.serial);
            match tokio::task::spawn_blocking(move || {
                let _serial = serial;
                proposal.commit_if(&file, || open() && permit.check(&grants, || ()).is_ok())
            })
            .await
            {
                Ok(Ok(result)) => {
                    self.wrote = true;
                    #[cfg(test)]
                    self.source.after_save.arrive().await;
                    return Ok(result);
                }
                Ok(Err((Fault::Closed, retry))) => proposal = *retry,
                _ => return Err(wire::avoided()),
            }
        }
        Err(wire::avoided())
    }

    async fn persist(
        &mut self,
        handoff: Result<Handoff, Refusal>,
    ) -> Result<Result<Reply, Refusal>, Vec<u8>> {
        Ok(match handoff {
            Ok(Handoff::Unchanged(reply)) => {
                let file = Arc::clone(&self.file);
                tokio::task::spawn_blocking(move || file.confirm())
                    .await
                    .map_err(|_| wire::avoided())?
                    .map_err(|_| wire::avoided())?;
                Ok(reply)
            }
            Ok(Handoff::Proposed(proposal)) => Ok(self.commit(*proposal).await?.1),
            Err(reason) => Err(reason),
        })
    }

    async fn finish(self, reply: Result<Reply, Refusal>) -> Result<(Vec<u8>, Proof), Vec<u8>> {
        if !(self.open)() || (self.wrote && reply.is_err()) {
            return Err(wire::avoided());
        }
        let authority = self
            .source
            .unchanged(self.before, &self.route.owner, self.id, self.end)
            .await?;
        Ok((
            wire::notice(reply),
            Proof {
                authority,
                id: self.id.into(),
                owner: self.route.owner.clone(),
            },
        ))
    }
}
