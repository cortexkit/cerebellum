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
    /// after them.
    pub(super) fn refresh<R: RawMail>(
        &mut self,
        inbox: &Inbox,
        asking: &Asking<'_, R>,
    ) -> Result<(), SourceError> {
        const ATTEMPTS: usize = 2;
        let mut numbers = asking.numbers(inbox)?;
        if numbers == self.numbers {
            return Ok(());
        }
        for _ in 0..ATTEMPTS {
            if numbers.is_empty() {
                *self = Self::default();
                return Ok(());
            }
            let dates = asking.dates(inbox)?;
            let again = asking.numbers(inbox)?;
            if again == numbers && dates.len() == numbers.len() {
                self.keep(inbox, numbers, dates);
                return Ok(());
            }
            numbers = again;
        }
        Err(SourceError::Restarted)
    }

    fn keep(&mut self, inbox: &Inbox, numbers: Vec<u64>, dates: Vec<Option<i64>>) {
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
