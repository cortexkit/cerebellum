//! Windows-only findings, distinct from the protocol's structured log manifest.

use crate::causes::Code;
use crate::doctor::finding;
use cortexkit_doctor::{Finding, Fix, Severity};

pub(super) const INSTALL_WRITABLE: Definition = Definition {
    id: "browser.install_writable",
    cause: Code::ChromeFolderOpen,
    severity: Severity::Warning,
    summary: "Chrome is installed in a folder that programs running as you can change. The Chrome program file is checked, but other files it loads from that folder are not.",
};
pub(super) const INSTALL_UNKNOWN: Definition = Definition {
    id: "browser.install_writability_unknown",
    cause: Code::ChromeFolderNotChecked,
    severity: Severity::Warning,
    summary: "Couldn't check whether programs running as you can change your Chrome install.",
};
/// A protected Chrome is installed for everyone under Program Files, but the
/// Chrome agents launch is a different file.
pub(super) const MACHINE_INSTALL_BYPASSED: Definition = Definition {
    id: "browser.machine_install_bypassed",
    cause: Code::ChromeForEveryoneNotUsed,
    severity: Severity::Warning,
    summary: MACHINE_INSTALL_BYPASSED_SUMMARY,
};
pub(super) const MACHINE_INSTALL_BYPASSED_SUMMARY: &str = "The Chrome set for your Fonsos is not the one installed for everyone on this computer. It doesn't get that install's protection against changes.";
pub(super) const TEARDOWN_PENDING: Definition = Definition {
    id: "browser.teardown_pending",
    cause: Code::FonsoChromeLeftOpen,
    severity: Severity::Warning,
    summary: "A Chrome window started for your Fonsos may still be open. Close it, or restart Browser and Computer Use with `ck module restart cerebellum`.",
};
pub(super) const TEARDOWN_UNKNOWN: Definition = Definition {
    id: "browser.teardown_status_unknown",
    cause: Code::FonsoChromeNotChecked,
    severity: Severity::Info,
    summary: "Couldn't tell whether a Chrome window started for your Fonsos is still in use.",
};

pub(super) struct Definition {
    id: &'static str,
    cause: Code,
    severity: Severity,
    summary: &'static str,
}

impl Definition {
    pub(super) fn finding(self) -> Finding {
        finding(
            self.id,
            self.severity,
            self.summary,
            self.cause,
            vec![],
            Fix::none(false),
        )
    }
}
