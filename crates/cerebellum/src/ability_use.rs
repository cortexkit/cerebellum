//! The outer ability tool owns admission, grant lookup, and the reply.

#[cfg(any(test, organizer_changes_reviewed))]
pub(super) mod change_replay;
mod filing_scope;
pub(crate) mod host_command;
mod mail_address;
#[cfg(any(test, organizer_changes_reviewed))]
pub(crate) mod organizer;
pub(crate) mod release;
#[cfg(test)]
mod tests;
mod values;
pub(crate) use release::DeliveryGrant;

use std::sync::{atomic::AtomicBool, Arc};

use cerebellum_ability::package::Package;
use cerebellum_core::activity::{CallLog, Code, Place};
use serde_json::{json, Value};
use subc_protocol::scope::ScopeKind;
use tokio::{sync::mpsc, time::Instant};

use crate::ability::call::{AbilityCall, ABILITY_CALL};
use crate::{
    ability::activity,
    ability_catalog::{
        lookup,
        reconcile::{self, CatalogIdentity},
    },
    ability_grants::{
        card_picks::OfferedPicks,
        mail_limit::{self, AdmittedCall},
        turn_on::{AbilityVersion, CallAnswer, FilingError, OfferLookup, TurnOnSettlement},
        GrantRow, GuardRefusal, InvocationGuard, NamedResolution, Stamp, StoreError,
    },
    ability_runtime::{grant_required, refusal, Failure, Progress},
    cingulate_client::desk::{self, Ending, InCall, LetGo, NoCard},
    management_dispatch::ability_access::pick_refusal,
    AcceptedBindFacts, CancelHandle, Frame, ModuleError,
};

#[derive(Clone, Copy)]
pub(crate) struct LookupServices<'a> {
    pub(crate) catalog: Option<&'a crate::ability_catalog::Consumer>,
    pub(crate) abilities: &'a crate::ability_access::managed::Abilities,
}

type ConsentContext<'a> = dyn Fn() -> crate::computer_grants::ConsentContext + Send + Sync + 'a;
type ListUnknown<'a> = dyn Fn(
        &crate::ability_grants::AbilityGrants,
        Option<&reconcile::Reconciler>,
        &str,
    ) -> Result<Vec<Value>, StoreError>
    + Send
    + Sync
    + 'a;
pub(crate) type SendStored<'a> = dyn Fn(
        crate::egress::StoredReply,
    )
        -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), ModuleError>> + Send + 'a>>
    + Send
    + Sync
    + 'a;

pub(crate) struct Services<'a> {
    pub(crate) lookup: LookupServices<'a>,
    pub(crate) activity: &'a cerebellum_core::activity::ActivityLog,
    #[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
    pub(crate) agent_data: &'a crate::agent_data::Participant,
    pub(crate) calls: &'a Arc<crate::journal::call_records::CallRecords>,
    pub(crate) cancellations: &'a crate::request_cancellations::RequestCancellations,
    pub(crate) consent: &'a Arc<crate::cingulate_client::desk::ConsentDesk>,
    pub(crate) consent_drain: &'a Arc<crate::consent_drain::ConsentDrain>,
    pub(crate) mail_address: &'a Option<Arc<crate::mail_address::MailWorker>>,
    #[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
    pub(crate) agent_grants: &'a Arc<crate::agent_grants::AgentGrants>,
    pub(crate) permission_setup: &'a Arc<crate::permission_setup::Signals>,
    pub(crate) routes: &'a Arc<crate::RouteBindings>,
    pub(crate) consent_context: Box<ConsentContext<'a>>,
    pub(crate) list_unknown: Box<ListUnknown<'a>>,
    pub(crate) send_stored: Box<SendStored<'a>>,
    #[cfg(ability_package_host_reviewed)]
    pub(crate) invocation:
        Box<dyn Fn() -> crate::ability_runtime::InvocationServices + Send + Sync + 'a>,
}

