use sha2::{Digest, Sha256};

use super::{InboxMail, MailKey, SourceError};

/// A point in the order, not a reference to a mail that must still exist.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Position {
    pub received_second: i64,
    pub tie_breaker: [u8; 32],
}

impl Position {
    pub(crate) fn new(key: &MailKey) -> Self {
        Self::for_number(&key.account, key.number, key.received_second)
    }

    pub(super) fn for_number(account: &str, number: u64, received_second: i64) -> Self {
        // The fixed-width number is the last eight bytes, so unlike a joined
        // string this input can't confuse two account/number pairs.
        let mut hash = Sha256::new();
        hash.update(account.as_bytes());
        hash.update(number.to_be_bytes());
        Self {
            received_second,
            tie_breaker: hash.finalize().into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Direction {
    OldestFirst,
    NewestFirst,
}

impl Direction {
    pub(crate) fn advances(self, previous: Position, next: Position) -> bool {
        match self {
            Self::OldestFirst => previous < next,
            Self::NewestFirst => previous > next,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct PageQuery {
    pub direction: Direction,
    /// Both time bounds are inclusive; `after` is exclusive in either direction.
    pub oldest_second: Option<i64>,
    pub newest_second: Option<i64>,
    pub after: Option<Position>,
    /// The smaller of the page size and the remaining scan allowance.
    pub limit: usize,
}

impl PageQuery {
    pub(crate) fn includes(self, position: Position) -> bool {
        self.oldest_second
            .is_none_or(|t| t <= position.received_second)
            && self
                .newest_second
                .is_none_or(|t| t >= position.received_second)
            && self
                .after
                .is_none_or(|after| self.direction.advances(after, position))
    }
}

#[derive(Clone)]
pub(crate) enum Entry {
    Readable(InboxMail),
    /// The inbox lists this mail, but Mail couldn't tell who it is for, or didn't
    /// answer in time about it before and wasn't asked now. So nobody knows whether
    /// the mail is for the Fonso.
    Unreadable(Option<Position>),
}

impl Entry {
    pub(crate) fn position(&self) -> Option<Position> {
        match self {
            Self::Readable(mail) => Some(mail.position()),
            Self::Unreadable(position) => *position,
        }
    }
}

pub(crate) struct Page {
    query: PageQuery,
    entries: Vec<Entry>,
    exhausted: bool,
    resume: Option<Position>,
    without_date: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Progress {
    pub end: bool,
    pub position: Option<Position>,
}

impl Page {
    /// Include a slot for every mail looked at. If exhaustion or the required
    /// continuation isn't known, return an error instead of constructing a page.
    pub(crate) fn new(
        query: PageQuery,
        entries: Vec<Entry>,
        exhausted: bool,
        resume: Option<Position>,
    ) -> Result<Self, SourceError> {
        if query.limit == 0
            || entries.len() > query.limit
            || (!exhausted && (entries.is_empty() || resume.is_none()))
        {
            return Err(SourceError::Internal);
        }
        let mut last = query.after;
        for position in entries.iter().filter_map(Entry::position) {
            if !query.includes(position)
                || last.is_some_and(|last| !query.direction.advances(last, position))
            {
                return Err(SourceError::Internal);
            }
            last = Some(position);
        }
        if let Some(resume) = resume {
            let valid = query.includes(resume)
                && match entries.last() {
                    None => false,
                    Some(entry) => match entry.position() {
                        Some(position) => resume == position,
                        None => last.is_none_or(|last| query.direction.advances(last, resume)),
                    },
                };
            if !valid {
                return Err(SourceError::Internal);
            }
        }
        Ok(Self {
            query,
            entries,
            exhausted,
            resume,
            without_date: 0,
        })
    }

    pub(crate) fn with_undated_mail(mut self, count: usize) -> Self {
        self.without_date = count;
        self
    }

    pub(super) fn without_date(&self) -> usize {
        self.without_date
    }

    pub(super) fn answers(&self, query: PageQuery) -> bool {
        self.query == query
    }

    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// How many of the first `processed` mails Mail told nothing about.
    pub(crate) fn unreadable(&self, processed: usize) -> usize {
        let entries = self.entries.iter().take(processed);
        entries
            .filter(|entry| matches!(entry, Entry::Unreadable(_)))
            .count()
    }

    pub(crate) fn looked_at(&self) -> usize {
        self.entries.len()
    }

    /// `processed` counts the mails the caller actually passed, not the next
    /// match that didn't fit. Only a wholly processed page can use its resume.
    pub(crate) fn progress(&self, processed: usize) -> Result<Progress, SourceError> {
        if processed == self.looked_at() {
            return Ok(Progress {
                end: self.exhausted,
                position: self.resume,
            });
        }
        let prefix = self.entries.get(..processed).ok_or(SourceError::Internal)?;
        Ok(Progress {
            end: false,
            position: prefix
                .iter()
                .rev()
                .find_map(Entry::position)
                .or(self.query.after),
        })
    }
}
