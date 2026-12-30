//! Pure approval policy for a host-verified interactive Fonso. A decision to
//! show a card or use a standing rule is not permission to commit: the host
//! must finalize against fresh facts before any write.

use std::fmt;

use super::target::{
    self, Caller, GrantGeneration, Sharing, SharingBinding, TargetFacts, ValidatedTarget,
};
use super::{Ability, Change, Operation, Refuse};

/// Exact standing rule scope. It includes no item identity, item revision or change data.
#[derive(Clone, Eq, PartialEq)]
pub struct RuleKey {
    caller: Caller,
    ability: Ability,
    operation: Operation,
    place: String,
    generation: GrantGeneration,
    sharing: SharingBinding,
}

impl RuleKey {
    /// Reconstructs a key from a trusted rule row. Policy derives its own key
    /// independently rather than accepting one as the scope of a request.
    pub fn new(
        caller: Caller,
        ability: Ability,
        operation: Operation,
        place: String,
        generation: GrantGeneration,
        sharing: SharingBinding,
    ) -> Self {
        Self {
            caller,
            ability,
            operation,
            place,
            generation,
            sharing,
        }
    }

    pub fn caller(&self) -> &Caller {
        &self.caller
    }

    pub fn ability(&self) -> Ability {
        self.ability
    }

    pub fn operation(&self) -> Operation {
        self.operation
    }

    pub fn place(&self) -> &str {
        &self.place
    }

    pub fn generation(&self) -> GrantGeneration {
        self.generation
    }

    pub fn sharing(&self) -> &SharingBinding {
        &self.sharing
    }
}

impl fmt::Debug for RuleKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuleKey").finish_non_exhaustive()
    }
}

/// The supplier must never reuse a version for the same key after a row
/// changes, including when a deleted row is recreated.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct RuleVersion(pub u64);

pub struct RuleRow {
    pub key: RuleKey,
    pub rule_version: RuleVersion,
}

/// Trusted rule store snapshot. An unavailable store confers no authority.
pub enum RuleLookup<'a> {
    Unavailable,
    Readable(&'a [RuleRow]),
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ExactLookup {
    Unavailable,
    Absent,
    Present(RuleVersion),
}

impl RuleLookup<'_> {
    fn exact(&self, key: &RuleKey) -> Result<ExactLookup, Refuse> {
        let Self::Readable(rows) = self else {
            return Ok(ExactLookup::Unavailable);
        };
        let mut matches = rows.iter().filter(|row| row.key == *key);
        let Some(row) = matches.next() else {
            return Ok(ExactLookup::Absent);
        };
        if matches.next().is_some() {
            return Err(Refuse::Ambiguous);
        }
        Ok(ExactLookup::Present(row.rule_version))
    }

    fn require(self, key: &RuleKey, expected: ExactLookup) -> Result<(), Refuse> {
        if self.exact(key)? != expected {
            return Err(Refuse::LookupChanged);
        }
        Ok(())
    }
}

/// Trusted binding for one change. The host supplies a unique attempt id even
/// when an invocation repeats the exact same change.
pub struct Attempt {
    pub invocation_id: String,
    pub attempt_id: String,
    /// In ticks of the same host clock used for the final check's `now`.
    pub deadline: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InvocationState {
    Live,
    Cancelled,
    Stopped,
}

pub struct FinalContext {
    pub invocation_id: String,
    pub attempt_id: String,
    pub deadline: u64,
    pub state: InvocationState,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice {
    Once,
    Always,
    Decline,
}

/// The host supplies the answer from the card for this exact attempt.
pub struct CardAnswer {
    pub attempt_id: String,
    pub choice: Choice,
}

#[derive(Debug)]
pub enum Decision {
    AskOnce {
        pending: Pending,
        always_offerable: bool,
    },
    AllowedByStandingRule {
        pending: Pending,
    },
    Refuse(Refuse),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CardSharing {
    KnownShared,
    MayBeShared,
    KnownPrivate,
}

impl Decision {
    /// The exact key a verified answer to this decision's standing option can save.
    pub fn standing_offer_key(&self) -> Option<&RuleKey> {
        match self {
            Self::AskOnce {
                pending:
                    Pending {
                        mode: Mode::Prompted(Prompt::Absent(key)),
                        ..
                    },
                always_offerable: true,
            } => Some(key),
            _ => None,
        }
    }

