//! Authorize one email before constructing or committing the message, and send
//! it. New emails and replies both go this way.

mod card;
mod rule;

#[cfg(all(test, mail_reviewed))]
pub(crate) use card::samples as sample_cards;
pub(super) use card::Card;
use std::{sync::Arc, time::Duration};

use tokio::{sync::oneshot, task::spawn_blocking, time::Instant};

use crate::{
    cingulate_client::{desk::ConsentDesk, live_call::LiveCall},
    email_rules::{
        computer_self_on,
        matching::{
            CommitRules, Evaluation, MarkedRules, Path, Refusal as RuleRefusal, Review, SendScope,
        },
        ComputerId, Store,
    },
    mail_restart::LONGEST as LONGEST_RESTART,
    mail_threads::{LONGEST_CHECK, RESTART_NEEDED},
    management::ManagementPlane,
};

use super::{
    authority::AuthorizedCommit,
    kind::{Kind, Request},
    restart::{at_the_end, wait_for_running},
    text::{CLEAN_UP_TIMEOUT, TEXT_TIMEOUT},
    Account, Adapter, Command, Context, MailDraft, MailError, Outcome, Refusal, Sender, Work,
    FIELDS_TIMEOUT,
};

pub(in super::super) struct Services {
    management: Arc<ManagementPlane>,
    desk: Arc<ConsentDesk>,
    live: Option<Arc<LiveCall>>,
    agent: String,
}

/// When the card must have its answer, so that the rest still fits in the
/// budget. `None` when it no longer does.
struct AnswerBy {
    /// For an answer that only sends this email.
    send: Option<Instant>,
    /// For an answer that saves a rule first. Also `None` for a kind of email
    /// that no saved Allow covers.
    rule: Option<Instant>,
}

enum Approval {
    /// The send may go ahead.
    Granted,
    /// The permission in the card's answer has to be saved first.
    Save(rule::Answer),
}

impl Approval {
    /// The email isn't sent, for this reason. A permission that came with the approval may
    /// still count.
    async fn without_the_email(
        self,
        context: &Context,
        services: &Services,
        why: Refusal,
    ) -> Refusal {
        match self {
            Self::Granted => why,
            Self::Save(answer) => {
                let told = answer.without_the_email(context, services, why, rule::as_it_is);
                told.await
            }
        }
    }
}

impl Services {
    pub(in super::super) fn new(call: &super::super::super::Call<'_, '_>) -> Self {
        let live = if call.facts.flow_id.is_none() {
            crate::consent_drain::live_call_with_routes(call.frame, call.facts, call.planes.routes)
                .ok()
                .map(Arc::new)
        } else {
            None
        };
        Self {
            management: Arc::clone(call.planes.management),
            desk: Arc::clone(call.planes.consent),
            live,
            agent: super::super::super::agent(call.facts)
                .expect("host command resolved for an admitted agent")
                .to_owned(),
        }
    }

