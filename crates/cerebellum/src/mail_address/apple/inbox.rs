//! What is kept of each inbox between questions: numbers and times, no text, no
//! address and no Message-ID.

use super::{
    super::{
        page::{PageQuery, Position},
        MailKey, SourceError,
    },
    asking::Asking,
    raw::{Inbox, RawMail},
};

/// The mails of one inbox. A list from an earlier question is only used after
/// Mail named the same numbers again.
#[derive(Default)]
pub(super) struct Kept {
    /// In the order Mail named them.
    numbers: Vec<u64>,
    /// The same mails in the order of their positions. A mail without a
    /// received time has no place in that order and is left out.
    mails: Vec<Listed>,
    without_date: usize,
    /// The first half of a newer list, whose question ended before Mail had given
    /// the rest. The next question goes on from here. With a very large inbox no
    /// single question might have the time for all of it.
    begun: Option<Begun>,
}

/// Mail named the numbers, and after that the times, if it got that far.
struct Begun {
    numbers: Vec<u64>,
    dates: Option<Vec<Option<i64>>>,
}

impl Begun {
    fn with(numbers: Vec<u64>) -> Self {
        Self {
            numbers,
            dates: None,
        }
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Listed {
    pub position: Position,
    pub number: u64,
}

impl Kept {
    /// Brings the list up to date. An inbox that didn't change costs one event.
    ///
    /// Mail names numbers and times in two answers, and mail can arrive between
    /// them. So the times count only if the numbers are the same before and
    /// after them, however much later that is.
    pub(super) fn refresh<R: RawMail>(
        &mut self,
        inbox: &Inbox,
        asking: &Asking<'_, R>,
    ) -> Result<(), SourceError> {
        const ATTEMPTS: usize = 2;
        // What an earlier question began can be out of date, so it is no attempt.
        let attempts = ATTEMPTS + usize::from(self.begun.is_some());
        for _ in 0..attempts {
            let begun = match &mut self.begun {
                Some(begun) => begun,
                None => self.begun.insert(Begun::with(asking.numbers(inbox)?)),
            };
            if begun.numbers == self.numbers {
                self.begun = None;
                return Ok(());
            }
            if begun.numbers.is_empty() {
                *self = Self::default();
                return Ok(());
            }
            if begun.dates.is_none() {
                begun.dates = Some(asking.dates(inbox)?);
            }
            let again = asking.numbers(inbox)?;
            let complete = self.begun.replace(Begun::with(again.clone()));
            let complete = complete.filter(|begun| begun.numbers == again);
            let dates = complete.and_then(|begun| begun.dates);
            if let Some(dates) = dates.filter(|dates| dates.len() == again.len()) {
                self.keep(inbox, again, dates);
                self.begun = None;
                return Ok(());
            }
        }
        self.begun = None;
        Err(SourceError::Restarted)
    }

    fn keep(&mut self, inbox: &Inbox, numbers: Vec<u64>, dates: Vec<Option<i64>>) {
        self.without_date = dates.iter().filter(|date| date.is_none()).count();
        let mut key = MailKey {
            account: inbox.account.clone(),
            number: 0,
            received_second: 0,
            message_id: None,
        };
        self.mails = numbers
            .iter()
            .zip(dates)
            .filter_map(|(&number, second)| {
                key.number = number;
                key.received_second = second?;
                Some(Listed {
                    position: Position::new(&key),
                    number,
                })
            })
            .collect();
        self.mails.sort_unstable();
        self.mails.dedup();
        self.numbers = numbers;
    }

    pub(super) fn without_date(&self) -> usize {
        self.without_date
    }

    pub(super) fn within(&self, query: PageQuery) -> impl Iterator<Item = Listed> + '_ {
        self.mails
            .iter()
            .copied()
            .filter(move |mail| query.includes(mail.position))
    }

    pub(super) fn second_of(&self, number: u64) -> Option<i64> {
        let mail = self.mails.iter().find(|mail| mail.number == number)?;
        Some(mail.position.received_second)
    }

    /// The numbers of all mails received in this second.
    pub(super) fn received_in(&self, second: i64) -> impl Iterator<Item = u64> + '_ {
        let time = |mail: &Listed| mail.position.received_second;
        let start = self.mails.partition_point(|mail| time(mail) < second);
        self.mails[start..]
            .iter()
            .take_while(move |mail| time(mail) == second)
            .map(|mail| mail.number)
    }
}
