//! The outer ability tool owns admission, grant lookup, and the reply.

#[cfg(test)]
mod tests;
mod values;

use std::sync::Arc;

use cerebellum_ability::package::Package;
use serde_json::{json, Value};
use tokio::{sync::mpsc, time::Instant};

use crate::{
    ability_catalog::reconcile::{self, CatalogIdentity},
    ability_grants::{
        card_picks::OfferedPicks,
        turn_on::{AbilityVersion, CallAnswer, CallChoices, FilingError, TurnOnSettlement},
        GrantRow, InvocationGuard, NamedResolution, Stamp, StoreError,
    },
    ability_runtime::{grant_required, refusal, Failure, Progress},
    cingulate_client::desk::{self, Ending, InCall, LetGo, NoCard},
    journal::{GoverningObservation, GrantDecision, JournalEntry, JournalIdentity, Phase},
    management_dispatch::ability_access::{
        listed_abilities, pick_refusal, resolve_local, resolve_package, ListView,
    },
    private_content::{self, Source},
    AcceptedBindFacts, CancelHandle, Frame, ModuleError, Planes, TerminalArbiter,
};

pub(super) fn is_request(frame: &Frame) -> bool {
    serde_json::from_slice::<Value>(&frame.body)
        .is_ok_and(|body| body["name"] == crate::flat_tools::ABILITY_USE)
}

/// The grant a call ran under, kept with its reply.
#[derive(Clone, Debug)]
pub struct KeptGrant {
    ability: String,
    stamp: Stamp,
}

/// A finished call's reply can contain data read under the agent's grant.
/// Never deliver it after that grant stops covering: neither when it is first
/// sent, because writing its marks takes time, nor when it is repeated.
///
/// `kept` decides which grant that is, not the reply: a failed call's reply
/// names no ability, but its message can still repeat what the ability read.
/// A reply without a kept grant is a refusal with a fixed text.
pub(super) async fn check_delivery(
    planes: &Planes,
    agent: &str,
    body: &Value,
    kept: Option<&KeptGrant>,
) -> Result<Option<Value>, subc_protocol::ErrorBody> {
    let body = body.get("structuredContent").unwrap_or(body);
    let stamp = kept.map(|kept| kept.stamp);
    let Some(name) = kept
        .map(|kept| kept.ability.as_str())
        .or_else(|| body.get("ability").and_then(Value::as_str))
    else {
        return Ok(None);
    };
    if !reconcile::builtin(name) {
        crate::ability_catalog::reconcile_in_call(planes).await;
    }
    let result = (|| {
        let store = planes
            .management
            .ability_grants
            .as_ref()
            .ok_or(StoreError::DataHomeUnavailable)?;
        let catalog = reconcile::catalog(planes, name)?;
        let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
        let current = store.snapshot(agent, name)?;
        let version = resolve_package(planes, catalog, name)
            .ok()
            .flatten()
            .map(|resolved| AbilityVersion::from_package(resolved.package()));
        Ok::<_, StoreError>(
            stamp == Some(current.stamp)
                && version.is_some_and(|version| {
                    current
                        .row
                        .is_some_and(|row| row.covers(&version.reach, version.acts))
                }),
        )
    })();
    let refusal = match result {
        Ok(true) => return Ok(None),
        Ok(false) => grant_required(),
        Err(error) => error.into(),
    };
    match refusal {
        Failure::Reply(reply) => Ok(Some(reply)),
        Failure::CommitInProgress => Err(reconcile::retryable_error()),
        Failure::Stopped => unreachable!("delivery refusals carry a reply"),
    }
}

