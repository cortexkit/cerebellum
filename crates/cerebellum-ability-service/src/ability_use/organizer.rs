//! Admits one change to Calendar, Reminders or Contacts.
//!
//! These changes have no command in the grant's reach, so they don't take the
//! path of an Apple Mail command. What they need instead is a build whose
//! readers and changes both passed a security review, a covering read grant and
//! the opt-in to changes. Like Mail, they run on a worker that outlives the
//! call. Keyed call records, not the diagnostic log, keep the effect state.
//!
//! A repeated call key is answered from its record before a call gets here.
//! The order of the checks matters: whether the Fonso may make changes at all,
//! then whether it was given the place and has read the item, and only then
//! does the helper look at the item. So a guessed id, or an item that moved to
//! a place that wasn't picked, is refused without saying anything about it.

pub mod approval;
#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;
mod handover;
pub(crate) mod reads;
pub mod replies;
pub(crate) mod source;

use std::{
    collections::BTreeSet,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
};

use cerebellum_ability::{
    app_command::raw,
    changes::{
        self,
        approval::{self as policy, Decision, Pending},
        target::{Access, AuthorizedRead, Caller, KnownBool, Subject, TargetFacts, WriteGrant},
        Ability, Change, DecodeError,
    },
    helper_server::pim_changes::{
        expected_result, ChangeRefusal, ExpectedResult, InspectReply, InspectedSubject, Inspection,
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
    source::{ChangeRequest, ChangeSource, InspectChange},
};
use super::{
    host_command::{self, Outcome},
    refusal, AbilityVersion, Audit, Call, Failure, InvocationGuard, KeptGrant,
};
use crate::{
    ability::call::AbilityCall,
    ability_grants::{
        organizer::{ChangeError, ChangeOffer, ChangePermission, ReadItem},
        AbilityGrants,
    },
    ability_helper::change_turn::{ChangeDeadline, ChangeStop, FrameError},
    call_context,
    cingulate_client::{desk::ConsentDesk, live_call::LiveCall},
    organizer_wording::preview::{Preview, PreviewError, RenderedPreview},
    CancelHandle,
};

#[cfg(any(test, ability_fixtures))]
pub(crate) type TestFinish = Arc<
    dyn Fn(Admitted) -> std::pin::Pin<Box<dyn std::future::Future<Output = Outcome> + Send>>
        + Send
        + Sync,
>;

/// Whether `action` is a change that this build offers for the ability.
pub(super) fn serves(planes: &super::Services<'_>, package: &Package, action: &str) -> bool {
    #[cfg(any(test, ability_fixtures))]
    if planes.lookup.abilities.ability_access_fixture.serve_changes {
        let name = package.manifest()["name"].as_str().expect("validated name");
        // An empty input is never valid, but an unknown pair of names is
        // reported before the input is looked at.
        return organizer_token(name).is_some()
            && !matches!(
                changes::decode(name, action, b""),
                Err(DecodeError::UnknownPair)
            );
    }
    crate::ability::organizer_changes_reviewed(planes.lookup.abilities.abilities.platform)
        && super::operations(package)
            .iter()
            .any(|operation| operation["name"] == action && operation["changes"] == true)
}

/// Run one change that [`serves`] accepted.
pub(super) async fn invoke(
    call: &Call<'_, '_>,
    package: &Package,
    action: &str,
    audit: &mut Audit,
) -> Result<Value, Failure> {
    audit.change = true;
    audit.operation = Some(action.to_owned());
    let original = call.begin_host_work()?;
    if call.facts.flow_id.is_some() {
        return Err(Failure::Reply((call.planes.flow_consent_refusal)(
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

    let abilities = &call.planes.lookup.abilities;
    let grants = abilities
        .ability_grants
        .as_ref()
        .ok_or_else(|| refused("changes_unavailable"))?;
    let token = organizer_token(&version.ability).ok_or_else(|| refused("changes_unavailable"))?;
    let turns = match token {
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        Token::Notes => {
            #[cfg(any(test, ability_fixtures))]
            let fixture = abilities.ability_access_fixture.notes_turns.clone();
            #[cfg(not(any(test, ability_fixtures)))]
            let fixture = None;
            let notes = fixture
                .or_else(|| {
                    // Unit tests may supply the same worker over a fake desk, but
                    // never start or send an event to the operator's Notes.
                    if cfg!(any(test, ability_fixtures)) {
                        None
                    } else {
                        crate::notes_port::change_turns().ok()
                    }
                })
                .ok_or_else(|| refused("changes_unavailable"))?;
            ChangeSource::Notes(notes)
        }
        _ => ChangeSource::Helper(
            abilities
                .abilities
                .change_turns()
                .cloned()
                .ok_or_else(|| refused("changes_unavailable"))?,
        ),
    };
    let permission = grants
        .begin_change(
            agent,
            &version.ability,
            &version.reach,
            version.acts,
            || !call.gate.stopped(),
        )
        .map_err(|error| match error {
            ChangeError::Stopped => Failure::Stopped,
            ChangeError::Store(error) => error.into(),
            error => refused(change_error(error).code()),
        })?;
    let stamp = permission.stamp();
    let kept = KeptGrant::for_change(version.ability.clone(), &permission);
    call.planes.calls.bind_ability_grant(
        cerebellum_core::call::principal_label(call.facts.principal.as_ref()),
        key.to_owned(),
        kept.clone(),
    );
    audit.grant = Some(kept);
    let guard = InvocationGuard::bind(
        grants,
        permission.grant(),
        stamp,
        version.clone(),
        Some(deadline),
        call.cancel.clone(),
    )
    .map_err(|_| refused("withdrawn"))?;
    crate::grant_enforcement::track_invocation(&guard);

    let header = &call.frame.header;
    let gave_approval = Arc::new(AtomicBool::new(false));
    let activity = Arc::new(audit.call_log(call));
    let reads = Reads::under(
        grants,
        &call.gate,
        permission.grant(),
        token,
        permission.read_scope().clone(),
    );
    let admission = Admission {
        grants: Arc::clone(grants),
        agent_grants: Arc::clone(call.planes.agent_grants),
        #[cfg(any(test, ability_fixtures))]
        fixture: {
            let f = &abilities.ability_access_fixture;
            ChangeHooks {
                finish_change: f.finish_change.clone(),
                before_change_commit: f.before_change_commit.clone(),
                after_change_commit: f.after_change_commit.clone(),
                computer: f.computer,
            }
        },
        activity: Arc::clone(&activity),
        terminal: Arc::clone(&call.gate),
        turns,
        action: action.to_owned(),
        input,
        permission,
        reads,
        deadline: ChangeDeadline::new(deadline),
        invocation: format!("{}/{}/{}", header.channel, header.epoch, header.corr),
        guard: Arc::clone(&guard),
        cancel: call.cancel.clone(),
        desk: Arc::clone(call.planes.consent),
        live: call.live().ok(),
        gave_approval: Arc::clone(&gave_approval),
        route: Route {
            bind: call.bind_proof().map_err(|_| refused("withdrawn"))?,
            address: (header.channel, header.epoch),
            in_flight: call_context::ROUTE_GUARD.try_with(Arc::clone).ok(),
        },
    };
    // The worker can outlive the call, which must still count as running when
    // the Fonso is moved to another computer.
    let running = (call
        .planes
        .hold_move
        .as_ref()
        .ok_or_else(|| refused("withdrawn"))?)(call.facts);
    let operation = change.operation();
    let lost = move || {
        let lost_approval = gave_approval.load(Ordering::Acquire);
        Outcome::ChangeUncertain(Uncertain::new(operation).with_lost_approval(lost_approval))
    };
    host_command::run_change_worker(call, &guard, audit, activity, lost, async move {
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

/// A change whose Fonso may make changes. It stays bound to the opt-in it
/// started under, so turning changes off and on again refuses it.
pub(crate) struct Admission {
    grants: Arc<AbilityGrants>,
    agent_grants: Arc<crate::agent_grants::AgentGrants>,
    #[cfg(any(test, ability_fixtures))]
    fixture: ChangeHooks,
    activity: Arc<cerebellum_core::activity::CallLog>,
    pub(crate) terminal: Arc<dyn AbilityCall>,
    turns: ChangeSource,
    action: String,
    /// The decoded input as the Fonso sent it, for the helper's own decoding.
    input: Value,
    pub(crate) permission: ChangePermission,
    pub(crate) reads: Reads,
    deadline: ChangeDeadline,
    invocation: String,
    guard: Arc<InvocationGuard>,
    cancel: Option<CancelHandle>,
    desk: Arc<ConsentDesk>,
    /// The proof that the call may show a card. Absent when it may not.
    live: Option<LiveCall>,
    /// The person chose to always allow changes like this one, and that hasn't
    /// been saved. The answer for a worker that failed says so.
    gave_approval: Arc<AtomicBool>,
    route: Route,
}

#[cfg(any(test, ability_fixtures))]
struct ChangeHooks {
    finish_change: Option<TestFinish>,
    before_change_commit: Option<crate::RouteTestHandler>,
    after_change_commit: Option<Arc<dyn Fn() + Send + Sync>>,
    computer: Option<(&'static str, &'static str)>,
}

/// The connection the call came over.
struct Route {
    bind: Box<dyn crate::ability::routes::BindProof>,
    address: (u16, u32),
    /// Keeps the call counted as running until the change has ended.
    in_flight: Option<Arc<cerebellum_core::dispatch::InFlightGuard>>,
}

/// A change that needs only its answer, or that a standing rule allows. It is
/// no permission to save: the final check still has to pass against fresh facts.
pub struct Admitted {
    pub(crate) admission: Admission,
    /// Never a refusal.
    pub(crate) decision: Decision,
    pub(crate) offer: Option<ChangeOffer>,
    /// What the helper read, for the card and for the final comparison.
    pub(crate) inspection: Box<Inspection>,
    /// What the card shows, the helper saves and the saved item is compared
    /// with.
    pub(crate) expected: ExpectedResult,
    /// The complete text for the card. Absent when a standing rule allows the
    /// change. It holds the person's data, so it is never stored or logged.
    pub(crate) preview: Option<RenderedPreview>,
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
                self.grants
                    .authorized_read(&self.permission, item, || !self.terminal.stopped())
                    .map_err(change_error)?
                    .ok_or(Refusal::new("read_required"))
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
        let attempt = policy::Attempt {
            invocation_id: self.invocation.clone(),
            attempt_id: attempt_id.clone(),
            deadline: clock.at(self.deadline.last_start()),
        };
        let (decision, offer) = self
            .grants
            .decide_change(&self.permission, change, &facts, attempt, || {
                !self.terminal.stopped()
            })
            .map_err(change_error)?;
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
            .then(|| preview(pending, &inspection, &expected, self.computer()))
            .transpose()?;
        Ok(Admitted {
            admission: self,
            decision,
            offer,
            inspection,
            expected,
            preview,
            read,
            attempt_id,
            clock,
        })
    }

    fn picks(&self, token: Token) -> BTreeSet<String> {
        let stores = &self.permission.grant().picks.stores;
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
        let computer = self.permission.grant().machine_uuid.clone();
        let caller = Caller {
            computer: computer.ok_or(Refusal::new("changes_unavailable"))?,
            fonso: self.permission.grant().agent_id.clone(),
        };
        let generation = self.permission.generation();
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
        organizer_token(&self.permission.grant().ability)
    }

    /// The name and the time zone of this computer, for the card.
    fn computer(&self) -> (Option<String>, Option<String>) {
        #[cfg(any(test, ability_fixtures))]
        if let Some((name, zone)) = self.fixture.computer {
            return (Some(name.into()), Some(zone.into()));
        }
        this_computer()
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
        let frame = self.inspect_frame(token, picks)?;
        let reply = self
            .turns
            .inspect(&frame, self.deadline, &self.terminal)
            .await
            .map_err(|stop| self.stopped_by(stop))?;
        read(reply)
    }

    fn inspect_frame(
        &self,
        token: Token,
        picks: &BTreeSet<String>,
    ) -> Result<InspectChange, Refusal> {
        self.turns
            .inspect_frame(self.request(token, picks.clone()))
            .map_err(refused_frame)
    }

    fn request(&self, token: Token, scope: BTreeSet<String>) -> ChangeRequest {
        ChangeRequest {
            token,
            op: self.action.clone(),
            input: self.input.clone(),
            scope,
        }
    }

    fn stopped_by(&self, stop: ChangeStop) -> Refusal {
        match stop {
            ChangeStop::Cancelled => self.stopped(),
            ChangeStop::Expired => Refusal::new("expired"),
            ChangeStop::HelperUnavailable => Refusal::new("helper_unavailable"),
            #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
            ChangeStop::SourceRefused(code) => Refusal::new(code),
        }
    }
}

fn read(reply: InspectReply) -> Result<Box<Inspection>, Refusal> {
    match reply {
        InspectReply::Inspected { inspection } => Ok(inspection),
        InspectReply::Refused { code } => Err(refused_by_helper(code)),
    }
}

fn refused_frame(error: FrameError) -> Refusal {
    Refusal::new(match error {
        FrameError::TooLarge => "preview_too_large",
        FrameError::Invalid => "internal_error",
    })
}

fn organizer_token(name: &str) -> Option<Token> {
    match name {
        "@cortexkit/ability-calendar" => Some(Token::Calendar),
        "@cortexkit/ability-contacts" => Some(Token::Contacts),
        "@cortexkit/ability-reminders" => Some(Token::Reminders),
        #[cfg(all(notes_reviewed, organizer_changes_reviewed))]
        "@cortexkit/ability-notes" => Some(Token::Notes),
        _ => None,
    }
}

fn change_error(error: ChangeError) -> Refusal {
    Refusal::new(match error {
        ChangeError::Stopped => "cancelled",
        ChangeError::Unavailable | ChangeError::Store(_) => "changes_unavailable",
        ChangeError::NotAllowed => "writes_not_allowed",
        ChangeError::Withdrawn => "withdrawn",
        ChangeError::InvalidDecision => "internal_error",
    })
}

/// A change whose preview doesn't fit is refused before anybody is asked.
fn preview(
    pending: &Pending,
    inspection: &Inspection,
    expected: &ExpectedResult,
    (computer, zone): (Option<String>, Option<String>),
) -> Result<RenderedPreview, Refusal> {
    let preview = Preview {
        change: pending.change(),
        inspection,
        expected,
        sharing: pending.target().sharing(),
        computer: computer.as_deref(),
        zone: SourceTimeZone::from_iana_name(zone.as_deref()).ok(),
        shows_a_time: Default::default(),
    };
    preview.render().map_err(|error| {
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

async fn finish(admitted: Admitted) -> Outcome {
    #[cfg(any(test, ability_fixtures))]
    if let Some(finish) = admitted.admission.fixture.finish_change.clone() {
        return finish(admitted).await;
    }
    handover::finish(admitted).await
}
