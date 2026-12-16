//! Host-owned command metadata. The registry does not grant or execute commands.

/// A command recognized by the host's closed registry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppCommand {
    MailCreateDraft,
}

/// Metadata fixed by the host, independent of the package declaring a command.
pub struct AppCommandSpec {
    pub platform: &'static str,
    pub app: &'static str,
    pub command: &'static str,
    pub outside: bool,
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
    // Mail can sync drafts before anyone sends them.
    outside: true,
    label: "Create a draft email in Mail",
    decoder: AppCommand::MailCreateDraft,
};

impl AppCommand {
    pub const fn spec(self) -> &'static AppCommandSpec {
        match self {
            Self::MailCreateDraft => &MAIL_CREATE_DRAFT,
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
