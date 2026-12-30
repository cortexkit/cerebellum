//! The calls that Connected Devices makes to this module.
//!
//! Each reply stands in `{"result": ...}`. Connected Devices takes a bare one for a
//! refusal.
//!
//! | Operation | Reply |
//! | --- | --- |
//! | `fleet.record_deliver {container_b64url}` | `{}` once the record is saved and in force, and also for one that can never count here. The answer about the record is reported separately. |
//! | `fleet.records_held {cursor?}` | `{containers_b64url: [...], next_cursor?}`: the records as they came, for a hub that lost them. |
//! | `fleet.recovery_inventory {hold, fleet_id, snapshot?, cursor?}` | `{snapshot, containers_b64url: [...], next_cursor?, to_sign}`: a consistent inventory taken during the named hold. |
//! | `fleet.records_caught_up {through, fleet_id, request?}` | `{}`. Every removal and every "Don't allow" was delivered, so the pause after a restore ends. The reply is the same when the call comes too early and ends no pause, see [`crate::agent_grants::AgentGrants::shared_caught_up`]. |
//!
//! Only `reserved:callosum` may call them, on the route that it opens for itself.
//! A paired phone or app comes over the same principal and isn't admitted here.
//!
//! A call that can work later is refused with an error, and Connected Devices
//! repeats it:
//!
//! | Code | Meaning |
//! | --- | --- |
//! | `no_current_fleet` | This computer is in no group of computers, so nothing is shared with it. |
//! | `fleet_mismatch` | The record belongs to another group than this computer's. |
//! | `hold_unknown` | The recovery hold or its fleet does not match the book. |
//! | `snapshot_changed` | The inventory changed. Start again without a snapshot or cursor. |
//! | `record_unsettled` | Another record with this id still waits for its check. |
//! | `state_full` | There is no room for another record. What counted before still counts. |
//! | `connected_devices_unavailable` | It isn't known yet which computer this is, because the key book hasn't come yet. |
//! | `shared_permissions_unreadable` | The file can't be read. Nothing is written over it. |
//! | `shared_permissions_not_saved` | Saving failed, and nothing was changed. A removal or a "Don't allow" is also tried again here, without another delivery. |
//!
//! `cursor_invalid` is final: the caller has to begin again without a cursor.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cerebellum_core::identity::PairedBind;
use serde_json::{json, Map, Value};
use subc_protocol::{Frame, Principal, RouteTarget};
use tokio::sync::mpsc;

use crate::fleet_permissions::operations::{
    InventoryRequest, CAUGHT_UP, DELIVER, HELD, RECOVERY_INVENTORY,
};
use crate::{AcceptedBindFacts, ModuleError, Planes, RouteSurface};

pub(crate) fn is_operation(method: &str) -> bool {
    matches!(method, DELIVER | HELD | RECOVERY_INVENTORY | CAUGHT_UP)
}

/// Whether a question to Connected Devices can have this name, as its contract limits it.
fn names_a_question(name: &str) -> bool {
    let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
    (1..=64).contains(&name.len()) && name.bytes().all(allowed)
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

/// Serve the fleet operations on the carrier's own route. None applies a consent
/// answer or touches a session.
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
            Some(container) => grants.deliver_shared(container).await.map(|()| json!({})),
            None => return invalid(writer, route, "container_b64url").await,
        },
        HELD => {
            let cursor = match params.get("cursor") {
                None => None,
                Some(Value::String(cursor)) => Some(cursor.as_str()),
                Some(_) => return invalid(writer, route, "cursor").await,
            };
            grants.held_shared(cursor).await.map(|page| {
                let containers: Vec<_> = page
                    .containers
                    .iter()
                    .map(|bytes| URL_SAFE_NO_PAD.encode(bytes))
                    .collect();
                let mut reply = json!({"containers_b64url": containers});
                if let Some(cursor) = page.next_cursor {
                    reply["next_cursor"] = json!(cursor);
                }
                reply
            })
        }
        RECOVERY_INVENTORY => {
            let request = match InventoryRequest::parse(params) {
                Ok(request) => request,
                Err(field) => return invalid(writer, route, field).await,
            };
            match grants.recovery_inventory(request).await {
                Ok(reply) => Ok(reply),
                Err(problem) => {
                    let (code, message) = problem.wire_error();
                    return refuse(writer, route, code, message).await;
                }
            }
        }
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
            grants
                .shared_caught_up(through, fleet_id, request)
                .await
                .map(|()| json!({}))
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
