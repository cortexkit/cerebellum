//! What Mail to one address says to the person and to the Fonso.
//!
//! The other texts of this ability are in the two files beside this one: the
//! title and what each operation does in `mail_address.json`, and the Fonso's
//! guide in `mail_address.md`. A reply shares the texts of a sent email where
//! they fit.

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

/// The card for one reply. The complete reply stands on it as its preview.
pub const REPLY_TITLE: &str = "Reply to this email?";
pub const REPLY_PROMPT: &str = "Send this reply with Apple Mail?";
pub const REPLY_SEND: &str = "Send the reply";
pub const REPLY_DECLINE: &str = "Don't send the reply";
/// Facts on that card, each a label and a value. All the notes that apply share
/// one fact with this label, their sentences joined by one space.
pub const REPLY_NOTE: &str = "Note";
pub const NOTE_UNCHECKED: &str =
    "Alfonso couldn't check this email. It may be faked or already answered.";
pub const NOTE_NOT_PROVEN: &str =
    "Alfonso can't tell whether this email really comes from this address.";
pub const NOTE_AUTOMATIC: &str =
    "This looks like an automatic email. Maybe nobody reads the answer.";
pub const NOTE_ANSWERED: &str = "This email was already answered.";
pub const REPLY_ORIGINAL: &str = "Original email";
pub const REPLY_ORIGINAL_BELOW: &str = "Mail adds it below the reply.";

/// What the Fonso is told when a reply wasn't sent.
pub const RECIPIENT_UNCLEAR: &str =
    "This email doesn't name one clear sender, so it can't be answered. Nothing was sent.";
/// The sender is clear, but not every address that exists can be sent to.
pub const RECIPIENT_UNSUPPORTED: &str = "This sender's address has characters that Alfonso can't send to. Nothing was sent. Tell the person, who can answer in Mail.";
pub const SENDER_UNAVAILABLE: &str = "Mail on this computer can't send from this address. Nothing was sent. Tell the person, who can add the address to the account in Mail's settings.";
pub const ORIGINAL_CHANGED: &str =
    "The original email changed or was moved meanwhile. Nothing was sent. Read it again.";
pub const ORIGINAL_ANSWERED: &str = "This email was answered while the person looked at the card. Nothing was sent. If your reply is still needed, send it again: the new card says that the email was already answered.";
/// For a reply whose card gave no warning about it.
pub const ORIGINAL_ANSWER_UNKNOWN: &str = "Alfonso can't tell any more whether this email was already answered. Nothing was sent. If your reply is still needed, send it again: the person then gets a new card.";
/// The note that a reply was sent has to be saved before it leaves.
pub const REPLY_NOT_NOTED: &str = "Nothing was sent, because Alfonso couldn't save a file that it needs first. Try again. If that fails too, tell the person that the disk may be full.";
/// Mail has a setting that puts the text of a reply below the whole original.
pub const REPLY_BELOW_ORIGINAL: &str = "Nothing was sent. Apple Mail would put the reply below the original email. Ask the person to switch on “Place signature above quoted text” in Mail's settings, under Signatures. Then try again.";
/// The draft that shows where the text stands didn't come or couldn't be read.
pub const REPLY_NOT_CHECKED: &str =
    "Nothing was sent. Alfonso couldn't check how Apple Mail wrote the reply. Try again later.";
/// Follows one of the texts above once Mail began the reply.
pub const DRAFT_MAY_BE_LEFT: &str = "A draft of it may be in Drafts in Apple Mail.";

/// Each message that a program makes in Mail costs it something that only a
/// restart gives back, and after 63 of them it answers no program any more.
/// The first text is for a draft, an email or a reply that stops before that.
/// Nothing was made then.
pub const NO_MORE_EMAILS: &str = "Apple Mail can't make more emails for programs until it's restarted. That's a fault of Apple Mail: each email costs it something that only a restart gives back. Nothing was drafted or sent. Ask the person to quit Apple Mail and open it again, then try again.";
/// Follows the answer of a call that waited while Mail was restarted for it.
pub const RESTARTED_FIRST: &str = "Alfonso restarted Apple Mail first, because Mail had reached its limit for emails made by programs.";
/// For a call whose time ends before Mail is back.
pub const RESTARTING: &str = "Alfonso is restarting Apple Mail, because Mail had reached its limit for emails made by programs. Nothing was sent. Try again in a minute.";
pub const NOT_REOPENED: &str = "Alfonso closed Apple Mail to restart it and couldn't open it again. Nothing was sent. Ask the person to open Apple Mail.";
/// For a read. Mail made too many messages for programs and no longer answers it.
pub const NO_MORE_ANSWERS: &str = "Apple Mail doesn't answer programs any more until it's restarted. Ask the person to quit Apple Mail and open it again.";
