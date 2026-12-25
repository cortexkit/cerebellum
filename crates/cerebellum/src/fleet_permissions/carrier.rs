//! What this program asks of Connected Devices, which carries the signed records
//! between a person's computers and knows whose signatures count.
//!
//! There is a call only when there is something to say or to check: after a
//! record came, after a removal, and after a restore. Nothing listens.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cortexkit_fleet_guard::cortexkit_fleet_records::{DeviceKey, KeyBook};
use serde_json::{json, Value};

use crate::login_capture::vault::{ClaustrumVault, CookieVault};

pub(super) const KEY_BOOK: &str = "callosum.fleet_keybook_read";
pub(super) const REPORT: &str = "callosum.fleet_result_report";
pub(super) const SIGN_REMOVAL: &str = "callosum.fleet_revoke_sign";
pub(super) const RESYNC: &str = "callosum.fleet_resync";

const LIMIT: Duration = Duration::from_millis(crate::budgets::SHARED_KEY_BOOK_MS);

/// Nobody answered, or the answer was a refusal. Either way it's tried again.
#[derive(Debug)]
pub(crate) struct NoAnswer;

pub(crate) type Answered<'a> = Pin<Box<dyn Future<Output = Result<Value, NoAnswer>> + Send + 'a>>;

pub(crate) trait Carrier: Send + Sync {
    fn call(&self, method: &'static str, params: Value) -> Answered<'_>;
}

pub(crate) struct ConnectedDevices(ClaustrumVault);

impl ConnectedDevices {
    pub(crate) fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        Self(ClaustrumVault::management(
            connection_file,
            module_id,
            "callosum",
        ))
    }
}

impl Carrier for ConnectedDevices {
    fn call(&self, method: &'static str, params: Value) -> Answered<'_> {
        Box::pin(async move {
            let request = json!({"method": method, "params": params}).to_string();
            tokio::time::timeout(LIMIT, async {
                let mut route = self.0.open().await.map_err(|_| NoAnswer)?;
                let reply = route.call(request.as_bytes()).await.map_err(|_| NoAnswer)?;
                serde_json::from_slice(&reply).map_err(|_| NoAnswer)
            })
            .await
            .map_err(|_| NoAnswer)?
        })
    }
}

/// What the key book says about the group of this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Group {
    /// It isn't known yet, for example right after a start of Connected Devices.
    /// What was known before goes on.
    NotSaid,
    None,
    In(String),
}

pub(super) struct Book {
    pub(super) computer_id: Option<String>,
    pub(super) group: Group,
    devices: BTreeMap<String, DeviceKey>,
    computers: BTreeMap<String, Vec<[u8; 32]>>,
}

impl Book {
    /// `None` when the reply isn't a key book. A row that can't be read is left
    /// out, so its signer isn't known. Members that this version doesn't know are
    /// ignored, so that a newer Connected Devices can add some.
    pub(super) fn decode(reply: &Value) -> Option<Self> {
        let mut devices = BTreeMap::new();
        for row in reply.get("devices")?.as_array()? {
            let read = || {
                Some((
                    row["fingerprint"].as_str()?.to_owned(),
                    DeviceKey {
                        public_key: URL_SAFE_NO_PAD
                            .decode(row["public_key_b64url"].as_str()?)
                            .ok()?,
                        registered_at_ms: row["registered_at_ms"].as_u64()?,
                        removed_after: match row.get("removed_after") {
                            None => None,
                            Some(removed) => Some(removed.as_u64()?),
                        },
                    },
                ))
            };
            devices.extend(read());
        }
        let mut computers = BTreeMap::new();
        for row in reply.get("computers")?.as_array()? {
            let read = || {
                let keys = row["public_keys_b64url"].as_array()?.iter();
                Some((
                    row["box_id"].as_str()?.to_owned(),
                    keys.filter_map(|key| {
                        URL_SAFE_NO_PAD.decode(key.as_str()?).ok()?.try_into().ok()
                    })
                    .collect(),
                ))
            };
            computers.extend(read());
        }
        Some(Self {
            computer_id: reply["box_id"]
                .as_str()
                .filter(|id| {
                    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                })
                .map(str::to_owned),
            group: match reply.get("fleet_id") {
                Some(Value::Null) => Group::None,
                Some(Value::String(id)) if !id.is_empty() => Group::In(id.clone()),
                _ => Group::NotSaid,
            },
            devices,
            computers,
        })
    }
}

impl KeyBook for Book {
    fn device(&self, fingerprint: &str) -> Option<DeviceKey> {
        self.devices.get(fingerprint).cloned()
    }

    fn computer(&self, box_id: &str) -> Vec<[u8; 32]> {
        self.computers.get(box_id).cloned().unwrap_or_default()
    }
}