pub(super) fn agent(facts: &AcceptedBindFacts) -> Option<&str> {
    let head = facts.head_context();
    let stamp = head.scope.as_ref()?;
    // Basal runs flows for agents; its bind project is not the agent's identity.
    // The accepted flow route must delegate to the agent identified by the stamp.
    let eligible = if facts.flow_id.is_some() {
        cerebellum_core::identity::flow_carrier_admitted(stamp, &head.principal)
            && head.acts_as_agent
    } else {
        stamp.owner_authorized
            && cerebellum_core::principal::is_prefrontal(&stamp.owner)
            && (cerebellum_core::principal::admits_session_calls(&head.principal)
                || (head.is_runner_head_route() && head.acts_as_agent))
            && stamp.attributes.flow_id.is_none()
    };
    let agent = stamp.attributes.agent_id.as_deref()?;
    (eligible
        && head.agent_project_id_attested
        && agent == head.identity.agent_project_id
        && !agent.is_empty())
    .then_some(agent)
}

pub(super) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    arguments: Option<&Value>,
) -> Result<(), ModuleError> {
    let gate =
        TerminalArbiter::current().unwrap_or_else(|| Arc::new(TerminalArbiter::new(frame.clone())));
    let call = Call {
        frame,
        writer,
        facts,
        planes,
        gate,
        deadline: crate::call_context::CALL_DEADLINE.try_with(|end| *end).ok(),
        cancel: planes.cancellations.get((
            frame.header.channel,
            frame.header.epoch,
            frame.header.corr,
        )),
    };
    let mut audit = Audit::default();
    let started = Instant::now();
    let result = call.run(arguments, &mut audit).await;
    #[cfg(all(test, ability_package_host_reviewed))]
    let _ = OBSERVED_PROGRESS.try_with(|progress| {
        progress.set(Some((audit.progress.host_calls, audit.progress.acted)));
    });
    let outcome = match &result {
        Ok(_) => "ok",
        Err(Failure::Reply(body)) => body["outcome"].as_str().expect("typed refusal"),
        Err(Failure::CommitInProgress) => "unavailable",
        Err(Failure::Stopped) => "stopped",
    };
    let recorded = audit
        .record(&call, outcome, started.elapsed().as_millis())
        .await;
    if call.gate.gate.stopped()
        || planes
            .routes
            .get(frame.header.channel, frame.header.epoch)
            .is_none()
    {
        return Ok(());
    }
    let mut reply = match result {
        Ok(reply) if recorded.is_ok() => reply,
        Ok(_) => json!({"outcome": "journal_unavailable"}),
        Err(Failure::CommitInProgress) => {
            let h = &frame.header;
            return crate::tool_provider::send_error(
                reconcile::retryable_error(),
                (h.ver, h.channel, h.epoch, h.corr),
                writer,
            )
            .await;
        }
        Err(Failure::Stopped) => return Ok(()),
        Err(Failure::Reply(reply)) => reply,
    };
    let h = &frame.header;
    let address = (h.ver, h.channel, h.epoch, h.corr);
    let refused = reply.get("outcome").is_some();
    // A built-in ability's successful reply is the store's own answer. Its
    // refusals are fixed codes and texts, sent without one.
    let store_answer = audit.native_answer && !refused;
    if store_answer {
        audit.progress.private_sources = vec![Source::DesktopApp];
    }
    // A failed installed ability keeps its grant and sources: its message is
    // the guest's own text and can repeat what the guest read.
    let kept = audit
        .grant
        .take()
        .filter(|grant| !refused || !reconcile::builtin(&grant.ability));
    let sources = std::mem::take(&mut audit.progress.private_sources);
    if let Some(key) = crate::call_context::current_call_key() {
        planes.calls.bind_ability_reply(
            crate::journal::call_records::principal_label(facts.principal.as_ref()),
            key,
            kept.clone(),
            sources.clone(),
        );
    }
    if refused {
        audit.progress.annotate_failure(&mut reply);
    }
    if store_answer {
        // The store's own answer is private whatever it holds: an empty page
        // or a list of accounts marks like any other. An installed ability's
        // marks were written when its invocation ended.
        private_content::write_delivery_marks(planes, facts, &sources).await;
    }
    if !sources.is_empty() {
        let agent = agent(facts).expect("a call that read private content has an agent");
        // Boxed so that this future adds little to the serving thread's stack.
        match Box::pin(check_delivery(planes, agent, &reply, kept.as_ref())).await {
            Ok(None) => {}
            Ok(Some(refusal)) => {
                reply = refusal;
                audit.progress.annotate_failure(&mut reply);
            }
            Err(error) => return crate::tool_provider::send_error(error, address, writer).await,
        }
    }
    crate::send_tool_response(writer, h.ver, h.channel, h.epoch, h.corr, reply).await
}

