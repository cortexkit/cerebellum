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

/// What the person can do when Mail can't be read, one sentence per reason.
pub const NOT_RUNNING: &str = "Open Mail on this computer and try again.";
/// For a person macOS hasn't asked yet and for one who refused.
pub const NOT_PERMITTED: &str =
    "Allow Alfonso to control Mail when macOS asks or in System Settings if you refused before.";
pub const TIMEOUT: &str = "Try again once Mail is responding on this computer.";
