//! Check that the text of a reply stands above the original email.
//!
//! The text goes into the reply as a signature, and Mail has a setting for
//! putting signatures below the quoted original. Mail tells no program how it is
//! set, and the content of a reply that isn't sent yet reads as empty. Only the
//! draft that a Save makes shows the order.

use std::{collections::HashSet, time::Duration};

use cerebellum_ability::package::mail_address_texts as texts;

use super::{Adapter, Budget, MailError, Refusal};

/// Event time for listing the drafts before the reply is made.
pub(super) const BEFORE_TIMEOUT: Duration = Duration::from_secs(1);
/// For all questions after the Save and the waiting between them. The draft was
/// there 0.3 s after the Save, also without a connection.
pub(super) const CHECK_TIMEOUT: Duration = Duration::from_secs(3);
const BETWEEN_LOOKS: Duration = Duration::from_millis(200);

/// The numbers of the messages that were in Mail's drafts at one moment.
pub(super) struct Drafts(HashSet<i32>);

impl Drafts {
    pub(super) fn now<A: Adapter>(mail: &mut A, budget: &mut Budget) -> Result<Self, Refusal> {
        let mut left = BEFORE_TIMEOUT;
        budget
            .event_in(&mut left, Duration::ZERO, |time| mail.drafts(time))
            .map(|numbers| Self(numbers.into_iter().collect()))
            .map_err(|error| mail.refusal(budget.deadline, error))
    }

    /// Look for `text` in the drafts that weren't there before, until one begins
    /// with it.
    ///
    /// Nothing says which new draft is ours: the person can save one at the same
    /// time, and one can arrive from another device. So a draft without the text
    /// decides nothing, and one that holds it further down only once all the
    /// others were read.
    pub(super) fn check_new<A: Adapter>(
        &self,
        mail: &mut A,
        budget: &mut Budget,
        left: Duration,
        text: &str,
        check: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let text = without_white_space(text);
        let mut left = left.min(CHECK_TIMEOUT);
        let mut read = HashSet::new();
        let mut below = false;
        loop {
            check()?;
            let listed = budget.event_in(&mut left, Duration::ZERO, |time| mail.drafts(time));
            let mut failed = listed.as_ref().err().copied();
            for number in listed.unwrap_or_default() {
                if self.0.contains(&number) || read.contains(&number) {
                    continue;
                }
                let content = budget.event_in(&mut left, Duration::ZERO, |time| {
                    mail.draft_text(time, number)
                });
                match content.map(|content| place(&text, &content)) {
                    Ok(Place::Start) => return Ok(()),
                    // Mail may not have its text yet, so it is read again.
                    Ok(Place::NoContent) => {}
                    Ok(place) => {
                        below |= place == Place::Below;
                        read.insert(number);
                    }
                    Err(error) => {
                        failed.get_or_insert(error);
                    }
                }
            }
            if let Some(
                error @ (MailError::NotRunning
                | MailError::IdentityChanged
                | MailError::AutomationDenied),
            ) = failed
            {
                return Err(error.refusal());
            }
            if below && failed.is_none() {
                return Err(below_original());
            }
            if left <= BETWEEN_LOOKS {
                let silent = failed.and_then(|error| mail.restart_needed(budget.deadline, error));
                return Err(silent.unwrap_or_else(|| {
                    if below {
                        below_original()
                    } else {
                        not_checked()
                    }
                }));
            }
            // This runs on a thread for blocking work. The wait counts as event
            // time, which the reserves for the events after it rely on.
            std::thread::sleep(BETWEEN_LOOKS);
            left -= BETWEEN_LOOKS;
            budget.remaining = budget.remaining.saturating_sub(BETWEEN_LOOKS);
        }
    }
}

fn below_original() -> Refusal {
    Refusal::told("reply_below_original", texts::REPLY_BELOW_ORIGINAL)
}

pub(super) fn not_checked() -> Refusal {
    Refusal::told("reply_not_checked", texts::REPLY_NOT_CHECKED)
}

/// Mail writes blank lines and several spaces in another way than they were
/// given. No-break spaces count as white space, too.
fn without_white_space(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

#[derive(Debug, PartialEq, Eq)]
enum Place {
    Start,
    Below,
    /// The draft says something else.
    Nowhere,
    NoContent,
}

/// Where a draft with this content has our text, which has no white space any
/// more. The original can quote the text, so only its first place counts.
fn place(text: &str, content: &str) -> Place {
    let content = without_white_space(content);
    if content.is_empty() {
        return Place::NoContent;
    }
    match content.find(text) {
        // Every content begins with an empty text.
        _ if text.is_empty() => Place::Nowhere,
        Some(0) => Place::Start,
        Some(_) => Place::Below,
        None => Place::Nowhere,
    }
}

#[cfg(test)]
#[test]
fn only_the_first_place_of_the_text_counts_and_white_space_never_does() {
    let ours = "Thank you.\n\nTwo  spaces\t日本語\n";
    let text = without_white_space(ours);
    let shown = "\u{a0}\r\nThank\u{a0}you.\nTwo\u{202f}\u{3000}spaces\u{2028}日本語 ";
    let quote = "On Monday, Wera Writer wrote:";
    for (content, expected) in [
        (shown.to_owned(), Place::Start),
        (format!("{shown}{quote}\nHello"), Place::Start),
        (format!("{shown}{quote}\n{ours}"), Place::Start),
        (format!("{quote}\nHello\n{shown}"), Place::Below),
        (format!("{quote}\n{ours}\n{shown}"), Place::Below),
        (format!("x{shown}"), Place::Below),
        (format!("{quote}\nHello"), Place::Nowhere),
        ("Thank you. Two spaces".to_owned(), Place::Nowhere),
        (" \u{a0}\r\n".to_owned(), Place::NoContent),
        (String::new(), Place::NoContent),
    ] {
        assert_eq!(place(&text, &content), expected, "{content:?}");
    }
    assert_eq!(place("", shown), Place::Nowhere);
}
