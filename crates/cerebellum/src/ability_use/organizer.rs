//! Admits one change to Calendar, Reminders or Contacts.
//!
//! These changes have no command in the grant's reach, so they don't take the
//! path of an Apple Mail command. What they need instead is a build whose
//! readers and changes both passed a security review, a covering read grant and
//! the opt-in to changes. Like Mail, they run on a worker that outlives the
//! call, write one audit row, and record the moment just before anything is
//! changed, so that a call without that record is known to have changed nothing.
//!
//! A repeated call key is answered from its record before a call gets here.
//! The order of the checks matters: whether the Fonso may make changes at all,
//! then whether it was given the place and has read the item, and only then
//! does the helper look at the item. So a guessed id, or an item that moved to
//! a place that wasn't picked, is refused without saying anything about it.

pub(crate) mod approval;
pub(crate) mod reads;
pub(crate) mod replies;

use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock,
    },
};

use cerebellum_ability::{
    app_command::raw,
    changes::{
        self,
        approval::{self as policy, Decision, Pending, RuleLookup, RuleRow, RuleVersion},
        target::{Access, AuthorizedRead, Caller, KnownBool, Subject, TargetFacts, WriteGrant},
        Ability, Change, DecodeError,
    },
    helper_server::pim_changes::{
        expected_result, ChangeRefusal, ExpectedResult, InspectReply, InspectedSubject, Inspection,
        PimChangeRequest,
    },
    package::Package,
    time::SourceTimeZone,
    Token,
};
use serde_json::{json, Value};
use tokio::time::Instant;

use self::{
    reads::Reads,
    replies::{refused_by_policy, Moment, Refusal, Uncertain},
};
use super::{
    host_command::{self, Outcome},
    refusal, AbilityVersion, Audit, Call, Failure, InvocationGuard, KeptGrant,
};
use crate::{
    ability_changes::{
        image::{Rule, StoredAbility},
        store::{
            reads::ReadItem,
            withdrawals::{Attempt, AttemptRefusal},
            LoadError, LockedStore,
        },
    },
    ability_grants::GrantRow,
    ability_helper::change_turn::{
        ChangeDeadline, ChangeStop, ChangeTurns, FrameError, InspectFrame,
    },
    cingulate_client::{desk::ConsentDesk, live_call::LiveCall},
    management::ManagementPlane,
    organizer_wording::preview::{Preview, PreviewError},
    CancelHandle, Planes, TerminalArbiter,
};

#[cfg(test)]
pub(crate) type TestFinish = Arc<
    dyn Fn(Admitted) -> std::pin::Pin<Box<dyn std::future::Future<Output = Outcome> + Send>>
        + Send
        + Sync,
>;

/// Whether `action` is a change that this build offers for the ability.
pub(super) fn serves(planes: &Planes, package: &Package, action: &str) -> bool {
    #[cfg(test)]
    if planes.management.ability_access_fixture.serve_changes {
        let name = package.manifest()["name"].as_str().expect("validated name");
        // An empty input is never valid, but an unknown pair of names is
        // reported before the input is looked at.
        return StoredAbility::for_grant(name).is_some()
            && !matches!(
                changes::decode(name, action, b""),
                Err(DecodeError::UnknownPair)
            );
    }
    crate::ability::organizer_changes_reviewed(planes.management.abilities.platform)
        && super::operations(package)
            .iter()
            .any(|operation| operation["name"] == action && operation["changes"] == true)
}

