//! The three calls that Connected Devices makes to this module.
//!
//! Each reply stands in `{"result": ...}`. Connected Devices takes a bare one for a
//! refusal.
//!
//! | Operation | Reply |
//! | --- | --- |
//! | `fleet.record_deliver {container_b64url}` | `{}` once the record is saved and in force, and also for one that can never count here. The answer about the record is reported separately. |
//! | `fleet.records_held {cursor?}` | `{containers_b64url: [...], next_cursor?}`: the records as they came, for a hub that lost them. |
//! | `fleet.records_caught_up {through, fleet_id, request?}` | `{}`. Every removal and every "Don't allow" was delivered, so the pause after a restore ends. The reply is the same when the call comes too early and ends no pause, see [`AgentGrants::shared_caught_up`]. |
//!
//! Only `reserved:callosum` may call them, on the route that it opens for itself.
//! A paired phone or app comes over the same principal and isn't admitted here.
//!
//! A call that can work later is refused with an error, and Connected Devices
//! repeats it:
//!
//! | Code | Meaning |
//! | --- | --- |
//! | `no_current_fleet` | This computer is in no group of computers, so nothing is shared with it. All three calls are refused with this one on a computer without paired computers. |
//! | `fleet_mismatch` | The record belongs to another group than this computer's. |
//! | `record_unsettled` | Another record with this id still waits for its check. |
//! | `state_full` | There is no room for another record. What counted before still counts. |
//! | `connected_devices_unavailable` | It isn't known yet which computer this is, because the key book hasn't come yet. |
//! | `shared_permissions_unreadable` | The file can't be read. Nothing is written over it. |
//! | `shared_permissions_not_saved` | Saving failed, and nothing was changed. A removal or a "Don't allow" is also tried again here, without another delivery. |
//!
//! `cursor_invalid` is final: the caller has to begin again without a cursor.

use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cerebellum_core::identity::PairedBind;
use cortexkit_fleet_guard::{Class, PageLimit, Tap};
use serde_json::{json, Map, Value};
use subc_protocol::{Frame, Principal, RouteTarget};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Asked, Problem, Records};
use crate::agent_grants::shared_rows::{RecordOf, ID_PREFIX};
use crate::agent_grants::AgentGrants;
use crate::{AcceptedBindFacts, ModuleError, Planes, RouteSurface};

pub(crate) const DELIVER: &str = "fleet.record_deliver";
pub(crate) const HELD: &str = "fleet.records_held";
pub(crate) const CAUGHT_UP: &str = "fleet.records_caught_up";

/// What the manifest declares so that Connected Devices finds this module.
pub(crate) const ROLE: &str = "fleet-guard/v1";
const PERMISSION: &str = "fleet-grant/v1";
const REMOVAL: &str = "fleet-revoke/v1";
const DENY: &str = "fleet-deny/v1";
pub(crate) const KINDS: [&str; 4] = [PERMISSION, REMOVAL, DENY, "fleet-deny-lift/v1"];
/// Also declared: this module tells a permission that a mere tap gave from one that the
/// person confirmed. Only then does the key book name the keys that sign after a tap.
pub(crate) const TAP: &str = "fleet-guard-tap/v1";

/// One page stays far below the largest frame, also as base64url.
const PAGE: PageLimit = PageLimit {
    containers: 64,
    bytes: 4 * 1024 * 1024,
};

pub(crate) fn is_operation(method: &str) -> bool {
    matches!(method, DELIVER | HELD | CAUGHT_UP)
}

/// Whether a question to Connected Devices can have this name, as its contract limits it.
fn names_a_question(name: &str) -> bool {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
    (1..=64).contains(&name.len()) && name.bytes().all(allowed)
}

/// Whether this record is a permission, by its own word. Nobody has checked it yet.
pub(super) fn is_permission(record: &Value) -> bool {
    record["kind"] == PERMISSION
}

/// Whether this is a record of one of these kinds, by its own word. Nobody has checked
/// it yet.
fn is_one_of(kinds: &[&str], container: &[u8]) -> bool {
    let container = serde_json::from_slice::<Value>(container).unwrap_or_default();
    let kind = container["record"]["kind"].as_str();
    kind.is_some_and(|kind| kinds.contains(&kind))
}

