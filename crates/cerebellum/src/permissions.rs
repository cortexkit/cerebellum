//! Operator inventory is a projection of enforcement's rows, never a second
//! grant store. Revoking a row wakes the work bound to that exact id.

use std::collections::BTreeMap;
use std::sync::Arc;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cortexkit_causes::Cause;
use cortexkit_fleet_guard::cingulate_grant::DenyHolder;
use serde_json::{json, Value};
use subc_protocol::ErrorBody;

use crate::agent_grants::shared_rows::{self, RecordOf, SharedRow};
use crate::agent_grants::{AgentGrant, BrowserTarget, GrantHolder, GrantSubject};
use crate::authorization::{HazardClass, COMPOSE, MUTATE_DURABLE, MUTATE_REVERSIBLE, OBSERVE};
use crate::causes::{before_any_change, beside, in_detail, Code};
use crate::email_rules::shared::{self, Listed, SharedAllow, SharedDeny};
use crate::email_rules::{self, RecipientScope};
use crate::fleet_permissions::{sentence_of, Problem, BROWSER, BROWSER_NAME};
use crate::management::website_offer::{access_name, exact_site_label};
use crate::management::StoredApp;
use crate::tool_provider::send_error;
use crate::website_access::WebsiteAccessOffer;
use crate::{AcceptedBindFacts, Frame, ModuleError, Planes};

pub(crate) const CAPABILITY: &str = "permissions/v1";
pub(crate) const LIST: &str = "permissions.list";
pub(crate) const REVOKE: &str = "permissions.revoke";
/// Hands the signed record behind a listed row to Approvals, so that the person's
/// device can sign the same permission anew.
pub(crate) const RECORD: &str = "permissions.record";

/// Why a listed row doesn't count now: a removal or a "Don't allow" may still be on
/// its way here, so it waits until all of them were delivered. Approvals shows the
/// text as it is.
const CATCHING_UP: (&str, &str) = (
    "catching_up",
    "Doesn't count yet: this computer is still catching up with your other computers. Until then, you're asked.",
);

/// What `permissions.revoke` answers.
///
/// Earlier versions could also answer `kept_regranted`. The word stays reserved for
/// that meaning, because readers of the reply may still know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RevokeOutcome {
    NotFound,
    Revoked,
    /// A "Don't allow" rule was kept because the revoke carried no device
    /// check. The person can remove it again from Permissions.
    CheckRequired,
}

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
        // Only Approvals (reserved:cingulate, checked above) reaches this
        // route, and the daemon stamps that identity on it: no request field
        // can claim it. Under `deny-revoke-check/v1` Approvals promises to
        // send a revoke of a "Don't allow" rule only after the person passed
        // its device check, so this direct revoke counts as device-checked
        // only while Approvals advertises that capability. When it doesn't,
        // or its capabilities can't be read, the revoke keeps a "Don't allow"
        // rule and replies check_required. Only an email rule depends on the
        // check, so the catalog is read only for these. The capability is
        // read when the revoke arrives, not when Approvals sent it: if
        // Approvals is replaced by a build that advertises it while an older
        // process's revoke is still in flight, that revoke is trusted as
        // checked. Both processes are Approvals under the same daemon-stamped
        // identity, so this narrow window is accepted.
        let check = if email_rules::is_rule_id(id)
            && planes
                .consent
                .peer_features()
                .await
                .is_some_and(|features| features.deny_revoke_check)
        {
            email_rules::DenialCheck::Device
        } else {
            email_rules::DenialCheck::Absent
        };
        revoke(planes, id, None, check)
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

#[derive(Debug)]
pub(crate) enum StoreError {
    Agent(crate::agent_grants::AgentGrantStoreError),
    EmailRules,
    /// The records behind the permissions that count on several computers.
    Shared(Problem),
    /// The rule is gone, but a Send it allowed is still being handed to Apple
    /// Mail, or that call has just timed out. A durable revoke request must
    /// stay outstanding.
    HandoffOutstanding,
}