    /// Sharing disclosure for the change card, including a change covered by a
    /// standing rule. Any affected shared place makes the change known shared;
    /// it is known private only if every affected place is verified private.
    pub fn card_sharing(&self) -> Option<CardSharing> {
        let pending = match self {
            Self::AskOnce { pending, .. } | Self::AllowedByStandingRule { pending } => pending,
            Self::Refuse(_) => return None,
        };
        let mut sharing = CardSharing::KnownPrivate;
        for place in pending.target.sharing().values() {
            match place {
                Sharing::VerifiedShared(_) => return Some(CardSharing::KnownShared),
                Sharing::Unknown => sharing = CardSharing::MayBeShared,
                Sharing::VerifiedPrivate(_) => {}
            }
        }
        Some(sharing)
    }
}

enum Prompt {
    AlwaysConfirm,
    Unavailable(RuleKey),
    Absent(RuleKey),
}

impl Prompt {
    fn recheck(&self, lookup: RuleLookup<'_>) -> Result<(), Refuse> {
        match self {
            Self::AlwaysConfirm => Ok(()),
            Self::Unavailable(key) => lookup.require(key, ExactLookup::Unavailable),
            Self::Absent(key) => lookup.require(key, ExactLookup::Absent),
        }
    }
}

enum Mode {
    Prompted(Prompt),
    Standing {
        key: RuleKey,
        rule_version: RuleVersion,
    },
}

/// An in-flight decision that can only be used by consuming a finalizer.
pub struct Pending {
    change: Change,
    target: ValidatedTarget,
    attempt: Attempt,
    mode: Mode,
}

impl fmt::Debug for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pending").finish_non_exhaustive()
    }
}

pub enum Provenance {
    Once,
    StandingRule { rule_version: RuleVersion },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveExpectation {
    Absent,
}

pub enum Outcome {
    Commit {
        provenance: Provenance,
    },
    CommitAndSave {
        key: RuleKey,
        /// Persist the rule only if this exact key is still absent.
        expect: SaveExpectation,
    },
    Refuse(Refuse),
}

impl fmt::Debug for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Commit { .. } => f.debug_struct("Commit").finish_non_exhaustive(),
            Self::CommitAndSave { .. } => f.debug_struct("CommitAndSave").finish_non_exhaustive(),
            Self::Refuse(code) => f.debug_tuple("Refuse").field(code).finish(),
        }
    }
}

/// Checks the target before deciding whether to prompt or use a standing rule.
pub fn decide(
    change: Change,
    facts: &TargetFacts,
    lookup: RuleLookup<'_>,
    attempt: Attempt,
) -> Decision {
    let target = match target::validate(&change, facts) {
        Ok(target) => target,
        Err(code) => return Decision::Refuse(code),
    };
    let mode = if operation_allows_standing(change.operation()) && target.target_allows_standing() {
        let key = RuleKey::new(
            target.caller().clone(),
            change.ability(),
            change.operation(),
            target.place().to_owned(),
            target.generation(),
            target.sharing().clone(),
        );
        match lookup.exact(&key) {
            Ok(ExactLookup::Unavailable) => Mode::Prompted(Prompt::Unavailable(key)),
            Ok(ExactLookup::Absent) => Mode::Prompted(Prompt::Absent(key)),
            Ok(ExactLookup::Present(rule_version)) => Mode::Standing { key, rule_version },
            Err(code) => return Decision::Refuse(code),
        }
    } else {
        Mode::Prompted(Prompt::AlwaysConfirm)
    };

    let pending = Pending {
        change,
        target,
        attempt,
        mode,
    };
    match &pending.mode {
        Mode::Prompted(prompt) => Decision::AskOnce {
            always_offerable: matches!(prompt, Prompt::Absent(_)),
            pending,
        },
        Mode::Standing { .. } => Decision::AllowedByStandingRule { pending },
    }
}

