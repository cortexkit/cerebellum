//! Reads the steps of a journal that grows by one line per step.
//!
//! The first line holds the whole state, as [`super::storage`] reads it. Every
//! line after it is one finished step with whole records, in order:
//!
//! ```text
//! {"schema_version":5,"state":{…}}
//! {"n":1,"next_sequence":842,"reservation":{"841":{…}}}
//! {"n":2,"next_sequence":842,"released":[841],"entry":{"841":{…}},"transition":{…},"evicted":[12],"transitions_evicted":2}
//! ```
//!
//! This build only reads the form. Its next save writes the whole state anew in
//! the form it writes, which also takes away an unfinished last line.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::step::{self, Accounting, Change, Eviction};
use super::{DurableState, ReservationRecord, TerminalRecord, TerminalTransition};

/// One line after the first. A field that is left out changed nothing.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(serde::Serialize))]
#[serde(deny_unknown_fields)]
struct StepLine {
    /// Counts from 1 after the first line, so that a missing line shows.
    n: u64,
    next_sequence: u64,
    /// Reservations this step wrote, new or replaced.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    reservation: BTreeMap<u64, ReservationRecord>,
    /// Reservations this step ended.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    released: Vec<u64>,
    /// Finished records this step added.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    entry: BTreeMap<u64, TerminalRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transition: Option<TerminalTransition>,
    /// Entries the budget pushed out, each with all of its transitions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    evicted: Vec<u64>,
    /// How many of the oldest transitions the budget pushed out as well.
    #[serde(default)]
    transitions_evicted: usize,
}

/// The state after every confirmed step in `lines`.
///
/// Nobody was told that an unfinished last line is saved, so it is left out.
/// Anything else that doesn't fit is damage, and the error says where.
pub(super) fn replay(mut state: DurableState, lines: &[u8]) -> Result<DurableState, String> {
    let mut sums = Accounting::of(&state);
    let mut rest = lines;
    let mut n = 0;
    // What follows the last newline is a line that was never finished.
    while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
        let line = &rest[..end];
        rest = &rest[end + 1..];
        n += 1;
        let step = match serde_json::from_slice::<StepLine>(line) {
            Ok(step) => step,
            Err(_) if rest.is_empty() && is_torn(line) => break,
            Err(source) => return Err(format!("step {n} can't be read: {source}")),
        };
        let change = check(&state, step, n).map_err(|reason| format!("step {n} {reason}"))?;
        step::apply(&mut state, &mut sums, change);
    }
    Ok(state)
}

/// Whether a line is an append that only partly reached the disk. One that
/// begins with a whole JSON value and goes on after it isn't: two lines ran
/// together there, and the first of them was confirmed.
fn is_torn(line: &[u8]) -> bool {
    !matches!(
        serde_json::Deserializer::from_slice(line)
            .into_iter::<serde::de::IgnoredAny>()
            .next(),
        Some(Ok(_))
    )
}

/// Turn a line into a change, unless it doesn't follow from `state`.
fn check(state: &DurableState, line: StepLine, n: u64) -> Result<Change, &'static str> {
    if line.n != n {
        return Err("is out of order");
    }
    if line.next_sequence < state.next_sequence {
        return Err("takes a sequence number back");
    }
    if line
        .reservation
        .keys()
        .chain(line.entry.keys())
        .any(|sequence| *sequence >= line.next_sequence)
    {
        return Err("holds a record whose sequence number isn't allocated");
    }
    if !line
        .released
        .iter()
        .all(|sequence| state.reservations.contains_key(sequence))
    {
        return Err("ends a reservation that isn't there");
    }
    if !line
        .evicted
        .iter()
        .all(|sequence| state.entries.contains_key(sequence))
        || line.transitions_evicted > state.transitions.len()
    {
        return Err("evicts a record that isn't there");
    }
    if line
        .transition
        .is_some_and(|transition| transition.cursor != state.next_cursor)
    {
        return Err("publishes a transition out of order");
    }
    Ok(Change {
        next_sequence: Some(line.next_sequence),
        reservations: line.reservation.into_iter().collect(),
        released: line.released,
        entries: line.entry.into_iter().collect(),
        transition: line
            .transition
            .map(|transition| (transition, step::transition_charge(&transition))),
        eviction: Eviction {
            entries: line.evicted,
            transitions: line.transitions_evicted,
        },
        oversize_flag: None,
    })
}

#[cfg(test)]
mod tests;
