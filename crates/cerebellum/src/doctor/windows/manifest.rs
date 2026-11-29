//! Windows-only findings, distinct from the protocol's structured log manifest.

use crate::doctor::finding;
use cortexkit_doctor::{Finding, Fix, Severity};

pub(super) const INSTALL_WRITABLE: Definition = Definition {
    id: "browser.install_writable",
    severity: Severity::Warning,
    summary: "The browser install is writable by the account running the agent.",
};
pub(super) const INSTALL_UNKNOWN: Definition = Definition {
    id: "browser.install_writability_unknown",
    severity: Severity::Warning,
    summary:
        "The browser install could not be checked for writability by the account running the agent.",
};
pub(super) const TEARDOWN_PENDING: Definition = Definition {
    id: "browser.teardown_pending",
    severity: Severity::Warning,
    summary: "A browser launch reservation still awaits teardown confirmation after its supervisor exited.",
};
pub(super) const TEARDOWN_UNKNOWN: Definition = Definition {
    id: "browser.teardown_status_unknown",
    severity: Severity::Info,
    summary: "A browser launch reservation may be live or awaiting teardown; its supervisor could not be checked.",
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