impl Services<'_> {
    fn ability_pick_source(&self) -> crate::ability::choices::PickSource<'_> {
        crate::ability::choices::PickSource {
            plane: &self.lookup.abilities.abilities,
            activity: self.activity,
        }
    }
}

/// The tools whose calls run under an ability's permission. Their replies are
/// kept with that permission, which is checked again before a resend.
pub(crate) fn runs_under_grant(tool: Option<&str>) -> bool {
    matches!(
        tool,
        Some(crate::flat_tools::ABILITY_USE | crate::mail_address::tool::NAME)
    )
}

/// Calls that run under an ability's permission. They decide themselves whether
/// to read the person's waiting answers.
pub(super) fn is_request(frame: &Frame) -> bool {
    serde_json::from_slice::<Value>(&frame.body)
        .is_ok_and(|body| runs_under_grant(body["name"].as_str()))
}

/// The grant a call ran under, kept with its reply.
#[derive(Clone, Debug)]
pub struct KeptGrant {
    ability: String,
    stamp: Stamp,
    /// The call was a command that does something, such as sending an email or
    /// exporting a picture. Its reply says what was done, so it is always
    /// delivered. This depends on what the command does: one that only reads
    /// from its app, such as listing the open documents, is a reading like any
    /// other (see `AppCommand::only_reads`).
    command: bool,
    /// What the call had done, so that a refusal in place of its reply can say
    /// so. Set once the call finished.
    progress: Progress,
    /// The opt-in generation, for a change to Calendar, Reminders or Contacts.
    #[cfg(any(test, organizer_changes_reviewed))]
    change: Option<u64>,
}

/// What a resend of a finished ability call is answered with.
#[cfg(any(test, organizer_changes_reviewed))]
#[derive(Debug, PartialEq)]
pub(super) enum Replay {
    /// The kept reply.
    Kept,
    /// As if the reply of this finished change were no longer kept.
    NotRetained,
    /// As if no reply was recorded for this change, which may have been made.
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

impl KeptGrant {
    pub(crate) fn release_stamp(&self) -> (&str, Stamp) {
        (&self.ability, self.stamp)
    }

    pub(crate) async fn reconcile_for_replay(&self, lookup: LookupServices<'_>) {
        if !self.command && !reconcile::builtin(&self.ability) {
            crate::ability_catalog::reconcile_in_call(lookup.catalog).await;
        }
    }

    pub(crate) fn new(ability: &str, stamp: Stamp) -> Self {
        Self {
            ability: ability.to_owned(),
            stamp,
            #[cfg(any(test, organizer_changes_reviewed))]
            change: None,
            command: false,
            progress: Progress::default(),
        }
    }

    /// Whether the permission the call ran under is still in force, unchanged.
    pub(crate) fn still_covers(
        &self,
        planes: LookupServices<'_>,
        agent: &str,
    ) -> Result<bool, StoreError> {
        covers(planes, agent, &self.ability, Some(self.stamp))
    }
}

fn covers(
    planes: LookupServices<'_>,
    agent: &str,
    name: &str,
    stamp: Option<Stamp>,
) -> Result<bool, StoreError> {
    let store = planes
        .abilities
        .ability_grants
        .as_ref()
        .ok_or(StoreError::DataHomeUnavailable)?;
    let catalog = crate::ability_catalog::catalog(planes.catalog, name)?;
    let _commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
    let current = store.snapshot(agent, name)?;
    let version = lookup::find(planes.catalog, planes.abilities, name)
        .map(|resolved| AbilityVersion::from_package(resolved.package()));
    Ok(stamp == Some(current.stamp)
        && version.is_some_and(|version| {
            current
                .row
                .is_some_and(|row| row.covers(&version.reach, version.acts))
        }))
}

/// A finished call's reply can contain data read under the agent's grant.
/// Never deliver it after that grant stops covering: neither when it is first
/// sent, because the read takes time, nor when it is repeated.
///
/// `kept` decides which grant that is, not the reply: a failed call's reply
/// names no ability, but its message can still repeat what the ability read.
/// A reply without a kept grant is a refusal with a fixed text.
///
/// The reply of a command that did something is delivered whether or not the
/// grant still covers it. Hiding that an email went out could make the agent
/// send it again.
pub(super) async fn check_delivery(
    planes: LookupServices<'_>,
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
        crate::ability_catalog::reconcile_in_call(planes.catalog).await;
    }
    let refusal = match covers(planes, agent, name, stamp) {
        Ok(true) => return Ok(None),
        Ok(false) => grant_required(),
        Err(error) => error.into(),
    };
    let mut refusal = replay_refusal(refusal)?;
    if let Some(kept) = kept {
        kept.progress.annotate_failure(&mut refusal);
    }
    Ok(Some(refusal))
}

