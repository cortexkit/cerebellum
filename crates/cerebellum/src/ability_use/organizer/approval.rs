//! From an admitted change to its result: the card and its answer, the final
//! check against fresh facts, and the standing approval that an answer can add.
//!
//! Each step consumes the one before, so nothing can be asked, checked or
//! saved twice. A standing approval is saved only by [`Completion::applied`],
//! and only for a change that was made. Every way out after an answer that
//! included one says when it wasn't saved.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

use cerebellum_ability::{
    changes::{
        self,
        approval::{
            CardAnswer, Choice, Decision, FinalContext, InvocationState, Outcome as Verdict,
            Pending, RuleKey, RuleLookup, SaveExpectation,
        },
        target::KnownBool,
        Operation,
    },
    helper_server::pim_changes::{ExpectedResult, Inspection},
    label::clean_label,
};
use serde_json::{json, Value};
use tokio::{sync::oneshot, time::Instant};

use super::{
    reads::Reads,
    refused_by_policy,
    replies::{applied, StandingApproval},
    rule_rows, Admission, Admitted, ChangeRow, Moment, Refusal,
};
use crate::{
    ability_changes::{image::Labels, store::mutations::RuleSaveError, SaveError},
    ability_helper::change_turn::ApplyOutcome,
    ability_use::host_command::{
        preview_card::{self, Filing},
        Outcome,
    },
    management::ManagementPlane,
    organizer_wording::{card, preview},
    TerminalArbiter,
};

const ONCE: &str = "once";
const ALWAYS: &str = "always";
const DECLINE: &str = "deny";

impl Admitted {
    /// Ask the person, unless a standing rule allows the change. No turn and no
    /// lock may be held here, so that an open card holds up nothing else.
    ///
    /// The card must be the last thing that can fail for a reason known before
    /// it, so check the size of the complete `apply` first.
    pub(crate) async fn ask(mut self) -> Result<Approved, Refusal> {
        let (operation, always) = match &self.decision {
            Decision::AskOnce {
                pending,
                always_offerable,
            } => (
                pending.change().operation(),
                // The choice names the place only by its name and account.
                *always_offerable && name_is_unique(&self.inspection),
            ),
            Decision::AllowedByStandingRule { .. } => {
                return Ok(Approved {
                    admitted: self,
                    choice: None,
                });
            }
            Decision::Refuse(_) => return Err(Refusal::new("internal_error")),
        };
        let text = self.preview.take().ok_or(Refusal::new("internal_error"))?;
        let choice = self.admission.ask(operation, always, text).await?;
        Ok(Approved {
            admitted: self,
            choice: Some(choice),
        })
    }
}

fn name_is_unique(inspection: &Inspection) -> bool {
    inspection.place.name_unique == KnownBool::Yes
}

impl Admission {
    async fn ask(
        &self,
        operation: Operation,
        always: bool,
        text: String,
    ) -> Result<Choice, Refusal> {
        let (signal, mut stop) = oneshot::channel();
        if !self.terminal.publish_or_close(Box::new(move || {
            let _ = signal.send(());
        })) {
            return Err(self.stopped());
        }
        let live = self
            .live
            .as_ref()
            .ok_or(Refusal::new("consent_unavailable"))?;
        let cutoff = self.deadline.last_start();
        let open = async {
            preview_card::open(&self.desk, live)
                .await
                .map_err(Refusal::new)
        };
        let route = self.unless_ended(&mut stop, cutoff, open).await?;
        let always = always
            && route
                .features()
                .is_some_and(|features| features.option_presence);
        let review_id = random_review_id()?;
        let filing = Filing {
            params: params(operation, &self.action, always, &review_id, text)?,
            check_digest: true,
        };
        let _ = self.review_id.set(review_id);
        let (decision, expires) =
            preview_card::file(route, filing, cutoff).map_err(Refusal::new)?;
        let answer = async {
            decision
                .await
                .unwrap_or(Err("consent_unavailable"))
                .map_err(Refusal::new)
        };
        let answer = self.unless_ended(&mut stop, expires, answer).await?;
        // The card checked the choice and any presence requirement on it.
        let choice = match answer.choice.as_str() {
            ONCE => Choice::Once,
            ALWAYS if always => {
                self.gave_approval.store(true, Ordering::Release);
                Choice::Always
            }
            _ => return Err(Refusal::new("consent_unavailable")),
        };
        let _ = answer.accepted.send(());
        Ok(choice)
    }