/// Run one change that [`serves`] accepted.
pub(super) async fn invoke(
    call: &Call<'_>,
    package: &Package,
    action: &str,
    audit: &mut Audit,
) -> Result<Value, Failure> {
    audit.change = true;
    audit.operation = Some(action.to_owned());
    let original = call.begin_host_work()?;
    if call.facts.flow_id.is_some() {
        return Err(Failure::Reply(crate::tool_dispatch::flow_consent_refusal(
            "unattended_flow",
        )));
    }
    let Some(key) = call.ingress.key else {
        return Err(refused("call_key_required"));
    };
    let deadline = call.deadline.ok_or_else(|| refusal("internal_error"))?;
    let version = AbilityVersion::from_package(package);
    let (change, input) = decode(package, &version.ability, action, original)?;
    let agent = super::agent(call.facts).ok_or_else(|| refusal("ability_agent_required"))?;

    let Permission {
        grant,
        stamp,
        attempt,
        reads,
        turns,
    } = Permission::check(call, &version, agent)?;
    let kept = KeptGrant::for_change(version.ability.clone(), stamp, attempt.generation());
    call.planes.calls.bind_ability_grant(
        crate::journal::call_records::principal_label(call.facts.principal.as_ref()),
        key.to_owned(),
        kept.clone(),
    );
    audit.grant = Some(kept);
    let grants = call
        .planes
        .management
        .ability_grants
        .as_ref()
        .ok_or_else(|| refused("changes_unavailable"))?;
    let guard = InvocationGuard::bind(
        grants,
        &grant,
        stamp,
        version,
        Some(deadline),
        call.cancel.clone(),
    )
    .map_err(|_| refused("withdrawn"))?;
    crate::grant_enforcement::track_invocation(&guard);

    let header = &call.frame.header;
    let review_id = Arc::default();
    let admission = Admission {
        management: Arc::clone(&call.planes.management),
        terminal: Arc::clone(&call.gate),
        turns,
        action: action.to_owned(),
        input,
        grant,
        attempt,
        reads,
        deadline: ChangeDeadline::new(deadline),
        invocation: format!("{}/{}/{}", header.channel, header.epoch, header.corr),
        guard: Arc::clone(&guard),
        cancel: call.cancel.clone(),
        desk: Arc::clone(&call.planes.consent),
        live: crate::consent_drain::live_call(call.frame, call.facts, call.planes).ok(),
        review_id: Arc::clone(&review_id),
    };
    // The worker can outlive the call, which must still count as running when
    // the Fonso is moved to another computer.
    let running = call.planes.agent_data.extend_call(call.facts);
    let lost = Outcome::ChangeUncertain(Uncertain::new(change.operation()));
    host_command::run_worker(call, &guard, audit, Some(review_id), lost, async move {
        let _running = running;
        match admission.decide(change).await {
            Ok(admitted) => finish(admitted).await,
            Err(refusal) => Outcome::ChangeRefused(refusal),
        }
    })
    .await
}

fn refused(code: &'static str) -> Failure {
    Failure::Reply(Refusal::new(code).reply())
}

/// Decode the input from the request's original bytes, so that a repeated
/// member is refused instead of silently replaced.
fn decode(
    package: &Package,
    ability: &str,
    action: &str,
    original: &[u8],
) -> Result<(Change, Value), Failure> {
    let invalid = |error: DecodeError| {
        let mut detail = json!({"schema": "input", "problem": problem(error)});
        if let Some(operation) = super::operations(package)
            .iter()
            .find(|operation| operation["name"] == action)
        {
            detail["input_schema"] = operation["input"].clone();
        }
        Failure::Reply(json!({"outcome": "ability_input_invalid", "detail": detail}))
    };
    raw::unique_all_levels(original).map_err(|_| invalid(DecodeError::DuplicateMember))?;
    let input = raw::input_span(original)
        .map_err(|_| invalid(DecodeError::Malformed))?
        .ok_or_else(|| refusal("internal_error"))?;
    let change = changes::decode(ability, action, input).map_err(invalid)?;
    let input = serde_json::from_slice(input).map_err(|_| invalid(DecodeError::Malformed))?;
    Ok((change, input))
}

fn problem(error: DecodeError) -> &'static str {
    match error {
        DecodeError::Malformed => "not a single valid JSON value",
        DecodeError::DuplicateMember => "an object repeats a member name",
        DecodeError::UnknownPair => "unknown operation",
        DecodeError::Shape => {
            "a member is missing, unknown or of the wrong type, an edit is empty, or a time span is mixed or partial"
        }
        DecodeError::FieldInvalid => "a value isn't allowed for its member",
        DecodeError::FieldTooLong => "a text or a list is too long",
        DecodeError::TooLarge => "larger than 128 KiB",
    }
}

/// What a change runs under from its first permission check on.
struct Permission {
    grant: GrantRow,
    stamp: super::Stamp,
    attempt: Attempt,
    reads: Reads,
    turns: Arc<ChangeTurns>,
}

impl Permission {
    /// A missing grant and a missing opt-in are both answered with the setting
    /// that has to be on. Neither ever asks the person for access.
    fn check(call: &Call<'_>, version: &AbilityVersion, agent: &str) -> Result<Self, Failure> {
        let management = &call.planes.management;
        let unavailable = || refused("changes_unavailable");
        let (Some(store), Some(grants), Some(turns), Some(ability)) = (
            &management.ability_changes,
            &management.ability_grants,
            management.abilities.change_turns(),
            StoredAbility::for_grant(&version.ability),
        ) else {
            return Err(unavailable());
        };
        if !grants.supports_changes(&version.ability) {
            return Err(unavailable());
        }
        let changes = store
            .load(|| !call.gate.gate.stopped())
            .map_err(|error| match error {
                LoadError::Stopped => Failure::Stopped,
                LoadError::Unavailable => unavailable(),
            })?;
        let current = grants.snapshot(agent, &version.ability)?;
        let grant = current
            .row
            .filter(|row| row.covers(&version.reach, version.acts))
            .ok_or_else(|| refused("writes_not_allowed"))?;
        let attempt = changes
            .begin_attempt(&grant)
            .map_err(|_| unavailable())?
            .ok_or_else(|| refused("writes_not_allowed"))?;
        let scope = changes.read_scope(&grant).ok_or_else(unavailable)?;
        let reads = Reads::under(management, &call.gate, &grant, ability, scope);
        Ok(Self {
            grant,
            stamp: current.stamp,
            attempt,
            reads,
            turns: Arc::clone(turns),
        })
    }
}

