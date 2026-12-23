//! Host-run abilities may be reserved even in builds that do not offer them.

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HostReach {
    AppCommands,
    MailAddress,
}

pub struct HostBuiltin {
    pub name: &'static str,
    pub manifest: &'static [u8],
    pub guide: &'static str,
    pub platform: &'static str,
    pub review_key: &'static str,
    /// The automation that belongs to this ability: Agent Coordination gives a
    /// Fonso its own copy while the person allows the ability.
    pub automation: Option<&'static str>,
    pub(crate) reach: HostReach,
}

pub const MAIL_DRAFTS: &str = "@cortexkit/ability-mail-drafts";
pub const MAIL_ADDRESS: &str = "@cortexkit/ability-mail-address";
pub const PHOTOSHOP_EXPORT: &str = "@cortexkit/ability-photoshop-export";

pub(super) const MAIL_DRAFTS_BUILTIN: HostBuiltin = HostBuiltin {
    name: MAIL_DRAFTS,
    manifest: include_bytes!("mail_drafts.json"),
    guide: include_str!("mail_drafts.md"),
    platform: "macos",
    review_key: "CEREBELLUM_APP_COMMANDS_REVIEW_REVISION",
    automation: None,
    reach: HostReach::AppCommands,
};

pub static HOST_BUILTINS: &[HostBuiltin] = &[
    MAIL_DRAFTS_BUILTIN,
    HostBuiltin {
        name: MAIL_ADDRESS,
        manifest: include_bytes!("mail_address.json"),
        guide: include_str!("mail_address.md"),
        platform: "macos",
        review_key: "CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION",
        automation: Some("@cortexkit/flow-mail-address"),
        reach: HostReach::MailAddress,
    },
    HostBuiltin {
        name: PHOTOSHOP_EXPORT,
        manifest: include_bytes!("photoshop_export.json"),
        guide: include_str!("photoshop_export.md"),
        platform: "macos",
        review_key: "CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION",
        automation: None,
        reach: HostReach::AppCommands,
    },
];
