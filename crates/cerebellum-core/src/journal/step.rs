//! One durable step of the journal: what it changes, what it pushes out of the
//! retention budget, and how it is taken back when it could not be saved.
//!
//! A step names only the records it touches, so working it out and applying it
//! costs what those records cost and not what the retained history costs.

use std::collections::{BTreeSet, HashMap};

use super::{DurableState, JournalConfig, ReservationRecord, TerminalRecord, TerminalTransition};

/// The records one step puts, removes and appends. [`apply`] evicts first, then
/// releases, then puts, so a step can replace what it pushed out.
#[derive(Debug, Default)]
pub(super) struct Change {
    pub(super) next_sequence: Option<u64>,
    pub(super) reservations: Vec<(u64, ReservationRecord)>,
    pub(super) released: Vec<u64>,
    pub(super) entries: Vec<(u64, TerminalRecord)>,
    /// The published transition with its charge.
    pub(super) transition: Option<(TerminalTransition, u64)>,
    pub(super) eviction: Eviction,
    pub(super) oversize_flag: Option<bool>,
}

/// Finished history that goes to keep the journal inside its budget.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Eviction {
    /// These entries go, each with every transition of its action.
    pub(super) entries: Vec<u64>,
    /// This many of the oldest transitions go as well.
    pub(super) transitions: usize,
}

impl Eviction {
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.transitions == 0
    }
}

/// The counted bytes of a state, kept up to date by [`apply`] so that a step
/// measures only its own records.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Accounting {
    entries: u64,
    reserved: u64,
    transitions: u64,
    /// The charge of each transition, in the order of the feed.
    charges: Vec<u64>,
    /// The charge of all retained transitions of one action together.
    by_obligation: HashMap<u64, u64>,
}

impl Accounting {
    /// Measure a whole state, as opening a journal has to.
    pub(super) fn of(state: &DurableState) -> Self {
        let mut sums = Self {
            entries: state
                .entries
                .values()
                .map(|entry| entry.accounted_size)
                .sum(),
            reserved: state
                .reservations
                .values()
                .map(|record| record.charge)
                .sum(),
            ..Self::default()
        };
        for transition in &state.transitions {
            sums.add_transition(transition, transition_charge(transition));
        }
        sums
    }

    /// Everything the retention budget counts.
    pub(super) fn retained(&self) -> u64 {
        self.entries + self.reserved + self.transitions
    }

    /// Bytes held by active reservations, which eviction cannot remove.
    pub(super) fn reserved(&self) -> u64 {
        self.reserved
    }

    fn add_transition(&mut self, transition: &TerminalTransition, charge: u64) {
        self.transitions += charge;
        self.charges.push(charge);
        *self
            .by_obligation
            .entry(transition.action_obligation_id)
            .or_default() += charge;
    }
}

/// What must go so that `needed` more bytes fit once `freed` bytes of an active
/// reservation are given up. `None` when they could not fit even with all
/// finished history gone: a refused action must not erase any of it.
pub(super) fn make_room(
    state: &DurableState,
    sums: &Accounting,
    freed: u64,
    needed: u64,
    config: JournalConfig,
) -> Option<Eviction> {
    let budget = config.journal_retention_bytes;
    if sums.reserved.saturating_sub(freed).saturating_add(needed) > budget {
        return None;
    }
    let (eviction, fits) = evict_oldest_while(state, sums, |retained| {
        retained.saturating_sub(freed).saturating_add(needed) > budget
    });
    fits.then_some(eviction)
}

/// What an opened journal gives up to be inside its budget, as far as eviction
/// can go: active reservations alone may exceed it.
pub(super) fn trim(state: &DurableState, sums: &Accounting, config: JournalConfig) -> Eviction {
    evict_oldest_while(state, sums, |retained| {
        retained > config.journal_retention_bytes
    })
    .0
}

/// Choose the oldest finished history while `over` says the retained bytes are
/// over budget: a transition older than the oldest entry, otherwise that entry
/// with all of its transitions. The second value is false when nothing
/// evictable is left and `over` still holds.
fn evict_oldest_while(
    state: &DurableState,
    sums: &Accounting,
    over: impl Fn(u64) -> bool,
) -> (Eviction, bool) {
    let mut retained = sums.retained();
    let mut entries = state.entries.iter().peekable();
    let mut evicted = BTreeSet::new();
    // Transitions before `front` are chosen, and so are all those of an entry
    // in `evicted`.
    let mut front = 0;
    // What the chosen transitions of an action whose entry stays so far took
    // off, so that choosing the entry later doesn't take it off twice.
    let mut taken: HashMap<u64, u64> = HashMap::new();
    let mut fits = true;
    while over(retained) {
        while state
            .transitions
            .get(front)
            .is_some_and(|transition| evicted.contains(&transition.action_obligation_id))
        {
            front += 1;
        }
        let entry = entries
            .peek()
            .map(|(sequence, entry)| (**sequence, entry.accounted_size));
        let transition = state
            .transitions
            .get(front)
            .map(|item| item.action_obligation_id);
        match (entry, transition) {
            (Some((sequence, size)), id) if id.is_none_or(|id| id >= sequence) => {
                entries.next();
                let feed = sums
                    .by_obligation
                    .get(&sequence)
                    .copied()
                    .unwrap_or(0)
                    .saturating_sub(taken.remove(&sequence).unwrap_or(0));
                retained = retained.saturating_sub(size).saturating_sub(feed);
                evicted.insert(sequence);
            }
            (_, Some(id)) => {
                let charge = sums.charges[front];
                retained = retained.saturating_sub(charge);
                *taken.entry(id).or_default() += charge;
                front += 1;
            }
            (_, None) => {
                fits = false;
                break;
            }
        }
    }
    (
        Eviction {
            entries: evicted.into_iter().collect(),
            transitions: front,
        },
        fits,
    )
}

