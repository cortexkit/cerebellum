//! The reply to one email that came to the address the person gave the Fonso.
//!
//! The Fonso chooses the email and writes the text. Everything else comes from
//! the email itself, and the person sees every reply before it leaves. The
//! email is read again after the person's answer, because it can have moved or
//! been replaced while they looked at the card.

use std::{sync::Arc, time::Duration};

use cerebellum_ability::{
    app_command::address_parts,
    mail_reply::{self, Sign, Unclear},
    mime,
    package::mail_address_texts as texts,
};
use tokio::time::Instant;

use super::{
    kind::{Kind, Request},
    place::{self, Drafts},
    send::Card,
    Adapter, Budget, Context, MailDraft, MailError, Refusal, Window,
};
use crate::{
    ability_grants::{GuardRefusal, InvocationGuard},
    consent_card::Phrase,
    mail_address::{
        cursor::GrantDigest,
        reads::{Limits, Reader},
        visible::{self, ReadError},
        MailWorker, Original, SourceError, MAIL_UNAVAILABLE,
    },
    mail_replies::{Answered, MailReplies, Noted},
};

/// Mail answers within a second even with a very full inbox, but other questions
/// can wait in front of this one.
const LOOK_AGAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// One `messages.reply`, with what its permission lets it use.
pub(crate) struct ReplyRequest {
    pub(crate) worker: Arc<MailWorker>,
    pub(crate) replies: Arc<MailReplies>,
    /// The address the permission names. Only mail to it can be answered, and
    /// the reply comes from it.
    pub(crate) address: String,
    pub(crate) id: String,
    pub(crate) text: String,
}

/// A reply whose recipient is known.
pub(super) struct Reply {
    request: ReplyRequest,
    guard: Arc<InvocationGuard>,
    /// The email as it was when the card was made, with the number Mail uses
    /// for it now.
    original: Original,
    recipient: String,
    signs: Vec<Sign>,
    noted: Option<Noted>,
    /// What was in Mail's drafts before the reply was made.
    drafts: Option<Drafts>,
}

impl Request for ReplyRequest {
    type Kind = Reply;

    async fn prepare(self, context: &Context) -> Result<(MailDraft, Reply), Refusal> {
        if !context.send.as_ref().is_some_and(|send| send.can_ask()) {
            return Err(Refusal::new("review_unavailable"));
        }
        let guard = Arc::clone(&context.guard);
        let reader = Reader {
            worker: &self.worker,
            guard: Some(&guard),
            address: &self.address,
            grant: GrantDigest::new(guard.agent_id(), &self.address, guard.granted_at_ms()),
            call_end: context.deadline.map(Instant::into_std),
            limits: Limits::default(),
        };
        let replies = Arc::clone(&self.replies);
        let take = move |original: &Original, own: &str| Taken::from(original, own, &replies);
        let found = while_permitted(&guard, reader.original(&self.id, take)).await?;
        let (original, taken) = found;
        let Taken {
            recipient,
            subject,
            signs,
        } = taken?;
        if address_parts(&self.address).is_none() {
            return Err(sender_unavailable());
        }
        let draft = MailDraft::new(
            Some(&self.address),
            &[recipient.as_str()],
            &subject,
            &self.text,
        )
        .map_err(|_| Refusal::new("internal_error"))?;
        let reply = Reply {
            request: self,
            guard,
            original,
            recipient,
            signs,
            noted: None,
            drafts: None,
        };
        Ok((draft, reply))
    }
}

/// What a new reply takes from the text of the email that it answers. All of it is
/// worked out on the thread that reads mail, because a panic of another thread could
/// quote the email.
struct Taken {
    recipient: String,
    subject: String,
    signs: Vec<Sign>,
}

impl Taken {
    fn from(original: &Original, own: &str, replies: &MailReplies) -> Result<Self, Refusal> {
        let recipient = recipient(original, own)?;
        let signs = mail_reply::signs(
            original.headers.as_deref(),
            original.server.as_deref().unwrap_or_default(),
            &recipient,
            was_answered(original, replies),
        );
        Ok(Self {
            recipient,
            subject: mail_reply::subject(original.subject.as_deref().unwrap_or_default()),
            signs,
        })
    }
}

/// Either Mail or this program can know of an answer. That there is none is only
/// known when both say so.
fn was_answered(original: &Original, replies: &MailReplies) -> Option<bool> {
    if original.replied_to == Some(true) {
        return Some(true);
    }
    match replies.answered(named(original)) {
        Some(false) => original.replied_to,
        answered => answered,
    }
}

