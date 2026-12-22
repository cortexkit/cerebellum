//! `messages.list` and `messages.get` for one address.

use std::time::{Duration, Instant};

use cerebellum_ability::mail_address::{Content, FullMailItem, Mail, MailItem};
use serde_json::{json, Value};

use super::{
    page::{Direction, Entry, PageQuery},
    visible::{details, is_visible, read, ReadError, Visible},
    Details, FullMail, MailWorker, SourceError, State, PAGE_SIZE,
};

/// How long one question to Mail may take, waiting for the worker included.
const QUESTION_LIMIT: Duration = Duration::from_secs(10);
/// Kept free at the end of a call, so that a Mail that doesn't answer still
/// ends in a reply and a journal entry instead of the call's own timeout.
const REPLY_RESERVE: Duration = Duration::from_millis(500);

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
    pub(crate) async fn run(
        self,
        worker: &MailWorker,
        address: &str,
        call_end: Option<Instant>,
    ) -> Result<Value, ReadError> {
        let time = Time(call_end);
        match self {
            Self::List {
                cursor: Some(_), ..
            } => Err(ReadError::InvalidCursor),
            Self::List {
                cursor: None,
                limit,
            } => {
                check_state(worker, time).await?;
                let items = first_page(worker, address, limit, time).await?;
                Ok(json!({"items": items}))
            }
            Self::Get { id } => {
                check_state(worker, time).await?;
                let found = read(worker, address, &id, time.next_question()).await?;
                Ok(json!({"item": full_item(found)}))
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Time(Option<Instant>);

impl Time {
    fn next_question(self) -> Instant {
        let limit = Instant::now() + QUESTION_LIMIT;
        self.0.map_or(limit, |end| {
            limit.min(end.checked_sub(REPLY_RESERVE).unwrap_or(end))
        })
    }
}

/// The state question sends Mail nothing. Asking it first keeps a read from
/// causing the macOS question whether this program may control Mail.
async fn check_state(worker: &MailWorker, time: Time) -> Result<(), SourceError> {
    match worker.state(time.next_question()).await? {
        State::Ready | State::Unknown => Ok(()),
        State::NotRunning => Err(SourceError::NotRunning),
        State::Refused => Err(SourceError::OsStatus(-1743)),
        State::NotAskedYet => Err(SourceError::OsStatus(-1744)),
    }
}

/// The newest visible mails among those on the source's first page.
///
/// Older matches behind that page, or more than `limit` of them, aren't
/// reported in any way yet: continuing a list with a cursor isn't built.
async fn first_page(
    worker: &MailWorker,
    address: &str,
    limit: usize,
    time: Time,
) -> Result<Vec<MailItem>, SourceError> {
    let query = PageQuery {
        direction: Direction::NewestFirst,
        oldest_second: None,
        newest_second: None,
        after: None,
        limit: PAGE_SIZE,
    };
    let page = worker.page(query, time.next_question()).await?;
    let keys: Vec<_> = page
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            Entry::Readable(mail) if is_visible(mail, address) => Some(mail.key.clone()),
            _ => None,
        })
        .take(limit)
        .collect();
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let found = details(worker, address, &keys, time.next_question()).await?;
    Ok(found
        .into_iter()
        .flatten()
        .map(|found| mail(found.id, found.mail).into())
        .collect())
}

fn mail(id: String, details: Details) -> Mail {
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
