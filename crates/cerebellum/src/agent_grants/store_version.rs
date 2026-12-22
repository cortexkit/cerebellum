//! Which version of `agent-grants.json` each save writes.
//!
//! Both versions have the same fields. Version 2 exists only to keep older
//! builds out: a build that predates the separate Browse level reads level 2
//! as permission to type, so it would turn a Browse approval into a wider one.
//! Such a build refuses version 2 and then grants nothing from the file.
//!
//! A store that never held a new Browse approval keeps being written as
//! version 1, byte for byte as before, so going back to an older build stays
//! possible until the new cards are used.

use super::{AgentGrant, AgentGrantStoreState, BrowserTarget};
use crate::website_access::WebsiteAccessOffer;
use cerebellum_core::format_floor::DurableFormat;

/// The highest version this build reads.
pub const AGENT_GRANT_STORE_FORMAT: DurableFormat = DurableFormat::new("agent-grants", 2);

/// What a new store starts as, and what every older build writes.
pub(super) const FIRST_STORE_VERSION: u64 = 1;

/// The first version that builds without a separate Browse level refuse.
const BROWSE_STORE_VERSION: u64 = 2;

pub(super) fn readable(version: u64) -> bool {
    (FIRST_STORE_VERSION..=AGENT_GRANT_STORE_FORMAT.version).contains(&version)
}

/// Whether an older build would read more into this website row than the person
/// approved. `answered_here` says that an answer is writing the row now.
///
/// Only Browse counts. Edit and Full site access don't: an older build reads
/// level 3, and level 4 with every form permission, exactly as this one does.
///
/// In the person's browser, older builds never stored less than level 3, so a
/// level 2 row there is always a new Browse approval. In the agent's own
/// browser they did store level 2, for a card that offered typing as well. The
/// bytes are the same, so there only the write itself can tell the two apart:
/// every own-browser card this build raises uses the new terms, while a row
/// loaded from a version 1 file came from an old card, which an older build
/// reads as the person meant it.
pub(super) fn older_builds_misread(row: &AgentGrant, answered_here: bool) -> bool {
    let browse = WebsiteAccessOffer::Browse;
    row.max_level == browse.severity().tier
        && row.hazards.is_empty()
        && match row.browser_target {
            Some(BrowserTarget::UserBrowser) => true,
            Some(BrowserTarget::AgentProfile) => answered_here,
            None => false,
        }
}

/// The version for a save that takes the store from `current` to `next`, where
/// `answered` holds the ids of the rows an answer is writing. The version never
/// goes back down, even after the last Browse approval is removed.
///
/// `durable` selects the rows the file will hold. This computer's timed website
/// approvals are never saved, so they leave the version alone.
pub(super) fn version_to_save(
    current: &AgentGrantStoreState,
    next: &AgentGrantStoreState,
    answered: &[String],
    durable: impl Fn(&AgentGrant) -> bool,
) -> u64 {
    // A save that narrows one row and widens another first writes a mix of both
    // states, so a Browse row held only by `current` can still reach the file.
    let misread = current
        .grants
        .iter()
        .any(|row| durable(row) && older_builds_misread(row, false))
        || next
            .grants
            .iter()
            .any(|row| durable(row) && older_builds_misread(row, answered.contains(&row.id)));
    let reached = current.version.max(next.version);
    if misread {
        reached.max(BROWSE_STORE_VERSION)
    } else {
        reached
    }
}
