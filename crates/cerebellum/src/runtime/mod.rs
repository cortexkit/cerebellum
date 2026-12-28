//! Shared types and helpers for accepting and answering module calls.

pub(crate) mod bind_facts;
pub(crate) use cerebellum_core::runtime::{clock, error};
pub(crate) mod release;
pub(crate) mod replies;
pub(crate) mod result_schema;
pub(crate) mod servable;
