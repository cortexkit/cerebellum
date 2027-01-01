//! Ability tests that exercise the module's actual dispatch and reply path.

pub(crate) mod catalog;
mod eds;
mod mail_restrictions;
mod outlook_guard;
mod outlook_source;
mod runtime;
#[cfg(ability_package_host_reviewed)]
mod runtime_bridge;
mod source_stop;
