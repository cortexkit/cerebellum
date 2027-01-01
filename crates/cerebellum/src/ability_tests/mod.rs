//! Ability tests that exercise the module's actual dispatch and reply path.

pub(crate) mod ability;
pub(crate) mod catalog;
pub(crate) mod readers;
mod runtime;
#[cfg(ability_package_host_reviewed)]
mod runtime_bridge;
mod source_stop;
