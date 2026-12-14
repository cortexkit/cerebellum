//! Loads and invokes WebAssembly abilities under the host's sandbox rules.

mod abi;
mod invoke;
mod load;
#[cfg(test)]
mod load_tests;
mod reply;

pub use invoke::{InvokeError, Outcome, TrapKind, ABILITY_FUEL, ABILITY_FUEL_SLICE};
pub use load::{LoadError, Module};
pub use reply::{CallHandler, CallKind, Cancel, ReplySlot};
