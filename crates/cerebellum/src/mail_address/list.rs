//! `messages.list`: a walk through all inboxes, newest first, over many calls.

use std::{collections::VecDeque, time::Instant};

use cerebellum_ability::{mail_address::MailItem, page::MAX_PAGE_BYTES};
use serde_json::{json, Value};

use super::{
    page::{Direction, Entry, Page, PageQuery},
    reads::{mail, Reader},
    visible::{details, is_visible, ReadError},
    Found, MailKey, SourceError,
};

/// A page takes one question for its mails and at least one for the details of
/// those that match.
const PAGE_QUESTIONS: u32 = 2;
/// The most mails in one question for their details. Few, so that other calls get their
/// turn in between. If the question runs out of time, its answer has only the first of
/// them, and the rest is asked for in another one.
const MOST_DETAILS: usize = 5;

/// One reply's items. `next_cursor` is left out only when no older mail is
/// left, so a reply with few or no items can still have one.
///
/// If Mail fails after this call has passed a mail, the reply is what was found
/// up to there. Else a mail that Mail can't tell about would keep the Fonso from
/// everything in front of it too.
///
/// `skipped` is how many mails this call passed over although an inbox lists them,
/// because Mail didn't tell about them. Without it a mail would be missing and nobody
/// would know.
pub(super) async fn list(
    reader: &Reader<'_>,
    cursor: Option<&str>,
    limit: usize,
) -> Result<Value, ReadError> {
    let cursors = &reader.worker.list_cursors;
    let start = cursor
        .map(|cursor| {
            let found = cursors.find(&reader.grant, cursor, Instant::now());
            found.ok_or(ReadError::InvalidCursor)
        })
        .transpose()?;
    let mut after = start;
    reader.check_state_or_ask().await?;
    let mut items = Items::new(limit);
    let mut looked_at = 0;
    loop {
        let query = PageQuery {
            direction: Direction::NewestFirst,
            oldest_second: None,
            newest_second: None,
            after,
            limit: reader.limits.page.min(reader.limits.scan - looked_at),
        };
        let page = reader.questions().page(query, reader.next_question()).await;
        let (whole_page, failure) = match page {
            Err(error) => (false, Some(error)),
            Ok(page) => {
                let (processed, failure) = take_matches(reader, &page, &mut items).await;
                items.skipped += page.unreadable(processed);
                let progress = page.progress(processed)?;
                if matches!(failure, Some(ReadError::Guard(_))) {
                    return Err(failure.expect("guard refused the details question"));
                }
                if progress.end {
                    return Ok(finished(items));
                }
                after = progress.position;
                looked_at += page.looked_at();
                (processed == page.looked_at(), failure)
            }
        };
        if let Some(error) = failure
            .filter(|err| matches!(err, ReadError::Guard(_)) || after.is_none() || after == start)
        {
            return Err(error);
        }
        if !whole_page || looked_at >= reader.limits.scan || !reader.has_time_for(PAGE_QUESTIONS) {
            // Every stop is behind a mail with a position or behind a whole
            // page. Without a position the next call would start all over.
            let after = after.ok_or(SourceError::Internal)?;
            let mut reply = finished(items);
            reply["next_cursor"] = json!(cursors.make(&reader.grant, after, Instant::now()));
            return Ok(reply);
        }
    }
}

fn finished(items: Items) -> Value {
    let mut reply = json!({"items": items.taken});
    if items.skipped > 0 {
        reply["skipped"] = json!(items.skipped);
    }
    reply
}

/// Goes through the page mail by mail and takes the matches. Returns how many
/// mails it passed: all of them, or those in front of the first match that
/// didn't fit into this reply or whose details weren't given, with that error.
async fn take_matches(
    reader: &Reader<'_>,
    page: &Page,
    items: &mut Items,
) -> (usize, Option<ReadError>) {
    let entries = page.entries();
    let matching = |entry: &Entry| -> Option<MailKey> {
        match entry {
            Entry::Readable(mail) if is_visible(mail, reader.address) => Some(mail.key.clone()),
            _ => None,
        }
    };
    let mut asked = false;
    let mut found = VecDeque::new();
    for (place, entry) in entries.iter().enumerate() {
        if matching(entry).is_none() {
            continue;
        }
        if items.room() == 0 {
            return (place, None);
        }
        if found.is_empty() {
            if asked && !reader.has_time_for(1) {
                return (place, None);
            }
            asked = true;
            let keys: Vec<_> = entries[place..]
                .iter()
                .filter_map(matching)
                .take(items.room().min(MOST_DETAILS))
                .collect();
            let deadline = reader.next_question();
            found = match details(reader.questions(), reader.address, &keys, deadline).await {
                Ok(details) => details.into(),
                Err(error) => return (place, Some(error)),
            };
        }
        match found.pop_front() {
            Some(Found::Mail(found)) => {
                if !items.take(mail(found.id, found.mail).into()) {
                    return (place, None);
                }
            }
            Some(Found::Unreadable) => items.skipped += 1,
            Some(Found::Gone) | None => {}
        }
    }
    (entries.len(), None)
}

/// The items of one reply, within `limit` and the size every list keeps to.
struct Items {
    taken: Vec<MailItem>,
    limit: usize,
    /// The size of `taken` as a JSON array.
    bytes: usize,
    /// The mails that this call passed although Mail didn't tell about them.
    skipped: usize,
}

impl Items {
    fn new(limit: usize) -> Self {
        Self {
            taken: Vec::new(),
            limit,
            bytes: "[]".len(),
            skipped: 0,
        }
    }

    fn room(&self) -> usize {
        self.limit - self.taken.len()
    }

    /// False, and nothing changed, if the item would make the array too large.
    fn take(&mut self, item: MailItem) -> bool {
        let comma = usize::from(!self.taken.is_empty());
        let size = serde_json::to_vec(&item)
            .expect("a list item serializes")
            .len();
        if self.bytes + comma + size > MAX_PAGE_BYTES {
            return false;
        }
        self.bytes += comma + size;
        self.taken.push(item);
        true
    }
}