impl Reply {
    /// Whether the person knew this about an earlier answer when they approved
    /// the reply. `answered` is None if nobody can tell. A card that warned of a
    /// possible answer covers that, but not an answer that is known by now.
    fn approved_knowing(&self, answered: Option<bool>) -> Result<(), Refusal> {
        let told = |sign| self.signs.contains(&sign);
        let text = match answered {
            Some(false) => return Ok(()),
            _ if told(Sign::Answered) => return Ok(()),
            None if told(Sign::Unchecked) => return Ok(()),
            Some(true) => texts::ORIGINAL_ANSWERED,
            None => texts::ORIGINAL_ANSWER_UNKNOWN,
        };
        Err(Refusal::told("original_changed", text))
    }
}

/// The card for a reply about whose original email these signs are known.
pub(super) fn card(signs: &[Sign], quoted: bool) -> Card {
    let note = signs
        .iter()
        .map(|sign| match sign {
            Sign::Unchecked => Phrase::EmailNotChecked,
            Sign::NotProven => Phrase::EmailSenderNotProven,
            Sign::Automatic => Phrase::EmailLooksAutomatic,
            Sign::Answered => Phrase::EmailAlreadyAnswered,
        })
        .collect();
    let original = (Phrase::OriginalEmail, Phrase::MailAddsItBelow);
    Card {
        title: Phrase::ReplyToThisEmail,
        prompt: Phrase::AskToSendThisReply,
        operation: "mail.reply",
        send: Phrase::Reply,
        decline: Phrase::DontReply,
        lifetime: Duration::from_secs(30 * 60),
        note,
        facts: quoted.then_some(original).into_iter().collect(),
    }
}

impl Kind for Reply {
    const ADDS_RECIPIENTS: bool = false;
    const ALLOWS_COUNT: bool = false;
    const LOOK_AGAIN_TIMEOUT: Duration = LOOK_AGAIN_TIMEOUT;
    const BEFORE_MAKE_TIMEOUT: Duration = place::BEFORE_TIMEOUT;
    const CHECK_SAVED_TIMEOUT: Duration = place::CHECK_TIMEOUT;

    fn before_make<A: Adapter>(
        &mut self,
        mail: &mut A,
        budget: &mut Budget,
        check: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        check()?;
        self.drafts = Some(Drafts::now(mail, budget)?);
        Ok(())
    }

    fn make<A: Adapter>(
        &self,
        adapter: &mut A,
        time: &mut Window,
    ) -> Result<A::Message, MailError> {
        adapter.reply(time, self.original.mail.key.number)
    }

    /// The person approved the reply with the original below it. If they turned
    /// off "Place signature above quoted text", Mail puts the original on top.
    fn check_saved<A: Adapter>(
        &self,
        mail: &mut A,
        message: &mut A::Message,
        budget: &mut Budget,
        left: Duration,
        draft: &MailDraft,
        check: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let before = self.drafts.as_ref().ok_or_else(place::not_checked)?;
        before.check_new(mail, message, budget, left, draft, check)
    }

    fn card(&self) -> Card {
        card(&self.signs, self.original.quoted)
    }

    async fn look_again(&mut self, cutoff: Instant) -> Result<(), Refusal> {
        // Asked here first, so that a reply that can't be noted leaves no draft.
        if !self.request.replies.can_note() {
            return Err(not_noted());
        }
        let end = cutoff.min(Instant::now() + LOOK_AGAIN_TIMEOUT);
        let ReplyRequest {
            worker,
            address,
            id,
            ..
        } = &self.request;
        let found = visible::original(
            worker.questions(Some(&self.guard)),
            address,
            id,
            end.into_std(),
            recipient,
        );
        let changed = || Refusal::told("original_changed", texts::ORIGINAL_CHANGED);
        let (now, recipient) = match while_permitted(&self.guard, found).await {
            Err(refusal) if refusal.code == NOT_FOUND => return Err(changed()),
            now => now?,
        };
        let same = now.mail.key.message_id == self.original.mail.key.message_id
            && recipient.ok().as_ref() == Some(&self.recipient);
        if !same {
            return Err(changed());
        }
        self.approved_knowing(was_answered(&now, &self.request.replies))?;
        // Mail can have given the same email another number.
        self.original.mail.key.number = now.mail.key.number;
        Ok(())
    }