/// A change whose Fonso may make changes. It stays bound to the opt-in it
/// started under, so turning changes off and on again refuses it.
#[allow(
    dead_code,
    reason = "The step that shows the card and sends the `apply` will read all of it"
)]
pub(crate) struct Admission {
    management: Arc<ManagementPlane>,
    pub(crate) terminal: Arc<TerminalArbiter>,
    turns: Arc<ChangeTurns>,
    action: String,
    /// The decoded input as the Fonso sent it, for the helper's own decoding.
    input: Value,
    grant: GrantRow,
    pub(crate) attempt: Attempt,
    pub(crate) reads: Reads,
    deadline: ChangeDeadline,
    invocation: String,
    guard: Arc<InvocationGuard>,
    cancel: Option<CancelHandle>,
    desk: Arc<ConsentDesk>,
    /// The proof that the call may show a card. Absent when it may not.
    live: Option<LiveCall>,
    /// The random id of the card, set once it is filed. The journal entry
    /// about this call names it.
    review_id: Arc<OnceLock<String>>,
}

/// A change that needs only its answer, or that a standing rule allows. It is
/// no permission to save: the final check still has to pass against fresh facts.
#[allow(
    dead_code,
    reason = "The card, the final check and the `apply` will read it"
)]
pub(crate) struct Admitted {
    pub(crate) admission: Admission,
    /// Never a refusal.
    pub(crate) decision: Decision,
    /// What the helper read, for the card and for the final comparison.
    pub(crate) inspection: Box<Inspection>,
    /// What the card shows, the helper saves and the saved item is compared
    /// with.
    pub(crate) expected: ExpectedResult,
    /// The complete text for the card. Absent when a standing rule allows the
    /// change. It holds the person's data, so it is never stored or logged.
    pub(crate) preview: Option<String>,
    /// The read that allows changing an existing item. Absent for a create.
    pub(crate) read: Option<AuthorizedRead>,
    pub(crate) attempt_id: String,
    pub(crate) clock: Clock,
}

/// Times for the approval policy, counted from when the decision began.
#[derive(Clone, Copy)]
pub(crate) struct Clock(Instant);

impl Clock {
    fn at(self, time: Instant) -> u64 {
        u64::try_from(time.saturating_duration_since(self.0).as_millis()).unwrap_or(u64::MAX)
    }
}

impl Admission {
    async fn decide(self, change: Change) -> Result<Admitted, Refusal> {
        let token = self.token().ok_or(Refusal::new("internal_error"))?;
        let picks = self.picks(token);
        if !picks.contains(change.place()) {
            return Err(Refusal::new("place_unavailable"));
        }
        // A create has no item to have read. It is checked against its place.
        let read = change
            .existing()
            .map(|existing| {
                let item = ReadItem {
                    place: change.place().into(),
                    item: existing.id.clone(),
                    revision: existing.revision.clone(),
                };
                self.while_permitted(|changes, _| {
                    changes
                        .authorized_read(self.reads.scope(), item)
                        .ok_or(Refusal::new("read_required"))
                })
            })
            .transpose()?;
        let read_cut = read
            .as_ref()
            .is_some_and(|read| read.untruncated != KnownBool::Yes);
        if read_cut {
            return Err(Refusal::new("read_incomplete"));
        }

        let inspection = self.inspect(token, &picks).await?;
        let facts = self.facts(change.ability(), &inspection, read.as_ref())?;
        let clock = Clock(Instant::now());
        let attempt_id = next_attempt_id();
        let decision = self.while_permitted(|changes, grant| {
            let rules = changes
                .live_rules(grant, &facts.caller.computer)
                .map_err(|_| Refusal::new("changes_unavailable"))?;
            let rows = rule_rows(&rules);
            let attempt = policy::Attempt {
                invocation_id: self.invocation.clone(),
                attempt_id: attempt_id.clone(),
                deadline: clock.at(self.deadline.last_start()),
            };
            let decision = policy::decide(change, &facts, RuleLookup::Readable(&rows), attempt);
            if let Decision::AllowedByStandingRule { pending } = &decision {
                let version = pending.rule_version().map(|version| version.0);
                let rule = rules
                    .iter()
                    .find(|rule| Some(rule.rule_version) == version)
                    .ok_or(Refusal::new("internal_error"))?;
                changes.rely_on_rule(&self.attempt, rule);
            }
            Ok(decision)
        })?;
        let refuse = |reason| {
            let moment = Moment {
                attempt_started: true,
                card_shown: false,
                read_cut,
            };
            refused_by_policy(reason, &moment)
        };
        let (pending, asks) = match &decision {
            Decision::Refuse(reason) => return Err(refuse(*reason)),
            Decision::AskOnce { pending, .. } => (pending, true),
            Decision::AllowedByStandingRule { pending } => (pending, false),
        };
        let expected = expected_result(pending.change(), &inspection).map_err(refuse)?;
        let preview = asks
            .then(|| preview(pending, &inspection, &expected))
            .transpose()?;
        Ok(Admitted {
            admission: self,
            decision,
            inspection,
            expected,
            preview,
            read,
            attempt_id,
            clock,
        })
    }

