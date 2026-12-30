//! Operator inventory is a projection of enforcement's rows, never a second
//! grant store. Revoking a row wakes the work bound to that exact id.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cortexkit_fleet_guard::cingulate_grant::DenyHolder;
use serde_json::{json, Value};
use subc_protocol::ErrorBody;

use crate::agent_grants::shared_rows::{RecordOf, SharedRow};
use crate::agent_grants::{AgentGrant, GrantHolder, GrantSubject};
use crate::causes::{beside, in_detail, Code};
use crate::computer_capability::apps::StoredApp;
use crate::consent_card::words::{Name, Phrase, Said};
use crate::email_rules::shared::{self, Listed, SharedAllow, SharedDeny};
use crate::email_rules::{self, mail_account_name, RecipientScope};
use crate::fleet_permissions::{BROWSER, BROWSER_NAME};
use crate::permission_revoke::{revoke_direct, StoreError};
use crate::tool_provider::send_error;
use crate::{AcceptedBindFacts, Frame, ModuleError, Planes};

mod labels;
#[cfg(any(test, organizer_changes_reviewed))]
mod standing_rules;
use labels::{list_reply, note_paused, website_labels, with_labels};
#[cfg(windows)]
mod windows_names;
#[cfg(windows)]
pub(crate) use windows_names::verified_windows_names;

pub(crate) const CAPABILITY: &str = "permissions/v1";
pub(crate) const LIST: &str = "permissions.list";
pub(crate) const REVOKE: &str = "permissions.revoke";
/// Hands the signed record behind a listed row to Approvals, so that the person's
/// device can sign the same permission anew.
pub(crate) const RECORD: &str = "permissions.record";

pub(crate) fn is_operation(method: &str) -> bool {
    matches!(method, LIST | REVOKE | RECORD)
}

pub(crate) fn bind_admitted(
    principal: &Option<subc_protocol::Principal>,
    target: &subc_protocol::RouteTarget,
) -> bool {
    // Cingulate collects permissions and revocations for the operator. Give it
    // a management route without first-party membership, which would also
    // expose unrelated operator operations, tools and sessions.
    is_aggregator(principal)
        && matches!(target, subc_protocol::RouteTarget::ManagementSurface { module_id } if module_id == "cerebellum")
}

fn is_aggregator(principal: &Option<subc_protocol::Principal>) -> bool {
    matches!(principal, Some(subc_protocol::Principal::Reserved { module_id }) if module_id == "cingulate")
}

