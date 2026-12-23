//! The outer ability tool owns admission, grant lookup, and the reply.

#[cfg(any(test, organizer_changes_reviewed))]
mod change_replay;
pub(crate) mod host_command;
#[cfg(any(test, organizer_changes_reviewed))]
pub(crate) mod organizer;
mod release;
#[cfg(test)]
mod tests;
mod values;
pub(crate) use release::{send_replay, DeliveryGrant};

use std::sync::{atomic::AtomicBool, Arc};

use cerebellum_ability::{app_command::AppCommand, package::Package};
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
    /// The call was a command to another app, such as sending an email, or a
    /// change to the person's calendar, contacts or reminders. Its reply says
    /// what was done, never anything read from the app.
    command: bool,
    /// What the call had done, so that a refusal in place of its reply can say
    /// so. Set once the call finished.
    progress: Progress,
    /// The opt-in generation, for a change to Calendar, Reminders or Contacts.
    #[cfg(any(test, organizer_changes_reviewed))]
    change: Option<u64>,
}

/// What a resend of a finished ability call is answered with.
#[derive(Debug, PartialEq)]
pub(super) enum Replay {
    /// The kept reply.
    Kept,
    /// This refusal instead.
    Refused(Value),
    /// As if the reply of this finished change were no longer kept.
    #[cfg(any(test, organizer_changes_reviewed))]
    NotRetained,
    /// As if no reply was recorded for this change, which may have been made.
    #[cfg(any(test, organizer_changes_reviewed))]
    OutcomeUnknown,
}

#[cfg(test)]
impl KeptGrant {
    /// The grant of an installed ability that acted once.
    pub(crate) fn after_an_action(ability: &str, stamp: Stamp) -> Self {
        Self {
            ability: ability.into(),
            stamp,
            change: None,
            command: false,
            progress: Progress {
                host_calls: 1,
                acted: true,
            },
        }
    }
}

/// What a resend of a finished call gets. `body` is absent for an error frame,
/// and `state` is what the call record says. A change never gets a new refusal
/// here; see `change_replay`.
pub(super) async fn check_replay(
    planes: &Planes,
    agent: &str,
    body: Option<&Value>,
    #[cfg_attr(
        not(any(test, organizer_changes_reviewed)),
        allow(unused_variables, reason = "Only a change's reply depends on it")
    )]
    state: crate::journal::call_records::CallState,
    kept: Option<&KeptGrant>,
) -> Result<Replay, subc_protocol::ErrorBody> {
    let body = body.map(|body| body.get("structuredContent").unwrap_or(body));
    #[cfg(any(test, organizer_changes_reviewed))]
    if change_replay::is_change(kept, body) {
        return Ok(change_replay::check(planes, agent, body, state, kept));
    }
    let Some(body) = body else {
        return Ok(Replay::Kept);
    };
    Ok(match check_delivery(planes, agent, body, kept).await? {
        Some(refusal) => Replay::Refused(refusal),
        None => Replay::Kept,
    })
}

/// A finished call's reply can contain data read under the agent's grant.
/// Never deliver it after that grant stops covering: neither when it is first
/// sent, because the read takes time, nor when it is repeated.
///
/// `kept` decides which grant that is, not the reply: a failed call's reply
/// names no ability, but its message can still repeat what the ability read.
/// A reply without a kept grant is a refusal with a fixed text.
///
/// The reply of a command or a change is delivered whether or not the grant
/// still covers it. Hiding that an email went out could make the agent send it
/// again.
pub(super) async fn check_delivery(
    planes: &Planes,
    agent: &str,
    body: &Value,
    kept: Option<&KeptGrant>,
) -> Result<Option<Value>, subc_protocol::ErrorBody> {
    if kept.is_some_and(|kept| kept.command) {
        return Ok(None);
    }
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
    let refusal = match covering_row(planes, agent, name, stamp) {
        Ok(Some(_)) => return Ok(None),
        Ok(None) => grant_required(),
        Err(error) => error.into(),
    };
    match refusal {
        Failure::Reply(mut reply) => {
            if let Some(kept) = kept {
                kept.progress.annotate_failure(&mut reply);
            }
            Ok(Some(reply))
        }
        Failure::CommitInProgress => Err(reconcile::retryable_error()),
        Failure::Stopped => unreachable!("delivery refusals carry a reply"),
    }
}