/// What [`apply`] replaced or removed, moved out of the state and not copied.
#[derive(Debug, Default)]
pub(super) struct Undo {
    next_sequence: u64,
    next_cursor: u64,
    oversize_flag: bool,
    /// Each touched key with the record it had, in the order of the touches.
    reservations: Vec<(u64, Option<ReservationRecord>)>,
    entries: Vec<(u64, Option<TerminalRecord>)>,
    /// Evicted transitions with their place in the feed, oldest first.
    transitions: Vec<(usize, TerminalTransition)>,
    published: bool,
}

impl Undo {
    /// Put the state back to what it was before the step.
    pub(super) fn restore(self, state: &mut DurableState) {
        if self.published {
            state.transitions.pop();
        }
        for (index, transition) in self.transitions {
            state.transitions.insert(index, transition);
        }
        for (sequence, previous) in self.entries.into_iter().rev() {
            match previous {
                Some(entry) => state.entries.insert(sequence, entry),
                None => state.entries.remove(&sequence),
            };
        }
        for (sequence, previous) in self.reservations.into_iter().rev() {
            match previous {
                Some(record) => state.reservations.insert(sequence, record),
                None => state.reservations.remove(&sequence),
            };
        }
        state.next_sequence = self.next_sequence;
        state.next_cursor = self.next_cursor;
        state.oversize_flag = self.oversize_flag;
    }
}

/// Carry out a step on the state and its sums.
pub(super) fn apply(state: &mut DurableState, sums: &mut Accounting, change: Change) -> Undo {
    let mut undo = Undo {
        next_sequence: state.next_sequence,
        next_cursor: state.next_cursor,
        oversize_flag: state.oversize_flag,
        ..Undo::default()
    };
    if !change.eviction.is_empty() {
        evict(state, sums, change.eviction, &mut undo);
    }
    for sequence in change.released {
        if let Some(record) = state.reservations.remove(&sequence) {
            sums.reserved = sums.reserved.saturating_sub(record.charge);
            undo.reservations.push((sequence, Some(record)));
        }
    }
    for (sequence, record) in change.reservations {
        sums.reserved += record.charge;
        let previous = state.reservations.insert(sequence, record);
        if let Some(previous) = &previous {
            sums.reserved = sums.reserved.saturating_sub(previous.charge);
        }
        undo.reservations.push((sequence, previous));
    }
    for (sequence, entry) in change.entries {
        sums.entries += entry.accounted_size;
        let previous = state.entries.insert(sequence, entry);
        if let Some(previous) = &previous {
            sums.entries = sums.entries.saturating_sub(previous.accounted_size);
        }
        undo.entries.push((sequence, previous));
    }
    if let Some((transition, charge)) = change.transition {
        state.next_cursor = transition.cursor.saturating_add(1);
        sums.add_transition(&transition, charge);
        state.transitions.push(transition);
        undo.published = true;
    }
    if let Some(next_sequence) = change.next_sequence {
        state.next_sequence = next_sequence;
    }
    if let Some(oversize_flag) = change.oversize_flag {
        state.oversize_flag = oversize_flag;
    }
    undo
}

fn evict(state: &mut DurableState, sums: &mut Accounting, eviction: Eviction, undo: &mut Undo) {
    for sequence in &eviction.entries {
        if let Some(entry) = state.entries.remove(sequence) {
            sums.entries = sums.entries.saturating_sub(entry.accounted_size);
            undo.entries.push((*sequence, Some(entry)));
        }
    }
    let evicted: BTreeSet<u64> = eviction.entries.into_iter().collect();
    let mut index = 0;
    state.transitions.retain(|transition| {
        let keep =
            index >= eviction.transitions && !evicted.contains(&transition.action_obligation_id);
        if !keep {
            undo.transitions.push((index, *transition));
        }
        index += 1;
        keep
    });
    let mut gone = undo.transitions.iter().peekable();
    let mut index = 0;
    sums.charges.retain(|charge| {
        let removed = gone.next_if(|(place, _)| *place == index);
        index += 1;
        let Some((_, transition)) = removed else {
            return true;
        };
        let id = transition.action_obligation_id;
        sums.transitions = sums.transitions.saturating_sub(*charge);
        if let Some(left) = sums.by_obligation.get_mut(&id) {
            *left = left.saturating_sub(*charge);
            if *left == 0 {
                sums.by_obligation.remove(&id);
            }
        }
        false
    });
}

#[cfg(test)]
thread_local! {
    /// How many times `transition_charge` measured a transition on this thread.
    pub(super) static TRANSITION_MEASUREMENTS: std::cell::Cell<usize> =
        const { std::cell::Cell::new(0) };
}

pub(super) fn transition_charge(transition: &TerminalTransition) -> u64 {
    #[cfg(test)]
    TRANSITION_MEASUREMENTS.with(|count| count.set(count.get() + 1));
    serde_json::to_vec(transition)
        .expect("terminal transition serializes")
        .len() as u64
}

#[cfg(test)]
pub(super) mod tests;
