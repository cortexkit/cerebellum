//! Authorize one Mail send before constructing or committing the message.

mod card;

use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};

use tokio::{sync::oneshot, task::spawn_blocking, time::Instant};

use crate::{
    cingulate_client::{desk::ConsentDesk, live_call::LiveCall},
    email_rules::{
        computer_self_on,
        matching::{Evaluation, MarkedRules, Path, Refusal as RuleRefusal, Review, SendScope},
        ComputerId, Store,
    },
    management::ManagementPlane,
};

use super::{
    authority::AuthorizedCommit, Adapter, Context, MailDraft, MailError, Outcome, Refusal, Sender,
    Work, DELETE_START_MARGIN,
};

pub(in super::super) struct Services {
    management: Arc<ManagementPlane>,
    desk: Arc<ConsentDesk>,
    live: Option<Arc<LiveCall>>,
    agent: String,
    pub(in super::super) review_id: Arc<OnceLock<String>>,
}

impl Services {
    pub(in super::super) fn new(call: &super::super::super::Call<'_>) -> Self {
        let live = if call.facts.flow_id.is_none() {
            crate::consent_drain::live_call(call.frame, call.facts, call.planes)
                .ok()
                .map(Arc::new)
        } else {
            None
        };
        Self {
            management: Arc::clone(&call.planes.management),
            desk: Arc::clone(&call.planes.consent),
            live,
            agent: super::super::super::agent(call.facts)
                .expect("host command resolved for an admitted agent")
                .to_owned(),
            review_id: Arc::default(),
        }
    }

    async fn computer(&self) -> Option<ComputerId> {
        computer_self_on(&self.management).await.ok()
    }

    fn scope<'a>(&'a self, sender: &'a Sender, draft: &'a MailDraft) -> SendScope<'a> {
        SendScope {
            agent_id: &self.agent,
            mail_account_id: &sender.account_id,
            sender: &sender.address,
            recipients: draft.to(),
        }
    }

    async fn evaluate(
        &self,
        draft: &MailDraft,
        sender: &Sender,
        cutoff: Instant,
    ) -> Result<Evaluation, Refusal> {
        self.management
            .email_rules
            .evaluate(
                self.scope(sender, draft),
                || self.computer(),
                &self.management.agent_grants().revoke_drain,
                cutoff,
            )
            .await
            .map_err(rule_refusal)
    }

    async fn approve(
        &self,
        draft: &MailDraft,
        sender: &Sender,
        evaluation: &mut Evaluation,
        context: &Context,
        stop: &mut oneshot::Receiver<()>,
        filing_deadline: Option<Instant>,
    ) -> Result<(), Refusal> {
        let Path::Review(review) = &mut evaluation.path else {
            return Ok(());
        };
        let _ = self.review_id.set(review.id().to_owned());
        let live = self
            .live
            .as_ref()
            .ok_or_else(|| Refusal::new("review_unavailable"))?;
        context.check_pre_make()?;
        let cutoff = filing_deadline.ok_or_else(|| Refusal::new("expired"))?;
        let preview = card::preview(&sender.address, draft)?;
        let route = tokio::select! {
            biased;
            _ = &mut *stop => return Err(stopped(context)),
            _ = review.withdrawn() => return Err(Refusal::new("withdrawn")),
            _ = tokio::time::sleep_until(cutoff) => return Err(Refusal::new("expired")),
            opened = card::open(&self.desk, live) => opened?,
        };
        let (decision, expires) = card::file(
            route,
            card::Preview {
                review_id: review.id().to_owned(),
                text: preview,
            },
            cutoff,
        )?;
        let registered = wait_for_decision(context, review, stop, decision, expires).await?;
        tokio::select! {
            biased;
            _ = stop => Err(stopped(context)),
            result = self.management.email_rules.approve(review, cutoff) => result.map_err(rule_refusal),
        }?;
        let _ = registered.send(());
        Ok(())
    }
}

async fn wait_for_decision(
    context: &Context,
    review: &mut Review,
    stop: &mut oneshot::Receiver<()>,
    decision: oneshot::Receiver<Result<oneshot::Sender<()>, Refusal>>,
    expires: Instant,
) -> Result<oneshot::Sender<()>, Refusal> {
    tokio::select! {
        biased;
        _ = stop => Err(stopped(context)),
        _ = review.withdrawn() => Err(Refusal::new("withdrawn")),
        _ = tokio::time::sleep_until(expires) => Err(Refusal::new("expired")),
        reason = context.guard.wait_for_refusal() => {
            Err(context.check_running().err().unwrap_or_else(|| {
                match reason {
                    crate::ability_grants::GuardRefusal::Deadline => Refusal::new("expired"),
                    _ => Refusal::new("withdrawn"),
                }
            }))
        }
        answer = decision => answer.unwrap_or_else(|_| Err(Refusal::new("consent_unavailable"))),
    }
}