/// The refusal a resend gets in place of the held reply.
pub(crate) fn replay_refusal(refusal: Failure) -> Result<Value, subc_protocol::ErrorBody> {
    match refusal {
        Failure::Reply(reply) => Ok(reply),
        Failure::CommitInProgress => Err(reconcile::retryable_error()),
        Failure::Stopped => unreachable!("delivery refusals carry a reply"),
    }
}

pub(super) fn agent(facts: &AcceptedBindFacts) -> Option<&str> {
    let head = facts.head_context();
    let stamp = head.scope.as_ref()?;
    // Basal runs flows for agents; its bind project is not the agent's identity.
    // The accepted flow route must delegate to the agent identified by the stamp.
    // The kind of the scope is compared here, too. That a worker has none of its
    // agent's permissions must not rest on another program leaving out the agent's
    // id in a worker's scope.
    let eligible = if facts.flow_id.is_some() {
        cerebellum_core::identity::flow_carrier_admitted(stamp, &head.principal)
            && head.acts_as_agent
            && stamp.kind != ScopeKind::Worker
    } else {
        stamp.owner_authorized
            && stamp.kind == ScopeKind::Head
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

pub(super) async fn handle<'a, 'services>(
    frame: &'a Frame,
    writer: &'a mpsc::Sender<Frame>,
    facts: &'a AcceptedBindFacts,
    planes: &'a Services<'services>,
    arguments: Option<&Value>,
    ingress: Ingress<'a>,
) -> Result<(), ModuleError> {
    let terminal = ABILITY_CALL.try_with(Arc::clone).ok();
    let arbitrated = terminal.is_some();
    let gate = terminal.unwrap_or_else(|| {
        crate::terminal_arbiter::ability_call::unowned_ability_call(frame.clone())
    });
    let call = Call {
        frame,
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
    let ready = Instant::now();
    // What a built-in ability read must not leave after its permission ended.
    // Check before the audit row is written too, so the row names the refusal.
    // An installed ability made the same check when its program finished, and
    // every reply is checked once more as it is sent. The reply of a command or
    // a change says what was done, so it must arrive even then.
    let read = audit.mail.is_none()
        && matches!(&result, Ok(reply)
        if audit.grant.as_ref().is_none_or(|kept| !kept.command)
            && reply["ability"].as_str().is_some_and(reconcile::builtin));
    if read {
        result = Box::pin(call.recheck(result, audit.grant.as_ref())).await;
    }
    #[cfg(all(test, ability_package_host_reviewed))]
    let _ = OBSERVED_PROGRESS.try_with(|progress| {
        progress.set(Some((audit.progress.host_calls, audit.progress.acted)));
    });
    let outcome = match &result {
        Ok(body) if audit.command.is_some() => body["result"]["status"].as_str().unwrap_or("ok"),
        Ok(_) => "ok",
        Err(Failure::Reply(body)) => body["outcome"].as_str().expect("typed refusal"),
        Err(Failure::CommitInProgress) => "unavailable",
        Err(Failure::Stopped) => "stopped",
    };
    #[cfg(test)]
    let _ = AROUND_AUDIT_ROW.try_with(|at| at(false));
    let deferred_audit = audit.mail.is_some() && audit.command.is_none();
    if let Some(command) = &audit.command_activity {
        command.finish(outcome);
    } else if !(deferred_audit || audit.worker_owns) {
        let count = result
            .as_ref()
            .ok()
            .and_then(|body| activity::item_count(&body["result"]));
        activity::note(
            planes.activity,
            facts,
            audit.label(),
            audit.place(),
            outcome,
            count,
        );
    }
    #[cfg(test)]
    if let Some(hook) = &planes.lookup.abilities.ability_access_fixture.audit_written {
        hook();
    }
    #[cfg(test)]
    let _ = AROUND_AUDIT_ROW.try_with(|at| at(true));
    let suppress = if audit.host_work() {
        call.gate.has_chosen()
    } else {
        call.gate.stopped()
            || planes
                .routes
                .get(frame.header.channel, frame.header.epoch)
                .is_none()
    };
    if suppress {
        if deferred_audit {
            activity::note(
                planes.activity,
                facts,
                audit.label(),
                audit.place(),
                "stopped",
                None,
            );
        }
        return Ok(());
    }
    let mail_audit = deferred_audit.then(|| {
        let count = result
            .as_ref()
            .ok()
            .and_then(|body| activity::item_count(&body["result"]));
        release::mail::Activity::new(
            planes.activity,
            activity::who(facts),
            audit.label(),
            audit.place(),
            outcome,
            count,
        )
    });
    if read {
        result = Box::pin(call.recheck(result, audit.grant.as_ref())).await;
    }
    let mut wire_error = None;
    let mut reply = match result {
        Ok(reply) => reply,
        Err(Failure::CommitInProgress) if audit.mail.is_some() => {
            wire_error = Some(reconcile::retryable_error());
            Value::Null
        }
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
        if audit.mail.is_some() {
            audit.progress.annotate_mail_failure(&mut reply);
        } else {
            audit.progress.annotate_failure(&mut reply);
        }
    }
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    let rule = audit.command.map(|_| call.gate.rule_save().disclosure());
    #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
    if let Some(rule) = rule {
        rule.disclose(&mut reply);
    }
    if let Some(feature) = audit.setup_feature {
        planes.permission_setup.observe(facts, feature, || {
            crate::permission_setup::reader_observation(feature, &reply)
        });
    }
    let h = &frame.header;
    let address = (h.ver, h.channel, h.epoch, h.corr);
    if let Some(mail) = audit.mail {
        let store = planes
            .lookup
            .abilities
            .ability_grants
            .as_ref()
            .expect("admitted Mail store");
        let call_facts = mail.recorded();
        let command = audit.command.map(|_| {
            call_facts.freeze_command_reply_watch();
            release::mail::CommandSummary::from_typed_reply(&reply, audit.command_text, |_safe| {
                #[cfg(any(mail_command_worker, all(test, mail_reviewed)))]
                if let Some(rule) = rule {
                    rule.disclose(_safe);
                }
            })
        });
        let policy =
            release::mail::Policy::ability(audit.progress, command).preserves_refusal(&reply);
        let record = key.map(|key| (Arc::clone(planes.calls), (principal, key)));
        if let Some((calls, key)) = &record {
            calls.bind_mail_reply_policy(key, &call_facts, policy.clone());
        }
        let grant = kept
            .filter(|grant| !grant.command)
            .map(|grant| (grant.ability, grant.stamp));
        let reply = match wire_error {
            Some(error) => release::mail::error_frame(address, error)?,
            None => crate::tool_response_frame(h.ver, h.channel, h.epoch, h.corr, reply)?,
        };
        return (planes.send_stored)(crate::egress::StoredReply {
            frame: reply,
            check: crate::egress::Disclosure::Mail(Box::new(release::mail::Delivery {
                store: Arc::clone(store),
                call: call_facts,
                cutoff: release::mail::cutoff(ready, call.deadline, policy.is_command()),
                policy,
                grant,
                grant_precheck: None,
                record,
                activity: mail_audit,
                admission: Some(mail),
                replay: None,
                content_v1: release::mail::content_v1(),
            })),
        })
        .await;
    }
    // Only these replies can hold what was read. The other refusals are fixed
    // texts, and tell more than that the permission ended.
    let may_hold_a_reading = !refused || reply["outcome"] == "ability_failed";
    if let Some(kept) = kept.filter(|kept| !kept.command && may_hold_a_reading) {
        let record = key.map(|key| (principal, key));
        return Box::pin(release::send(
            release::Services {
                grants: planes.lookup.abilities.ability_grants.as_ref(),
                send: planes.send_stored.as_ref(),
            },
            facts,
            writer,
            address,
            reply,
            kept,
            record,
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

struct Call<'a, 'services> {
    frame: &'a Frame,
    facts: &'a AcceptedBindFacts,
    planes: &'a Services<'services>,
    gate: Arc<dyn AbilityCall>,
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

impl Call<'_, '_> {
    async fn run(&self, arguments: Option<&Value>, audit: &mut Audit) -> Result<Value, Failure> {
        let agent = agent(self.facts).ok_or_else(|| refusal("ability_agent_required"))?;
        if let Some(name) = arguments.and_then(|args| args["ability"].as_str()) {
            if !reconcile::builtin(name) {
                crate::ability_catalog::reconcile_in_call(self.planes.lookup.catalog).await;
            }
            if let Some(catalog) =
                crate::ability_catalog::catalog(self.planes.lookup.catalog, name)?
            {
                catalog.check_serving()?;
            }
        }
        let store = self
            .planes
            .lookup
            .abilities
            .ability_grants
            .as_ref()
            .ok_or(StoreError::DataHomeUnavailable)?;
        store.check_usable()?;

        let publish = |change| self.planes.calls.events.ability_access_changed(change);
        let choices = self
            .planes
            .ability_pick_source()
            .for_call(self.facts, self.gate.clone());
        let settlement = TurnOnSettlement {
            grants: store,
            resolve: OfferLookup::Live(self.planes.lookup.abilities.read_offers()),
            choices: &choices,
            publish: &publish,
            catalog: self
                .planes
                .lookup
                .catalog
                .and_then(|consumer| consumer.installations()),
        };
        let live = if self.facts.flow_id.is_none() {
            crate::consent_drain::live_call_with_routes(self.frame, self.facts, self.planes.routes)
                .ok()
                .map(Arc::new)
        } else {
            None
        };
        if let Some(live) = &live {
            settlement
                .drain_for_mail_lookup(
                    (self.planes.consent_drain, self.planes.consent, live),
                    Some(self.planes.calls.as_ref()),
                    store,
                    arguments
                        .and_then(|arguments| arguments.get("ability"))
                        .and_then(Value::as_str),
                    mail_limit::hold_cutoff(self.started, self.deadline),
                )
                .await
                .map_err(desk_failure)?;
        }
        if self.gate.stopped() {
            return Err(Failure::Stopped);
        }

        let request = values::Arguments::parse(arguments)?;
        let (resolved, grant) = {
            let catalog =
                crate::ability_catalog::catalog(self.planes.lookup.catalog, request.ability)?;
            let commit = catalog.map(reconcile::Reconciler::serving).transpose()?;
            match store.resolve_named_read(
                agent,
                request.ability,
                commit.as_ref(),
                self.planes.lookup.abilities.read_offers(),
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
                NamedResolution::Invalid(error) => {
                    return Err(Failure::Reply(
                        crate::management_dispatch::ability_access::resolution_reply(error),
                    ));
                }
            }
        };
        let package = resolved.package();
        let selected = resolved.selected();
        audit.package = package.manifest()["name"].as_str().map(str::to_owned);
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
        let version = AbilityVersion::from_package(package);
        // An automation only learns whether new mail arrived, from a tool of its
        // own. Reading could also make macOS ask for a permission while nobody is
        // there. Its reply is refused later, before the mail is read, because
        // nobody could answer the approval card.
        if version.reach.mail_address && action != values::REPLY && self.facts.flow_id.is_some() {
            return Err(Failure::Reply(json!({
                "outcome": "call_mode_unsupported",
                "detail": {"tool": crate::flat_tools::ABILITY_USE, "mode": "flow", "action": action},
            })));
        }
        let command = package
            .commands()
            .iter()
            .find(|command| command.operation() == action);
        let replies = version.reach.mail_address && action == values::REPLY;
        if command.is_some() || replies {
            audit.command =
                Some(command.map_or("reply", |command| command.command().spec().command));
            audit.command_activity = Some(host_command::HandlerActivity::new(
                audit.call_log(self),
                Arc::clone(&self.gate),
            ));
        }
        if mail_limit::broad(&version.reach) {
            let deadline_ended = || self.deadline.is_some_and(|end| Instant::now() >= end);
            if deadline_ended() {
                return Err(GuardRefusal::Deadline.into());
            }
            let cutoff = mail_limit::hold_cutoff(self.started, self.deadline);
            let mail = tokio::select! {
                biased;
                _ = self.gate.watch_reply() => return Err(Failure::Stopped),
                mail = store.admit_mail(agent, cutoff) => mail,
            };
            if deadline_ended() {
                return Err(GuardRefusal::Deadline.into());
            }
            let mail = mail?;
            if let Some(key) = self
                .ingress
                .key
                .map(str::to_owned)
                .or_else(crate::call_context::current_call_key)
            {
                self.planes.calls.bind_mail_admission(
                    crate::journal::call_records::principal_label(self.facts.principal.as_ref()),
                    key,
                    mail.recorded(),
                );
            }
            if let Some((command, terminal)) = audit
                .command
                .filter(|_| self.arbitrated)
                .zip(crate::TerminalArbiter::current())
            {
                terminal.track_mail_command(Arc::clone(&mail), command != "create_draft");
            }
            #[cfg(ability_package_host_reviewed)]
            if self.arbitrated && audit.command.is_none() && selected.is_some() {
                if let Some(terminal) = crate::TerminalArbiter::current() {
                    terminal.track_mail_package(mail.recorded());
                }
            }
            audit.mail = Some(mail);
        }
        let row = grant
            .row
            .filter(|row| row.covers(&version.reach, version.acts));
        if version.reach.mail_address && row.is_none() {
            // Approval cards cannot take a typed address. Only settings can
            // turn on this ability.
            return Err(grant_required());
        }
        // A reply is a command to Mail like any other: its result says only
        // whether the email went out, and must reach the Fonso in any case.
        let prepared = if command.is_some() || replies {
            self.gate.note_host_command();
            if let Some(point) = self.ingress.commit_point {
                point.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let original = self
                .ingress
                .original
                .filter(|_| self.arbitrated)
                .ok_or_else(|| refusal("internal_error"))?;
            let key = self.ingress.key;
            match command {
                Some(command) => {
                    values::prepare_host_command(command, original, key, self.deadline)?
                }
                None => {
                    let input = request.input;
                    values::prepare_reply(package, operation, input, original, key, self.deadline)?
                }
            }
        } else {
            values::prepare(package, operation, request.input, self.deadline)?
        };

        let (row, stamp) = match row {
            Some(row) => (Box::new(row), grant.stamp),
            None if self.facts.flow_id.is_some() => return Err(grant_required()),
            None => {
                let live = live
                    .as_ref()
                    .ok_or_else(|| desk_failure(Ending::NoCard(NoCard::NoAgentSession)))?;
                let identity = selected.map(|selected| &selected.identity);
                Box::pin(self.turn_on(
                    live,
                    &settlement,
                    package,
                    &version,
                    agent,
                    (identity, audit.mail.as_ref()),
                ))
                .await?
            }
        };
        audit.grant = Some(KeptGrant {
            ability: version.ability.clone(),
            stamp,
            command: replies || command.is_some_and(|command| !command.command().only_reads()),
            #[cfg(any(test, organizer_changes_reviewed))]
            change: None,
            progress: Progress::default(),
        });
        let guard = InvocationGuard::bind_call(
            store,
            &row,
            stamp,
            version.clone(),
            self.deadline,
            self.cancel.clone(),
            audit.mail.clone(),
        )
        .await?;
        if audit.command.is_some() {
            audit.command_mail_lifetime = guard.command_mail_lifetime(self.ingress.key.is_some());
        }
        if audit.mail.is_some() {
            guard.check_read().await?;
        }
        crate::grant_enforcement::track_invocation(&guard);
        if self.planes.lookup.abilities.abilities.platform
            == cerebellum_ability::tokens::Platform::MacOs
        {
            if let values::PreparedInput::Native(call) = &prepared {
                audit.setup_feature = Some(call.setup_feature());
            }
        }
        #[cfg(any(test, organizer_changes_reviewed))]
        let reads = organizer::reads::Reads::begin(store, &self.gate, &row);
        let result = Box::pin(self.invoke(prepared, operation, selected, &guard, audit)).await?;
        if audit.command.is_none() {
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
    #[cfg(any(test, organizer_changes_reviewed))]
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
        match check_delivery(self.planes.lookup, agent, &reply, kept).await {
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
        let catalog = crate::ability_catalog::installations(self.planes.lookup.catalog)?;
        let _commit = catalog
            .filter(|_| !catalog_locked)
            .map(reconcile::Reconciler::serving)
            .transpose()?;
        let abilities = (self.planes.list_unknown)(store, catalog, agent)?;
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
                let reading = self.planes.lookup.abilities.abilities.read_checked(
                    self.gate.clone(),
                    call,
                    guard,
                    || audit.progress.host_calls += 1,
                );
                let result = if guard.mail_call().is_some() {
                    let refusal = guard.wait_for_refusal();
                    tokio::pin!(refusal);
                    let result = tokio::select! {
                        biased;
                        reason = &mut refusal => Err(crate::ability::Refusal::Guard(reason)),
                        result = reading => result,
                    };
                    match result {
                        Err(crate::ability::Refusal::Guard(_)) | Ok(None) => result,
                        _ => tokio::select! {
                            biased;
                            reason = &mut refusal => Err(crate::ability::Refusal::Guard(reason)),
                            check = guard.check_read() => check.map_err(crate::ability::Refusal::Guard).and(result),
                        },
                    }
                } else {
                    reading.await
                };
                guard.end(match &result {
                    Ok(Some(_)) => "ok",
                    Ok(None) => "cancelled",
                    Err(error) => error.wire().0,
                });
                result
                    .map_err(|error| {
                        if let crate::ability::Refusal::Guard(reason) = error {
                            return reason.into();
                        }
                        let (code, message) = error.wire();
                        match code {
                            "ability_grant_required" => grant_required(),
                            "ability_out_of_reach" => Failure::Reply(
                                json!({"outcome": code, "detail": {"kind": "store"}}),
                            ),
                            "cancelled" => Failure::Stopped,
                            _ if message.is_empty() => refusal(code),
                            _ => Failure::Reply(json!({"outcome": code, "message": message})),
                        }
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
                        services: (self.planes.invocation)(),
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
            #[cfg(mail_address_reviewed)]
            values::PreparedInput::MailReply { id, text } => {
                Box::pin(host_command::reply(self, id, text, guard, audit)).await
            }
            values::PreparedInput::MailAddress(request) => {
                Box::pin(mail_address::read(self, request, guard)).await
            }
        }
    }

    async fn turn_on(
        &self,
        live: &Arc<crate::cingulate_client::live_call::LiveCall>,
        settlement: &TurnOnSettlement<'_>,
        package: &Package,
        version: &AbilityVersion,
        agent: &str,
        (identity, mail): (Option<&CatalogIdentity>, Option<&Arc<AdmittedCall>>),
    ) -> Result<(Box<GrantRow>, Stamp), Failure> {
        let store = self
            .planes
            .lookup
            .abilities
            .ability_grants
            .as_ref()
            .expect("turn-on grant store");
        if let Some(mail) = mail {
            store.prepare_mail_review(mail, false).await?;
        }
        let mut session = self
            .planes
            .consent
            .session(live)
            .await
            .map_err(|error| desk_failure(Ending::of_refusal(&error)))?;
        let picks = OfferedPicks::read_attended_miss(
            &session,
            self.planes
                .ability_pick_source()
                .for_call(self.facts, self.gate.clone()),
            &version.reach,
            |_| None,
        )
        .await
        .map_err(|error| pick_refusal(error).map_or(Failure::Stopped, Failure::Reply))?;
        let name = match self.planes.lookup.abilities.ability_fleet_identity() {
            Some(fleet) => fleet.name(agent).await,
            None => None,
        };
        if let Some(catalog) =
            crate::ability_catalog::catalog(self.planes.lookup.catalog, &version.ability)?
        {
            catalog.check_serving()?;
        }
        let filed = if let Some(mail) = mail {
            tokio::select! {
                biased;
                _ = self.gate.watch_reply() => return Err(Failure::Stopped),
                filing = store.file_mail_turn_on(
                    (self.planes.consent, self.planes.consent_drain, live), package, picks, name.as_deref(), identity,
                    (mail.clone(), filing_scope::spawn),
                ) => filing,
            }
        } else {
            settlement
                .grants
                .file_turn_on_with_identity(&mut session, package, picks, name.as_deref(), identity)
                .await
        };
        let filing = filed.map_err(|error| match error {
            FilingError::Store(error) => error.into(),
            FilingError::Desk(ending) => desk_failure(ending),
            FilingError::Mail(reason) => reason.into(),
        })?;

        let context = (self.planes.consent_context)();
        let _parked = context
            .park_guard
            .as_ref()
            .map(|guard| guard.park_on_consent());
        let _park_clock = crate::runtime::clock::park_clock();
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
        let answer = if let Some(mail) = mail {
            settlement
                .await_mail_filed(
                    &mut session,
                    &filing,
                    context.park_limit,
                    cancelled,
                    store,
                    mail,
                )
                .await
        } else {
            settlement
                .await_filed(&mut session, &filing, context.park_limit, cancelled)
                .await
        };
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
            CallAnswer::Denied(_) | CallAnswer::Mail(_) => unreachable!("denials carry a reply"),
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
    mail: Option<Arc<AdmittedCall>>,
    // Keep the installed copy held through the reply, not just guest execution.
    _copy_hold: Option<Arc<crate::ability_catalog::copy_store::LoadedCopy>>,
    package: Option<String>,
    operation: Option<String>,
    /// The command to another app that this call is, by its name.
    command: Option<&'static str>,
    #[cfg(any(test, organizer_changes_reviewed))]
    change: bool,
    worker_owns: bool,
    command_text: release::mail::CommandText,
    command_activity: Option<host_command::HandlerActivity>,
    command_mail_lifetime: Option<crate::ability_grants::invocation::CommandMailLifetime>,
    progress: Progress,
    /// Set once a covering grant is found and the ability is about to run.
    grant: Option<KeptGrant>,
    setup_feature: Option<crate::permission_setup::Feature>,
}

impl Audit {
    fn host_work(&self) -> bool {
        #[cfg(any(test, organizer_changes_reviewed))]
        if self.change {
            return true;
        }
        self.command.is_some()
    }

    fn label(&self) -> &str {
        self.operation
            .as_deref()
            .unwrap_or(crate::flat_tools::ABILITY_USE)
    }

    fn place(&self) -> Place {
        self.package
            .as_deref()
            .map_or_else(Place::unknown, Place::ability)
    }

    fn call_log(&self, call: &Call<'_, '_>) -> CallLog {
        let log = CallLog::new(
            call.planes.activity,
            activity::who(call.facts),
            Code::new(self.label()),
        );
        log.at(self.place());
        log
    }
}