/// The agent's current grant, if it is still the one with `stamp` and covers the
/// ability as it is now.
fn covering_row(
    planes: &Planes,
    agent: &str,
    name: &str,
    stamp: Option<Stamp>,
) -> Result<Option<GrantRow>, StoreError> {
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
    Ok(current.row.filter(|row| {
        stamp == Some(current.stamp)
            && version.is_some_and(|version| row.covers(&version.reach, version.acts))
    }))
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
    ingress: Ingress<'_>,
) -> Result<(), ModuleError> {
    let terminal = TerminalArbiter::current();
    let arbitrated = terminal.is_some();
    let gate = terminal.unwrap_or_else(|| Arc::new(TerminalArbiter::new(frame.clone())));
    let call = Call {
        frame,
        writer,
        facts,
        planes,
        gate,
        arbitrated,
        ingress,
        started: Instant::now(),
        deadline: crate::call_context::CALL_DEADLINE.try_with(|end| *end).ok(),
        cancel: planes.cancellations.get((
            frame.header.channel,
            frame.header.epoch,
            frame.header.corr,
        )),
    };
    let mut audit = Audit::default();
    let mut result = call.run(arguments, &mut audit).await;
    // What a built-in ability read must not leave after its permission ended.
    // Check before the audit row is written too, so the row names the refusal.
    // An installed ability made the same check when its program finished, and
    // every reply is checked once more as it is sent. The reply of a command or
    // a change says what was done, so it must arrive even then.
    let read = matches!(&result, Ok(reply)
        if !audit.host_work() && reply["ability"].as_str().is_some_and(reconcile::builtin));
    if read {
        result = Box::pin(call.recheck(result, audit.grant.as_ref())).await;
    }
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
    #[cfg(test)]
    let _ = AROUND_AUDIT_ROW.try_with(|at| at(false));
    let recorded = if audit.worker_owns {
        Ok(())
    } else {
        audit
            .record(
                &planes.browser,
                audit_identity(facts),
                outcome,
                call.started,
            )
            .await
    };
    #[cfg(test)]
    let _ = AROUND_AUDIT_ROW.try_with(|at| at(true));
    let suppress = if audit.host_work() {
        call.gate.has_chosen()
    } else {
        call.gate.gate.stopped()
            || planes
                .routes
                .get(frame.header.channel, frame.header.epoch)
                .is_none()
    };
    if suppress {
        return Ok(());
    }
    // Writing the audit row takes time.
    if read && recorded.is_ok() {
        result = Box::pin(call.recheck(result, audit.grant.as_ref())).await;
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
    let refused = reply.get("outcome").is_some();
    // A failed installed ability keeps its grant too: its message is the
    // guest's own text and can repeat what the guest read. A built-in's
    // refusals are fixed codes and texts.
    let kept = audit
        .grant
        .take()
        .filter(|grant| !refused || !reconcile::builtin(&grant.ability))
        .map(|grant| KeptGrant {
            progress: audit.progress,
            ..grant
        });
    let key = if audit.host_work() {
        call.ingress.key.map(str::to_owned)
    } else {
        crate::call_context::current_call_key()
    };
    let principal = crate::journal::call_records::principal_label(facts.principal.as_ref());
    if let (Some(kept), Some(key)) = (&kept, &key) {
        planes
            .calls
            .bind_ability_grant(principal.clone(), key.clone(), kept.clone());
    }
    if refused {
        audit.progress.annotate_failure(&mut reply);
    }
    if let Some(feature) = audit.setup_feature {
        planes.permission_setup.observe(facts, feature, || {
            crate::permission_setup::reader_observation(feature, &reply)
        });
    }
    let h = &frame.header;
    let address = (h.ver, h.channel, h.epoch, h.corr);
    // Only these replies can hold what was read. The other refusals are fixed
    // texts, and tell more than that the permission ended.
    let may_hold_a_reading = !refused || reply["outcome"] == "ability_failed";
    if let Some(kept) = kept.filter(|kept| !kept.command && may_hold_a_reading) {
        let record = key.map(|key| (principal, key));
        return Box::pin(release::send(
            planes, facts, writer, address, reply, kept, record,
        ))
        .await;
    }
    crate::send_tool_response(writer, h.ver, h.channel, h.epoch, h.corr, reply).await
}

#[cfg(all(test, ability_package_host_reviewed))]
tokio::task_local! {
    pub(crate) static OBSERVED_PROGRESS: std::cell::Cell<Option<(u32, bool)>>;
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static HOST_DECODED_AT: Instant;
    /// Runs when a call finished, with whether its audit row was written.
    pub(crate) static AROUND_AUDIT_ROW: Box<dyn Fn(bool) + Send>;
}

struct Call<'a> {
    frame: &'a Frame,
    writer: &'a mpsc::Sender<Frame>,
    facts: &'a AcceptedBindFacts,
    planes: &'a Planes,
    gate: Arc<TerminalArbiter>,
    arbitrated: bool,
    ingress: Ingress<'a>,
    started: Instant,
    deadline: Option<Instant>,
    cancel: Option<CancelHandle>,
}