fn stopped(context: &Context) -> Refusal {
    context
        .check_running()
        .err()
        .unwrap_or_else(|| Refusal::new("cancelled"))
}

fn rule_refusal(reason: RuleRefusal) -> Refusal {
    Refusal::new(match reason {
        RuleRefusal::Blocked => "blocked_by_rule",
        RuleRefusal::DeviceUnavailable => "consent_unavailable",
        RuleRefusal::RulesUnavailable => "rules_unavailable",
        RuleRefusal::Withdrawn => "withdrawn",
        RuleRefusal::Expired => "expired",
    })
}

fn reserve<A: Adapter>(recipients: usize) -> Duration {
    // Three fields, one per recipient, and signature none. Both read-backs
    // and the commit-time account read may use their full event budgets.
    A::MAKE_TIMEOUT
        + A::SET_TIMEOUT * (4 + recipients as u32)
        + A::READ_BACK_TIMEOUT * 2
        + A::ACCOUNTS_TIMEOUT
        + A::SEND_TIMEOUT
        + A::DELETE_TIMEOUT
        + DELETE_START_MARGIN
}

pub(super) async fn run<A: Adapter>(context: Context, draft: MailDraft, adapter: A) -> Outcome {
    let (Some(_), Some(deadline)) = (context.send.as_ref(), context.deadline) else {
        return Outcome::Refused("internal_error");
    };
    if context.key.is_none() {
        return Outcome::Refused("call_key_required");
    }
    // The terminal hook does not touch the registry, desk or guard. The worker
    // releases those obligations outside the arbiter's state lock.
    let (signal, mut stop) = oneshot::channel();
    if !context.terminal.publish_or_close(Box::new(move || {
        let _ = signal.send(());
    })) {
        return Outcome::MailRefused(stopped(&context));
    }
    let context = Arc::new(context);
    let services = context.send.as_ref().expect("send services");
    let prepare_context = Arc::clone(&context);
    let mut work = Work::new(adapter, draft, deadline);
    let Ok((work, sender)) = spawn_blocking(move || {
        let sender = work.resolve_sender(&prepare_context);
        (work, sender)
    })
    .await
    else {
        return Outcome::Refused("internal_error");
    };
    let sender = match sender {
        Ok(sender) => sender,
        Err(refusal) => return Outcome::MailRefused(refusal),
    };
    let evaluated = tokio::select! {
        biased;
        _ = &mut stop => Err(stopped(&context)),
        evaluated = services.evaluate(&work.draft, &sender, work.cutoff_for_cleanup()) => evaluated,
    };
    let mut evaluation = match evaluated {
        Ok(evaluation) if matches!(evaluation.path, Path::Blocked) => {
            return Outcome::MailRefused(Refusal::new("blocked_by_rule"));
        }
        Ok(evaluation) => evaluation,
        Err(refusal) => return Outcome::MailRefused(refusal),
    };
    let reserve = reserve::<A>(work.draft.to().len());
    let filing_deadline =
        (!work.budget.available(reserve).is_zero()).then(|| work.budget.cutoff(reserve));
    let outcome = match services
        .approve(
            &work.draft,
            &sender,
            &mut evaluation,
            &context,
            &mut stop,
            filing_deadline,
        )
        .await
    {
        Ok(()) => {
            construct_and_send(&context, services, work, sender, &evaluation, &mut stop).await
        }
        Err(refusal) => Outcome::MailRefused(refusal),
    };
    if let Path::Review(review) = &evaluation.path {
        services.management.email_rules.remove_review(review).await;
    }
    outcome
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn production_event_reserve_leaves_budget_for_a_full_size_review() {
    use super::{native::Native, ADAPTER_BUDGET};
    // The account read before filing and every event after approval must fit
    // in the budget.
    assert!(Native::ACCOUNTS_TIMEOUT + reserve::<Native>(50) < ADAPTER_BUDGET);
}

async fn construct_and_send<A: Adapter>(
    context: &Arc<Context>,
    services: &Services,
    mut work: Work<A>,
    sender: Sender,
    evaluation: &Evaluation,
    stop: &mut oneshot::Receiver<()>,
) -> Outcome {
    let prepare_context = Arc::clone(context);
    let (work, sender, accounts) = match spawn_blocking(move || {
        let accounts = prepare_context
            .guard
            .check()
            .map_err(|_| {
                prepare_context
                    .check_running()
                    .err()
                    .unwrap_or_else(|| Refusal::new("withdrawn"))
            })
            .and_then(|_| work.construct(&prepare_context, &sender));
        (work, sender, accounts)
    })
    .await
    {
        Ok(joined) => joined,
        // The blocking worker owned the message. A JoinError cannot establish
        // that Make was never issued or that delete-only cleanup ran.
        Err(_) => return Outcome::MailRefused(Refusal::possible_residual()),
    };
    let cutoff = work.cutoff_for_cleanup();
    // Both read-backs compare the same immutable draft and sender the card
    // showed. The reply to the card supplies only the decision, not content.
    let mark = tokio::select! {
        biased;
        _ = stop => Err(stopped(context)),
        marked = async {
            sender.check(&accounts?)?;
            let rules = services.management.email_rules.lock_commit_rules(cutoff).await.map_err(rule_refusal)?;
            let current_self = tokio::time::timeout_at(cutoff, services.computer()).await
                .map_err(|_| Refusal::new("expired"))?;
            context.commit.check_call(context, cutoff).await?;
            let drain = &services.management.agent_grants().revoke_drain;
            let marked_rules = rules.authorize(
                services.scope(&sender, &work.draft),
                evaluation,
                current_self.as_ref(),
                drain,
            ).map_err(rule_refusal)?;
            let mark = context.commit.claim_and_mark(context, cutoff, || {
                // Revocation delivery from another device can start draining
                // during the desk check, even with the rule lock held.
                if matches!(evaluation.path, Path::Covered(_)) && !drain.ready() {
                    return Err(Refusal::new("withdrawn"));
                }
                Ok(())
            }).await;
            drop(rules);
            Ok((mark?, marked_rules))
        } => marked,
    };
    let authorized = match mark {
        Ok((mark, rules)) => mark
            .recheck_grants(context, cutoff)
            .await
            .map(|mark| (mark, rules)),
        Err(refusal) => Err(refusal),
    };
    // This also keeps the agent's call counted as running until the native
    // work ends, even if the call itself has already answered `uncertain`.
    let send_context = Arc::clone(context);
    let worker = spawn_blocking(move || match authorized {
        Ok((mark, rules)) => work.send(
            &sender,
            mark,
            &rules,
            send_context.send.as_ref().expect("send services"),
        ),
        Err(refusal) => work.cleanup(refusal),
    });
    let result = tokio::select! {
        biased;
        _ = context.handoff.unknown() => return Outcome::SendUncertain,
        result = worker => result,
    };
    match result {
        _ if context.handoff.is_unknown() => Outcome::SendUncertain,
        Ok(outcome) => outcome,
        Err(_) if context.terminal.witness.committed() => Outcome::SendUncertain,
        Err(_) => Outcome::MailRefused(Refusal::possible_residual()),
    }
}

impl<A: Adapter> Work<A> {
    fn send(
        mut self,
        sender: &Sender,
        mark: AuthorizedCommit,
        marked_rules: &MarkedRules,
        services: &Services,
    ) -> Outcome {
        if let Err(refusal) = self.read_back(sender) {
            return self.cleanup(refusal);
        }
        let cutoff = self.cutoff_for_cleanup();
        let authority = tokio::runtime::Handle::current().block_on(async {
            let rules = Store::lock_issue_rules(
                &services.management,
                |management| &management.email_rules,
                cutoff,
            )
            .await
            .map_err(rule_refusal)?;
            let current_self = tokio::time::timeout_at(cutoff, services.computer())
                .await
                .map_err(|_| Refusal::new("expired"))?;
            let handoff = rules
                .authorize_issue(
                    services.scope(sender, &self.draft),
                    marked_rules,
                    current_self.as_ref(),
                )
                .map_err(rule_refusal)?;
            Ok::<_, Refusal>((rules, mark.prepare_issue(cutoff).await?, handoff))
        });
        let (rules, issue, scope) = match authority {
            Ok(authorized) => authorized,
            Err(refusal) => return self.cleanup(refusal),
        };
        let drain = &services.management.agent_grants().revoke_drain;
        let mut issued = false;
        let target = self.message.as_mut().expect("constructed message");
        let result = self.budget.event(A::DELETE_TIMEOUT, |time| {
            let deadline = time.deadline;
            let issued = &mut issued;
            self.adapter.send(time, target, move || {
                let ready = if marked_rules.covered() {
                    Some(
                        drain
                            .hold_ready_for_mail()
                            .ok_or(MailError::IssueRefused("withdrawn"))?,
                    )
                } else {
                    None
                };
                Ok(move || {
                    let result = issue.issue(deadline, Some(scope));
                    drop(ready);
                    drop(rules);
                    let handoff = result.map_err(|why| MailError::IssueRefused(why.code))?;
                    *issued = true;
                    Ok(handoff)
                })
            })
        });
        if !issued {
            let refusal =
                Self::message_error(&mut self.message, result.err().unwrap_or(MailError::Failed));
            return self.cleanup(refusal);
        }
        match result {
            Ok(true) => Outcome::Sent,
            _ => Outcome::SendUncertain,
        }
    }
}
