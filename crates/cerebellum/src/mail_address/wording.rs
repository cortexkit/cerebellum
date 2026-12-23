use super::Unavailable;

// Provisional copy for settings, the tool for automations and Mail source
// refusals.
pub(crate) const LABEL: &str = "Email address";
pub(crate) const ITEM_NOUN: &str = "email address";
pub(crate) const HINT: &str = "The Fonso gets mail to this address when it arrives in Mail.";
pub(crate) const INVALID: &str = "Enter one email address, such as billing@example.com.";

/// What the person reads before they allow an automation to use the tool.
pub(super) const NEW_MAIL_TOOL: &str = "Whether new mail arrived for the address you chose for this Fonso, without its sender, subject or text.";

pub(super) fn unavailable(reason: Unavailable) -> &'static str {
    match reason {
        Unavailable::NotRunning => "Open Mail on this computer and try again.",
        Unavailable::NotPermitted => {
            "Allow Alfonso to control Mail when macOS asks or in System Settings if you refused before."
        }
        Unavailable::Timeout => "Try again once Mail is responding on this computer.",
    }
}
