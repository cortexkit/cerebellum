//! Windows-only findings, distinct from the protocol's structured log manifest.

use crate::doctor::finding;
use cortexkit_doctor::{Finding, Fix, Severity};

pub(super) const INSTALL_WRITABLE: Definition = Definition {
    id: "browser.install_writable",
    severity: Severity::Warning,
    summary: "Chrome is installed in a folder that programs running as you can change, so the Chrome your agents use can't be checked for tampering.",
};
pub(super) const INSTALL_UNKNOWN: Definition = Definition {
    id: "browser.install_writability_unknown",
    severity: Severity::Warning,
    summary: "Couldn't check whether programs running as you can change your Chrome install.",
};
pub(super) const TEARDOWN_PENDING: Definition = Definition {
    id: "browser.teardown_pending",
    severity: Severity::Warning,
    summary: "A Chrome window started for your agents may still be open. Close it, or restart Browser and Computer Use.",
};
pub(super) const TEARDOWN_UNKNOWN: Definition = Definition {
    id: "browser.teardown_status_unknown",
    severity: Severity::Info,
    summary: "Couldn't tell whether a Chrome window started for your agents is still in use.",
};

pub(super) struct Definition {
    id: &'static str,
    severity: Severity,
    summary: &'static str,
}

impl Definition {
    pub(super) fn finding(self) -> Finding {
        finding(
            self.id,
            self.severity,
            self.summary,
            vec![],
            Fix::none(false),
        )
    }
}
