//! Shared release and result facts for serving desktop capabilities.

pub(crate) mod release;
pub mod result_schema;
pub mod servable;

pub use release::{compiled_release_inputs, ComputerReleaseInputs};