#[cfg(all(test, ability_package_host_reviewed))]
tokio::task_local! {
    pub(crate) static OBSERVED_PROGRESS: std::cell::Cell<Option<(u32, bool)>>;
}

struct Call<'a> {
    frame: &'a Frame,
    writer: &'a mpsc::Sender<Frame>,
    facts: &'a AcceptedBindFacts,
    planes: &'a Planes,
    gate: Arc<TerminalArbiter>,
    deadline: Option<Instant>,
    cancel: Option<CancelHandle>,
}

impl Call<'_> {
    async fn run(&self, arguments: Option<&Value>, audit: &mut Audit) -> Result<Value, Failure> {
        let agent = agent(self.facts).ok_or_else(|| refusal("ability_agent_required"))?;
        if let Some(name) = arguments.and_then(|args| args["ability"].as_str()) {
            if !reconcile::builtin(name) {
                crate::ability_catalog::reconcile_in_call(self.planes).await;
            }
            if let Some(catalog) = reconcile::catalog(self.planes, name)? {
                catalog.check_serving()?;
            }
        }
        let store = self
            .planes
            .management
            .ability_grants
            .as_ref()
            .ok_or(StoreError::DataHomeUnavailable)?;
        store.check_usable()?;

        let version = |name: &str| {
            resolve_local(self.planes, name)
                .ok()
                .flatten()
                .as_ref()
                .map(AbilityVersion::from_package)
        };
        let publish = |change| self.planes.calls.events.ability_access_changed(change);
        let choices = CallChoices {
            planes: self.planes,
            facts: self.facts,
            gate: self.gate.clone(),
        };
        let settlement = TurnOnSettlement {
            grants: store,
            resolve: &version,
            choices: &choices,
            publish: &publish,
            catalog: self
                .planes
                .catalog
                .as_ref()
                .and_then(|consumer| consumer.installations()),
        };
        let live = if self.facts.flow_id.is_none() {
            crate::consent_drain::live_call(self.frame, self.facts, self.planes).ok()
        } else {
            None
        };
        if let Some(live) = &live {
            settlement
                .drain_before_lookup(
                    &self.planes.consent_drain,
                    &self.planes.consent,
                    live,
                    Some(&self.planes.calls),
                )
                .await
                .map_err(desk_failure)?;
        }
        if self.gate.gate.stopped() {
            return Err(Failure::Stopped);
        }

        let request = values::Arguments::parse(arguments)?;
        let (resolved, grant) = {
            let catalog = reconcile::catalog(self.planes, request.ability)?;
            let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
            match store.resolve_named(
                agent,
                request.ability,
                || resolve_package(self.planes, catalog, request.ability),
                |_| Default::default(),
                publish,
            )? {
                NamedResolution::Resolved { ability, grant } => {
                    if let (Some(catalog), Some(selected)) = (catalog, ability.selected()) {
                        audit._copy_hold = Some(Arc::clone(&selected.copy));
                        if grant.row.is_none() && catalog.withdrawn(agent, request.ability)? {
                            return Err(refusal("ability_off"));
                        }
                    }
                    (ability, *grant)
                }
                NamedResolution::Missing(missing) if missing.code() == "ability_unknown" => {
                    // A built-in unlisted on this platform does not take the catalog lock
                    // during lookup, but its suggestions still include applied roots.
                    let listing_catalog = reconcile::installations(self.planes)?;
                    let _listing_commit = if catalog.is_none() {
                        listing_catalog
                            .map(reconcile::Reconciler::serving)
                            .transpose()?
                    } else {
                        None
                    };
                    let abilities = listed_abilities(
                        store,
                        self.planes,
                        listing_catalog,
                        agent,
                        ListView::Unknown,
                    )?;
                    return Err(Failure::Reply(
                        json!({"outcome": "ability_unknown", "detail": {"abilities": abilities}}),
                    ));
                }
                NamedResolution::Missing(missing) => return Err(refusal(missing.code())),
                NamedResolution::Invalid(error) => return Err(Failure::Reply(error.reply())),
            }
        };
        let package = resolved.package();
        let selected = resolved.selected();
        audit.resolved(package);
        let manifest = package.manifest();
        let operation = operations(package)
            .iter()
            .find(|op| op["name"] == request.action)
            .ok_or_else(|| {
                Failure::Reply(json!({"outcome": "ability_unknown_action",
                "detail": {"operations": operation_names(package)}}))
            })?;
        let action = operation["name"]
            .as_str()
            .expect("validated operation name");
        audit.operation = Some(action.to_owned());
        let prepared = values::prepare(package, operation, request.input, self.deadline)?;

        let version = AbilityVersion::from_package(package);
        let (row, stamp) = match grant
            .row
            .filter(|row| row.covers(&version.reach, version.acts))
        {
            Some(row) => (Box::new(row), grant.stamp),
            None if self.facts.flow_id.is_some() => return Err(grant_required()),
            None => {
                let live = live
                    .as_ref()
                    .ok_or_else(|| desk_failure(Ending::NoCard(NoCard::NoAgentSession)))?;
                let identity = selected.map(|selected| &selected.identity);
                Box::pin(self.turn_on(live, &settlement, package, &version, agent, identity))
                    .await?
            }
        };
        let native = matches!(prepared, values::PreparedInput::Native(_));
        audit.grant = Some(KeptGrant {
            ability: version.ability.clone(),
            stamp,
        });
        let guard = InvocationGuard::bind(
            store,
            &row,
            stamp,
            version.clone(),
            self.deadline,
            self.cancel.clone(),
        )?;
        crate::grant_enforcement::track_invocation(&guard);
        let result =
            Box::pin(self.invoke(prepared, operation, selected, &guard, &mut audit.progress))
                .await?;
        values::check_output(package, action, &result, self.deadline)?;
        audit.native_answer = native;
        Ok(
            json!({"ability": version.ability, "version": manifest["version"], "action": action, "result": result}),
        )
    }

    async fn invoke(
        &self,
        prepared: values::PreparedInput<'_>,
        _operation: &Value,
        _selected: Option<&reconcile::SelectedCopy>,
        guard: &Arc<InvocationGuard>,
        progress: &mut Progress,
    ) -> Result<Value, Failure> {
        match prepared {
            values::PreparedInput::Native(call) => {
                let result = self
                    .planes
                    .management
                    .abilities
                    .read_guarded(
                        &self.planes.browser,
                        self.facts,
                        self.gate.clone(),
                        call,
                        guard,
                        || progress.host_calls += 1,
                    )
                    .await;
                guard.end(match &result {
                    Ok(Some(_)) => "ok",
                    Ok(None) => "cancelled",
                    Err((code, _)) => code,
                });
                result
                    .map_err(|(code, message)| match code {
                        "ability_grant_required" => grant_required(),
                        "ability_out_of_reach" => {
                            Failure::Reply(json!({"outcome": code, "detail": {"kind": "store"}}))
                        }
                        "cancelled" => Failure::Stopped,
                        _ if message.is_empty() => refusal(code),
                        _ => Failure::Reply(json!({"outcome": code, "message": message})),
                    })?
                    .ok_or(Failure::Stopped)
            }
            values::PreparedInput::Packaged {
                input: _input,
                module: _module,
            } => {
                #[cfg(ability_package_host_reviewed)]
                {
                    // Wire calls always carry their admitted deadline, including
                    // time already spent on preparation and consent.
                    let deadline = self.deadline.ok_or_else(|| refusal("ability_deadline"))?;
                    let module = match _selected {
                        Some(selected) => crate::ability_runtime::GuestModule::Installed(
                            Arc::clone(&selected.copy),
                        ),
                        #[cfg(feature = "test-support")]
                        None => crate::ability_runtime::GuestModule::Fixture(_module.to_vec()),
                        #[cfg(not(feature = "test-support"))]
                        None => {
                            guard.end("ability_host_unavailable");
                            return Err(refusal("ability_host_unavailable"));
                        }
                    };
                    self.gate.register_packaged_invocation();
                    crate::ability_runtime::Invocation {
                        planes: self.planes,
                        facts: self.facts,
                        terminal: Arc::clone(&self.gate),
                        guard: Arc::clone(guard),
                        cancel: self.cancel.clone(),
                        deadline,
                        request: (
                            self.frame.header.channel,
                            self.frame.header.epoch,
                            self.frame.header.corr,
                        ),
                        acts: _operation["acts"]
                            .as_bool()
                            .expect("validated operation acts"),
                    }
                    .run(
                        module,
                        _operation["name"]
                            .as_str()
                            .expect("validated operation name")
                            .to_owned(),
                        _input,
                        progress,
                    )
                    .await
                }
                #[cfg(not(ability_package_host_reviewed))]
                {
                    guard.end("ability_host_unavailable");
                    Err(refusal("ability_host_unavailable"))
                }
            }
        }
    }

    async fn turn_on(
        &self,
        live: &crate::cingulate_client::live_call::LiveCall,
        settlement: &TurnOnSettlement<'_>,
        package: &Package,
        version: &AbilityVersion,
        agent: &str,
        identity: Option<&CatalogIdentity>,
    ) -> Result<(Box<GrantRow>, Stamp), Failure> {
        let mut session = self
            .planes
            .consent
            .session(live)
            .await
            .map_err(|error| desk_failure(Ending::of_refusal(&error)))?;
        let picks = OfferedPicks::read_attended_miss(
            &session,
            self.planes,
            self.facts,
            self.gate.clone(),
            &version.reach,
            |_| None,
        )
        .await
        .map_err(|error| pick_refusal(error).map_or(Failure::Stopped, Failure::Reply))?;
        let name = match self.planes.management.ability_fleet_identity() {
            Some(fleet) => fleet.name(agent).await,
            None => None,
        };
        if let Some(catalog) = reconcile::catalog(self.planes, &version.ability)? {
            catalog.check_serving()?;
        }
        let filing = settlement
            .grants
            .file_turn_on_with_identity(&mut session, package, picks, name.as_deref(), identity)
            .await
            .map_err(|error| match error {
                FilingError::Store(error) => error.into(),
                FilingError::Desk(ending) => desk_failure(ending),
            })?;

        let h = &self.frame.header;
        let context =
            crate::consent_context(self.planes, self.facts, self.writer, h.channel, h.epoch);
        let _parked = context
            .park_guard
            .as_ref()
            .map(|guard| guard.park_on_consent());
        let _park_clock = crate::computer_capability::park_clock();
        let mut drain = context.drain.clone();
        let cancelled = async {
            tokio::select! {
                biased;
                _ = drain.wait_for(|draining| *draining) => LetGo::Withdraw,
                _ = self.gate.watch_reply() => {
                    if context.route.route_open() && context.route.conversation_open() {
                        LetGo::Detach
                    } else {
                        LetGo::Withdraw
                    }
                }
            }
        };
        let answer = settlement
            .await_filed(&mut session, &filing, context.park_limit, cancelled)
            .await;
        if let Some(reply) = answer.denial_reply() {
            return Err(Failure::Reply(reply));
        }
        match answer {
            CallAnswer::Covered { row, stamp } => Ok((row, stamp)),
            CallAnswer::Store(error) => Err(error.into()),
            CallAnswer::Desk(InCall::Pending { ask_id }) => {
                Err(Failure::Reply(desk::pending_reply(&ask_id)))
            }
            CallAnswer::Desk(InCall::Settled(ending)) => Err(desk_failure(ending)),
            CallAnswer::Desk(InCall::Cancelled | InCall::RouteClosed) => Err(Failure::Stopped),
            CallAnswer::Denied(_) => unreachable!("denials carry a reply"),
        }
    }
}

