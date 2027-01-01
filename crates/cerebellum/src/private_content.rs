//! Module routes and reply delivery for private-content marks.

#[cfg(any(test, module_fixtures, mail_source_reviewed))]
pub(crate) use crate::private_content_wire::mark_assigned_mail;
pub(crate) use crate::private_content_wire::{
    bind_admitted, handle, is_broca, mark_delivered, send_reply,
};
#[cfg(any(test, ability_package_host_reviewed))]
pub(crate) use crate::private_content_wire::{classify_delivered, write_delivery_marks};
#[cfg(any(test, module_fixtures, mail_source_reviewed))]
pub(crate) use cerebellum_agent_data::private_content::record_assigned_mail;
#[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
pub(crate) use cerebellum_agent_data::private_content::validate_snapshot;
pub(crate) use cerebellum_agent_data::private_content::{
    checked_query, classify_reply, closed_answer, record_delivery, replay_plane,
    take_over_restored, LiveSessions, PrivateContent, ReplyPlane, Source, VerifiedSession,
    VisitRoutes, CAPABILITY, QUERY,
};
#[cfg(test)]
pub(crate) use cerebellum_core::file_replace::directory_faults;
pub(crate) use cerebellum_core::file_replace::write_atomically;

#[cfg(test)]
pub(crate) use cerebellum_agent_data::private_content::{
    Retention, BROWSER_METADATA_FIELDS, FILE_NAME, PRIVATE_CONTENT_FORMAT,
};

#[cfg(test)]
#[path = "private_content/agent_marks/host_tests.rs"]
mod agent_marks;
#[cfg(test)]
#[path = "private_content/restore_tests.rs"]
mod restored;
