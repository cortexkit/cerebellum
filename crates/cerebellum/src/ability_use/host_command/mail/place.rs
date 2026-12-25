//! Check that the text of a reply stands above the original email.
//!
//! The text goes into the reply as a signature, and Mail has a setting for
//! putting signatures below the quoted original. Mail tells no program how it is
//! set, and the content of a reply that isn't sent yet reads as empty. Only the
//! draft that a Save makes shows the order.

use std::{collections::HashSet, time::Duration};

use cerebellum_ability::package::mail_address_texts as texts;

use super::{Adapter, Budget, DraftHead, MailDraft, MailError, Refusal};

/// Event time for listing the drafts before the reply is made.
pub(super) const BEFORE_TIMEOUT: Duration = Duration::from_secs(1);
/// For all questions after the Save and the waiting between them. The draft was
/// there 0.3 s after the Save, also without a connection. While Mail reads a large
/// mailbox, it can take several seconds.
pub(super) const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const BETWEEN_LOOKS: Duration = Duration::from_millis(200);
/// Looks between two Saves, and between two readings of a draft that seemed to be
/// another one: about a second.
const LOOKS_A_SECOND: usize = 5;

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

    /// Look for the reply in the drafts that weren't there before, until one begins
    /// with its text.
    ///
    /// Nothing says which new draft is ours: the person can save one at the same time,
    /// one can arrive from another device, and Mail can give an old one a new number.
    /// So only those with our subject and recipients count. More than one can have
    /// them, and then each has to begin with the text.
    ///
    /// Mail on macOS 26 can list our own draft with a subject or recipients that
    /// aren't the final ones. So while none was found, the drafts that seemed to be
    /// others are read again, but not at every look: there can be many of them.
    ///
    /// Mail on macOS 15 can save a reply before it has put the text into it. That
    /// draft never changes, so the message is saved again until one has the text.
    pub(super) fn check_new<A: Adapter>(
        &self,
        mail: &mut A,
        message: &mut A::Message,
        budget: &mut Budget,
        left: Duration,
        draft: &MailDraft,
        check: &impl Fn() -> Result<(), Refusal>,
    ) -> Result<(), Refusal> {
        let text = without_white_space(draft.body());
        let mut left = left.min(CHECK_TIMEOUT);
        // Those that seemed to say nothing about the reply when they were read last.
        let mut others = HashSet::new();
        let mut ever_found = false;
        let mut looks_since_save = LOOKS_A_SECOND;
        let mut look = 0_usize;
        loop {
            check()?;
            look += 1;
            if look.is_multiple_of(LOOKS_A_SECOND) && !ever_found {
                others.clear();
            }
            let listed = budget.event_in(&mut left, Duration::ZERO, |time| mail.drafts(time));
            let mut failed = listed.as_ref().err().copied();
            let (mut found, mut unfinished, mut without_text) = (false, false, false);
            for number in listed.unwrap_or_default() {
                if self.0.contains(&number) || others.contains(&number) {
                    continue;
                }
                let read = budget.event_in(&mut left, Duration::ZERO, |time| {
                    mail.draft_head(time, number)
                });
                let read = read.and_then(|head| {
                    // Mail may have listed our own draft before it filled it in.
                    if head.to.is_empty() || without_white_space(&head.subject).is_empty() {
                        return Ok(Place::NoContent);
                    }
                    if !is_ours(&head, draft) {
                        return Ok(Place::Elsewhere);
                    }
                    let content = budget.event_in(&mut left, Duration::ZERO, |time| {
                        mail.draft_text(time, number)
                    });
                    Ok(place(&text, &content?))
                });
                match read {
                    Ok(Place::Start) => found = true,
                    Ok(Place::Below) => return Err(below_original()),
                    // Mail may not have all of it yet, so it is read again.
                    Ok(Place::NoContent) => unfinished = true,
                    Ok(Place::Nowhere) => without_text = true,
                    Ok(Place::Elsewhere) => {
                        others.insert(number);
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
            ever_found |= found;
            // A draft that can't be read yet can be the one with the text below.
            if found && !unfinished && failed.is_none() {
                return Ok(());
            }
            looks_since_save += 1;
            if without_text && looks_since_save > LOOKS_A_SECOND {
                looks_since_save = 0;
                check()?;
                // A failure needs no answer of its own: without a draft that has the
                // text, the reply doesn't leave.
                let _ = budget.event_in(&mut left, Duration::ZERO, |time| {
                    mail.save_before_send(time, message)
                });
            }
            if left <= BETWEEN_LOOKS {
                let silent = failed.and_then(|error| mail.restart_needed(budget.deadline, error));
                return Err(silent.unwrap_or_else(not_checked));
            }
            // This runs on a thread for blocking work. The wait counts as event
            // time, which the reserves for the events after it rely on.
            std::thread::sleep(BETWEEN_LOOKS);
            left -= BETWEEN_LOOKS;
            budget.remaining = budget.remaining.saturating_sub(BETWEEN_LOOKS);
        }
    }
}

/// Whether a draft in Mail has the subject and the recipients of ours. Mail may write
/// the spaces of a subject in another way than they were given.
fn is_ours(head: &DraftHead, ours: &MailDraft) -> bool {
    without_white_space(&head.subject) == without_white_space(ours.subject())
        && head.to.len() == ours.to().len()
        && head
            .to
            .iter()
            .zip(ours.to())
            .all(|(actual, wanted)| actual.eq_ignore_ascii_case(wanted))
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
    /// The draft says something else, or doesn't have our text yet.
    Nowhere,
    /// The draft has another subject or other recipients.
    Elsewhere,
    /// Or it has no subject or no recipients yet.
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
fn a_draft_is_ours_by_its_subject_and_all_its_recipients() {
    let ours = MailDraft::new(None, &["Wera@example.com"], "Re: Two words", "b").unwrap();
    for (subject, to, expected) in [
        ("Re: Two words", &["Wera@example.com"][..], true),
        ("Re:  Two\u{a0}words", &["wera@EXAMPLE.com"], true),
        ("Two words", &["Wera@example.com"], false),
        ("Re: Two words", &["ada@example.com"], false),
        (
            "Re: Two words",
            &["Wera@example.com", "ada@example.com"],
            false,
        ),
        ("Re: Two words", &[], false),
    ] {
        let head = DraftHead {
            subject: subject.into(),
            to: to.iter().map(|to| (*to).into()).collect(),
        };
        assert_eq!(is_ours(&head, &ours), expected, "{subject:?} {to:?}");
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
