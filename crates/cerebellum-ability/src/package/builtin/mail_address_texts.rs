//! Wording shared by the Apple Mail command and release paths.
pub const TIMEOUT: &str = "Mail didn't answer in time: try again, and if that fails too, ask the person to check Mail on this computer.";
/// Added when a draft may remain after an unsuccessful attempt.
pub const DRAFT_MAY_BE_LEFT: &str = "A draft of it may be in Drafts in Apple Mail.";

/// Each message that a program makes in Mail costs it something that only a
/// restart gives back, and after 63 of them it answers no program any more.
/// The first text is for a draft or an email that stops before that.
/// Nothing was made then.
pub const NO_MORE_EMAILS: &str = "Apple Mail can't make more emails for programs until it's restarted. That's a fault of Apple Mail: each email costs it something that only a restart gives back. Nothing was drafted or sent. Ask the person to quit Apple Mail and open it again, then try again.";
/// Follows the answer of a call that waited while Mail was restarted for it.
pub const RESTARTED_FIRST: &str = "Alfonso restarted Apple Mail first, because Mail had reached its limit for emails made by programs.";
/// For a call whose time ends before Mail is back.
pub const RESTARTING: &str = "Alfonso is restarting Apple Mail, because Mail had reached its limit for emails made by programs. Nothing was sent. Try again in a minute.";
pub const NOT_REOPENED: &str = "Alfonso closed Apple Mail to restart it and couldn't open it again. Nothing was sent. Ask the person to open Apple Mail.";
/// For a read. Mail made too many messages for programs and no longer answers it.
pub const NO_MORE_ANSWERS: &str = "Apple Mail doesn't answer programs any more until it's restarted. Ask the person to quit Apple Mail and open it again.";