    /// Run `work` until the call stops, the permission ends or time is up.
    async fn unless_ended<T>(
        &self,
        stop: &mut oneshot::Receiver<()>,
        until: Instant,
        work: impl std::future::Future<Output = Result<T, Refusal>>,
    ) -> Result<T, Refusal> {
        use crate::ability_grants::GuardRefusal;
        tokio::select! {
            biased;
            _ = stop => Err(self.stopped()),
            _ = self.attempt.withdrawn() => Err(Refusal::new("withdrawn")),
            _ = tokio::time::sleep_until(until) => Err(Refusal::new("expired")),
            reason = self.guard.wait_for_refusal() => {
                Err(Refusal::new(self.stop_code().unwrap_or(match reason {
                    GuardRefusal::Deadline => "expired",
                    _ => "withdrawn",
                })))
            }
            done = work => done,
        }
    }

    pub(super) fn stopped(&self) -> Refusal {
        Refusal::new(self.stop_code().unwrap_or("cancelled"))
    }

    pub(super) fn stop_code(&self) -> Option<&'static str> {
        use crate::TerminalCause;
        match self.terminal.stop_cause() {
            Some(TerminalCause::Deadline) => Some("expired"),
            Some(TerminalCause::RouteClosed) => Some("withdrawn"),
            Some(_) => Some("cancelled"),
            None => self
                .cancel
                .as_ref()
                .is_some_and(crate::CancelHandle::is_cancelled)
                .then_some("cancelled"),
        }
    }
}