    /// Whether the person can be asked in this call. Nobody is there to answer
    /// an automation's card.
    #[cfg(mail_address_reviewed)]
    pub(super) fn can_ask(&self) -> bool {
        self.live.is_some()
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

    /// Lock the rules and check the call and its grant. Until the lock is
    /// released, no rule can change.
    async fn lock_rules(
        &self,
        context: &Arc<Context>,
        cutoff: Instant,
    ) -> Result<(CommitRules<'_>, Option<ComputerId>), Refusal> {
        let rules = self
            .management
            .abilities
            .email_rules
            .lock_commit_rules(cutoff)
            .await
            .map_err(rule_refusal)?;
        let current_self = tokio::time::timeout_at(cutoff, self.computer())
            .await
            .map_err(|_| Refusal::new("expired"))?;
        context.commit.check_call(context, cutoff).await?;
        Ok((rules, current_self))
    }

    /// Check the call, its permission and the rule or the card's answer, and use
    /// none of them up.
    async fn still_allowed(
        &self,
        context: &Arc<Context>,
        draft: &MailDraft,
        sender: &Sender,
        evaluation: &Evaluation,
        cutoff: Instant,
    ) -> Result<(), Refusal> {
        let (rules, current_self) = self.lock_rules(context, cutoff).await?;
        let drain = &self.management.agent_grants().revoke_drain;
        rules
            .still_holds(
                self.scope(sender, draft),
                evaluation,
                current_self.as_ref(),
                drain,
            )
            .map_err(rule_refusal)
    }

    async fn evaluate<K: Kind>(
        &self,
        draft: &MailDraft,
        sender: &Sender,
        cutoff: Instant,
    ) -> Result<Evaluation, Refusal> {
        let rules = &self.management.abilities.email_rules;
        let scope = self.scope(sender, draft);
        let grants = self.management.agent_grants();
        if K::ALLOWS_COUNT {
            tokio::time::timeout_at(cutoff, grants.fleet.wait_for_shared_mail(scope))
                .await
                .map_err(|_| Refusal::new("expired"))?;
        }
        let drain = &grants.revoke_drain;
        rules
            .evaluate_with(scope, || self.computer(), drain, cutoff, K::ALLOWS_COUNT)
            .await
            .map_err(rule_refusal)
    }

    async fn approve(
        &self,
        Shown {
            draft,
            sender,
            card,
        }: Shown<'_>,
        evaluation: &mut Evaluation,
        context: &Context,
        stop: &mut oneshot::Receiver<()>,
        answer_by: &AnswerBy,
    ) -> Result<Approval, Refusal> {
        let Evaluation { computer, path, .. } = evaluation;
        let Path::Review(review) = path else {
            return Ok(Approval::Granted);
        };
        let live = self
            .live
            .as_ref()
            .ok_or_else(|| Refusal::new("review_unavailable"))?;
        context.check_pre_make()?;
        let cutoff = answer_by.send.ok_or_else(|| Refusal::new("expired"))?;
        let preview = card::preview(&sender.address, draft)?;
        let route = tokio::select! {
            biased;
            _ = &mut *stop => return Err(stopped(context)),
            _ = review.withdrawn() => return Err(Refusal::new("withdrawn")),
            _ = tokio::time::sleep_until(cutoff) => return Err(Refusal::new("expired")),
            opened = card::open(&self.desk, live) => opened?,
        };
        // An older Approvals would take this answer without a device check.
        let features = route.features().unwrap_or_default();
        let offer = if features.option_presence {
            tokio::select! {
                biased;
                _ = &mut *stop => return Err(stopped(context)),
                _ = review.withdrawn() => return Err(Refusal::new("withdrawn")),
                _ = tokio::time::sleep_until(cutoff) => return Err(Refusal::new("expired")),
                offer = Box::pin(self.offer_rule(
                    draft, sender, computer, answer_by.rule, features.option_grant,
                )) => offer,
            }
        } else {
            None
        };
        let expires = offer.as_ref().map_or(cutoff, |offer| offer.cutoff);
        let always = offer.map(|offer| offer.always);
        let everywhere = always
            .as_ref()
            .and_then(|always| always.everywhere.as_ref());
        let choice = everywhere.map(|everywhere| everywhere.choice.clone());
        let (decision, expires) = card::file(
            route,
            card,
            card::Preview {
                review_id: review.id().to_owned(),
                text: preview,
                always,
            },
            expires,
            Arc::clone(&context.guard),
        )?;
        let (grant, registered) =
            wait_for_decision(context, review, stop, decision, expires).await?;
        if let card::Grant::Always(containers) = grant {
            // The rule path checks Mail before saving or using the choice. If
            // the device already signed it, that path also reports the retained rule.
            return Ok(Approval::Save(rule::Answer {
                signed: containers.map(|containers| rule::Signed { containers, choice }),
                applied: registered,
            }));
        }
        tokio::select! {
            biased;
            _ = &mut *stop => return Err(stopped(context)),
            _ = review.withdrawn() => return Err(Refusal::new("withdrawn")),
            checked = context.guard.prepare_mail_command(expires, true, false) =>
                checked.map_err(super::authority::grant_refusal)?,
        }
        tokio::select! {
            biased;
            _ = stop => Err(stopped(context)),
            result = self.management.abilities.email_rules.approve(review, cutoff) => result.map_err(rule_refusal),
        }?;
        let _ = registered.send(());
        Ok(Approval::Granted)
    }
}

/// What the person decides about.
struct Shown<'a> {
    draft: &'a MailDraft,
    sender: &'a Sender,
    card: Card,
}

