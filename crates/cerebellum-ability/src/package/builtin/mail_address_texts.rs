//! What Mail to one address says to the person and to the Fonso.
//!
//! All of it is provisional until Ufuk approves it. The other texts of this
//! ability are in the two files beside this one: the title and what each
//! operation does in `mail_address.json`, and the Fonso's guide in
//! `mail_address.md`.

/// The settings field, and the noun for asking to fill it in.
pub const LABEL: &str = "Email address";
pub const ITEM_NOUN: &str = "email address";
pub const HINT: &str = "The Fonso gets mail to this address when it arrives in Mail.";
/// The answer to anything but one plain address. The address in it is a fixed
/// example, never what the person typed.
pub const INVALID: &str = "Enter one email address, such as billing@example.com.";

/// What the person reads before they allow an automation to use the tool
/// `mail_address_new`.
pub const NEW_MAIL_TOOL: &str = "Whether new mail arrived for the address you chose for this Fonso, without its sender, subject or text.";

/// What the Fonso is told when Mail can't be read. One sentence per reason: what
/// happened, then what the person can do about it.
pub const NOT_RUNNING: &str =
    "Mail is closed on this computer: ask the person to open it, then try again.";
/// For a person macOS hasn't asked yet and for one who refused.
pub const NOT_PERMITTED: &str =
    "macOS doesn't let Alfonso control Mail: ask the person to allow it when macOS asks, or in System Settings if they refused before.";
pub const TIMEOUT: &str = "Mail didn't answer in time: try again, and if that fails too, ask the person to check Mail on this computer.";