impl StoreError {
    /// A person can do something about a "Don't allow" that needs a signature. In
    /// every other case the permissions can't be read or changed now.
    fn code(&self) -> &'static str {
        match self {
            Self::Shared(problem @ Problem::LiftRequired) => problem.code(),
            _ => "permissions_unavailable",
        }
    }

    /// What is wrong. Where health says the same, it's the same code.
    fn trouble(&self, store: &crate::agent_grants::AgentGrants) -> Code {
        use crate::agent_grants::AgentGrantStoreError as Error;
        match self {
            Self::Agent(_) if store.change_interrupted() => Code::PermissionChangeInterrupted,
            Self::Agent(
                Error::Unreadable { .. }
                | Error::Corrupt { .. }
                | Error::UnknownVersion { .. }
                | Error::Legacy { .. },
            ) => Code::PermissionsUnreadable,
            Self::Agent(Error::WriteFailed { .. }) => Code::PermissionNotRemoved,
            Self::Agent(Error::NoMachineIdentity) => Code::ComputerIdMissing,
            Self::Agent(Error::RemovalsUnread) => Code::RemovalsStillChecked,
            Self::EmailRules => Code::EmailPermissionsUnavailable,
            Self::HandoffOutstanding => Code::MailMayStillFinish,
            Self::Shared(problem) => match problem {
                Problem::ConnectedDevicesSilent => Code::ConnectedDevicesSilent,
                Problem::CatchingUp => Code::SharedPermissionsPaused,
                Problem::LiftRequired => Code::DenyNeedsYourDevice,
                Problem::Refused(_) => Code::SharedPermissionUnusable,
                Problem::SendOutstanding => Code::MailMayStillFinish,
                Problem::Unusable(_)
                | Problem::NotOpened
                | Problem::NotSaved
                | Problem::NotRemoved(_)
                | Problem::StillCounts => sentence_of(problem).code(),
            },
        }
    }

    /// Why the permission wasn't removed. Some of these are found before anything is tried.
    /// A failed write or a part of a removal says nothing about what has changed.
    fn cause_of_removal(&self, store: &crate::agent_grants::AgentGrants) -> Cause {
        let cause = self.trouble(store).cause();
        match self {
            Self::Shared(
                Problem::Unusable(_)
                | Problem::NotOpened
                | Problem::ConnectedDevicesSilent
                | Problem::LiftRequired,
            ) => before_any_change(cause),
            _ => cause,
        }
    }

    fn message(&self, store: &crate::agent_grants::AgentGrants) -> String {
        match self {
            Self::Agent(error) => format!(
                "the agent grant store is unavailable: {}",
                store.store_error_detail(error)
            ),
            Self::Shared(problem) => problem.message().into(),
            Self::EmailRules => "the email rule store is unavailable".into(),
            Self::HandoffOutstanding => {
                "a withdrawn send is still being handed to Apple Mail".into()
            }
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
        .email_rules
        .list_for_permissions(agent)
        .await
        .map_err(|_| StoreError::EmailRules)?;
    let names = app_names(planes, &rows).await;
    let mut grants: Vec<_> = rows.iter().map(|row| describe(row, &names)).collect();
    let mail = planes.management.email_rules.shared_rules().listed().await;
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
    grants.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let mut listed = json!({"grants": grants});
    if store.fleet.list_is_incomplete() || !all_shown {
        // Something is missing here: rows that can't be read or may not have come yet,
        // or one that can't be shown: a "Don't allow", or a permission that waits.
        listed["incomplete"] = json!(true);
    }
    Ok(listed)
}

/// Whether Approvals can have the person sign what a row needs: that a "Don't allow"
/// ends, or that a waiting permission is confirmed. If it can't, an app would offer an
/// ordinary removal for the first, which is refused, and show the second as if it
/// counted.
async fn can_offer_a_signature(planes: &Planes) -> bool {
    let features = planes.consent.peer_features().await;
    features.is_some_and(|features| features.permissions_sign)
}

/// Say that this permission allows nothing until every removal was delivered. It isn't
/// `waiting`: Approvals would leave such a row out, and the person couldn't remove it.
fn note_paused(row: &mut Value, paused: bool) {
    if paused {
        let (reason, text) = CATCHING_UP;
        row["problem"] = json!({"reason": reason, "text": text});
    }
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

pub(crate) fn mail_account_name(address: &str) -> String {
    format!("Apple Mail ({address})")
}

/// "Send, and always allow this Fonso to email …" for all computers. It has no `email_scope`: that
/// names Mail's own number of the account, which is different on every computer. So
/// the sentence says from where and to whom.
fn describe_shared_allow(allow: &SharedAllow) -> Value {
    let to = match &allow.recipients {
        RecipientScope::Exact { value } => value.clone(),
        RecipientScope::Domain { value } => format!("anyone at {value}"),
        RecipientScope::Anyone {} => "anyone".into(),
    };
    json!({
        "id": allow.id,
        "agent_id": allow.agent_id,
        "holder": {"kind": "agent", "agent_id": allow.agent_id},
        "module": "cerebellum",
        "subject_label": mail_account_name(&allow.sender),
        "scope": "email_send",
        "scope_label": format!("Send email from {} to {to}", allow.sender),
        "granted_at_ms": allow.granted_at_ms,
        "fleet": fleet_of(&allow.record),
    })
}

/// `None` when it can't be read when it was said.
fn describe_shared_deny(deny: &SharedDeny) -> Option<Value> {
    let to = deny
        .recipients()
        .map_or_else(String::new, |to| format!(" to {to}"));
    let mut described = json!({
        "id": deny.id,
        "effect": "deny",
        "holder": deny.holder(),
        "module": "cerebellum",
        "subject_label": "Block email",
        "scope": "email_send",
        "scope_label": format!("Block email{to} with Apple Mail, from any account"),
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
    Some(described)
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
    tokio::task::spawn_blocking(move || management.names_of_running(apps))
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
fn email_rule_labels(effect: email_rules::Effect) -> (&'static str, &'static str) {
    match effect {
        email_rules::Effect::Allow => ("Send email", "Send email from this account"),
        email_rules::Effect::Block => ("Block email", "Block email from this account"),
    }
}

fn describe_email_rule(row: &email_rules::Rule) -> Value {
    let (subject_label, scope_label) = email_rule_labels(row.effect);
    let mut described = json!({
        "id": row.rule_id,
        "agent_id": row.agent_id,
        "holder": {"kind": "agent", "agent_id": row.agent_id},
        "module": "cerebellum",
        "subject_label": subject_label,
        "scope": "email_send",
        "scope_label": scope_label,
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
    described
}

/// Revoke one listed row. `check` says whether the person passed the device
/// check; only a "Don't allow" rule for emails depends on it. What older answers wrote
/// about the same after `requested_at_ms` goes as well.
pub(crate) async fn revoke(
    planes: &Planes,
    id: &str,
    requested_at_ms: Option<u64>,
    check: email_rules::DenialCheck,
) -> Result<(RevokeOutcome, bool), StoreError> {
    if email_rules::is_rule_id(id) {
        // A rule id is never regranted; even an older request removes that
        // exact row. A paired device's clock can lag this computer's clock.
        let removal = planes
            .management
            .email_rules
            .revoke_checked(id, check)
            .await
            .map_err(|error| match error {
                email_rules::Error::HandoffOutstanding => StoreError::HandoffOutstanding,
                _ => StoreError::EmailRules,
            })?;
        return Ok((rule_outcome(removal, requested_at_ms), false));
    }
    let store = planes.management.agent_grants();
    if id.starts_with(shared_rows::ID_PREFIX) {
        let unconfirmed = |problem| match problem {
            Problem::SendOutstanding => StoreError::HandoffOutstanding,
            problem => StoreError::Shared(problem),
        };
        if let Some(at_ms) = requested_at_ms {
            let older = store.remove_answers_older_than_shared(id, None, at_ms);
            older.map_err(StoreError::Agent)?;
        }
        let removed = store.remove_shared_row(id).await.map_err(unconfirmed)?;
        if removed.count != 0 {
            return Ok((RevokeOutcome::Revoked, removed.stopping));
        }
        let absent = planes.management.email_rules.shared_absent(id).await;
        let absent = absent.map_err(|_| StoreError::HandoffOutstanding)?;
        return Ok((rule_outcome(absent, requested_at_ms), false));
    }
    let now = store.now_ms();
    #[cfg(takeover_timed_approval_reviewed)]
    {
        use cerebellum_core::clock::MonotonicClock;
        let grants = planes.management.computer_grants();
        let timed = grants.revoke_timed_takeover(id, planes.lease_clock.suspend_inclusive_now());
        if timed != RevokeOutcome::NotFound {
            return Ok((timed, false));
        }
    }
    loop {
        if let Some(at_ms) = requested_at_ms {
            // Finds something only for a row that goes with a signed permission.
            let older = store.remove_answers_older_than_shared(id, None, at_ms);
            older.map_err(StoreError::Agent)?;
        }
        let with_signed = store.remove_stand_ins(|row| row.id == id).await;
        let with_signed = with_signed.map_err(StoreError::Shared)?;
        if with_signed.count != 0 {
            return Ok((RevokeOutcome::Revoked, with_signed.stopping));
        }
        let removed = store
            .revoke_with_stopping(id, now, requested_at_ms, |_agent| {
                // Withdrawing whole-computer permission also withdraws all timed
                // approvals for that agent, even when the durable revoke had to be
                // recovered and is still reported as failed.
                #[cfg(takeover_timed_approval_reviewed)]
                planes
                    .management
                    .computer_grants()
                    .revoke_timed_takeover_for_agent(_agent);
            })
            .map_err(StoreError::Agent)?;
        // An answer can have written the row as one that goes only together with a signed
        // permission, just after the first look.
        let written_since = removed.0 == RevokeOutcome::NotFound
            && store.stand_ins().iter().any(|(row, _)| row.id == id);
        if !written_since {
            return Ok(removed);
        }
    }
}

fn rule_outcome(removal: email_rules::Removal, requested_at_ms: Option<u64>) -> RevokeOutcome {
    match removal {
        email_rules::Removal::Removed => RevokeOutcome::Revoked,
        // Only the revoke feed passes a request time. It delivers a request
        // again until it is confirmed, so it is told what the request did.
        email_rules::Removal::RemovedEarlier if requested_at_ms.is_some() => RevokeOutcome::Revoked,
        email_rules::Removal::RemovedEarlier | email_rules::Removal::NotFound => {
            RevokeOutcome::NotFound
        }
        email_rules::Removal::KeptDenial => RevokeOutcome::CheckRequired,
    }
}

#[cfg(takeover_timed_approval_reviewed)]
fn timed_takeover_rows(planes: &Planes, agent: Option<&str>) -> Vec<Value> {
    use cerebellum_core::clock::MonotonicClock;
    let management = &planes.management;
    management
        .computer_grants()
        .timed_takeover_rows(
            agent,
            planes.lease_clock.suspend_inclusive_now(),
            |target| timed_target_ended(management, target),
        )
        .into_iter()
        .map(|row| {
            let app = management.application_name(&row.target);
            json!({
                "id": row.id, "agent_id": row.holder.agent_id(),
                "holder": describe_holder(&row.holder),
                "module":"cerebellum", "subject_label": format!("Takeover in {app}"),
                "scope": "app",
                "scope_label": format!("using your mouse in the app {}", row.target.bundle_identity),
                "granted_at_ms": row.granted_at_ms, "expires_at_ms": row.expires_at_ms,
                "group": "danger"
            })
        })
        .collect()
}

#[cfg(takeover_timed_approval_reviewed)]
fn timed_target_ended(
    management: &crate::management::ManagementPlane,
    target: &cerebellum_computer::platform::ProcessGrant,
) -> bool {
    if let Some(current) = management.process_for_pid(target.pid) {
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
    let browser = if row.browser_target == Some(BrowserTarget::UserBrowser) {
        "the person's Chrome"
    } else {
        "the Fonso browser"
    };
    let (scope, subject, label) = match &row.subject {
        GrantSubject::App(bundle) => {
            // The running name is easier to recognise, but the application
            // chooses it. The scope always says which application is meant.
            let name = stored_app(row).and_then(|app| app_names.get(&app));
            (
                "app",
                name.unwrap_or(bundle).clone(),
                format!("the app {bundle}"),
            )
        }
        GrantSubject::WholeComputer => (
            "whole_computer",
            "Whole computer".into(),
            "the whole computer, including your mouse and keyboard".into(),
        ),
        GrantSubject::Origin(origin) => {
            let site = exact_site_label(origin);
            browser_labels(
                row,
                "site",
                site,
                format!("the exact site {site} in {browser}"),
            )
        }
        GrantSubject::Domain(domain) => {
            let sites = format!("{domain} and its subdomains");
            browser_labels(row, "site", &sites, format!("{sites} in {browser}"))
        }
        GrantSubject::AllSites => browser_labels(
            row,
            "all_sites",
            "Eligible public sites",
            format!("eligible public sites in {browser}"),
        ),
    };
    let subject = if row.browser_target == Some(BrowserTarget::UserBrowser) {
        format!("{subject} in {browser}")
    } else {
        subject
    };
    let mut described = json!({"id":row.id,"agent_id":row.holder.agent_id(),"holder":holder,"module":"cerebellum","subject_label":subject,"scope":scope,"scope_label":label,"granted_at_ms":row.granted_at_ms});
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
    described
}

fn browser_access(row: &AgentGrant) -> &'static str {
    // Older rows may allow only some of the actions and forms in a modern
    // approval. Use its name only when the stored ceiling and forms match.
    match (row.max_level, row.hazards.is_empty()) {
        (COMPOSE, true) => access_name(WebsiteAccessOffer::Browse),
        (MUTATE_REVERSIBLE, true) => access_name(WebsiteAccessOffer::Edit),
        (MUTATE_DURABLE, false)
            if !matches!(row.subject, GrantSubject::AllSites)
                && WebsiteAccessOffer::Full
                    .hazards()
                    .iter()
                    .all(|hazard| row.hazards.contains(hazard)) =>
        {
            access_name(WebsiteAccessOffer::Full)
        }
        (OBSERVE, true) => "Read only",
        (OBSERVE, false) => "Read",
        (COMPOSE, false) => "Read and use ordinary links and buttons",
        (MUTATE_REVERSIBLE, false) => "Read, type and change form fields",
        // The store rejects ceilings above the lasting-changes level.
        _ => "Read, fill in forms and make lasting changes",
    }
}

fn browser_labels(
    row: &AgentGrant,
    scope: &'static str,
    sites: &str,
    mut label: String,
) -> (&'static str, String, String) {
    let hazards: Vec<_> = HazardClass::ALL
        .iter()
        .filter(|hazard| row.hazards.contains(hazard))
        .map(|hazard| match hazard {
            HazardClass::CredentialFormSubmit => "sign-in forms",
            HazardClass::FinancialFormSubmit => "payment forms",
            HazardClass::UnverifiedFormContents => "unchecked forms",
        })
        .collect();
    if !hazards.is_empty() {
        label.push_str("; form consent includes ");
        label.push_str(&hazards.join(", "));
    }
    if matches!(row.subject, GrantSubject::Domain(_)) {
        label.push_str(". Only over HTTPS on the standard port (443).");
    }
    if row.expires_at_ms.is_some() {
        if !label.ends_with('.') {
            label.push('.');
        }
        label.push_str(" Ends early if Browser and Computer Use restarts.");
    }
    (scope, format!("{sites}: {}", browser_access(row)), label)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::operator_revoke_response;