#[derive(Default)]
pub(super) struct Ingress<'a> {
    original: Option<&'a [u8]>,
    key: Option<&'a str>,
    commit_point: Option<&'a AtomicBool>,
}

impl<'a> Ingress<'a> {
    pub(super) fn from_original(original: Option<&'a [u8]>) -> Self {
        Self {
            original,
            ..Self::default()
        }
    }

    pub(super) fn admitted(self, call: &'a crate::CallObservation) -> Self {
        Self {
            key: call.call_key.as_deref(),
            commit_point: Some(&call.commit_point),
            ..self
        }
    }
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
        if crate::ability::hidden_builtin(
            self.planes.management.abilities.platform,
            request.ability,
        ) {
            // Not an uninstall: resolving the name would remove its rows.
            return Err(self.unknown_ability(store, agent, false)?);
        }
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
                    return Err(self.unknown_ability(store, agent, catalog.is_some())?);
                }
                NamedResolution::Missing(missing) => return Err(refusal(missing.code())),
                NamedResolution::Invalid(error) => return Err(Failure::Reply(error.reply())),
            }
        };
        let package = resolved.package();
        let selected = resolved.selected();
        audit.resolved(package);
        let manifest = package.manifest();
        #[cfg(any(test, organizer_changes_reviewed))]
        if organizer::serves(self.planes, package, request.action) {
            let done = Box::pin(organizer::invoke(self, package, request.action, audit));
            return Ok(name_reply(done.await?, package, request.action));
        }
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
        let command = package
            .commands()
            .iter()
            .find(|command| command.operation() == action);
        let prepared = if let Some(command) = command {
            audit.command = Some(command.command());
            let original = self.begin_host_work()?;
            values::prepare_host_command(command, original, self.ingress.key, self.deadline)?
        } else {
            values::prepare(package, operation, request.input, self.deadline)?
        };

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
        audit.grant = Some(KeptGrant {
            ability: version.ability.clone(),
            stamp,
            #[cfg(any(test, organizer_changes_reviewed))]
            change: None,
            command: command.is_some(),
            progress: Progress::default(),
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
        if self.planes.management.abilities.platform == cerebellum_ability::tokens::Platform::MacOs
        {
            if let values::PreparedInput::Native(call) = &prepared {
                audit.setup_feature = Some(call.setup_feature());
            }
        }
        #[cfg(any(test, organizer_changes_reviewed))]
        let reads = organizer::reads::Reads::begin(&self.planes.management, &self.gate, &row);
        let result = Box::pin(self.invoke(prepared, operation, selected, &guard, audit)).await?;
        if command.is_none() {
            values::check_output(package, action, &result, self.deadline)?;
            #[cfg(any(test, organizer_changes_reviewed))]
            if let Some(reads) = reads {
                reads.record_reply(&result);
            }
            return Ok(
                json!({"ability": version.ability, "version": manifest["version"], "action": action, "result": result}),
            );
        }
        Ok(name_reply(result, package, action))
    }

    /// Mark the call as work the host does itself. Such work records the moment
    /// just before it changes anything, so without that record the call is
    /// known to have changed nothing. Returns the request's original bytes,
    /// which still show a repeated member that parsing would hide.
    fn begin_host_work(&self) -> Result<&[u8], Failure> {
        self.gate.note_host_command();
        if let Some(point) = self.ingress.commit_point {
            point.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        self.ingress
            .original
            .filter(|_| self.arbitrated)
            .ok_or_else(|| refusal("internal_error"))
    }

    /// Replace a finished read with a refusal if the grant it ran under ended
    /// or was replaced in the meantime.
    async fn recheck(
        &self,
        result: Result<Value, Failure>,
        kept: Option<&KeptGrant>,
    ) -> Result<Value, Failure> {
        let reply = result?;
        let agent = agent(self.facts).expect("a call that read a store has an agent");
        match check_delivery(self.planes, agent, &reply, kept).await {
            Ok(None) => Ok(reply),
            Ok(Some(refusal)) => Err(Failure::Reply(refusal)),
            Err(_) => Err(Failure::CommitInProgress),
        }
    }

    fn unknown_ability(
        &self,
        store: &crate::ability_grants::AbilityGrants,
        agent: &str,
        catalog_locked: bool,
    ) -> Result<Failure, StoreError> {
        // A built-in lookup doesn't need the catalog lock, but its suggestions
        // also include installed abilities.
        let catalog = reconcile::installations(self.planes)?;
        let _commit = catalog
            .filter(|_| !catalog_locked)
            .map(reconcile::Reconciler::serving)
            .transpose()?;
        let abilities = listed_abilities(
            store,
            self.planes,
            catalog,
            agent,
            ListView::Unknown,
            || !self.gate.gate.stopped(),
        )?;
        Ok(Failure::Reply(
            json!({"outcome": "ability_unknown", "detail": {"abilities": abilities}}),
        ))
    }

    async fn invoke(
        &self,
        prepared: values::PreparedInput<'_>,
        _operation: &Value,
        _selected: Option<&reconcile::SelectedCopy>,
        guard: &Arc<InvocationGuard>,
        audit: &mut Audit,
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
                        || audit.progress.host_calls += 1,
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
                        &mut audit.progress,
                    )
                    .await
                }
                #[cfg(not(ability_package_host_reviewed))]
                {
                    guard.end("ability_host_unavailable");
                    Err(refusal("ability_host_unavailable"))
                }
            }
            values::PreparedInput::HostCommand(command, args) => {
                Box::pin(host_command::invoke(self, command, args, guard, audit)).await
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
            // No program's call is ever suspended on an ability card.
            CallAnswer::Desk(InCall::Settled(ending) | InCall::LeftToProgram(ending)) => {
                Err(desk_failure(ending))
            }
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

/// Add what was called to the result of work the host did itself.
fn name_reply(mut reply: Value, package: &Package, action: &str) -> Value {
    let manifest = package.manifest();
    reply["ability"] = manifest["name"].clone();
    reply["version"] = manifest["version"].clone();
    reply["action"] = json!(action);
    reply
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
    command: Option<AppCommand>,
    /// The call is a change to Calendar, Reminders or Contacts.
    #[cfg(any(test, organizer_changes_reviewed))]
    change: bool,
    /// What such a change notes for its row while it runs.
    #[cfg(any(test, organizer_changes_reviewed))]
    change_row: Arc<organizer::ChangeRow>,
    worker_owns: bool,
    progress: Progress,
    /// Set once a covering grant is found and the ability is about to run.
    grant: Option<KeptGrant>,
    residual_message: bool,
    review_id: Option<String>,
    setup_feature: Option<crate::permission_setup::Feature>,
}

/// A journal row about one ability call.
fn journal_row(identity: JournalIdentity, mut detail: Value, outcome: &str) -> JournalEntry {
    detail["event"] = json!(crate::flat_tools::ABILITY_USE);
    detail["outcome"] = json!(outcome);
    JournalEntry {
        format_version: crate::journal::FORMAT_VERSION.into(),
        sequence: 0,
        phase: Phase::PolicyEvent,
        identity,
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
    }
}

fn audit_identity(facts: &AcceptedBindFacts) -> JournalIdentity {
    JournalIdentity {
        principal: crate::principal_label(&facts.principal),
        ..crate::browser::journal_identity(&facts.identity)
    }
}

impl Audit {
    /// Whether the host does the work itself instead of only reading.
    fn host_work(&self) -> bool {
        #[cfg(any(test, organizer_changes_reviewed))]
        if self.change {
            return true;
        }
        self.command.is_some()
    }

    fn resolved(&mut self, package: &Package) {
        self.resolved = Some(json!({
            "ability": package.manifest()["name"], "version": package.manifest()["version"],
            "package_digest": package.package_digest(),
        }));
    }

    async fn record(
        &self,
        browser: &crate::browser::BrowserPlane,
        identity: JournalIdentity,
        outcome: &str,
        started: Instant,
    ) -> Result<(), crate::journal::JournalError> {
        let mut detail = self.resolved.clone().unwrap_or_else(|| json!({}));
        if self.resolved.is_some() {
            detail["host_calls"] = json!(self.progress.host_calls);
        }
        if let Some(operation) = &self.operation {
            detail["operation"] = json!(operation);
        }
        if let Some(command) = self.command {
            detail["command"] = json!(command.spec().command);
        }
        if let Some(review_id) = &self.review_id {
            detail["review_id"] = json!(review_id);
        }
        #[cfg(any(test, organizer_changes_reviewed))]
        self.change_row.add_to(&mut detail);
        if self.residual_message {
            detail["residual_message"] = json!(true);
        }
        detail["duration_ms"] = json!(started.elapsed().as_millis() as u64);
        browser
            .with_ability_journal(|store| {
                let Some(store) = store else { return Ok(()) };
                store.commit_policy_event(journal_row(identity, detail, outcome))
            })
            .await
    }
}