    fn picks(&self, token: Token) -> BTreeSet<String> {
        let stores = &self.grant.picks.stores;
        let picks = stores.get(token.as_str()).into_iter().flatten();
        picks.cloned().collect()
    }

    /// What the approval policy decides from, under the opt-in this change
    /// started under. Whether that still holds is for `while_permitted`.
    fn facts(
        &self,
        ability: Ability,
        inspection: &Inspection,
        read: Option<&AuthorizedRead>,
    ) -> Result<TargetFacts, Refusal> {
        let picks = self.picks(self.token().ok_or(Refusal::new("internal_error"))?);
        // The helper names only picked groups. A card never shows another name.
        if inspection
            .other_groups
            .iter()
            .any(|group| !picks.contains(&group.id))
        {
            return Err(Refusal::new("contact_out_of_scope"));
        }
        let computer = self.grant.machine_uuid.clone();
        let caller = Caller {
            computer: computer.ok_or(Refusal::new("changes_unavailable"))?,
            fonso: self.grant.agent_id.clone(),
        };
        let generation = self.attempt.generation();
        Ok(TargetFacts {
            caller: caller.clone(),
            current_generation: Some(generation),
            grant: Some(WriteGrant {
                caller,
                ability,
                generation,
                enabled: KnownBool::Yes,
                write_opt_in: KnownBool::Yes,
                access: Access::Write,
                picked_places: Some(picks),
            }),
            store: inspection.store.clone(),
            subject: match &inspection.subject {
                InspectedSubject::Existing { fresh, .. } => Subject::Existing {
                    read: read.cloned(),
                    fresh: Some(fresh.clone()),
                },
                InspectedSubject::Create { destination } => Subject::Create(destination.clone()),
            },
        })
    }

    fn token(&self) -> Option<Token> {
        Some(match StoredAbility::for_grant(&self.grant.ability)? {
            StoredAbility::Calendar => Token::Calendar,
            StoredAbility::Contacts => Token::Contacts,
            StoredAbility::Reminders => Token::Reminders,
        })
    }

