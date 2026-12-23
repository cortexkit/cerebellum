//! Host-owned command metadata and argument decoders. Neither grants nor executes commands.

mod draft;
mod draft_error;
pub mod raw;

pub use draft::{address_eq, address_parts, check_body, valid_domain, MailDraft};
pub(crate) use draft::{refused_in_subject, MAX_SUBJECT_SCALARS};
pub use draft_error::{DraftError, DraftReason};

/// A checked argument value selected by the host registry.
pub enum CommandArgs {
    MailCreateDraft(MailDraft),
    MailSend(MailDraft),
}

/// Decode the original request bytes with the registry-selected argument rules.
/// Decoding does not confer authority to execute the command.
pub fn decode(command: AppCommand, raw: &[u8]) -> Result<CommandArgs, DraftError> {
    match command.spec().decoder() {
        AppCommand::MailCreateDraft => draft::decode(raw).map(CommandArgs::MailCreateDraft),
        AppCommand::MailSend => draft::decode(raw).map(CommandArgs::MailSend),
    }
}

/// A command recognized by the host's closed registry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppCommand {
    MailCreateDraft,
    MailSend,
}

/// Metadata fixed by the host, independent of the package declaring a command.
pub struct AppCommandSpec {
    pub platform: &'static str,
    pub app: &'static str,
    pub command: &'static str,
    /// Host effect class, independent of the operation name in the package.
    pub operation: &'static str,
    pub outside: bool,
    pub card: &'static str,
    /// Fixed host label for contract review, not live consent text.
    pub label: &'static str,
    decoder: AppCommand,
}

impl AppCommandSpec {
    /// The typed identity that selects the argument decoder, not a package schema.
    pub const fn decoder(&self) -> AppCommand {
        self.decoder
    }
}

const MAIL_CREATE_DRAFT: AppCommandSpec = AppCommandSpec {
    platform: "macos",
    app: "com.apple.mail",
    command: "create_draft",
    operation: "create",
    // Mail can sync drafts before anyone sends them.
    outside: true,
    card: "none",
    label: "Create a draft email in Mail",
    decoder: AppCommand::MailCreateDraft,
};

const MAIL_SEND: AppCommandSpec = AppCommandSpec {
    platform: "macos",
    app: "com.apple.mail",
    command: "send",
    operation: "send",
    outside: true,
    card: "email_rules",
    label: "Send an email in Mail",
    decoder: AppCommand::MailSend,
};

impl AppCommand {
    pub const ALL: [Self; 2] = [Self::MailCreateDraft, Self::MailSend];

    pub const fn spec(self) -> &'static AppCommandSpec {
        match self {
            Self::MailCreateDraft => &MAIL_CREATE_DRAFT,
            Self::MailSend => &MAIL_SEND,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::AppCommand;

    #[test]
    fn mail_create_draft_spec_pins_host_metadata_and_decoder() {
        let spec = AppCommand::MailCreateDraft.spec();
        assert_eq!(spec.platform, "macos");
        assert_eq!(spec.app, "com.apple.mail");
        assert_eq!(spec.command, "create_draft");
        assert!(spec.outside);
        assert_eq!(spec.label, "Create a draft email in Mail");
        assert_eq!(spec.decoder(), AppCommand::MailCreateDraft);
    }
}
