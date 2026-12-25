//! What this program asks of Connected Devices, which carries the signed records
//! between a person's computers and knows whose signatures count.
//!
//! One connection stays open: over it Connected Devices says which keys count and
//! which group this computer is in, at once and whenever that changes. Everything
//! else is a call of its own, made only when there is something to say.

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use serde_json::{json, Value};
use subc_client_rs::consumer::{ConsumerOptions, SubscribeOptions, Subscription};
use subc_client_rs::SubcConsumer;
use subc_protocol::{BindIdentity, RouteTarget};

use crate::cingulate_client::features::module_provides;
use crate::login_capture::vault::{ClaustrumVault, CookieVault};

pub(super) const KEY_BOOK: &str = "callosum.fleet_keybook_watch";
pub(super) const REPORT: &str = "callosum.fleet_result_report";
pub(super) const SIGN_REMOVAL: &str = "callosum.fleet_revoke_sign";
pub(super) const SIGN_DENY: &str = "callosum.fleet_deny_sign";
pub(super) const RESYNC: &str = "callosum.fleet_resync";

const MODULE: &str = "callosum";

/// Connected Devices declares this when [`RESYNC`] may carry a name that comes back with the
/// answer. A version that doesn't declare it refuses the whole question because of the name.
const NAMED_RESYNC: &str = "fleet-resync-request/v1";

/// For one call, and for opening the watch.
pub(super) const LIMIT: Duration = Duration::from_millis(crate::budgets::SHARED_CALL_MS);

/// Nobody answered, or the answer was a refusal. Either way it's tried again.
#[derive(Debug)]
pub(crate) struct NoAnswer;

/// Why a call gave nothing.
#[derive(Debug)]
pub(crate) enum Failed {
    /// Trying again can help.
    NoAnswer,
    /// This computer's vault will never sign that "Don't allow", so asking again is of no
    /// use.
    NeverSigned,
}

impl From<NoAnswer> for Failed {
    fn from(_: NoAnswer) -> Self {
        Self::NoAnswer
    }
}

/// The reasons for which a "Don't allow" is never signed. After any other refusal
/// Connected Devices or the vault can still change its mind, for example with an update.
const NEVER_SIGNED: [&str; 2] = ["deny_not_requested", "deny_not_addressed"];

impl Failed {
    /// A refusal that gave this reason beside its code.
    pub(super) fn because(reason: Option<&str>) -> Self {
        if reason.is_some_and(|reason| NEVER_SIGNED.contains(&reason)) {
            Self::NeverSigned
        } else {
            Self::NoAnswer
        }
    }
}

pub(crate) type Later<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub(crate) type Answered<'a> = Later<'a, Result<Value, Failed>>;

pub(crate) trait Carrier: Send + Sync {
    fn call(&self, method: &'static str, params: Value) -> Answered<'_>;

    /// Whether [`RESYNC`] may carry a name now. `false` also when nobody can tell. Ask each
    /// time: Connected Devices can be updated or put back while this program runs.
    fn names_resync(&self) -> Later<'_, bool>;

    fn watch_key_book(&self) -> Later<'_, Result<Box<dyn KeyBookWatch>, NoAnswer>>;
}

/// An open watch. Dropping it ends it.
pub(crate) trait KeyBookWatch: Send {
    /// The next message as it came, or `None` once the watch has ended.
    fn next(&mut self) -> Later<'_, Option<Vec<u8>>>;
}

pub(crate) struct ConnectedDevices {
    calls: ClaustrumVault,
    connection_file: PathBuf,
}

impl ConnectedDevices {
    pub(crate) fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        Self {
            calls: ClaustrumVault::management(connection_file.clone(), module_id, MODULE),
            connection_file,
        }
    }
}

pub(super) fn request(method: &str, params: &Value) -> Vec<u8> {
    let request = json!({"method": method, "params": params});
    request.to_string().into_bytes()
}

impl Carrier for ConnectedDevices {
    fn call(&self, method: &'static str, params: Value) -> Answered<'_> {
        Box::pin(async move {
            tokio::time::timeout(LIMIT, async {
                let mut route = self.calls.open().await.map_err(|_| NoAnswer)?;
                let Ok(reply) = route.call(&request(method, &params)).await else {
                    return Err(Failed::because(route.refusal_reason()));
                };
                serde_json::from_slice(&reply).map_err(|_| Failed::NoAnswer)
            })
            .await
            .map_err(|_| NoAnswer)?
        })
    }

    fn names_resync(&self) -> Later<'_, bool> {
        Box::pin(async move {
            let provides = module_provides(&self.connection_file, MODULE, NAMED_RESYNC);
            tokio::time::timeout(LIMIT, provides).await.unwrap_or(false)
        })
    }

    fn watch_key_book(&self) -> Later<'_, Result<Box<dyn KeyBookWatch>, NoAnswer>> {
        Box::pin(async move {
            tokio::time::timeout(LIMIT, async {
                let options = ConsumerOptions::default();
                let connection = SubcConsumer::connect(&self.connection_file, options)
                    .await
                    .map_err(|_| NoAnswer)?;
                let messages = connection
                    .subscribe(
                        RouteTarget::ManagementSurface {
                            module_id: MODULE.to_owned(),
                        },
                        BindIdentity::new("cerebellum", "shared_permissions"),
                        request(KEY_BOOK, &json!({})),
                        SubscribeOptions::default(),
                    )
                    .await
                    .map_err(|_| NoAnswer)?;
                Ok(Box::new(Watching {
                    messages,
                    _connection: connection,
                }) as Box<dyn KeyBookWatch>)
            })
            .await
            .map_err(|_| NoAnswer)?
        })
    }
}

struct Watching {
    messages: Subscription,
    _connection: SubcConsumer,
}

impl KeyBookWatch for Watching {
    fn next(&mut self) -> Later<'_, Option<Vec<u8>>> {
        Box::pin(async { self.messages.events().recv().await })
    }
}