    /// Run `check` under the locks of both stores while the opt-in this change
    /// started under still holds. It receives the grant row stored now.
    fn while_permitted<T>(
        &self,
        check: impl FnOnce(&LockedStore<'_, &dyn Fn() -> bool>, &GrantRow) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        let unavailable = || Refusal::new("changes_unavailable");
        let (Some(store), Some(grants)) = (
            &self.management.ability_changes,
            &self.management.ability_grants,
        ) else {
            return Err(unavailable());
        };
        let live = || !self.terminal.gate.stopped();
        let live: &dyn Fn() -> bool = &live;
        // The change store is always locked before the grant store.
        let changes = store.load(live).map_err(|error| match error {
            LoadError::Stopped => Refusal::new("cancelled"),
            LoadError::Unavailable => unavailable(),
        })?;
        let grant = grants
            .snapshot(&self.grant.agent_id, &self.grant.ability)
            .map_err(|_| unavailable())?
            .row;
        changes
            .recheck_attempt(&self.attempt, grant.as_ref())
            .map_err(|refused| match refused {
                AttemptRefusal::Withdrawn => Refusal::new("withdrawn"),
                AttemptRefusal::Unavailable => unavailable(),
            })?;
        check(&changes, &grant.ok_or(Refusal::new("withdrawn"))?)
    }

    /// Let the helper look for the item, or for the place of a create. It gets
    /// the picked places separately from the ids in the request.
    async fn inspect(
        &self,
        token: Token,
        picks: &BTreeSet<String>,
    ) -> Result<Box<Inspection>, Refusal> {
        if Instant::now() >= self.deadline.last_start() {
            return Err(Refusal::new("expired"));
        }
        let request = PimChangeRequest::Inspect {
            token,
            op: self.action.clone(),
            args: self.input.clone(),
            scope: json!({token.info().scope_key: picks}),
        };
        let frame = InspectFrame::new(&request).map_err(|error| {
            Refusal::new(match error {
                FrameError::TooLarge => "preview_too_large",
                FrameError::Invalid => "internal_error",
            })
        })?;
        let reply = self
            .turns
            .inspect(&frame, self.deadline, &self.terminal)
            .await
            .map_err(|stop| {
                Refusal::new(match stop {
                    ChangeStop::Cancelled => "cancelled",
                    ChangeStop::Expired => "expired",
                    ChangeStop::HelperUnavailable => "helper_unavailable",
                })
            })?;
        match reply {
            InspectReply::Inspected { inspection } => Ok(inspection),
            InspectReply::Refused { code } => Err(refused_by_helper(code)),
        }
    }
}

fn rule_rows(rules: &[&Rule]) -> Vec<RuleRow> {
    rules
        .iter()
        .map(|rule| RuleRow {
            key: rule.key.to_rule_key(),
            rule_version: RuleVersion(rule.rule_version),
        })
        .collect()
}

/// The complete text of the card. A change that can't be shown in full is
/// refused before anybody is asked.
fn preview(
    pending: &Pending,
    inspection: &Inspection,
    expected: &ExpectedResult,
) -> Result<String, Refusal> {
    let (computer, zone) = this_computer();
    let preview = Preview {
        change: pending.change(),
        inspection,
        expected,
        sharing: pending.target().sharing(),
        computer: computer.as_deref(),
        zone: SourceTimeZone::from_iana_name(zone.as_deref()).ok(),
        shows_a_time: Default::default(),
    };
    preview.text().map_err(|error| {
        Refusal::new(match error {
            PreviewError::TooLarge => "preview_too_large",
            PreviewError::Unknown => "item_unverifiable",
        })
    })
}

/// The name and the time zone of this computer.
#[cfg(target_os = "macos")]
fn this_computer() -> (Option<String>, Option<String>) {
    let name = cerebellum_macos::host_name()
        .map(|name| name.strip_suffix(".local").unwrap_or(&name).to_owned());
    (name, cerebellum_macos::system_time_zone_name())
}

/// Changes are served only on macOS. Elsewhere only tests get here.
#[cfg(not(target_os = "macos"))]
fn this_computer() -> (Option<String>, Option<String>) {
    (None, Some("UTC".into()))
}

fn next_attempt_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed).to_string()
}

fn refused_by_helper(code: ChangeRefusal) -> Refusal {
    Refusal::new(match code {
        // The host built the request, so this isn't the Fonso's mistake.
        ChangeRefusal::InvalidRequest => "internal_error",
        ChangeRefusal::ItemChanged => "item_changed",
        ChangeRefusal::ItemNotFound => "item_not_found",
        ChangeRefusal::ItemUnverifiable => "item_unverifiable",
        ChangeRefusal::PlaceUnavailable => "place_unavailable",
        ChangeRefusal::ItemRecurring => "item_recurring",
        ChangeRefusal::NotOrganizer => "not_organizer",
        ChangeRefusal::KindMismatch => "kind_mismatch",
        ChangeRefusal::ContactOutOfScope => "contact_out_of_scope",
        ChangeRefusal::ContentWouldBeLost => "content_would_be_lost",
        ChangeRefusal::HelperUnavailable => "helper_unavailable",
        ChangeRefusal::NotSaved => "not_saved",
    })
}

/// Continues with an admitted change. Nothing can save yet, so it is refused
/// before the person is asked, and nothing is changed.
///
/// What is still missing goes here: first check the size of the complete
/// `apply`, then [`Admitted::ask`], then take the change turn and read the item
/// again for [`approval::Approved::finalize`].
async fn finish(admitted: Admitted) -> Outcome {
    #[cfg(test)]
    if let Some(finish) = admitted
        .admission
        .management
        .ability_access_fixture
        .finish_change
        .clone()
    {
        return finish(admitted).await;
    }
    drop(admitted);
    Outcome::ChangeRefused(Refusal::new("changes_unavailable"))
}
