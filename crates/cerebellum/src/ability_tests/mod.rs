//! Ability tests that exercise the module's actual dispatch and reply path.

pub(crate) mod ability;
mod assigned_mail;
pub(crate) mod catalog;
mod eds;
mod guest_reply;
mod mail_restrictions;
mod organizer_reply;
mod outlook_guard;
mod outlook_source;
pub(crate) mod readers;
mod retired_wire;
mod runtime;
#[cfg(ability_package_host_reviewed)]
mod runtime_bridge;
mod source_stop;