/// How long the answer about a tap may lie before the step that uses it begins. The step
/// waits for other work with the permissions, and the person can change the setting
/// meanwhile. An older answer counts as none, and the next delivery asks again.
const TAP_ANSWER_LASTS: Duration = Duration::from_secs(2);

/// How many records are kept that couldn't be saved. Connected Devices delivers each
/// one again anyway.
const MAX_UNSAVED: usize = 64;

impl Records {
    /// Whether a `fleet.records_caught_up` with this `request` answers the last question for
    /// everything that Connected Devices took over.
    fn is_answered_by(&self, request: Option<&str>) -> bool {
        match &self.asked {
            // The book forgets its question when the group changes and when the watch ends.
            Some(Asked::Named(name)) => {
                request == Some(name.as_str()) && self.book.answered(request)
            }
            Some(Asked::Unnamed(group)) => {
                request.is_none() && self.book.fleet_id() == Some(group.as_str())
            }
            None => false,
        }
    }

    /// See [`Records::asked_for_all`].
    fn delivery_came(&mut self) {
        if self.asked_for_all.is_some() {
            self.asked_for_all = Some(Instant::now());
        }
    }

    /// Remember a removal or a "Don't allow" that couldn't be saved, so that the outbox tries
    /// it again and health says so, or forget it once it was saved or refused.
    fn note_unsaved(&mut self, container: &[u8], failed: bool) {
        let known = self.unsaved.iter().position(|unsaved| unsaved == container);
        match known {
            Some(known) if !failed => {
                self.unsaved.remove(known);
            }
            None if failed
                && self.unsaved.len() < MAX_UNSAVED
                && is_one_of(&[REMOVAL, DENY], container) =>
            {
                self.unsaved.push(container.to_vec());
            }
            _ => {}
        }
    }
}

/// A bind classified as the record carrier is admitted to this module's
/// management surface alone, where [`handle`] serves it. No bind on another
/// surface is classified as one today. This says so again where the bind is
/// admitted, so that it doesn't depend on how binds are classified.
pub(crate) fn bind_admitted(paired: PairedBind, target: &RouteTarget) -> bool {
    RouteSurface::from_target(target) == RouteSurface::Management
        && paired == PairedBind::RecordCarrier
}

/// Whether Callosum opened this route for itself, as was found when it was bound.
pub(crate) fn is_carrier(facts: &AcceptedBindFacts) -> bool {
    facts.surface == RouteSurface::Management
        && facts.record_carrier
        && facts.paired_device.is_none()
        && matches!(&facts.principal, Some(Principal::Reserved { module_id })
            if module_id == cerebellum_core::identity::PAIRED_DEVICE_CARRIER)
}

/// Serve everything that comes over the carrier's own route. It may call only
/// these three, and none of them applies a consent answer or touches a session.
pub(crate) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    let route = (
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    );
    let request = serde_json::from_slice::<Value>(&frame.body).unwrap_or_default();
    let method = request["method"].as_str().unwrap_or_default();
    if !is_operation(method) {
        return refuse(
            writer,
            route,
            "principal_denied",
            "Connected Devices may call only fleet.record_deliver, fleet.records_held and fleet.records_caught_up here",
        )
        .await;
    }
    let empty = Map::new();
    let params = request["params"].as_object().unwrap_or(&empty);
    let grants = planes.management.agent_grants();
    let served = match method {
        DELIVER => match params.get("container_b64url").and_then(Value::as_str) {
            Some(container) => grants.deliver_shared(container).await,
            None => return invalid(writer, route, "container_b64url").await,
        },
        HELD => match params.get("cursor") {
            None => grants.held_shared(None).await,
            Some(Value::String(cursor)) => grants.held_shared(Some(cursor)).await,
            Some(_) => return invalid(writer, route, "cursor").await,
        },
        _ => {
            let Some(through) = params.get("through").and_then(Value::as_u64) else {
                return invalid(writer, route, "through").await;
            };
            let fleet_id = params.get("fleet_id").and_then(Value::as_str);
            let request = match params.get("request") {
                None => None,
                Some(Value::String(name)) if names_a_question(name) => Some(name.as_str()),
                Some(_) => return invalid(writer, route, "request").await,
            };
            grants.shared_caught_up(through, fleet_id, request).await
        }
    };
    let (ver, channel, epoch, corr) = route;
    match served {
        Ok(reply) => {
            let reply = json!({"result": reply});
            crate::send_tool_response(writer, ver, channel, epoch, corr, reply).await
        }
        Err(problem) => refuse(writer, route, problem.code(), problem.message()).await,
    }
}

