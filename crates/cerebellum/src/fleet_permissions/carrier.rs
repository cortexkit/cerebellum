//! What this program asks of Connected Devices, which carries the signed records
//! between a person's computers and knows whose signatures count.
//!
//! One connection stays open: over it Connected Devices says which keys count and
//! which group this computer is in, at once and whenever that changes. Everything
//! else is a call of its own, made only when there is something to say.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde_json::{json, Value};

pub(super) const KEY_BOOK: &str = "callosum.fleet_keybook_watch";
pub(super) const REPORT: &str = "callosum.fleet_result_report";
pub(super) const SIGN_REMOVAL: &str = "callosum.fleet_revoke_sign";
pub(super) const RESYNC: &str = "callosum.fleet_resync";

pub(crate) const MODULE: &str = "callosum";

/// Connected Devices declares this when [`RESYNC`] may carry a name that comes back with the
/// answer. A version that doesn't declare it refuses the whole question because of the name.
pub(crate) const NAMED_RESYNC: &str = "fleet-resync-request/v1";

/// For one call, and for opening the watch.
pub(crate) const LIMIT: Duration = Duration::from_millis(super::budgets::SHARED_CALL_MS);

/// Nobody answered, or the answer was a refusal. Either way it's tried again.
#[derive(Debug)]
pub(crate) struct NoAnswer;

pub(crate) type Later<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub(crate) type Answered<'a> = Later<'a, Result<Value, NoAnswer>>;

pub(crate) trait Carrier: Send + Sync {
    fn call(&self, method: &'static str, params: Value) -> Answered<'_>;

    /// Whether [`RESYNC`] may carry a name now, and `false` when nobody answers. Ask each
    /// time: Connected Devices can be updated or put back while this program runs.
    fn names_resync(&self) -> Later<'_, bool>;

    fn watch_key_book(&self) -> Later<'_, Result<Box<dyn KeyBookWatch>, NoAnswer>>;
}

/// An open watch. Dropping it ends it.
pub(crate) trait KeyBookWatch: Send {
    /// The next message as it came, or `None` once the watch has ended.
    fn next(&mut self) -> Later<'_, Option<Vec<u8>>>;
}

pub(crate) fn request(method: &str, params: &Value) -> Vec<u8> {
    let request = json!({"method": method, "params": params});
    request.to_string().into_bytes()
}

pub(crate) fn key_book_request() -> Vec<u8> {
    request(KEY_BOOK, &json!({}))
}

pub(crate) fn decode_reply(body: &[u8]) -> Result<Value, NoAnswer> {
    serde_json::from_slice(body).map_err(|_| NoAnswer)
}