fn random_review_id() -> Result<String, Refusal> {
    let mut random = [0; 16];
    getrandom::getrandom(&mut random).map_err(|_| Refusal::new("internal_error"))?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The card. Approvals stores all of it except `transient_preview`, so only
/// that may say anything about the item or its place.
fn params(
    operation: Operation,
    action: &str,
    always: bool,
    review_id: &str,
    mut text: String,
) -> Result<Value, Refusal> {
    let words = card::words(operation).ok_or(Refusal::new("internal_error"))?;
    let mut options = vec![
        json!({"id": ONCE, "label": card::ALLOW_ONCE, "effect": "grant", "once": true}),
        json!({"id": DECLINE, "label": card::DECLINE, "effect": "decline"}),
    ];
    if always {
        options.insert(
            1,
            json!({"id": ALWAYS, "label": words.always, "effect": "grant", "require_presence": true}),
        );
        text = preview::with_standing_approval(text, &words.about_always)
            .ok_or(Refusal::new("preview_too_large"))?;
    }
    Ok(json!({
        "kind": "consent",
        "title": words.title,
        "prompt": words.question,
        "target": {"kind": "app", "label": words.app},
        "scope": {"operation": action},
        "options": options,
        "default": DECLINE, "on_expiry": "deny", "urgency": "high",
        "material_damage": true, "late_execution": "notify_only",
        "requester_ref": review_id,
        "transient_preview": {"label": card::PREVIEW, "complete": true, "text": text},
    }))
}

#[cfg(test)]
#[test]
fn the_standing_approval_paragraph_counts_toward_the_preview_limit() {
    let paragraph = "\n\n“Always allow” also approves this change. This Fonso can then go on marking reminders as done in this list without asking, until you remove that in Permissions.";
    let zone = "\n\nTime zone: Europe/Berlin";
    let limit = 81_920;
    let base = format!("{}{zone}", "x".repeat(limit - zone.len() - paragraph.len()));
    let card = |always, text| {
        params(
            Operation::RemindersComplete,
            "reminders.complete",
            always,
            "review",
            text,
        )
    };

    let filed = card(true, base.clone()).unwrap();
    assert_eq!(
        filed["transient_preview"]["text"],
        format!("{base}{paragraph}")
    );

    let over = format!("x{base}");
    assert_eq!(
        card(true, over.clone()).unwrap_err().code(),
        "preview_too_large"
    );
    let once = card(false, over.clone()).unwrap();
    assert_eq!(once["transient_preview"]["text"], over);
}

/// A change that the person or a standing rule allowed. It is still no
/// permission to save.
pub(crate) struct Approved {
    admitted: Admitted,
    /// `None` when a standing rule allows the change.
    choice: Option<Choice>,
}

impl Approved {
    pub(crate) fn admission(&self) -> &Admission {
        &self.admitted.admission
    }

    /// The change ends here, before the final check. Nothing was sent.
    pub(crate) fn refused(self, refusal: Refusal) -> Outcome {
        Outcome::ChangeRefused(self.mark(refusal))
    }

    fn mark(&self, refusal: Refusal) -> Refusal {
        lost_with(self.choice == Some(Choice::Always), refusal)
    }

    /// The final check by the approval policy. `fresh` is the inspection made
    /// in the session that will send the `apply`.
    ///
    /// It takes the store locks only while it runs. The commit has to lock them
    /// again and check the attempt once more before it hands the change over.
    pub(crate) fn finalize(self, fresh: Box<Inspection>) -> Result<Finalized, Refusal> {
        let always = self.choice == Some(Choice::Always);
        self.check(fresh)
            .map_err(|refusal| lost_with(always, refusal))
    }

    fn check(self, fresh: Box<Inspection>) -> Result<Finalized, Refusal> {
        let Self { admitted, choice } = self;
        let Admitted {
            admission,
            decision,
            inspection: approved,
            expected,
            read,
            attempt_id,
            clock,
            ..
        } = admitted;
        let pending = match decision {
            Decision::AskOnce { pending, .. } | Decision::AllowedByStandingRule { pending } => {
                pending
            }
            Decision::Refuse(_) => return Err(Refusal::new("internal_error")),
        };
        if let Some(code) = admission.stop_code() {
            return Err(Refusal::new(code));
        }
        let operation = pending.change().operation();
        let place = pending.change().place().to_owned();
        // Decode the input that will be sent, so that it is what was approved.
        let candidate = serde_json::to_vec(&admission.input)
            .ok()
            .and_then(|input| {
                changes::decode(&admission.grant.ability, &admission.action, &input).ok()
            })
            .ok_or(Refusal::new("internal_error"))?;
        let facts = admission.facts(candidate.ability(), &fresh, read.as_ref())?;
        let context = FinalContext {
            invocation_id: admission.invocation.clone(),
            attempt_id: attempt_id.clone(),
            deadline: clock.at(admission.deadline.last_start()),
            state: InvocationState::Live,
        };
        let verdict = admission.while_permitted(|changes, grant| {
            let rules = changes
                .live_rules(grant, &facts.caller.computer)
                .map_err(|_| Refusal::new("changes_unavailable"))?;
            let rows = rule_rows(&rules);
            let (rows, now) = (RuleLookup::Readable(&rows), clock.at(Instant::now()));
            Ok(decide_finally(
                pending, &candidate, &facts, rows, &context, now, choice,
            ))
        })?;
        let save = match verdict {
            Verdict::Refuse(reason) => {
                let moment = Moment {
                    attempt_started: true,
                    card_shown: choice.is_some(),
                    // If the Fonso had read the item with part of it cut
                    // off, the change was refused before anybody was asked.
                    read_cut: false,
                };
                return Err(refused_by_policy(reason, &moment));
            }
            Verdict::Commit { .. } => None,
            // Another place now looks the same, so the person can't have said
            // which of the two the approval is for.
            Verdict::CommitAndSave { .. } if !name_is_unique(&fresh) => {
                return Err(Refusal::new("item_changed"));
            }
            Verdict::CommitAndSave { key, expect } => Some(RuleToSave {
                labels: labels(&fresh),
                key,
                expect,
            }),
        };
        // The policy compares ids and facts. The names aren't among them, but
        // the person decided by them.
        if shown_names(&approved) != shown_names(&fresh) {
            return Err(Refusal::new("item_changed"));
        }
        let completion = Completion {
            management: Arc::clone(&admission.management),
            terminal: Arc::clone(&admission.terminal),
            reads: admission.reads.clone(),
            row: Arc::clone(&admission.journal.change),
            operation,
            place,
            save,
            gave_approval: Arc::clone(&admission.gave_approval),
        };
        Ok(Finalized {
            admission,
            inspection: fresh,
            expected,
            by_rule: choice.is_none(),
            completion,
        })
    }
}

fn decide_finally(
    pending: Pending,
    candidate: &changes::Change,
    facts: &changes::target::TargetFacts,
    rows: RuleLookup<'_>,
    context: &FinalContext,
    now: u64,
    choice: Option<Choice>,
) -> Verdict {
    match choice {
        Some(choice) => {
            let answer = CardAnswer {
                attempt_id: context.attempt_id.clone(),
                choice,
            };
            pending.finalize_answer(candidate, facts, rows, context, now, &answer)
        }
        None => pending.finalize_standing(candidate, facts, rows, context, now),
    }
}

/// The names of the place, its account and the contact's other groups.
fn shown_names(inspection: &Inspection) -> (&str, &str, Vec<(&str, &str)>) {
    let place = &inspection.place;
    let mut groups: Vec<_> = inspection
        .other_groups
        .iter()
        .map(|group| (group.id.as_str(), group.name.as_str()))
        .collect();
    groups.sort_unstable();
    (place.name.as_str(), place.account.as_str(), groups)
}

/// The names that Permissions shows for the rule.
fn labels(inspection: &Inspection) -> Labels {
    let clean = |text: &str| clean_label(text).unwrap_or_default();
    Labels {
        place: clean(inspection.place.name.as_str()),
        account: clean(inspection.place.account.as_str()),
    }
}

fn lost_with(always: bool, refusal: Refusal) -> Refusal {
    if always {
        refusal.with_lost_approval()
    } else {
        refusal
    }
}

/// A change that passed the final check of the approval policy.
pub(crate) struct Finalized {
    /// Its attempt is the one to hand over.
    pub(crate) admission: Admission,
    /// The facts to send as approved. Only whether the place's name is unique
    /// can differ from what the card was made from.
    pub(crate) inspection: Box<Inspection>,
    pub(crate) expected: ExpectedResult,
    /// A standing rule allows the change, so revocations from other devices
    /// must be up to date when it is committed and handed over.
    pub(crate) by_rule: bool,
    pub(crate) completion: Completion,
}

/// How the call ends, whatever happens to the change from now on.
pub(crate) struct Completion {
    management: Arc<ManagementPlane>,
    terminal: Arc<TerminalArbiter>,
    reads: Reads,
    row: Arc<ChangeRow>,
    operation: Operation,
    place: String,
    /// Set when the person chose to always allow changes like this one.
    save: Option<RuleToSave>,
    gave_approval: Arc<AtomicBool>,
}

/// Bound to the opt-in the change started under. It is never saved under a
/// later one.
struct RuleToSave {
    key: RuleKey,
    expect: SaveExpectation,
    labels: Labels,
}

impl Completion {
    /// No byte of the `apply` was sent, so nothing was changed.
    pub(crate) fn refused(self, refusal: Refusal) -> Outcome {
        Outcome::ChangeRefused(lost_with(self.save.is_some(), refusal))
    }

    /// The `apply` was sent and ended this way. Call it with no store lock
    /// held. For a change that was made, this notes the new revision as read
    /// and saves the standing approval.
    pub(crate) fn applied(mut self, outcome: ApplyOutcome) -> Outcome {
        self.reads.record_saved(&self.place, &outcome);
        if let ApplyOutcome::Done { id, .. } = &outcome {
            self.row.saved(id);
        }
        let approval = match (self.save.take(), &outcome) {
            (None, _) => StandingApproval::AsAnswered,
            (Some(save), ApplyOutcome::Done { .. }) => self.save_rule(save),
            (Some(_), ApplyOutcome::Refused(_) | ApplyOutcome::Uncertain) => {
                StandingApproval::NotSaved
            }
        };
        applied(self.operation, outcome, approval)
    }

    fn save_rule(&self, save: RuleToSave) -> StandingApproval {
        let (Some(changes), Some(grants)) = (
            &self.management.ability_changes,
            &self.management.ability_grants,
        ) else {
            return StandingApproval::NotSaved;
        };
        // The change store is always locked before the grant store.
        let Ok(mut changes) = changes.load(|| !self.terminal.gate.stopped()) else {
            return StandingApproval::NotSaved;
        };
        let (agent, ability) = self.reads.grant();
        let Some(grant) = grants
            .snapshot(agent, ability)
            .ok()
            .and_then(|current| current.row)
        else {
            return StandingApproval::NotSaved;
        };
        let RuleToSave {
            key,
            expect,
            labels,
        } = save;
        // From here on the rule may be saved, so an answer for a worker that
        // failed must no longer say that it wasn't.
        self.gave_approval.store(false, Ordering::Release);
        let computer = key.caller().computer.clone();
        let now = crate::wall_clock_ms();
        match changes.save_rule(&grant, &computer, &key, expect, labels, now) {
            Ok(_) => StandingApproval::AsAnswered,
            // The interrupted write may have left the rule on the disk. Until
            // that is settled the store allows no changes at all.
            Err(RuleSaveError::Store(SaveError::Unconfirmed))
                if !changes.proves_rule_absent(&key) =>
            {
                StandingApproval::Unconfirmed
            }
            Err(_) => StandingApproval::NotSaved,
        }
    }
}
