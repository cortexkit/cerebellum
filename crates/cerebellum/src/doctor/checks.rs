//! Read-only checks of the module's own durable state.

use super::{finding, Doctor};
use cortexkit_doctor::{Evidence, Fix, Finding, FindingId, Mode, Severity};
use std::io;

const FORMAT_NEWER: &str = "format.newer_than_program";
const GRANTS_PENDING: &str = "grants.change_unconfirmed";
const PROFILE_UNIDENTIFIED: &str = "profile_folder.not_identified";
const STORE_UNREADABLE: &str = "store.unreadable";
const CALENDAR_HELPER_MISSING: &str = "readers.calendar_helper_missing";
const MAIL_HELPER_MISSING: &str = "readers.mail_helper_missing";
const PERMISSIONS_OPEN: &str = "data.permissions_open";

struct Wording {
    id: &'static str,
    summary: &'static str,
    step: Option<&'static str>,
}

// Every person-facing sentence for these checks lives in this one table.
const WORDING: &[Wording] = &[
    Wording {
        id: FORMAT_NEWER,
        summary: "Browser and Computer Use data was saved by a newer version, so this version can't open it. Install that newer version again.",
        step: None,
    },
    Wording {
        id: GRANTS_PENDING,
        summary: "A permission change was interrupted, so new website and app approvals wait. Restart Browser and Computer Use with `ck module restart cerebellum`.",
        step: None,
    },
    Wording {
        id: PROFILE_UNIDENTIFIED,
        summary: "The agent browser's profile folder was moved or restored, so the agent browser won't open it until you confirm it.",
        step: Some("Accept the moved folder as the agent browser's own profile folder."),
    },
    Wording {
        id: STORE_UNREADABLE,
        summary: "A Browser and Computer Use permission or privacy file can't be read, so actions that depend on it are refused. Restore it from Backup & Restore in Alfonso Desktop.",
        step: None,
    },
    Wording {
        id: CALENDAR_HELPER_MISSING,
        summary: "The Calendar, Reminders and Contacts reader is missing from this install. Run `ck setup cerebellum` to put back its current release.",
        step: None,
    },
    Wording {
        id: MAIL_HELPER_MISSING,
        summary: "The Mail and Messages reader is missing from this install. Run `ck setup cerebellum` to put back its current release.",
        step: None,
    },
    Wording {
        id: PERMISSIONS_OPEN,
        summary: "Browser and Computer Use's data folder can be read by other accounts on this computer.",
        step: Some("Make the data folder readable only by you."),
    },
];

fn wording(id: &str) -> &'static Wording {
    WORDING
        .iter()
        .find(|wording| wording.id == id)
        .expect("doctor wording is registered")
}

fn diagnosed(id: &str, severity: Severity, evidence: Vec<Evidence>) -> Finding {
    let wording = wording(id);
    let finding_id = FindingId::new(id).expect("fixed doctor id");
    let fix = match (wording.step, id) {
        (Some(step), PROFILE_UNIDENTIFIED) => Fix::risky(
            &finding_id,
            true,
            vec![step.to_owned()],
            10_000,
        ),
        (Some(step), PERMISSIONS_OPEN) => {
            Fix::safe(&finding_id, false, vec![step.to_owned()], 10_000)
        }
        (None, _) => Ok(Fix::none(false)),
        _ => unreachable!("only the two planned fixes have steps"),
    }
    .expect("valid doctor plan");
    finding(id, severity, wording.summary, evidence, fix)
}

pub(super) fn findings(_doctor: &Doctor, _mode: Mode) -> io::Result<Vec<Finding>> {
    Ok(Vec::new())
}

#[cfg(any(target_os = "macos", test))]
fn reader_findings_at(_directory: &std::path::Path, _readers_bound: bool) -> Vec<Finding> {
    Vec::new()
}

#[cfg(test)]
mod tests;