async fn refuse(
    writer: &mpsc::Sender<Frame>,
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    code: &str,
    message: &str,
) -> Result<(), ModuleError> {
    crate::send_route_error(writer, ver, channel, epoch, corr, code, message).await
}

async fn invalid(
    writer: &mpsc::Sender<Frame>,
    route: (u8, u16, u32, u64),
    field: &str,
) -> Result<(), ModuleError> {
    let message = format!("params.{field} is missing or has the wrong type");
    refuse(writer, route, "invalid_params", &message).await
}

/// What a container brought that was taken in.
pub(super) enum Taken {
    /// A permission that counts or still can.
    CanCount,
    /// A permission that a removal has taken away.
    Removed,
    /// Something else: a permission that can never count here, or no permission.
    Never,
}

impl AgentGrants {
    /// The signed record behind the listed row with this id, byte for byte as it
    /// came, also long after its delivery time. `None` for a row that has none, and
    /// an error while it isn't known which ones there are.
    pub(crate) async fn shared_record(&self, row_id: &str) -> Result<Option<Vec<u8>>, Problem> {
        if row_id.starts_with(ID_PREFIX) {
            if let Some(problem) = self.fleet.unknown() {
                return Err(problem);
            }
        }
        let Some((id, digest)) = self.record_behind(row_id).await else {
            return Ok(None);
        };
        let step = self.fleet_step(|work| Ok(work.guard.record(&work.state, &id, &work.env)));
        // A record that nobody has checked is only somebody's claim. It has no
        // row, and it isn't handed out as one that the person signed either.
        Ok(step
            .await?
            .reply
            .filter(|record| record.proven && record.digest == digest)
            .map(|record| record.container))
    }

    /// The id and the digest of the record that this row belongs to.
    async fn record_behind(&self, row_id: &str) -> Option<(String, String)> {
        let of = |record: &RecordOf| (record.grant_id.clone(), record.record_digest.clone());
        let websites = self.shared_rows();
        let waiting = self.waiting_rows();
        let mut rows = websites.iter().chain(&waiting);
        if let Some(row) = rows.find(|row| row.id() == row_id) {
            return Some(of(row.record()));
        }
        let mail = self.fleet.mail().listed().await;
        let allow = mail.allows.iter().find(|allow| allow.id == row_id);
        allow.map(|allow| of(&allow.record)).or_else(|| {
            let deny = mail.denies.iter().find(|deny| deny.id == row_id)?;
            Some((deny.deny_id.clone(), deny.record_digest.clone()))
        })
    }

    pub(super) async fn deliver_shared(&self, container: &str) -> Result<Value, Problem> {
        let Ok(container) = URL_SAFE_NO_PAD.decode(container) else {
            // The same text can never be read, so it needn't come again.
            return Ok(json!({}));
        };
        self.fleet.records().delivery_came();
        match self.take_in_shared(&container, true).await {
            Ok(_) => Ok(json!({})),
            Err(Problem::Refused(refusal)) if refusal.class() == Class::Final => Ok(json!({})),
            // Also when the record overtook the message about a new group: Connected
            // Devices delivers it again.
            Err(problem) => Err(problem),
        }
    }

    /// Check one signed container, save it, put it in force and have it answered.
    /// `delivered` is false for one that didn't come from Connected Devices.
    pub(super) async fn take_in_shared(
        &self,
        container: &[u8],
        delivered: bool,
    ) -> Result<Taken, Problem> {
        // A removal or a "Don't allow" counts whatever that setting says, so it must not
        // wait for Approvals.
        let asked = if is_one_of(&[PERMISSION], container) {
            let tap = self.fleet.ask_whether_a_tap_is_enough().await;
            Some((tap, Instant::now()))
        } else {
            None
        };
        let taken_in = self.take_in(container, asked, delivered).await;
        if matches!(taken_in, Ok(_) | Err(Problem::NotSaved)) {
            self.fleet.work.notify_one();
        }
        taken_in
    }

