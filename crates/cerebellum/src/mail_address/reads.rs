//! `messages.list` and `messages.get` for one address.

use std::time::{Duration, Instant};

use cerebellum_ability::mail_address::{Content, FullMailItem, Mail};
use serde_json::{json, Value};

use super::{
    cursor::GrantDigest,
    list::list,
    visible::{self, read, Visible},
    Details, FullMail, MailWorker, Original, SourceError, State, PAGE_SIZE, SCAN_LIMIT,
};

pub(crate) use super::visible::ReadError;

/// How long one question to Mail may take, waiting for the worker included.
const QUESTION_LIMIT: Duration = Duration::from_secs(10);
/// The same for a check for new mail, whose call has only 10 seconds in all. It
/// is enough for a page, and leaves time for another one if Mail is quick.
const CHECK_QUESTION_LIMIT: Duration = Duration::from_secs(4);
/// Kept free at the end of a call, so that a Mail that doesn't answer still
/// ends in a reply and a journal entry instead of the call's own timeout.
pub(crate) const REPLY_RESERVE: Duration = Duration::from_millis(500);

/// A call's input, already checked against the operation's schema.
pub(crate) enum Request {
    List {
        cursor: Option<String>,
        limit: usize,
    },
    Get {
        id: String,
    },
}

impl Request {
    /// None if `input` isn't what the operation's schema requires.
    pub(crate) fn from_checked(operation: &str, input: &Value) -> Option<Self> {
        Some(match operation {
            "messages.list" => Self::List {
                cursor: input["cursor"].as_str().map(str::to_owned),
                limit: input["limit"].as_u64()?.try_into().ok()?,
            },
            "messages.get" => Self::Get {
                id: input["id"].as_str()?.to_owned(),
            },
            _ => return None,
        })
    }

    /// The operation's result. The caller checks the permission before this
    /// and again before the result leaves.
    pub(crate) async fn run(self, reader: &Reader<'_>) -> Result<Value, ReadError> {
        match self {
            Self::List { cursor, limit } => list(reader, cursor.as_deref(), limit).await,
            Self::Get { id } => {
                reader.check_state_or_ask().await?;
                let deadline = reader.next_question();
                let found = read(reader.questions(), reader.address, &id, deadline).await?;
                Ok(json!({"item": full_item(found)}))
            }
        }
    }
}

/// How far a call looks and how long it waits for one answer.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// The mails looked at in one question to Mail, whether or not they match.
    pub page: usize,
    /// The same for the whole call.
    pub scan: usize,
    pub question: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            page: PAGE_SIZE,
            scan: SCAN_LIMIT,
            question: QUESTION_LIMIT,
        }
    }
}

impl Limits {
    pub(super) fn of_a_check() -> Self {
        Self {
            question: CHECK_QUESTION_LIMIT,
            ..Self::default()
        }
    }
}

/// The mail one call may read, and how long and how far it may look.
pub(crate) struct Reader<'a> {
    pub worker: &'a MailWorker,
    pub guard: Option<&'a std::sync::Arc<crate::ability_grants::InvocationGuard>>,
    pub address: &'a str,
    /// The permission that names `address`.
    pub grant: GrantDigest,
    pub call_end: Option<Instant>,
    pub limits: Limits,
}

impl Reader<'_> {
    pub(super) fn questions(&self) -> super::worker::Questions<'_> {
        self.worker.questions(self.guard)
    }

    fn last_question_end(&self) -> Option<Instant> {
        self.call_end
            .map(|end| end.checked_sub(REPLY_RESERVE).unwrap_or(end))
    }

    /// The deadline of a question asked now.
    pub(super) fn next_question(&self) -> Instant {
        let limit = Instant::now() + self.limits.question;
        self.last_question_end().map_or(limit, |end| limit.min(end))
    }

    /// Whether this many questions can each take their full time. A call that
    /// already has something to answer asks only then: a question that runs out of
    /// time adds nothing and keeps other calls waiting.
    pub(super) fn has_time_for(&self, questions: u32) -> bool {
        self.last_question_end()
            .is_none_or(|end| Instant::now() + self.limits.question * questions <= end)
    }

    /// The state question sends Mail nothing and never makes macOS ask the
    /// person whether this program may control Mail.
    pub(super) async fn check_state(&self) -> Result<(), ReadError> {
        Ok(Self::ready(
            self.questions().state(self.next_question()).await?,
        )?)
    }

    /// The same for a read by the Fonso, which makes macOS ask if it never did.
    /// The read then waits for the person as long as its call lasts.
    pub(super) async fn check_state_or_ask(&self) -> Result<(), ReadError> {
        let questions = self.questions();
        let mut state = questions.state(self.next_question()).await?;
        if state == State::NotAskedYet {
            let end = self.last_question_end();
            if questions.ask_permission_and_wait(end).await? {
                state = questions.state(self.next_question()).await?;
            }
        }
        Ok(Self::ready(state)?)
    }

    /// The mail with this id, with what a reply needs of it and what `take` made of that
    /// ([`MailWorker::original`]).
    #[cfg_attr(
        not(mail_address_reviewed),
        allow(dead_code, reason = "only a build with the review key can reply")
    )]
    pub(crate) async fn original<T: Send + 'static>(
        &self,
        id: &str,
        take: impl Fn(&Original, &str) -> T + Clone + Send + 'static,
    ) -> Result<(Original, T), ReadError> {
        self.check_state_or_ask().await?;
        let deadline = self.next_question();
        visible::original(self.questions(), self.address, id, deadline, take).await
    }

    fn ready(state: State) -> Result<(), SourceError> {
        match state {
            State::Ready | State::Unknown => Ok(()),
            State::NotRunning => Err(SourceError::NotRunning),
            State::Refused => Err(SourceError::OsStatus(-1743)),
            State::NotAskedYet => Err(SourceError::OsStatus(-1744)),
        }
    }
}

pub(super) fn mail(id: String, details: Details) -> Mail {
    Mail {
        id,
        received_second: details.mail.key.received_second,
        from: details.from,
        to: details.mail.to,
        cc: details.mail.cc,
        subject: details.subject,
        read: details.read,
        attachments: details.attachments,
    }
}

fn full_item(found: Visible<FullMail>) -> FullMailItem {
    let FullMail {
        details,
        body,
        body_state,
        attachment_names,
    } = found.mail;
    FullMailItem::new(
        mail(found.id, details),
        Content {
            body,
            body_state,
            attachment_names,
        },
    )
}