    fn note_leaving(&mut self) -> Result<(), Refusal> {
        if !self.request.replies.can_note() {
            return Err(not_noted());
        }
        let email = named(&self.original);
        // Another reply can have been noted since the last look at the email.
        // Notes are written one after the other, so of two replies that were
        // approved together the second one finds the first here.
        self.approved_knowing(self.request.replies.answered(email))?;
        let noted = self.request.replies.note(email, crate::wall_clock_ms());
        self.noted = Some(noted.map_err(|_| not_noted())?);
        Ok(())
    }

    fn never_left(&mut self) {
        if let Some(noted) = self.noted.take() {
            self.request.replies.never_left(noted);
        }
    }

    fn refused(refusal: Refusal) -> Refusal {
        match (refusal.code, refusal.cause) {
            // Mail keeps its own sender, without an error, when it doesn't know
            // the one that was set. Only the read-back shows it.
            ("sender_not_configured", _) | ("content_mismatch", Some("sender")) => Refusal {
                residual: refusal.residual,
                ..sender_unavailable()
            },
            _ => refusal,
        }
    }
}

const NOT_FOUND: &str = "mail_not_found";

impl Refusal {
    pub(super) fn told(code: &'static str, told: &'static str) -> Self {
        Self {
            told: Some(told),
            ..Self::new(code)
        }
    }
}

impl From<SourceError> for Refusal {
    fn from(error: SourceError) -> Self {
        if error == SourceError::RestartNeeded {
            return Self::restart_needed();
        }
        match error.unavailable() {
            Some(unavailable) => Self {
                reason: Some(unavailable.reason()),
                ..Self::told(MAIL_UNAVAILABLE, unavailable.message())
            },
            None => Self::new("internal_error"),
        }
    }
}

impl From<ReadError> for Refusal {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Source(error) => error.into(),
            ReadError::Guard(reason) => Self::new(reason.code()),
            ReadError::NotFound | ReadError::InvalidCursor => Self::new(NOT_FOUND),
        }
    }
}

fn sender_unavailable() -> Refusal {
    Refusal::told("reply_sender_unavailable", texts::SENDER_UNAVAILABLE)
}

fn not_noted() -> Refusal {
    Refusal::told("mail_failed", texts::REPLY_NOT_NOTED)
}

/// The one address that a reply to this email goes to. Like [`Taken`], this is only for
/// the thread that reads mail.
fn recipient(original: &Original, own: &str) -> Result<String, Refusal> {
    #[cfg(test)]
    assert!(crate::mail_address::never_quotes_mail());
    let refused = |told| Refusal::told("reply_recipient_unclear", told);
    let (Some(headers), Some(shown)) = (&original.headers, &original.sender) else {
        return Err(refused(texts::RECIPIENT_UNCLEAR));
    };
    mail_reply::recipient(headers, shown, own).map_err(|why| {
        // The rules and the last look at the message compare addresses by the
        // same grammar. Outside it a "Don't allow" would match nobody.
        let unsupported = why == Unclear::Unreadable
            && sole_sender(headers).is_some_and(|sender| address_parts(&sender).is_none());
        refused(if unsupported {
            texts::RECIPIENT_UNSUPPORTED
        } else {
            texts::RECIPIENT_UNCLEAR
        })
    })
}

/// The one sender that the headers name, also when no email can be sent there.
fn sole_sender(headers: &str) -> Option<String> {
    let headers = mime::raw_headers(headers).ok()?;
    let mut from = headers
        .iter()
        .filter(|header| header.name.eq_ignore_ascii_case("From"));
    let (Some(from), None) = (from.next(), from.next()) else {
        return None;
    };
    mime::sole_address(&from.value).ok()?
}

fn named(original: &Original) -> Answered<'_> {
    let key = &original.mail.key;
    Answered {
        account: &key.account,
        message_id: key.message_id.as_deref(),
        number: key.number,
        received_second: key.received_second,
    }
}

/// Mail is asked only while the permission is there. Dropping the question also
/// gives up its place in front of Mail.
async fn while_permitted<T>(
    guard: &Arc<InvocationGuard>,
    question: impl std::future::Future<Output = Result<T, ReadError>>,
) -> Result<T, Refusal> {
    tokio::select! {
        biased;
        reason = guard.wait_for_refusal() => Err(Refusal::new(match reason {
            GuardRefusal::Deadline => "expired",
            GuardRefusal::Ended(code) if code == "cancelled" => code,
            GuardRefusal::MailLimited | GuardRefusal::MailLimitUnknown { .. } => reason.code(),
            _ => "withdrawn",
        })),
        answer = question => answer.map_err(Refusal::from),
    }
}