    /// One record in a step of its own. `asked` is what Approvals said about a tap, and
    /// when, for a permission. `delivered` is false for one that couldn't be saved and that
    /// this computer tries again by itself, and for one that came with an answer.
    pub(super) async fn take_in(
        &self,
        container: &[u8],
        asked: Option<(Tap, Instant)>,
        delivered: bool,
    ) -> Result<Taken, Problem> {
        let read = serde_json::from_slice::<Value>(container).unwrap_or_default();
        let id = read["record"]["id"].as_str().unwrap_or_default();
        // The email rules first, then the records, as for every step.
        let mut mail = self.fleet.mail().lock().await;
        crate::blocking_permits::block_in_place_if_supported(|| {
            let mut records = self.fleet.records();
            let asked = asked.map(|(tap, at)| match at.elapsed() {
                since if since > TAP_ANSWER_LASTS => Tap::Unknown,
                _ => tap,
            });
            let step = self.fleet_step_locked(&mut mail, &mut records, asked, |work| {
                let step = work
                    .guard
                    .record_deliver(&work.state, container, &work.env)?;
                work.take(step);
                Ok(if work.can_count(id) {
                    Taken::CanCount
                } else if work.is_removed(id) {
                    Taken::Removed
                } else {
                    Taken::Never
                })
            });
            if delivered {
                // Once more, because the step can take a minute.
                records.delivery_came();
            }
            records.note_unsaved(container, matches!(step, Err(Problem::NotSaved)));
            self.fleet.show_health(&records);
            step.map(|step| step.reply)
        })
    }

    pub(super) async fn held_shared(&self, cursor: Option<&str>) -> Result<Value, Problem> {
        let step = self.fleet_step(|work| {
            work.in_a_group()?;
            work.guard
                .records_held(&work.state, cursor, PAGE, &work.env)
        });
        let page = step.await?.reply;
        let containers: Vec<_> = page
            .containers
            .iter()
            .map(|container| URL_SAFE_NO_PAD.encode(container))
            .collect();
        let mut reply = json!({"containers_b64url": containers});
        if let Some(cursor) = page.next_cursor {
            reply["next_cursor"] = json!(cursor);
        }
        Ok(reply)
    }

    /// Connected Devices says that it has delivered everything.
    ///
    /// It can't know of a restore before it was asked: by its own books this computer
    /// has all that it ever delivered. So the call ends the pause only after this
    /// start's own question for everything was taken over. If Connected Devices gives
    /// the name of a question back, only the call with that name counts, because one
    /// without it was on its way before the question or answers nobody's. It also
    /// needs the keys, because a removal that waits for its check would otherwise not
    /// count yet when the permissions do. While the pause lasts, the outbox goes on
    /// asking, so a call that came too early comes again.
    pub(super) async fn shared_caught_up(
        &self,
        through: u64,
        fleet_id: Option<&str>,
        request: Option<&str>,
    ) -> Result<Value, Problem> {
        let unnamed = matches!(self.fleet.records().asked, Some(Asked::Unnamed(_)));
        // Connected Devices can have been updated since that question. The new version
        // doesn't know of it and says by its own books that everything was delivered. If
        // nobody can say whether it's the new one, this counts as if it were.
        let from_before =
            unnamed && request.is_none() && self.fleet.names_resync().await != Some(false);
        // The email rules first, then the records, as for every step. The computer can
        // leave its group while this waits for them, so what was asked is looked at
        // only afterwards.
        let mut mail = self.fleet.mail().lock().await;
        crate::blocking_permits::block_in_place_if_supported(|| {
            let mut records = self.fleet.records();
            let answers = !from_before && records.is_answered_by(request);
            self.fleet_step_locked(&mut mail, &mut records, None, |work| {
                work.in_a_group()?;
                if !answers || work.env.keys.is_none() {
                    return Ok(());
                }
                // What was delivered while nobody could read the keys is checked now, in
                // the same step in which the permissions begin to count again.
                work.recheck();
                let step =
                    work.guard
                        .records_caught_up(&work.state, through, fleet_id, &work.env)?;
                work.take(step);
                Ok(())
            })
        })?;
        drop(mail);
        self.fleet.work.notify_one();
        Ok(json!({}))
    }
}