fn desk_failure(ending: Ending) -> Failure {
    match ending {
        Ending::NoCard(NoCard::CallEnded) => Failure::Stopped,
        Ending::NoCard(why @ (NoCard::AbilityCardUnsupported | NoCard::AbilityCardBusy)) => {
            Failure::Reply(json!({"outcome": why.reason(), "remedy": why.remedy()}))
        }
        Ending::NoCard(why) => Failure::Reply(json!({
            "outcome": "consent_unavailable", "detail": {"reason": why.reason()}, "remedy": why.remedy(),
        })),
        _ => refusal("consent_unavailable"),
    }
}

fn operations(package: &Package) -> &[Value] {
    package.manifest()["operations"]
        .as_array()
        .expect("validated operations")
}

fn operation_names(package: &Package) -> Vec<&Value> {
    operations(package)
        .iter()
        .map(|operation| &operation["name"])
        .collect()
}

#[derive(Default)]
struct Audit {
    // Keep the installed copy held through audit and reply, not just guest execution.
    _copy_hold: Option<Arc<crate::ability_catalog::copy_store::LoadedCopy>>,
    resolved: Option<Value>,
    operation: Option<String>,
    progress: Progress,
    /// Set once a covering grant is found and the ability is about to run.
    grant: Option<KeptGrant>,
    /// A built-in ability answered, straight from a personal store.
    native_answer: bool,
}

