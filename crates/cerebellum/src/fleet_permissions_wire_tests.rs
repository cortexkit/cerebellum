//! Shared permissions as the running service handles them: the calls of Connected Devices
//! and Approvals on their routes, the Permissions page, cards, removals from the queue and
//! health. The computer, its devices and the signatures are those of the tests of the rules
//! themselves in `fleet_permissions/tests.rs`, which need none of the service.

mod addresses;
mod cards;
mod durable;
mod mail;
mod mail_page;
mod operations;
mod questions;
mod removal;
mod taps;
mod unlisted;

use std::sync::atomic::Ordering;
use std::sync::Arc;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cortexkit_fleet_guard::cortexkit_fleet_records::{
    fingerprint, Cancel, Computers, Record, Revoke,
};
use p256::ecdsa::SigningKey;
use serde_json::{json, Value};

use crate::agent_grants::GrantHolder;
use crate::fleet_permissions::tests::{
    calls as carrier, cedar, durable::block, id, row_id, row_key, signed_mail, site, tap_key, Desk,
    Permission, CEDAR, DAY, ELSEWHERE, EXAMPLE, FLEET, HERE, NOW,
};