pub(crate) fn refused_method(frame: &Frame, facts: &AcceptedBindFacts) -> Option<String> {
    if !is_aggregator(&facts.principal) {
        return None;
    }
    // Processing pending consent answers can mint grants before an operation's
    // handler runs. Reject unrelated names before that processing or any other
    // handler's grant lookup, even if the handler would eventually refuse.
    // Anything that isn't plainly one of the three operations is refused,
    // including a body that doesn't parse or names no method, so a request
    // shape this check doesn't recognise can't slip past it.
    let request: Option<Value> = serde_json::from_slice(&frame.body).ok();
    let method = request
        .as_ref()
        .and_then(|request| request.get("method"))
        .and_then(Value::as_str);
    match method {
        Some(method) if is_operation(method) => None,
        Some(method) => Some(method.to_string()),
        None => Some(
            request
                .as_ref()
                .and_then(|request| request.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("<request without a method>")
                .to_string(),
        ),
    }
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &tokio::sync::mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    method: &str,
    request: &serde_json::Map<String, Value>,
) -> Result<(), ModuleError> {
    let (ver, channel, epoch, corr) = (
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    );
    // A direct route identifies an OS user, not a person: agent shells have
    // that identity too. Only the permissions aggregator may administer rows.
    if !is_aggregator(&facts.principal) {
        return crate::send_route_error(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "permissions_operator_required",
            "permissions operations need reserved:cingulate",
        )
        .await;
    }
    let empty = serde_json::Map::new();
    let params = match request.get("params") {
        None => &empty,
        Some(Value::Object(params)) => params,
        Some(_) => {
            return crate::send_invalid_request_response(
                writer,
                ver,
                channel,
                epoch,
                corr,
                "params",
                "wrong_type",
            )
            .await
        }
    };
    let field = if method == LIST { "agent_id" } else { "id" };
    let parsed = (|| {
        if let Some(unknown) = params.keys().find(|name| name.as_str() != field) {
            return Err((unknown.as_str(), "unknown_field"));
        }
        match params.get(field) {
            None if method == LIST => Ok(None),
            None => Err((field, "missing_field")),
            Some(Value::String(value)) if value.is_empty() => Err((field, "empty_value")),
            Some(Value::String(value)) => Ok(Some(value.as_str())),
            Some(_) => Err((field, "wrong_type")),
        }
    })();
    let value = match parsed {
        Ok(value) => value,
        Err((field, reason)) => {
            return crate::send_invalid_request_response(
                writer, ver, channel, epoch, corr, field, reason,
            )
            .await
        }
    };
    let result = if method == LIST {
        list(planes, value).await
    } else if method == RECORD {
        let id = value.expect("record requires an id");
        match planes.management.agent_grants().shared_record(id).await {
            Ok(Some(container)) => Ok(json!({
                "container_b64url": URL_SAFE_NO_PAD.encode(&container),
                "subject_names": subject_names(&container),
            })),
            Ok(None) => {
                let error = ErrorBody::new(
                    "not_found",
                    "No permission with this id counts on several computers. Read the list of permissions again.",
                );
                let error = in_detail(error, Code::PermissionGone.cause());
                return send_error(error, (ver, channel, epoch, corr), writer).await;
            }
            Err(problem) => Err(StoreError::Shared(problem)),
        }
    } else {
        let id = value.expect("revoke requires an id");
        #[cfg(any(test, organizer_changes_reviewed))]
        let standing = standing_rules::is_rule_id(id);
        #[cfg(not(any(test, organizer_changes_reviewed)))]
        let standing = false;
        if standing {
            #[cfg(any(test, organizer_changes_reviewed))]
            {
                standing_rules::revoke_reply(planes, id).await
            }
            #[cfg(not(any(test, organizer_changes_reviewed)))]
            unreachable!("organizer changes are not compiled in")
        } else {
            revoke_direct(
                planes.management.agent_grants(),
                &planes.management.abilities.email_rules,
                planes.management.apps.computer_grants(),
                planes.lease_clock.as_ref(),
                &planes.consent,
                id,
            )
            .await
            .map(|(outcome, stopping)| {
                if stopping {
                    json!({"outcome":outcome,"stopping":true})
                } else {
                    json!({"outcome":outcome})
                }
            })
            .or_else(|error| match error {
                StoreError::HandoffOutstanding => Ok(beside(
                    crate::mail_handoffs::unconfirmed_rule_removal(),
                    Code::MailMayStillFinish.cause(),
                )),
                other => Err(other),
            })
        }
    };
    match result {
        Ok(reply) => crate::send_tool_response(writer, ver, channel, epoch, corr, reply).await,
        // An unreadable inventory is not an empty inventory, and a failed
        // durable revoke must never be acknowledged as having removed access.
        Err(error) => {
            let store = planes.management.agent_grants();
            let body = ErrorBody::new(error.code(), error.message(store));
            // To read a list or a record again changes nothing, whatever happened.
            let body = match method {
                REVOKE => in_detail(body, error.cause_of_removal(store)),
                RECORD => in_detail(body, error.trouble(store).cause()),
                _ => body,
            };
            send_error(body, (ver, channel, epoch, corr), writer).await
        }
    }
}

async fn list(planes: &Planes, agent: Option<&str>) -> Result<Value, StoreError> {
    let store = planes.management.agent_grants();
    let mut rows = store
        .shown_rows(agent, store.now_ms())
        .map_err(StoreError::Agent)?;
    // Those of signed records follow below, together with the ones that pause.
    rows.retain(|row| !row.is_shared());
    let rules = planes
        .management
        .abilities
        .email_rules
        .list_for_permissions(agent)
        .await
        .map_err(|_| StoreError::EmailRules)?;
    let names = app_names(planes, &rows).await;
    let mut grants: Vec<_> = rows.iter().map(|row| describe(row, &names)).collect();
    let mail = planes
        .management
        .abilities
        .email_rules
        .shared_rules()
        .listed()
        .await;
    grants.extend(rules.iter().map(|rule| {
        let mut row = describe_email_rule(rule);
        if rule.effect == email_rules::Effect::Allow {
            note_paused(&mut row, mail.paused);
            note_stopped(&mut row, &mail, &rule.agent_id, &rule.recipients);
        }
        row
    }));
    // As for every holder that isn't one Fonso: a "Don't allow" for all of them isn't
    // in the list of one, although it counts for it.
    let belongs = |deny: &&SharedDeny| {
        agent.is_none_or(
            |agent| matches!(deny.holder(), DenyHolder::Agent { agent_id } if agent_id == agent),
        )
    };
    let allows = mail.allows.iter();
    let allows = allows.filter(|allow| agent.is_none_or(|agent| allow.agent_id == agent));
    grants.extend(allows.map(|allow| {
        let mut row = describe_shared_allow(allow);
        note_paused(&mut row, allow.paused);
        note_stopped(&mut row, &mail, &allow.agent_id, &allow.recipients);
        row
    }));
    let denies: Vec<_> = mail.denies.iter().filter(belongs).collect();
    let mut waiting = store.waiting_rows();
    waiting.retain(|row| agent.is_none_or(|agent| agent == row.agent_id()));
    let nothing_to_sign = denies.is_empty() && waiting.is_empty();
    let can_sign = nothing_to_sign || can_offer_a_signature(planes).await;
    let shown: Vec<_> = if can_sign {
        denies
            .iter()
            .filter_map(|d| describe_shared_deny(d))
            .collect()
    } else {
        Vec::new()
    };
    let mut all_shown = shown.len() == denies.len();
    grants.extend(shown);
    let shared = store.shared_rows();
    grants.extend(
        shared
            .iter()
            .filter(|row| agent.is_none_or(|agent| agent == row.agent_id()))
            .map(describe_shared),
    );
    // One that has begun to count since stands above.
    waiting.retain(|waiting| shared.iter().all(|row| row.id() != waiting.id()));
    all_shown &= can_sign || waiting.is_empty();
    if can_sign {
        grants.extend(waiting.iter().map(describe_waiting));
    }
    #[cfg(takeover_timed_approval_reviewed)]
    grants.extend(timed_takeover_rows(planes, agent));
    #[cfg(any(test, organizer_changes_reviewed))]
    {
        all_shown &= !standing_rules::add_rows(planes, agent, &mut grants)?;
    }
    // The list can omit unreadable, undelivered or unshowable rows, such as a
    // "Don't allow" or a waiting permission that Approvals can't get signed.
    Ok(list_reply(
        grants,
        store.fleet.list_is_incomplete() || !all_shown,
    ))
}

/// Whether Approvals can have the person sign what a row needs: that a "Don't allow"
/// ends, or that a waiting permission is confirmed. If it can't, an app would offer an
/// ordinary removal for the first, which is refused, and show the second as if it
/// counted.
async fn can_offer_a_signature(planes: &Planes) -> bool {
    let features = planes.consent.peer_features().await;
    features.is_some_and(|features| features.permissions_sign)
}

/// Say that this permission allows nothing now, and because of which "Don't allow".
/// That one may be missing in this list: it can be for every Fonso while the list is
/// for one, or Approvals can't show it.
fn note_stopped(row: &mut Value, mail: &Listed, agent: &str, recipients: &RecipientScope) {
    if let Some(deny) = mail.stopped_by(agent, recipients) {
        row["stopped_by"] = json!(deny);
    }
}

/// The names of what a signed record is about, for the sheet on which a person
/// signs. The record itself has only ids.
fn subject_names(container: &[u8]) -> Value {
    let read = || {
        let container: Value = serde_json::from_slice(container).ok()?;
        let payload = URL_SAFE_NO_PAD
            .decode(container["payload"].as_str()?)
            .ok()?;
        serde_json::from_slice::<Value>(&payload).ok()
    };
    let payload = read().unwrap_or_default();
    let rows = payload["rows"].as_array().map_or(&[][..], Vec::as_slice);
    let names = rows.iter().filter_map(|row| {
        let id = row["subject"]["id"].as_str()?;
        let name = match id.strip_prefix(shared::ACCOUNT_PREFIX) {
            Some(address) => mail_account_name(address),
            None if id == shared::ABILITY => "Apple Mail".to_owned(),
            None if id == BROWSER => BROWSER_NAME.to_owned(),
            None => return None,
        };
        Some((id.to_owned(), json!(name)))
    });
    Value::Object(names.collect())
}

/// "Send, and always allow … to email …" for all computers. It has no `email_scope`: that
/// names Mail's own number of the account, which is different on every computer. So
/// the sentence says from where and to whom.
fn describe_shared_allow(allow: &SharedAllow) -> Value {
    let from = Name::new(allow.sender.clone());
    let scope = match &allow.recipients {
        RecipientScope::Exact { value } => Phrase::SendEmailFromTo {
            from,
            to: Name::new(value),
        },
        RecipientScope::Domain { value } => Phrase::SendEmailFromToDomain {
            from,
            domain: Name::new(value),
        },
        RecipientScope::Anyone {} => Phrase::SendEmailFromToAnyone { from },
    };
    let row = json!({
        "id": allow.id,
        "agent_id": allow.agent_id,
        "holder": {"kind": "agent", "agent_id": allow.agent_id},
        "module": "cerebellum",
        "scope": "email_send",
        "granted_at_ms": allow.granted_at_ms,
        "fleet": fleet_of(&allow.record),
    });
    with_labels(
        row,
        Said::as_written(mail_account_name(&allow.sender)),
        scope.into(),
    )
}

/// `None` when it can't be read when it was said.
fn describe_shared_deny(deny: &SharedDeny) -> Option<Value> {
    // The signed record gives these labels one canonical spelling.
    let scope = match deny.recipients() {
        None => Phrase::BlockEmailAnywhere,
        Some("anyone") => Phrase::BlockEmailAnywhereToAnyone,
        Some(to) => match to.strip_prefix("anyone at ") {
            Some(domain) => Phrase::BlockEmailAnywhereToDomain {
                domain: Name::new(domain),
            },
            None => Phrase::BlockEmailAnywhereTo { to: Name::new(to) },
        },
    };
    let mut described = json!({
        "id": deny.id,
        "effect": "deny",
        "holder": deny.holder(),
        "module": "cerebellum",
        "scope": "email_send",
        "granted_at_ms": deny.denied_at_ms?,
        // `deny_id` stands in the place of a permission's id, so that nobody can
        // name it in an ordinary removal.
        "fleet": {
            "deny_id": deny.deny_id,
            "record_digest": deny.record_digest,
            "row_key": deny.row_key(),
            "computers": deny.computers(),
        },
    });
    if let DenyHolder::Agent { agent_id } = deny.holder() {
        described["agent_id"] = json!(agent_id);
    }
    Some(with_labels(
        described,
        Phrase::BlockEmail.into(),
        scope.into(),
    ))
}

/// A permission that counts on several computers. It reads like the same
/// permission given on this computer alone, and says which record it is.
fn describe_shared(row: &SharedRow) -> Value {
    let mut described = describe(row.terms(), &BTreeMap::new());
    described["fleet"] = fleet_of(row.record());
    note_paused(&mut described, row.is_paused());
    described
}

/// A permission that a tap gave on a computer that wants to know who it was. It allows
/// nothing until the person has confirmed it.
fn describe_waiting(row: &SharedRow) -> Value {
    let mut described = describe(row.terms(), &BTreeMap::new());
    described["fleet"] = fleet_of(row.record());
    described["waiting"] = json!({"reason": "needs_check"});
    described
}

fn fleet_of(record: &RecordOf) -> Value {
    json!({
        "grant_id": record.grant_id,
        "record_digest": record.record_digest,
        "row_key": record.row_key,
        "computers": record.computers,
    })
}

/// The names of the applications that these rows name. The apps read this list
/// again and again while their Permissions page is open, so it looks once for
/// all rows, and away from the threads that answer calls.
async fn app_names(planes: &Planes, rows: &[AgentGrant]) -> BTreeMap<StoredApp, String> {
    let apps: Vec<_> = rows.iter().filter_map(stored_app).collect();
    if apps.is_empty() {
        return BTreeMap::new();
    }
    let management = Arc::clone(&planes.management);
    tokio::task::spawn_blocking(move || management.apps.names_for_permissions(apps))
        .await
        .unwrap_or_default()
}

/// The application of an app row, with the signature its programs must have.
fn stored_app(row: &AgentGrant) -> Option<StoredApp> {
    match &row.subject {
        GrantSubject::App(identity) => {
            Some((identity.clone(), row.designated_requirement.clone()?))
        }
        _ => None,
    }
}

/// The subject and scope labels of an email rule row.
fn email_rule_labels(effect: email_rules::Effect) -> (Said, Said) {
    match effect {
        email_rules::Effect::Allow => (
            Phrase::SendEmail.into(),
            Phrase::SendEmailFromThisAccount.into(),
        ),
        email_rules::Effect::Block => (
            Phrase::BlockEmail.into(),
            Phrase::BlockEmailFromThisAccount.into(),
        ),
    }
}

fn describe_email_rule(row: &email_rules::Rule) -> Value {
    let (subject_label, scope_label) = email_rule_labels(row.effect);
    let mut described = json!({
        "id": row.rule_id,
        "agent_id": row.agent_id,
        "holder": {"kind": "agent", "agent_id": row.agent_id},
        "module": "cerebellum",
        "scope": "email_send",
        "granted_at_ms": row.created_at,
        "email_scope": {
            "method": row.method,
            "computer": row.computer,
            "account": row.account,
            "from": row.from,
            "recipients": row.recipients,
        },
    });
    // A Block rule is the person's standing "Don't allow" for this scope.
    // Readers show it as refused and ask for the device check to remove it.
    if row.effect == email_rules::Effect::Block {
        described["effect"] = json!("deny");
    }
    with_labels(described, subject_label, scope_label)
}

#[cfg(takeover_timed_approval_reviewed)]
fn timed_takeover_rows(planes: &Planes, agent: Option<&str>) -> Vec<Value> {
    use cerebellum_core::clock::MonotonicClock;
    let management = &planes.management;
    management
        .apps
        .computer_grants()
        .timed_takeover_rows(
            agent,
            planes.lease_clock.suspend_inclusive_now(),
            |target| timed_target_ended(management, target),
        )
        .into_iter()
        .map(|row| {
            let app = management.apps.application_name(&row.target);
            describe_timed_takeover(
                &row.id,
                &row.holder,
                &app,
                &row.target.bundle_identity,
                row.granted_at_ms,
                row.expires_at_ms,
            )
        })
        .collect()
}

#[cfg(any(test, takeover_timed_approval_reviewed))]
fn describe_timed_takeover(
    id: &str,
    holder: &GrantHolder,
    app: &str,
    identity: &str,
    granted_at_ms: u64,
    expires_at_ms: u64,
) -> Value {
    let row = json!({
        "id": id, "agent_id": holder.agent_id(), "holder": describe_holder(holder),
        "module":"cerebellum", "scope": "app", "group": "danger",
        "granted_at_ms": granted_at_ms, "expires_at_ms": expires_at_ms,
    });
    with_labels(
        row,
        Phrase::MouseControlInApp {
            app: Name::of_app(app),
        }
        .into(),
        Phrase::MouseByIdentifier {
            app: Name::new(identity),
        }
        .into(),
    )
}

#[cfg(takeover_timed_approval_reviewed)]
fn timed_target_ended(
    management: &crate::management::ManagementPlane,
    target: &cerebellum_computer::platform::ProcessGrant,
) -> bool {
    if let Some(current) = management.apps.process_for_pid(target.pid) {
        return current != *target;
    }
    // Unknown applications must remain withdrawable. Only remove the row when
    // the kernel proves exit or a different process generation.
    #[cfg(target_os = "macos")]
    {
        matches!(
            cerebellum_macos::process_start_time(target.pid),
            cerebellum_macos::ProcessStartTime::NoSuchProcess
        )
    }

    #[cfg(windows)]
    {
        target
            .process_generation_evidence
            .parse()
            .is_ok_and(|generation| {
                cerebellum_windows::process::observe_process_generation(target.pid, generation)
                    == cerebellum_windows::process::ProcessGenerationLiveness::Gone
            })
    }

    #[cfg(target_os = "linux")]
    {
        use cerebellum_linux::ProcessGenerationReading;
        match cerebellum_linux::process_generation(target.pid) {
            ProcessGenerationReading::NoSuchProcess => true,
            ProcessGenerationReading::Started {
                boot_id,
                start_ticks,
            } => linux_target_generation_changed(
                &target.process_generation_evidence,
                boot_id,
                start_ticks,
            ),
            _ => false,
        }
    }

    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    false
}

#[cfg(all(target_os = "linux", takeover_timed_approval_reviewed))]
fn linux_target_generation_changed(evidence: &str, boot_id: [u8; 16], start_ticks: u64) -> bool {
    let evidence = cerebellum_computer::platform::linux::kernel_generation(evidence);
    let mut fields = evidence.split(':');
    let boot = fields
        .next()
        .filter(|field| field.len() == 32)
        .and_then(|field| u128::from_str_radix(field, 16).ok());
    let ticks = fields.next().and_then(|field| field.parse::<u64>().ok());
    matches!((boot, ticks), (Some(boot), Some(ticks)) if boot != u128::from_be_bytes(boot_id) || ticks != start_ticks)
}

fn describe_holder(holder: &GrantHolder) -> Value {
    match holder {
        GrantHolder::Head { agent_id } => json!({"kind":"agent","agent_id":agent_id}),
        GrantHolder::Worker {
            agent_id,
            scope_ref,
        } => json!({"kind":"worker","agent_id":agent_id,"scope_ref":scope_ref}),
    }
}

fn describe(row: &AgentGrant, app_names: &BTreeMap<StoredApp, String>) -> Value {
    let holder = describe_holder(&row.holder);
    let (scope, subject, label) = match &row.subject {
        GrantSubject::App(bundle) => {
            // A name is easier to recognise. The details keep the exact code
            // the permission names, regardless of the title shown.
            let name = stored_app(row).and_then(|app| app_names.get(&app));
            (
                "app",
                Said::as_written(name.unwrap_or(bundle).clone()),
                Phrase::AppByIdentifier {
                    app: Name::new(bundle),
                }
                .into(),
            )
        }
        GrantSubject::WholeComputer => (
            "whole_computer",
            Phrase::WholeComputer.into(),
            Phrase::WholeComputerWithMouse.into(),
        ),
        GrantSubject::Origin(_) | GrantSubject::Domain(_) | GrantSubject::AllSites => {
            website_labels(row)
        }
    };
    let mut described = json!({"id":row.id,"agent_id":row.holder.agent_id(),"holder":holder,"module":"cerebellum","scope":scope,"granted_at_ms":row.granted_at_ms});
    if let Some(expires) = row.expires_at_ms {
        described["expires_at_ms"] = json!(expires);
    }
    if row.setting_issued() {
        described["source"] = json!("setting");
    } else if let Some(card) = row.elicitation_ref() {
        described["card_ref"] = json!(card);
    }
    if matches!(
        row.subject,
        GrantSubject::WholeComputer | GrantSubject::AllSites
    ) {
        described["group"] = json!("danger");
    }
    with_labels(described, subject, label)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::operator_revoke_response;

/// A separate Approvals connection reports the device check. The outstanding
/// send and its original card keep their own connection and pending replies.
#[cfg(test)]
pub(crate) async fn remove_local_rule(planes: &Planes, id: &str) {
    let approvals = crate::cingulate_client::ScriptedCingulate::new();
    approvals.report_features(Some(crate::cingulate_client::features::CingulateFeatures {
        deny_revoke_check: true,
        ..Default::default()
    }));
    let desk = crate::cingulate_client::desk::ConsentDesk::new(std::sync::Arc::new(approvals));
    let (outcome, _) = revoke_direct(
        planes.management.agent_grants(),
        &planes.management.abilities.email_rules,
        planes.management.apps.computer_grants(),
        planes.lease_clock.as_ref(),
        &desk,
        id,
    )
    .await
    .unwrap();
    assert_eq!(
        outcome,
        crate::permission_revoke::RevokeOutcome::Revoked,
        "{id}"
    );
}

#[cfg(test)]
pub(crate) async fn revoke_without_device_check(
    planes: &Planes,
    id: &str,
    requested_at_ms: Option<u64>,
) -> Result<(crate::permission_revoke::RevokeOutcome, bool), StoreError> {
    if standing_rules::is_rule_id(id) {
        return standing_rules::revoke(planes, id)
            .await
            .map(|outcome| (outcome, false));
    }
    crate::permission_revoke::revoke_without_device_check(
        planes.management.agent_grants(),
        &planes.management.abilities.email_rules,
        planes.management.apps.computer_grants(),
        planes.lease_clock.as_ref(),
        id,
        requested_at_ms,
    )
    .await
}