impl Audit {
    fn resolved(&mut self, package: &Package) {
        self.resolved = Some(json!({
            "ability": package.manifest()["name"], "version": package.manifest()["version"],
            "package_digest": package.package_digest(),
        }));
    }

    async fn record(
        &self,
        call: &Call<'_>,
        outcome: &str,
        duration_ms: u128,
    ) -> Result<(), crate::journal::JournalError> {
        let mut detail = self.resolved.clone().unwrap_or_else(|| json!({}));
        if self.resolved.is_some() {
            detail["host_calls"] = json!(self.progress.host_calls);
        }
        if let Some(operation) = &self.operation {
            detail["operation"] = json!(operation);
        }
        detail["event"] = json!(crate::flat_tools::ABILITY_USE);
        detail["outcome"] = json!(outcome);
        detail["duration_ms"] = json!(duration_ms as u64);
        call.planes
            .browser
            .with_ability_journal(|store| {
                let Some(store) = store else { return Ok(()) };
                store.commit_policy_event(JournalEntry {
                    format_version: crate::journal::FORMAT_VERSION.into(),
                    sequence: 0,
                    phase: Phase::PolicyEvent,
                    identity: JournalIdentity {
                        principal: crate::principal_label(&call.facts.principal),
                        ..crate::browser::journal_identity(&call.facts.identity)
                    },
                    capability: None,
                    intent_redacted: None,
                    requested_severity: None,
                    effective_severity: None,
                    grant_decision: GrantDecision::not_reached(),
                    governing_observation: GoverningObservation::observation_not_required(),
                    action: None,
                    locator: None,
                    snapshot_ids: Vec::new(),
                    outcome: None,
                    payload: None,
                    detail: Some(detail),
                })
            })
            .await
    }
}
