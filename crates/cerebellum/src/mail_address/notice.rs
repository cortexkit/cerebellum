//! What an automation learns about new mail for one address.

use serde::Serialize;

use super::{
    notice_cursor::{MailHash, Memory, Pass, MAX_SEEN},
    page::{Direction, Entry, PageQuery},
    reads::Reader,
    visible::is_visible,
};

/// How far back a pass must leave room for late mail.
const WINDOW_SECONDS: i64 = 48 * 60 * 60;
/// The most new mail one check counts.
const MAX_COUNT: u32 = 50;

/// The whole successful reply. It says nothing about who wrote or what about:
/// the automation doesn't need that, and it comes from strangers.
#[derive(Debug, Eq, PartialEq, Serialize)]
pub(super) struct NewMail {
    pub address: String,
    /// What the next check continues from. Nothing else remembers it.
    pub cursor: String,
    /// The new mail this check found, never a running total.
    pub count: u32,
    /// There is more to look at, so another check should follow at once. This
    /// can come with a count of 0.
    pub more: bool,
    /// The mails this check passed over because Mail didn't tell about them, so
    /// nobody knows whether they are new or for this address. Each check that comes
    /// by the same mail counts it again: `count` never includes it.
    #[serde(skip_serializing_if = "is_zero")]
    pub skipped: usize,
    /// The given cursor was of no use, so what was counted with it no longer
    /// counts either.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub reset: bool,
}

fn is_zero(number: &usize) -> bool {
    *number == 0
}

/// Looks for mail to the reader's address that no earlier check has counted.
///
/// A pass goes over all inboxes from the floor up to its bound, oldest first,
/// and can take several checks. The next pass starts at the floor again, not
/// behind the last mail, and so finds mail that arrived late.
///
/// `call_second` is the second in which the call began. The caller has checked
/// the permission and checks it again before the result leaves.
///
/// If Mail fails after this check has passed a mail, the result is what was found
/// up to there, with `more`. Else one mail that Mail can't tell about would hold
/// up every check at the same place. An error never comes with a count or a
/// cursor.
pub(super) async fn check(
    reader: &Reader<'_>,
    cursor: Option<&str>,
    call_second: i64,
) -> Result<NewMail, super::visible::ReadError> {
    let known = cursor
        .and_then(|cursor| Memory::decode(&reader.grant, cursor))
        .filter(|memory| memory.floor <= call_second);
    let reset = cursor.is_some() && known.is_none();
    let mut memory = known.unwrap_or_else(|| Memory {
        floor: call_second.saturating_sub(WINDOW_SECONDS),
        previous_start: None,
        seen: Default::default(),
        pass: Some(Pass::begin(true, call_second)),
    });
    let mut pass = memory
        .pass
        .take()
        .unwrap_or_else(|| Pass::begin(false, call_second));
    if pass.bound > call_second {
        pass.bound = call_second;
        pass.newest_second = pass.newest_second.map(|second| second.min(call_second));
    }

    reader.check_state().await?;
    let start = pass.position;
    let mut count = 0;
    let mut looked_at = 0;
    let mut skipped = 0;
    let mut without_date = 0;
    let more = loop {
        // After a clock correction, the position may already be past the
        // shortened range. Seen entries beyond the bound still remember mail.
        if pass
            .position
            .is_some_and(|position| position.received_second >= pass.bound)
        {
            break false;
        }
        let query = PageQuery {
            direction: Direction::OldestFirst,
            oldest_second: Some(memory.floor),
            newest_second: Some(pass.bound.saturating_sub(1)),
            after: pass.position,
            limit: reader.limits.page.min(reader.limits.scan - looked_at),
        };
        let page = match reader.questions().page(query, reader.next_question()).await {
            Ok(page) => page,
            Err(error @ super::visible::ReadError::Guard(_)) => return Err(error),
            Err(error) if pass.position == start => return Err(error),
            Err(_) => break true,
        };
        // The same unplaced mails are visible on every page, regardless of position.
        without_date = without_date.max(page.without_date());
        let mut processed = 0;
        for entry in page.entries() {
            // The floor can advance while there are still entries on this page.
            match entry {
                Entry::Readable(mail)
                    if mail.key.received_second >= memory.floor
                        && is_visible(mail, reader.address) =>
                {
                    let hash = MailHash::new(&reader.grant, mail);
                    let second = mail.key.received_second;
                    if let Some(newest) = memory.seen.get_mut(&hash) {
                        *newest = second.max(*newest);
                    } else {
                        if count == MAX_COUNT {
                            break;
                        }
                        count += u32::from(!pass.first);
                        memory.seen.insert(hash, second);
                        // Count the mail before dropping the entire oldest second,
                        // even if the new entry is itself among the oldest.
                        if memory.seen.len() > MAX_SEEN {
                            let oldest =
                                memory.seen.values().copied().min().expect("full seen map");
                            memory.advance_floor(oldest.saturating_add(1));
                        }
                    }
                }
                _ => {}
            }
            let met = entry.position().map(|position| position.received_second);
            pass.newest_second = pass.newest_second.max(met);
            processed += 1;
        }
        skipped += page.unreadable(processed);
        let progress = page.progress(processed)?;
        pass.position = progress.position;
        // Also passes unreadable mail that has no position of its own.
        let met = progress.position.map(|position| position.received_second);
        pass.newest_second = pass.newest_second.max(met);
        if progress.end {
            break false;
        }
        looked_at += page.looked_at();
        if processed < page.looked_at()
            || looked_at >= reader.limits.scan
            || !reader.has_time_for(1)
        {
            break true;
        }
    };
    if more {
        memory.pass = Some(pass);
    } else {
        // Time between passes shouldn't close the window for mail that hasn't
        // arrived yet. The size limit above can still move the floor farther:
        // it counts a match before forgetting the oldest second.
        if let (Some(newest), Some(previous)) = (pass.newest_second, memory.previous_start) {
            memory.advance_floor(newest.min(previous).saturating_sub(WINDOW_SECONDS));
        }
        memory.previous_start = Some(pass.started);
    }
    Ok(NewMail {
        address: reader.address.to_owned(),
        cursor: memory.encode(&reader.grant),
        count,
        more,
        skipped: skipped + without_date,
        reset,
    })
}
