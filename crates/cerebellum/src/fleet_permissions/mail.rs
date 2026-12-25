//! What "Always allow emails to …" in Apple Mail means in a signed record, and how one
//! is written. A "Don't allow" of this computer gets its row here as well.
//!
//! Exactly one form of a permission is known. A row for a sending address that names no recipients
//! is refused for good: to the library it would be an ordinary permission, and here
//! it would mean "send to anybody".

use cerebellum_ability::app_command::address_parts;
use cingulate_grant::{
    canonicalize, resource_label, Action, DenyHolder, DenyRow, DenyRowInput, DenySubject, Effect,
    Resource, ResourceKind, Row, SubjectKind,
};
use cortexkit_fleet_guard::cortexkit_fleet_records::fingerprint;
use cortexkit_fleet_guard::InEffect;
use serde_json::json;

use super::rules::{ACTION_UNKNOWN, SUBJECT_UNSUPPORTED, TERMS_UNSUPPORTED};
use crate::email_rules::shared::{enforced, ABILITY, ACCOUNT_PREFIX, SEND};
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
    label: "Always send email",
    effect: Effect::Send,
    text: "Send new emails from this address to these recipients without asking. Every reply still asks.",
    new_emails: true,
    replies: false,
    digest: "87ee40cd91c8abc28b2e1f646f03834b4352f1c2ac7f7ce196105f131f085e80",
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

    pub(super) fn action(&self) -> Action {
        Action {
            id: SEND.into(),
            definition_digest: self.digest.into(),
            label: self.label.into(),
            effect: self.effect,
        }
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MailRow {
    /// In lower case.
    pub(super) sender: String,
    pub(super) recipients: RecipientScope,
}

/// The sending address in the id of a connected account, if it's one that a record can
/// have.
pub(super) fn sender_in(id: &str) -> Option<&str> {
    id.strip_prefix(ACCOUNT_PREFIX).filter(|address| {
        id.len() <= MAX_SUBJECT_BYTES
            && !address.bytes().any(|byte| byte.is_ascii_uppercase())
            && address_parts(address).is_some()
    })
}

/// The recipients that the key of a record names. A domain where anybody can have an
/// address isn't one, as for a rule of this computer.
pub(super) fn recipients_in(key: &str) -> Option<RecipientScope> {
    let (kind, value) = match key.split_once(':') {
        Some((kind, value)) => (kind, Some(value)),
        None => (key, None),
    };
    RecipientScope::parse(kind, value).ok()
}

/// The opposite of [`recipients_in`]. `None` for an address that a record can't have,
/// for example one with letters outside ASCII before the `@`.
pub(super) fn resource_for(recipients: &RecipientScope) -> Option<Resource> {
    let key = match recipients {
        RecipientScope::Exact { value } => {
            // A record has one spelling for each address. Names of domains are the same in
            // capitals, and every check here compares them so.
            let (local, domain) = address_parts(value)?;
            format!("exact:{local}@{}", domain.to_ascii_lowercase())
        }
        RecipientScope::Domain { value } => format!("domain:{value}"),
        RecipientScope::Anyone {} => "anyone".into(),
    };
    Some(Resource {
        kind: ResourceKind::Email,
        label: resource_label(ResourceKind::Email, &key)?,
        key,
    })
}

/// Read a row that is about a connected account.
pub(super) fn read_row(row: &Row) -> Result<MailRow, &'static str> {
    let subject = row.subject();
    let sender = (subject.kind == SubjectKind::Connection)
        .then_some(&subject.id)
        .and_then(|id| sender_in(id))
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
    let recipients = recipients_in(&email.key).ok_or(TERMS_UNSUPPORTED)?;
    Ok(MailRow {
        sender: sender.to_owned(),
        recipients,
    })
}

/// "Don't allow emails to …" for this Fonso, from every account and on every computer.
/// `None` when no record can say it.
pub(super) fn no_emails(agent_id: &str, recipients: &RecipientScope) -> Option<DenyRowInput> {
    Some(DenyRowInput {
        holder: DenyHolder::Agent {
            agent_id: agent_id.to_owned(),
        },
        subject: DenySubject {
            kind: SubjectKind::Ability,
            id: ABILITY.into(),
        },
        resource: Some(resource_for(recipients)?),
        actions: None,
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