fn operation_allows_standing(operation: Operation) -> bool {
    use Operation::*;
    match operation {
        RemindersDelete | EventsDelete | ContactsDelete | NotesDelete => false,
        RemindersComplete | RemindersReopen | RemindersCreate | RemindersEdit | EventsCreate
        | EventsEdit | ContactsCreate | ContactsEdit | NotesCreate | NotesAppend | NotesEdit => {
            true
        }
    }
}

impl Pending {
    pub fn change(&self) -> &Change {
        &self.change
    }

    pub fn target(&self) -> &ValidatedTarget {
        &self.target
    }

    /// The version of the standing rule that allows this change. `None` for a
    /// change that needs an answer.
    pub fn rule_version(&self) -> Option<RuleVersion> {
        match &self.mode {
            Mode::Standing { rule_version, .. } => Some(*rule_version),
            Mode::Prompted(_) => None,
        }
    }

    /// Finalizes a prompted decision against the answer for this exact attempt.
    /// Always is never downgraded to Once.
    pub fn finalize_answer(
        self,
        candidate: &Change,
        facts: &TargetFacts,
        lookup: RuleLookup<'_>,
        context: &FinalContext,
        now: u64,
        answer: &CardAnswer,
    ) -> Outcome {
        let Mode::Prompted(prompt) = &self.mode else {
            return Outcome::Refuse(Refuse::ModeMismatch);
        };
        if answer.attempt_id != self.attempt.attempt_id {
            return Outcome::Refuse(Refuse::ContextMismatch);
        }
        if let Err(code) = self
            .recheck(candidate, facts, context, now)
            .and_then(|()| prompt.recheck(lookup))
        {
            return Outcome::Refuse(code);
        }
        match (answer.choice, prompt) {
            (Choice::Decline, _) => Outcome::Refuse(Refuse::Declined),
            (Choice::Once, _) => Outcome::Commit {
                provenance: Provenance::Once,
            },
            (Choice::Always, Prompt::Absent(key)) => Outcome::CommitAndSave {
                key: key.clone(),
                expect: SaveExpectation::Absent,
            },
            (Choice::Always, _) => Outcome::Refuse(Refuse::AlwaysNotOfferable),
        }
    }

    /// Finalizes a standing decision only if the exact row is still present
    /// at its bound rule version.
    pub fn finalize_standing(
        self,
        candidate: &Change,
        facts: &TargetFacts,
        lookup: RuleLookup<'_>,
        context: &FinalContext,
        now: u64,
    ) -> Outcome {
        let Mode::Standing { key, rule_version } = &self.mode else {
            return Outcome::Refuse(Refuse::ModeMismatch);
        };
        if let Err(code) = self
            .recheck(candidate, facts, context, now)
            .and_then(|()| lookup.require(key, ExactLookup::Present(*rule_version)))
        {
            return Outcome::Refuse(code);
        }
        Outcome::Commit {
            provenance: Provenance::StandingRule {
                rule_version: *rule_version,
            },
        }
    }

