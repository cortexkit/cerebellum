//! What tells the kinds of email apart. Everything else about sending one is
//! the same: the card with the complete email, the rules, the text, the last
//! look at the message, the commit and what a refusal says.

use std::{future::Future, time::Duration};

use tokio::time::Instant;

use super::{send::Card, Adapter, Budget, Context, MailDraft, MailError, Refusal, Window};

/// Every method here has the answer for a new email. Another kind says only
/// where it differs.
pub(super) trait Kind: Send + Sync + 'static {
    /// Whether the recipients are added to the message. Mail itself puts the
    /// recipient into a reply.
    const ADDS_RECIPIENTS: bool = true;
    /// Whether an Allow that the person saved stands in for the card.
    const ALLOWS_COUNT: bool = true;
    /// How long one [`Self::look_again`] may take.
    const LOOK_AGAIN_TIMEOUT: Duration = Duration::ZERO;
    /// Event time for [`Self::before_make`] and for [`Self::check_saved`].
    const BEFORE_MAKE_TIMEOUT: Duration = Duration::ZERO;
    const CHECK_SAVED_TIMEOUT: Duration = Duration::ZERO;
    /// Both together. The command gets this on top of the event time that every
    /// email has, so nothing else has less.
    const OWN_EVENTS_TIMEOUT: Duration =
        Self::BEFORE_MAKE_TIMEOUT.saturating_add(Self::CHECK_SAVED_TIMEOUT);

    /// Read what [`Self::check_saved`] needs to know from before the message.
    /// `check` says whether anything may still be made.
    fn before_make<A: Adapter>(
        &mut self,
        _mail: &mut A,
        _budget: &mut Budget,
        _check: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        Ok(())
    }

    fn make<A: Adapter>(
        &self,
        adapter: &mut A,
        time: &mut Window,
    ) -> Result<A::Message, MailError> {
        adapter.make(time)
    }

    /// Look at what Mail saved of the finished message with this content, before
    /// the commit. `left` is the time that the command has for it.
    fn check_saved<A: Adapter>(
        &self,
        _mail: &mut A,
        _message: &mut A::Message,
        _budget: &mut Budget,
        _left: Duration,
        _draft: &MailDraft,
        _check: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        Ok(())
    }

    fn card(&self) -> Card {
        Card::SEND
    }

    /// Check what the email depends on besides the permission and the rules.
    /// Asked twice after the person approved it: before anything is made in
    /// Mail, and as the last thing before the commit.
    fn look_again(&mut self, _cutoff: Instant) -> impl Future<Output = Result<(), Refusal>> + Send {
        std::future::ready(Ok(()))
    }

    /// Write down that the email leaves, once only the Send itself can still
    /// fail. After an error it doesn't leave.
    fn note_leaving(&mut self) -> Result<(), Refusal> {
        Ok(())
    }

    /// Mail never got the Send that was noted.
    fn never_left(&mut self) {}

    /// The refusal as this kind says it.
    fn refused(refusal: Refusal) -> Refusal {
        refusal
    }
}

/// An email that the Fonso writes from the start.
pub(super) struct NewEmail;

impl Kind for NewEmail {}

/// A request that becomes an email of one kind.
pub(super) trait Request: Send {
    type Kind: Kind;

    /// Find out what the email is going to say. Nothing is made in Mail yet.
    fn prepare(
        self,
        context: &Context,
    ) -> impl Future<Output = Result<(MailDraft, Self::Kind), Refusal>> + Send;
}

impl Request for MailDraft {
    type Kind = NewEmail;

    async fn prepare(self, _: &Context) -> Result<(MailDraft, NewEmail), Refusal> {
        Ok((self, NewEmail))
    }
}
