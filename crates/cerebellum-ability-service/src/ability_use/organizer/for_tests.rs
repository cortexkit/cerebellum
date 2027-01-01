use super::{approval, replies, Admitted, ExpectedResult, Inspection};
use crate::ability_use::host_command::Outcome;
use cerebellum_ability::changes::Operation;

pub use super::reads::Reads;
pub use crate::ability_helper::change_turn::ApplyOutcome;

pub struct HeldTurn {
    _turn: crate::ability_helper::change_turn::ChangeTurn,
}

pub async fn hold_turn(
    turns: &std::sync::Arc<crate::ability_helper::change_turn::ChangeTurns>,
    end: tokio::time::Instant,
    call: &dyn crate::ability::call::AbilityCall,
) -> Option<HeldTurn> {
    let deadline = crate::ability_helper::change_turn::ChangeDeadline::new(end);
    turns
        .take(deadline, call)
        .await
        .ok()
        .map(|turn| HeldTurn { _turn: turn })
}

pub struct Approved(approval::Approved);

impl Approved {
    pub fn committed(&self) -> bool {
        self.0.admission().terminal.witness().committed()
    }

    pub fn refused(self, code: &'static str) -> Outcome {
        self.0.refused(replies::Refusal::new(code))
    }

    pub fn finalize(self, inspection: Box<Inspection>) -> Result<Finalized, replies::Refusal> {
        self.0.finalize(inspection).map(Finalized)
    }
}

pub async fn ask(admitted: Admitted) -> Result<Approved, replies::Refusal> {
    admitted.ask().await.map(Approved)
}

impl Admitted {
    pub fn decision_for_test(&self) -> &super::Decision {
        &self.decision
    }

    pub fn needs_read_for_test(&self) -> bool {
        self.read.is_some()
    }

    pub fn record_saved_for_test(&self, place: &str, outcome: &ApplyOutcome) {
        self.admission.reads.record_saved(place, outcome);
    }

    pub fn withdrawn_for_test(&self) -> bool {
        self.admission.permission.is_withdrawn()
    }

    pub fn hand_over_for_test(
        self,
        store: &crate::ability_grants::organizer::fixture::Store,
    ) -> bool {
        store.hand_over_permission(self.admission.permission)
    }

    pub fn mark_committed_for_test(&self) {
        self.admission.terminal.witness().mark_committed();
    }

    pub fn expected_for_test(&self) -> &ExpectedResult {
        &self.expected
    }

    pub fn preview_text_for_test(self) -> Option<String> {
        self.preview.map(|preview| preview.text)
    }
}

pub struct Finalized(approval::Finalized);

impl Finalized {
    pub fn refused(self, code: &'static str) -> Outcome {
        self.0.completion.refused(replies::Refusal::new(code))
    }

    pub fn inspection(&self) -> &Inspection {
        &self.0.inspection
    }

    pub fn expected(&self) -> &ExpectedResult {
        &self.0.expected
    }

    pub fn committed(&self) -> bool {
        self.0.admission.terminal.witness().committed()
    }

    pub fn by_rule(&self) -> bool {
        self.0.by_rule
    }

    pub async fn apply(self, run: impl FnOnce() -> ApplyOutcome) -> Outcome {
        self.0.apply_for_test(run).await
    }
}

pub fn applied(operation: Operation, outcome: ApplyOutcome) -> Outcome {
    replies::applied(operation, outcome, replies::StandingApproval::AsAnswered)
}

pub fn kept_change(
    store: &crate::ability_grants::AbilityGrants,
    agent: &str,
    ability: &str,
) -> Option<crate::ability_use::KeptGrant> {
    let row = store.snapshot(agent, ability).ok()?.row?;
    let permission = store
        .begin_change(agent, ability, &row.reach, row.acts_allowed, || true)
        .ok()?;
    Some(crate::ability_use::KeptGrant::for_change(
        ability.to_owned(),
        &permission,
    ))
}

pub fn organizer_card() -> (serde_json::Value, serde_json::Value) {
    let filing = approval::params(
        Operation::RemindersComplete,
        "reminders.complete",
        true,
        "review",
        crate::organizer_wording::preview::for_tests::reminder_sample(),
    )
    .unwrap();
    (filing.params, filing.words.unwrap())
}