    fn recheck(
        &self,
        candidate: &Change,
        facts: &TargetFacts,
        context: &FinalContext,
        now: u64,
    ) -> Result<(), Refuse> {
        if context.invocation_id != self.attempt.invocation_id
            || context.attempt_id != self.attempt.attempt_id
            || context.deadline != self.attempt.deadline
        {
            return Err(Refuse::ContextMismatch);
        }
        if context.state != InvocationState::Live {
            return Err(Refuse::NotLive);
        }
        if now >= self.attempt.deadline {
            return Err(Refuse::Expired);
        }
        // A substituted request is divergence, even if it would fail target
        // validation. For the same request, preserve specific validation
        // refusals; divergence also covers a different still-valid snapshot.
        if candidate != &self.change || target::validate(candidate, facts)? != self.target {
            return Err(Refuse::Diverged);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::changes::decode;
    use crate::changes::target::{
        Access, AuthorizedRead, Destination, FreshTarget, KnownBool, NoteFacts, PlaceFact,
        PlaceResolution, ResolvedPlace, ResolvedPlaceKind, Subject, TargetDetails, TargetStore,
        VerifiedSharing, WriteGrant,
    };

    const DEADLINE: u64 = 20;

    fn create() -> Change {
        decode(
            "@cortexkit/ability-notes",
            "notes.create",
            br#"{"folder":"folder","fields":{"title":"A"}}"#,
        )
        .unwrap()
    }

    fn delete() -> Change {
        decode(
            "@cortexkit/ability-notes",
            "notes.delete",
            br#"{"folder":"folder","id":"note","revision":"original"}"#,
        )
        .unwrap()
    }

    fn caller() -> Caller {
        Caller {
            computer: "computer".into(),
            fonso: "fonso".into(),
        }
    }

    fn sharing() -> Sharing {
        Sharing::VerifiedPrivate(VerifiedSharing {
            identity: "private-folder".into(),
            revision: "first-sharing-revision".into(),
        })
    }

    fn facts(change: &Change) -> TargetFacts {
        let subject = match change.existing() {
            None => Subject::Create(Destination::Notes),
            Some(existing) => Subject::Existing {
                read: Some(AuthorizedRead {
                    caller: caller(),
                    ability: Ability::Notes,
                    generation: GrantGeneration(7),
                    place: "folder".into(),
                    item: existing.id.clone(),
                    revision: existing.revision.clone(),
                    untruncated: KnownBool::Yes,
                }),
                fresh: Some(Box::new(FreshTarget {
                    place: "folder".into(),
                    item: existing.id.clone(),
                    revision: existing.revision.clone(),
                    complete: KnownBool::Yes,
                    details: TargetDetails::Notes(NoteFacts {
                        locked: KnownBool::No,
                        append_preserves_other_content: KnownBool::Unknown,
                        body_plain_representable: KnownBool::Unknown,
                        title_preserves_other_content: KnownBool::Unknown,
                    }),
                })),
            },
        };
        TargetFacts {
            caller: caller(),
            current_generation: Some(GrantGeneration(7)),
            grant: Some(WriteGrant {
                caller: caller(),
                ability: Ability::Notes,
                generation: GrantGeneration(7),
                enabled: KnownBool::Yes,
                write_opt_in: KnownBool::Yes,
                access: Access::Write,
                picked_places: Some(["folder".into()].into()),
            }),
            store: TargetStore::Readable(vec![PlaceFact {
                id: "folder".into(),
                resolution: PlaceResolution::Unique(ResolvedPlace {
                    source: "notes-account".into(),
                    kind: ResolvedPlaceKind::Folder,
                    access: Access::Write,
                    sharing: sharing(),
                }),
            }]),
            subject,
        }
    }

    fn key(operation: Operation) -> RuleKey {
        RuleKey::new(
            caller(),
            Ability::Notes,
            operation,
            "folder".into(),
            GrantGeneration(7),
            [("folder".into(), sharing())].into(),
        )
    }

    fn row(operation: Operation, version: u64) -> RuleRow {
        RuleRow {
            key: key(operation),
            rule_version: RuleVersion(version),
        }
    }

    fn attempt() -> Attempt {
        Attempt {
            invocation_id: "invocation".into(),
            attempt_id: "attempt".into(),
            deadline: DEADLINE,
        }
    }

    fn live() -> FinalContext {
        FinalContext {
            invocation_id: "invocation".into(),
            attempt_id: "attempt".into(),
            deadline: DEADLINE,
            state: InvocationState::Live,
        }
    }

    fn answer(choice: Choice) -> CardAnswer {
        CardAnswer {
            attempt_id: "attempt".into(),
            choice,
        }
    }

    fn prompted(decision: Decision, expected_always_offerable: bool) -> Pending {
        let Decision::AskOnce {
            pending,
            always_offerable,
        } = decision
        else {
            panic!("expected a prompt, got {decision:?}");
        };
        assert_eq!(always_offerable, expected_always_offerable);
        assert!(pending.rule_version().is_none());
        pending
    }

    fn standing(decision: Decision) -> Pending {
        let Decision::AllowedByStandingRule { pending } = decision else {
            panic!("expected standing approval, got {decision:?}");
        };
        pending
    }

    fn refused(outcome: Outcome, expected: Refuse) {
        let Outcome::Refuse(code) = outcome else {
            panic!("expected {expected:?}, got {outcome:?}");
        };
        assert_eq!(code, expected);
    }

    fn once(outcome: Outcome) {
        assert!(
            matches!(
                outcome,
                Outcome::Commit {
                    provenance: Provenance::Once,
                }
            ),
            "expected a one-time commit, got {outcome:?}"
        );
    }

    #[test]
    fn absent_rule_offers_once_or_conditional_save() {
        let candidate = create();
        let facts = facts(&candidate);
        let decide_absent = || {
            prompted(
                decide(create(), &facts, RuleLookup::Readable(&[]), attempt()),
                true,
            )
        };
        let finalize = |choice| {
            decide_absent().finalize_answer(
                &candidate,
                &facts,
                RuleLookup::Readable(&[]),
                &live(),
                DEADLINE - 1,
                &answer(choice),
            )
        };
        once(finalize(Choice::Once));
        let outcome = finalize(Choice::Always);
        let Outcome::CommitAndSave {
            key: saved,
            expect: SaveExpectation::Absent,
        } = outcome
        else {
            panic!("expected conditional save, got {outcome:?}");
        };
        assert_eq!(saved, key(Operation::NotesCreate));
        refused(finalize(Choice::Decline), Refuse::Declined);
    }

    #[test]
    fn exact_rule_commits_with_its_version_and_decoded_candidate() {
        let candidate = decode(
            "@cortexkit/ability-notes",
            "notes.create",
            br#"{"folder":"folder","fields":{"title":"\u0041"}}"#,
        )
        .unwrap();
        let facts = facts(&candidate);
        let rows = [row(Operation::NotesCreate, 23)];
        let pending = standing(decide(
            create(),
            &facts,
            RuleLookup::Readable(&rows),
            attempt(),
        ));
        assert!(pending.rule_version() == Some(RuleVersion(23)));
        let outcome = pending.finalize_standing(
            &candidate,
            &facts,
            RuleLookup::Readable(&rows),
            &live(),
            DEADLINE - 1,
        );
        assert!(
            matches!(
                outcome,
                Outcome::Commit {
                    provenance: Provenance::StandingRule {
                        rule_version: RuleVersion(23)
                    },
                }
            ),
            "expected a standing commit, got {outcome:?}"
        );
    }

    #[test]
    fn unavailable_store_allows_only_once_and_only_while_unavailable() {
        let candidate = create();
        let facts = facts(&candidate);
        let finalize = |lookup, choice| {
            prompted(
                decide(create(), &facts, RuleLookup::Unavailable, attempt()),
                false,
            )
            .finalize_answer(&candidate, &facts, lookup, &live(), 1, &answer(choice))
        };
        once(finalize(RuleLookup::Unavailable, Choice::Once));
        refused(
            finalize(RuleLookup::Unavailable, Choice::Always),
            Refuse::AlwaysNotOfferable,
        );
        refused(
            finalize(RuleLookup::Readable(&[]), Choice::Once),
            Refuse::LookupChanged,
        );
    }

    #[test]
    fn delete_ignores_matching_rows_and_store_changes() {
        let candidate = delete();
        let facts = facts(&candidate);
        let rows = [
            row(Operation::NotesDelete, 1),
            row(Operation::NotesDelete, 2),
        ];
        let finalize = |choice| {
            prompted(
                decide(delete(), &facts, RuleLookup::Readable(&rows), attempt()),
                false,
            )
            .finalize_answer(
                &candidate,
                &facts,
                RuleLookup::Unavailable,
                &live(),
                1,
                &answer(choice),
            )
        };
        once(finalize(Choice::Once));
        refused(finalize(Choice::Always), Refuse::AlwaysNotOfferable);
    }

    #[test]
    fn refuses_ambiguous_and_changed_exact_matches() {
        let candidate = create();
        let facts = facts(&candidate);
        let rows = [
            row(Operation::NotesCreate, 1),
            row(Operation::NotesCreate, 2),
        ];
        assert!(matches!(
            decide(create(), &facts, RuleLookup::Readable(&rows), attempt()),
            Decision::Refuse(Refuse::Ambiguous)
        ));
        for (lookup, code) in [
            (RuleLookup::Readable(&rows), Refuse::Ambiguous),
            (RuleLookup::Readable(&rows[1..]), Refuse::LookupChanged),
            (RuleLookup::Readable(&[]), Refuse::LookupChanged),
        ] {
            let pending = standing(decide(
                create(),
                &facts,
                RuleLookup::Readable(&rows[..1]),
                attempt(),
            ));
            refused(
                pending.finalize_standing(&candidate, &facts, lookup, &live(), 1),
                code,
            );
        }
    }

    #[test]
    fn finalizers_require_the_bound_mode_and_attempt() {
        let candidate = create();
        let facts = facts(&candidate);
        let from_prompt = || {
            prompted(
                decide(create(), &facts, RuleLookup::Readable(&[]), attempt()),
                true,
            )
        };
        refused(
            from_prompt().finalize_standing(
                &candidate,
                &facts,
                RuleLookup::Readable(&[]),
                &live(),
                1,
            ),
            Refuse::ModeMismatch,
        );
        let rows = [row(Operation::NotesCreate, 2)];
        refused(
            standing(decide(
                create(),
                &facts,
                RuleLookup::Readable(&rows),
                attempt(),
            ))
            .finalize_answer(
                &candidate,
                &facts,
                RuleLookup::Readable(&rows),
                &live(),
                1,
                &answer(Choice::Once),
            ),
            Refuse::ModeMismatch,
        );
        refused(
            from_prompt().finalize_answer(
                &candidate,
                &facts,
                RuleLookup::Readable(&[]),
                &live(),
                1,
                &CardAnswer {
                    attempt_id: "different-attempt".into(),
                    choice: Choice::Once,
                },
            ),
            Refuse::ContextMismatch,
        );
    }

    #[test]
    fn final_context_requires_the_exact_deadline_and_unexpired_live_state() {
        let candidate = create();
        let facts = facts(&candidate);
        let rows = [row(Operation::NotesCreate, 1)];
        let finalize = |context, now| {
            standing(decide(
                create(),
                &facts,
                RuleLookup::Readable(&rows),
                attempt(),
            ))
            .finalize_standing(
                &candidate,
                &facts,
                RuleLookup::Readable(&rows),
                &context,
                now,
            )
        };
        for deadline in [DEADLINE - 1, DEADLINE + 1] {
            // Both the original and the substituted deadline are in the future.
            refused(
                finalize(FinalContext { deadline, ..live() }, DEADLINE - 2),
                Refuse::ContextMismatch,
            );
        }
        refused(finalize(live(), DEADLINE), Refuse::Expired);
        refused(
            finalize(
                FinalContext {
                    state: InvocationState::Cancelled,
                    ..live()
                },
                DEADLINE - 1,
            ),
            Refuse::NotLive,
        );
    }

    #[test]
    fn candidate_divergence_precedes_revalidation_and_revocation_keeps_its_code() {
        let candidate = create();
        let initial = facts(&candidate);
        let changed = decode(
            "@cortexkit/ability-notes",
            "notes.create",
            br#"{"folder":"folder","fields":{"title":"B"}}"#,
        )
        .unwrap();
        let revoked = TargetFacts {
            grant: None,
            ..facts(&candidate)
        };
        let finalize = |candidate| {
            prompted(
                decide(create(), &initial, RuleLookup::Readable(&[]), attempt()),
                true,
            )
            .finalize_answer(
                candidate,
                &revoked,
                RuleLookup::Readable(&[]),
                &live(),
                1,
                &answer(Choice::Once),
            )
        };
        refused(finalize(&changed), Refuse::Diverged);
        refused(finalize(&candidate), Refuse::Grant);
    }
}
