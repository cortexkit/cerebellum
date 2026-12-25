//! What "Always allow emails to …" in Apple Mail means in a signed record.
//!
//! Exactly one form is known. A row for a sending address that names no recipients
//! is refused for good: to the library it would be an ordinary permission, and here
//! it would mean "send to anybody".

use cingulate_grant::{canonicalize, Action, DenyRow, Effect, ResourceKind, Row, SubjectKind};
use cortexkit_fleet_guard::cortexkit_fleet_records::fingerprint;
use cortexkit_fleet_guard::InEffect;
use serde_json::json;

use super::rules::{ACTION_UNKNOWN, SUBJECT_UNSUPPORTED, TERMS_UNSUPPORTED};
use crate::email_rules::shared::{enforced, ACCOUNT_PREFIX, SEND};
use crate::email_rules::RecipientScope;

/// The longest id that a subject can have in a record.
const MAX_SUBJECT_BYTES: usize = 256;

/// One meaning of "send". As for a website's levels, the digest covers what the
/// permission allows and the words that describe it, and a change of either needs a
/// second definition beside this one.
pub(super) struct Sending {
    /// What the signed sheet says after "Cedar may".
    pub(super) label: &'static str,
    pub(super) effect: Effect,
    /// The whole meaning, for a person.
    pub(super) text: &'static str,
    /// Whether it lets an email go that the Fonso writes from the start.
    pub(super) new_emails: bool,
    /// Whether it lets a reply go. A reply is shown to the person each time.
    pub(super) replies: bool,
    pub(super) digest: &'static str,
}

pub(super) const SENDING: Sending = Sending {
    label: "Send email",
    effect: Effect::Send,
    text: "Send new emails from this address to these recipients without asking. Every reply still asks.",
    new_emails: true,
    replies: false,
    digest: "814bc47404c60e54a8bb2a05e38fbf6d2b0abf563874af4b8a5c022814d08f69",
};

impl Sending {
    pub(super) fn computed_digest(&self) -> String {
        let meaning = json!({
            "action": SEND,
            "sentences": [self.label, self.text],
            "new_emails": self.new_emails,
            "replies": self.replies,
        });
        let canonical = canonicalize(meaning.to_string().as_bytes())
            .expect("strings and booleans have a canonical form");
        fingerprint(&canonical)
    }

    /// Whether the action names exactly this meaning. The digest is worked out
    /// again, so that a changed meaning refuses the old records instead of giving
    /// them the new one.
    fn is(&self, action: &Action) -> bool {
        action.id == SEND
            && action.definition_digest == self.digest
            && action.label == self.label
            && action.effect == self.effect
            && self.digest == self.computed_digest()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct MailRow {
    /// In lower case.
    pub(super) sender: String,
    pub(super) recipients: RecipientScope,
}

/// Read a row that is about a connected account.
pub(super) fn read_row(row: &Row) -> Result<MailRow, &'static str> {
    let subject = row.subject();
    let sender = subject
        .id
        .strip_prefix(ACCOUNT_PREFIX)
        .filter(|address| {
            subject.kind == SubjectKind::Connection
                && subject.id.len() <= MAX_SUBJECT_BYTES
                && !address.bytes().any(|byte| byte.is_ascii_uppercase())
                && cerebellum_ability::app_command::address_parts(address).is_some()
        })
        .ok_or(SUBJECT_UNSUPPORTED)?;
    let email = row
        .resource()
        .filter(|resource| resource.kind == ResourceKind::Email)
        .ok_or(SUBJECT_UNSUPPORTED)?;
    let [action] = row.actions() else {
        return Err(TERMS_UNSUPPORTED);
    };
    if row.methods().is_some() {
        return Err(TERMS_UNSUPPORTED);
    }
    if !SENDING.is(action) {
        return Err(ACTION_UNKNOWN);
    }
    let (kind, value) = match email.key.split_once(':') {
        Some((kind, value)) => (kind, Some(value)),
        None => (email.key.as_str(), None),
    };
    // It also refuses a domain where anybody can have an address, as for a rule of
    // this computer.
    let recipients = RecipientScope::parse(kind, value).map_err(|_| TERMS_UNSUPPORTED)?;
    Ok(MailRow {
        sender: sender.to_owned(),
        recipients,
    })
}

/// Whether a "Don't allow", or a part of one, is about something else than sending
/// with Apple Mail. Nothing here applies that.
pub(super) fn some_deny_has_no_effect(in_effect: &InEffect) -> bool {
    let mut rows = deny_rows(in_effect);
    rows.any(|row| !enforced(row))
}

/// Whether there is a "Don't allow" that refuses emails here.
pub(super) fn some_deny_is_applied(in_effect: &InEffect) -> bool {
    deny_rows(in_effect).any(enforced)
}

fn deny_rows(in_effect: &InEffect) -> impl Iterator<Item = &DenyRow> {
    let denies = in_effect.denies.iter();
    denies.flat_map(|deny| deny.payload.rows())
}