async fn wait_for_decision(
    context: &Context,
    review: &mut Review,
    stop: &mut oneshot::Receiver<()>,
    decision: oneshot::Receiver<Result<card::Granted, Refusal>>,
    expires: Instant,
) -> Result<card::Granted, Refusal> {
    tokio::select! {
        biased;
        _ = stop => Err(stopped(context)),
        _ = review.withdrawn() => Err(Refusal::new("withdrawn")),
        _ = tokio::time::sleep_until(expires) => Err(Refusal::new("expired")),
        reason = context.guard.wait_for_refusal() => {
            Err(context.check_running().err().unwrap_or_else(|| super::authority::grant_refusal(reason)))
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
    if let RuleRefusal::SharedUnavailable(why) = reason {
        return Refusal {
            told: Some(why),
            ..Refusal::new("rules_unavailable")
        };
    }
    Refusal::new(match reason {
        RuleRefusal::Blocked => "blocked_by_rule",
        RuleRefusal::DeviceUnavailable => "consent_unavailable",
        RuleRefusal::RulesUnavailable | RuleRefusal::SharedUnavailable(_) => "rules_unavailable",
        RuleRefusal::Withdrawn => "withdrawn",
        RuleRefusal::Expired => "expired",
    })
}

pub(super) fn reserve<A: Adapter, K: Kind>(recipients: usize) -> Duration {
    // The fields are sender, subject and one per recipient. Both read-backs,
    // the last look at the message's signature and the account read before the
    // commit may use their full event budgets.
    let fields = A::EVENT_TIMEOUT * (2 + recipients as u32);
    LONGEST_CHECK // of Mail's worker threads
        + CLEAN_UP_TIMEOUT
        + A::MAKE_TIMEOUT
        + fields.min(FIELDS_TIMEOUT)
        + TEXT_TIMEOUT
        + A::READ_BACK_TIMEOUT * 2
        + A::EVENT_TIMEOUT // the message's signature
        + A::ACCOUNTS_TIMEOUT
        + A::EVENT_TIMEOUT // the Save before the commit
        + K::OWN_EVENTS_TIMEOUT
        + Work::<A, K>::COMMIT_RESERVE
}

/// A card that offers to save a rule leaves time to read the accounts once
/// more before the save. Only a card for one recipient offers it.
fn rule_reserve<A: Adapter, K: Kind>() -> Duration {
    reserve::<A, K>(1) + A::ACCOUNTS_TIMEOUT
}

pub(super) async fn run<R: Request, A: Adapter>(
    context: Context,
    request: R,
    adapter: A,
) -> Outcome {
    let restarts = Arc::clone(&context.restarts);
    let refused = |outcome| match at_the_end(outcome, &restarts) {
        Outcome::MailRefused(refusal) => Outcome::MailRefused(R::Kind::refused(refusal)),
        outcome => outcome,
    };
    match prepare_and_send(context, request, adapter).await {
        Outcome::AfterRestart(outcome) => Outcome::AfterRestart(Box::new(refused(*outcome))),
        outcome => refused(outcome),
    }
}

async fn prepare_and_send<R: Request, A: Adapter>(
    context: Context,
    request: R,
    adapter: A,
) -> Outcome {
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
    let prepared = tokio::select! {
        biased;
        _ = &mut stop => Err(stopped(&context)),
        prepared = async {
            wait_for_running::<A, R::Kind>(&context, deadline).await?;
            request.prepare(&context).await
        } => prepared,
    };
    let (draft, kind) = match prepared {
        Ok(prepared) => prepared,
        Err(refusal) => return Outcome::MailRefused(refusal),
    };
    let prepare_context = Arc::clone(&context);
    let temporary = Arc::clone(&context.temporary);
    let mut work = Work::of_kind(kind, adapter, draft, Command::Send, deadline, temporary);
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
        evaluated = services.evaluate::<R::Kind>(&work.draft, &sender, work.commit_cutoff()) => evaluated,
    };
    let mut evaluation = match evaluated {
        Ok(evaluation) if matches!(evaluation.path, Path::Blocked) => {
            return Outcome::MailRefused(Refusal::new("blocked_by_rule"));
        }
        Ok(evaluation) => evaluation,
        Err(refusal) => return Outcome::MailRefused(refusal),
    };
    let added = if R::Kind::ADDS_RECIPIENTS {
        work.draft.to().len()
    } else {
        0
    };
    // Looking again at what the email depends on takes time of its own, twice.
    let mut looks = R::Kind::LOOK_AGAIN_TIMEOUT * 2;
    if work.restart_expected {
        looks += LONGEST_RESTART;
    }
    let answer_by = |reserve| {
        (!work.budget.available(reserve).is_zero())
            .then(|| work.budget.cutoff(reserve).checked_sub(looks))
            .flatten()
    };
    let answer_by = AnswerBy {
        send: answer_by(reserve::<A, R::Kind>(added)),
        rule: R::Kind::ALLOWS_COUNT
            .then(|| answer_by(rule_reserve::<A, R::Kind>()))
            .flatten(),
    };
    let approved = services
        .approve(
            Shown {
                draft: &work.draft,
                sender: &sender,
                card: work.kind.card(),
            },
            &mut evaluation,
            &context,
            &mut stop,
            &answer_by,
        )
        .await;
    let outcome = match approved {
        Ok(approval) => {
            construct_and_send(
                &context,
                services,
                work,
                sender,
                &mut evaluation,
                approval,
                &mut stop,
            )
            .await
        }
        Err(refusal) => Outcome::MailRefused(refusal),
    };
    let review = match &evaluation.path {
        Path::Review(review) => Some(review),
        _ => evaluation.answered.as_ref(),
    };
    if let Some(review) = review {
        if services
            .management
            .abilities
            .email_rules
            .remove_review(review)
            .await
        {
            context.terminal.rule_save().taken_back();
        }
    }
    outcome
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn production_event_reserve_leaves_budget_for_a_full_size_review() {
    use super::{native::Native, NewEmail, ADAPTER_BUDGET};
    // The look at Mail's worker threads and the account read before filing, and
    // everything after approval, must fit in the budget.
    let before = LONGEST_CHECK + Native::ACCOUNTS_TIMEOUT;
    assert!(before + reserve::<Native, NewEmail>(50) < ADAPTER_BUDGET);
    assert!(before + rule_reserve::<Native, NewEmail>() < ADAPTER_BUDGET);
    #[cfg(mail_address_reviewed)]
    {
        use super::reply::Reply;
        assert!(before + reserve::<Native, Reply>(0) < Work::<Native, Reply>::BUDGET);
    }
}

/// What became of one try to make the message.
enum Made<A: Adapter, K: Kind> {
    /// Its accounts were read again, unless something went wrong.
    Tried(Box<Work<A, K>>, Result<Vec<Account>, Refusal>),
    /// Mail is at its limit and nothing was made. The approval still stands.
    AtTheLimit(Box<Work<A, K>>, Approval),
    Ended(Outcome),
}

async fn make<A: Adapter, K: Kind>(
    context: &Arc<Context>,
    services: &Services,
    mut work: Box<Work<A, K>>,
    sender: &Sender,
    evaluation: &mut Evaluation,
    approval: Approval,
    stop: &mut oneshot::Receiver<()>,
) -> Made<A, K> {
    let cutoff = work.commit_cutoff();
    let looked = tokio::select! {
        biased;
        _ = &mut *stop => Err(stopped(context)),
        looked = work.kind.look_again(cutoff) => looked,
    };
    if let Err(why) = looked {
        let refusal = approval.without_the_email(context, services, why).await;
        return Made::Ended(work.give_up(refusal));
    }
    let prepare_context = Arc::clone(context);
    let make_cutoff = work.make_cutoff();
    let (request, save) = match approval {
        Approval::Granted => (None, None),
        Approval::Save(answer) => {
            let (request, save) = rule::steps(work.draft.to(), sender, answer);
            (Some(request), Some(save))
        }
    };
    let sender = sender.clone();
    let wait = Arc::new(super::TextWait::default());
    let worker_wait = Arc::clone(&wait);
    let worker = spawn_blocking(move || {
        let accounts = work.construct(
            &prepare_context,
            &sender,
            &worker_wait,
            |work| match request {
                Some(request) => request.wait(work),
                None => work.check_can_make(),
            },
        );
        (work, accounts)
    });
    let saved = match save {
        Some(save) => {
            save.run(context, services, evaluation, make_cutoff, &wait)
                .await
        }
        None => rule::Saved::NotAsked,
    };
    match (worker.await, saved) {
        // The worker made nothing: it goes on only once the rule is saved.
        (Ok((work, _)), rule::Saved::Refused(refusal)) => Made::Ended(work.give_up(refusal)),
        (Ok((work, accounts)), saved) => {
            let at_the_limit = !work.make_issued
                && matches!(&accounts, Err(refusal) if refusal.code == RESTART_NEEDED);
            let approval = match saved {
                rule::Saved::NotReached(answer) => Approval::Save(answer),
                _ => Approval::Granted,
            };
            if at_the_limit {
                return Made::AtTheLimit(work, approval);
            }
            let accounts = match accounts {
                Err(why) => Err(approval.without_the_email(context, services, why).await),
                read => read,
            };
            Made::Tried(work, accounts)
        }
        (Err(_), rule::Saved::NotReached(answer)) => {
            // The worker had to wait for the save, so it can't have made anything.
            let why = Refusal::new("mail_failed");
            let unsaved = |_| Refusal::new("rule_not_saved");
            let refusal = answer.without_the_email(context, services, why, unsaved);
            Made::Ended(Outcome::MailRefused(refusal.await))
        }
        (Err(_), rule::Saved::Refused(refusal)) => Made::Ended(Outcome::MailRefused(refusal)),
        // The blocking worker owned the message. A JoinError cannot establish
        // that Make was never issued.
        (Err(_), rule::Saved::NotAsked | rule::Saved::Done) => Made::Ended(Outcome::MailRefused(
            Refusal::possible_residual(Command::Send),
        )),
    }
}

/// How long the last check of an email may take before Mail is asked to quit for
/// it.
pub(super) const ASKED_BEFORE_QUIT: Duration = Duration::from_secs(2);

/// The email is allowed. If Mail has to be restarted first, that happens here,
/// once for each call.
async fn construct_and_send<A: Adapter, K: Kind>(
    context: &Arc<Context>,
    services: &Services,
    work: Work<A, K>,
    sender: Sender,
    evaluation: &mut Evaluation,
    approval: Approval,
    stop: &mut oneshot::Receiver<()>,
) -> Outcome {
    let work = Box::new(work);
    let made = make(context, services, work, &sender, evaluation, approval, stop).await;
    let (mut work, approval) = match made {
        Made::Ended(outcome) => return outcome,
        Made::Tried(work, accounts) => {
            return send_made(context, services, *work, sender, evaluation, accounts, stop).await;
        }
        Made::AtTheLimit(work, approval) => (work, approval),
    };
    let restarted = tokio::select! {
        biased;
        _ = &mut *stop => Err(stopped(context)),
        restarted = async {
            // The person may have taken it back while the card was open or the
            // call waited for its turn. Then Mail isn't closed for it.
            let cutoff = work.commit_cutoff();
            context.prepare_mail(cutoff, true, false).await?;
            services.still_allowed(context, &work.draft, &sender, evaluation, cutoff).await?;
            let sender = &sender;
            let evaluation = &*evaluation;
            work.restart_mail(context, |draft, question, until| async move {
                // Mail and all its commands wait for this answer.
                let cutoff = cutoff.min(until).min(Instant::now() + ASKED_BEFORE_QUIT);
                services.still_allowed(context, draft, sender, evaluation, cutoff).await?;
                let context = Arc::clone(context);
                spawn_blocking(move || context.answer_restart(cutoff, question)).await.map_err(|_| Refusal::new("internal_error"))?
            }).await?;
            let cutoff = work.commit_cutoff();
            context.prepare_mail(cutoff, false, false).await?;
            services.still_allowed(context, &work.draft, sender, evaluation, cutoff).await
        } => restarted,
    };
    if let Err(why) = restarted {
        let refusal = approval.without_the_email(context, services, why).await;
        return work.give_up(refusal);
    }
    let made = make(context, services, work, &sender, evaluation, approval, stop).await;
    let outcome = match made {
        Made::Ended(outcome) => outcome,
        Made::Tried(work, accounts) => {
            send_made(context, services, *work, sender, evaluation, accounts, stop).await
        }
        Made::AtTheLimit(work, approval) => {
            let why = Refusal::restart_needed();
            let refusal = approval.without_the_email(context, services, why).await;
            work.give_up(refusal)
        }
    };
    Outcome::AfterRestart(Box::new(outcome))
}

/// Check everything once more and send the finished message.
async fn send_made<A: Adapter, K: Kind>(
    context: &Arc<Context>,
    services: &Services,
    mut work: Work<A, K>,
    sender: Sender,
    evaluation: &Evaluation,
    accounts: Result<Vec<Account>, Refusal>,
    stop: &mut oneshot::Receiver<()>,
) -> Outcome {
    let cutoff = work.commit_cutoff();
    let approved = tokio::select! {
        biased;
        _ = &mut *stop => Err(stopped(context)),
        approved = async {
            sender.check(&accounts?)?;
            context.prepare_mail(cutoff, false, false).await?;
            let (rules, current_self) = services.lock_rules(context, cutoff).await?;
            rules.authorize(
                services.scope(&sender, &work.draft),
                evaluation,
                current_self.as_ref(),
                &services.management.agent_grants().revoke_drain,
            ).map_err(rule_refusal)
        } => approved,
    };
    let marked_rules = match approved {
        Ok(rules) => rules,
        Err(refusal) => return work.give_up(refusal),
    };
    // Mail saves open messages every 30 seconds, and an email sent just before
    // that leaves a draft of itself. A saved one doesn't. The Save changes
    // nothing for the recipient, so a withdrawal doesn't wait for it, and the
    // rules lock is released meanwhile. Everything is checked again below.
    let save_context = Arc::clone(context);
    let saved = spawn_blocking(move || {
        let saved = work.save_before_send(&save_context);
        (work, saved)
    });
    let saved = match saved.await {
        Ok((returned, saved)) => {
            work = returned;
            saved
        }
        Err(_) => return Outcome::MailRefused(Refusal::possible_residual(Command::Send)),
    };
    let cutoff = work.commit_cutoff();
    // Both read-backs compare the same immutable draft and sender the card
    // showed. The reply to the card supplies only the decision, not content.
    let mark = tokio::select! {
        biased;
        _ = stop => Err(stopped(context)),
        marked = async {
            saved?;
            work.kind.look_again(cutoff).await?;
            let (rules, current_self) = services.lock_rules(context, cutoff).await?;
            rules.authorize_issue(
                services.scope(&sender, &work.draft),
                &marked_rules,
                current_self.as_ref(),
            ).map_err(rule_refusal)?;
            let drain = &services.management.agent_grants().revoke_drain;
            let mark = context.commit.claim_and_mark(context, cutoff, || {
                // Revocation delivery from another device can start draining
                // during the desk check, even with the rule lock held.
                if marked_rules.covered() && !drain.ready() {
                    return Err(Refusal::new("withdrawn"));
                }
                Ok(())
            }).await;
            drop(rules);
            mark
        } => marked,
    };
    let authorized = match mark {
        Ok(mark) => mark.recheck_grants(context, cutoff).await,
        Err(refusal) => Err(refusal),
    };
    let mark = match authorized {
        Ok(mark) => mark,
        Err(refusal) => return work.give_up(refusal),
    };
    // This also keeps the agent's call counted as running until the native
    // work ends, even if the call itself has already answered `uncertain`.
    let send_context = Arc::clone(context);
    let worker = spawn_blocking(move || {
        let services = send_context.send.as_ref().expect("send services");
        work.send(&send_context, &sender, mark, &marked_rules, services)
    });
    let result = tokio::select! {
        biased;
        _ = context.handoff.unknown() => return Outcome::SendUncertain,
        result = worker => result,
    };
    match result {
        _ if context.handoff.is_unknown() => Outcome::SendUncertain,
        Ok(outcome) => outcome,
        Err(_) if context.terminal.witness().committed() => Outcome::SendUncertain,
        Err(_) => Outcome::MailRefused(Refusal::possible_residual(Command::Send)),
    }
}

impl<A: Adapter, K: Kind> Work<A, K> {
    fn save_before_send(&mut self, context: &Context) -> Result<(), Refusal> {
        tokio::runtime::Handle::current().block_on(context.prepare_mail(
            self.commit_cutoff(),
            false,
            false,
        ))?;
        context.check_local_before(self.commit_cutoff())?;
        self.issue_save_before_send()?;
        let left = self.time_to_check_saved();
        let cutoff = self.commit_cutoff().min(Instant::now() + left);
        self.kind.check_saved(
            &mut self.adapter,
            self.message.as_mut().expect("constructed message"),
            &mut self.budget,
            left,
            &self.draft,
            &|| context.check_question(cutoff, false),
        )
    }

    /// The time that everything after this check doesn't need.
    fn time_to_check_saved(&self) -> Duration {
        let after = A::READ_BACK_TIMEOUT + A::EVENT_TIMEOUT + Self::COMMIT_RESERVE;
        // Looking again at what the email depends on takes no event time of the
        // command, but it takes time.
        let end = self.budget.cutoff(after + K::LOOK_AGAIN_TIMEOUT);
        self.budget
            .available(after)
            .min(end.saturating_duration_since(Instant::now()))
    }

    /// The caller has checked that the message may still be written.
    pub(super) fn issue_save_before_send(&mut self) -> Result<(), Refusal> {
        let target = self.message.as_mut().expect("constructed message");
        self.budget
            .event(|time| self.adapter.save_before_send(time, target))
            .map_err(|error| self.adapter.refusal(self.budget.deadline, error))
    }

    fn send(
        mut self,
        context: &Context,
        sender: &Sender,
        mark: AuthorizedCommit,
        marked_rules: &MarkedRules,
        services: &Services,
    ) -> Outcome {
        if let Err(refusal) = self.check_before_commit(Some(context), sender) {
            return self.give_up(refusal);
        }
        let cutoff = self.commit_cutoff();
        let authority = tokio::runtime::Handle::current().block_on(async {
            let issue = mark.prepare_issue(cutoff).await?;
            let rules = Store::lock_issue_rules(
                &services.management,
                |management| &management.abilities.email_rules,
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
            Ok::<_, Refusal>((rules, issue, handoff))
        });
        let (rules, issue, scope) = match authority {
            Ok(authorized) => authorized,
            Err(refusal) => return self.give_up(refusal),
        };
        // The rules stay locked meanwhile, and the grant is checked once more
        // at the issue.
        if let Err(refusal) = self.kind.note_leaving() {
            return self.give_up(refusal);
        }
        if Instant::now() >= cutoff {
            self.kind.never_left();
            return self.give_up(Refusal::new("expired"));
        }
        let drain = &services.management.agent_grants().revoke_drain;
        let mut begun = None;
        let mut reserved = None;
        let mut refused = None;
        let target = self.message.as_mut().expect("constructed message");
        let result = self.budget.event(|time| {
            let deadline = time.deadline;
            let wait = Self::permissions_wait(time);
            let begun = &mut begun;
            let reserved = &mut reserved;
            let refused = &mut refused;
            self.adapter.send(time, target, move || {
                Ok(move || {
                    // Only once the permissions are held: a call that holds them
                    // reads the drain as well and could wait for this one.
                    let ready = || {
                        let ready = marked_rules.covered().then(|| {
                            drain
                                .hold_ready_for_mail()
                                .ok_or_else(|| Refusal::new("withdrawn"))
                        });
                        ready.transpose()
                    };
                    let result = issue.issue(deadline, wait, Some(scope), ready);
                    drop(rules);
                    let (handoff, action, reservation) = result.map_err(|why| {
                        let code = why.code;
                        *refused = Some(why);
                        MailError::IssueRefused(code)
                    })?;
                    *begun = Some(action);
                    *reserved = reservation;
                    Ok(handoff)
                })
            })
        });
        let Some(begun) = begun else {
            self.kind.never_left();
            return self.give_up(
                refused.unwrap_or_else(|| result.err().unwrap_or(MailError::Failed).refusal()),
            );
        };
        if !result.is_err_and(|error| !error.may_have_arrived()) {
            services
                .management
                .abilities
                .email_rules
                .restarts
                .mail_took_an_email();
        }
        let outcome = match result {
            Ok(true) => self.with_copy(Outcome::Sent, sender),
            _ => Outcome::SendUncertain,
        };
        context.native_returned(reserved);
        begun.end(cerebellum_core::activity::Code::new(outcome.code()));
        outcome
    }
}
