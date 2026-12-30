//! Host-owned command metadata and argument decoders. Neither grants nor executes commands.

mod draft;
mod error;
mod photoshop;
pub mod raw;

pub use draft::{address_eq, address_parts, check_body, valid_domain, MailDraft};
pub(crate) use draft::{clean_subject, MAX_SUBJECT_SCALARS};
pub use error::{CommandError, CommandReason};
pub use photoshop::{PhotoshopExport, PhotoshopFormat};

/// A checked argument value selected by the host registry.
pub enum CommandArgs {
    MailCreateDraft(MailDraft),
    MailSend(MailDraft),
    PhotoshopDocuments,
    PhotoshopExport(PhotoshopExport),
}

/// Decode the original request bytes with the registry-selected argument rules.
/// Decoding does not confer authority to execute the command.
pub fn decode(command: AppCommand, raw: &[u8]) -> Result<CommandArgs, CommandError> {
    match command.spec().decoder() {
        AppCommand::MailCreateDraft => draft::decode(raw).map(CommandArgs::MailCreateDraft),
        AppCommand::MailSend => draft::decode(raw).map(CommandArgs::MailSend),
        AppCommand::PhotoshopDocuments => {
            photoshop::decode_documents(raw).map(|()| CommandArgs::PhotoshopDocuments)
        }
        AppCommand::PhotoshopExport => {
            photoshop::decode_export(raw).map(CommandArgs::PhotoshopExport)
        }
    }
}

/// A command recognized by the host's closed registry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppCommand {
    MailCreateDraft,
    MailSend,
    PhotoshopDocuments,
    PhotoshopExport,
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

const PHOTOSHOP_DOCUMENTS: AppCommandSpec = AppCommandSpec {
    platform: "macos",
    app: "com.adobe.Photoshop",
    command: "documents",
    operation: "documents",
    outside: false,
    card: "none",
    label: "List open Photoshop documents",
    decoder: AppCommand::PhotoshopDocuments,
};

const PHOTOSHOP_EXPORT: AppCommandSpec = AppCommandSpec {
    platform: "macos",
    app: "com.adobe.Photoshop",
    command: "export",
    operation: "export",
    outside: false,
    card: "none",
    label: "Export a Photoshop document",
    decoder: AppCommand::PhotoshopExport,
};

impl AppCommand {
    pub const ALL: [Self; 4] = [
        Self::MailCreateDraft,
        Self::MailSend,
        Self::PhotoshopDocuments,
        Self::PhotoshopExport,
    ];

    pub const fn spec(self) -> &'static AppCommandSpec {
        match self {
            Self::MailCreateDraft => &MAIL_CREATE_DRAFT,
            Self::MailSend => &MAIL_SEND,
            Self::PhotoshopDocuments => &PHOTOSHOP_DOCUMENTS,
            Self::PhotoshopExport => &PHOTOSHOP_EXPORT,
        }
    }

    /// Whether the command only reads from the app and changes nothing. Its
    /// reply then holds what was read, not what was done.
    pub const fn only_reads(self) -> bool {
        match self {
            Self::PhotoshopDocuments => true,
            Self::MailCreateDraft | Self::MailSend | Self::PhotoshopExport => false,
        }
    }

    /// State what the given field accepts without echoing any submitted value.
    pub fn input_hint(self, field: &str) -> Option<&'static str> {
        match (self, field) {
            (Self::PhotoshopDocuments, _) => Some("Pass an empty object to list open documents."),
            (Self::PhotoshopExport, "/document") => {
                Some("Choose a document ID from 1 to 2147483647 (a whole number).")
            }
            (Self::PhotoshopExport, "/format") => Some("Choose png or jpeg."),
            (Self::PhotoshopExport, "/quality") => {
                Some("Only JPEG accepts quality. Use a whole number from 1 to 100.")
            }
            (Self::PhotoshopExport, "/name") => Some(
                "Use a name of at most 1,024 UTF-8 bytes, without / or \\. It cannot be . or .., or end in .png, .jpg or .jpeg.",
            ),
            (Self::PhotoshopExport, _) => Some("Pass an object with document, format, and optional quality and name. Include each field at most once."),
            (Self::MailCreateDraft | Self::MailSend, _) => None,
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
