use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::*;
use crate::format_floor::DurableFormat;
use crate::journal::tests::{identity, FixtureCodec};
use crate::journal::{
    CompletedResult, DispatchCommitmentToken, DispatchMaterial, FinalContextAssociation,
    InMemoryJournalStorage, IoDiagnostic, JournalBinding, JournalError, JournalStorage,
    RecoveryAction, RejectionMaterial, ReservationHandle, ReservationMarker, StorageError,
    TerminalKind,
};

/// Keeps every saved state. Refuses to save while `fail` is set, and reports one
/// failure after the file was replaced when `fail_after_replacing` is.
#[derive(Clone, Default)]
pub(in crate::journal) struct RecordingStorage {
    inner: InMemoryJournalStorage,
    pub(in crate::journal) saved: Arc<Mutex<Vec<DurableState>>>,
    fail: Arc<AtomicBool>,
    fail_after_replacing: Arc<AtomicBool>,
}

impl RecordingStorage {
    fn holding(state: DurableState) -> Self {
        Self {
            inner: InMemoryJournalStorage::from_snapshot(state),
            ..Self::default()
        }
    }

    /// The number of saves since this was last asked.
    fn take_saves(&self) -> usize {
        std::mem::take(&mut *self.saved.lock().unwrap()).len()
    }
}

impl JournalStorage for RecordingStorage {
    fn load(&self) -> Result<DurableState, StorageError> {
        self.inner.load()
    }

    fn save(&self, state: &DurableState) -> Result<(), StorageError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(StorageError::TemporaryWrite {
                path: PathBuf::from("injected"),
                source: IoDiagnostic {
                    kind: std::io::ErrorKind::PermissionDenied,
                    message: "injected".into(),
                },
            });
        }
        self.saved.lock().unwrap().push(state.clone());
        self.inner.save(state)?;
        if self.fail_after_replacing.swap(false, Ordering::SeqCst) {
            return Err(StorageError::DirectorySync {
                path: PathBuf::from("injected"),
                source: IoDiagnostic {
                    kind: std::io::ErrorKind::Other,
                    message: "injected".into(),
                },
            });
        }
        Ok(())
    }

    fn raise_format(&self, _format: DurableFormat) -> Result<(), StorageError> {
        Ok(())
    }
}

pub(in crate::journal) type RecordedJournal =
    JournalBinding<FixtureCodec, (), (), RecordingStorage>;

pub(in crate::journal) fn journal(storage: &RecordingStorage, budget: u64) -> RecordedJournal {
    JournalBinding::new_without_policies(FixtureCodec, config(budget), storage.clone()).unwrap()
}

fn config(budget: u64) -> JournalConfig {
    JournalConfig {
        journal_retention_bytes: budget,
        journal_max_entry_bytes: 100,
    }
}

fn dispatch() -> DispatchMaterial {
    DispatchMaterial {
        dispatch_material: vec![2; 20],
        severity_inputs: None,
        grant_decision: Vec::new(),
        governing_observation: None,
    }
}

fn rejection() -> RejectionMaterial {
    RejectionMaterial {
        rejection_material: vec![3],
    }
}

fn completed() -> (CompletedResult, FinalContextAssociation) {
    (
        CompletedResult {
            completed_result: vec![4],
        },
        FinalContextAssociation {
            final_context: Vec::new(),
        },
    )
}

fn retained_bytes(state: &DurableState) -> u64 {
    Accounting::of(state).retained()
}

/// The rule of eviction in its plainest form: measure everything anew and
/// evict one record per pass.
fn trim_one_at_a_time(state: &mut DurableState, budget: u64) {
    while retained_bytes(state) > budget {
        let entry = state.entries.keys().next().copied();
        let transition = state
            .transitions
            .first()
            .map(|item| item.action_obligation_id);
        match (entry, transition) {
            (Some(sequence), Some(id)) if id < sequence => {
                state.transitions.remove(0);
            }
            (Some(sequence), _) => {
                state.entries.remove(&sequence);
                state
                    .transitions
                    .retain(|item| item.action_obligation_id != sequence);
            }
            (None, Some(_)) => {
                state.transitions.remove(0);
            }
            (None, None) => return,
        }
    }
}

/// A journal with `feed` terminal transitions. The first half carry no
/// retained entry; after the halfway point, every third transition also
/// has one.
fn long_history(feed: u64) -> DurableState {
    let mut state = DurableState::fresh();
    for id in 1..=feed {
        if id > feed / 2 && id % 3 == 0 {
            state.entries.insert(
                id,
                TerminalRecord {
                    identity: identity(),
                    invocation_descriptor: b"invoke".to_vec(),
                    bytes: b"done".to_vec(),
                    accounted_size: 120,
                    codec_id: "fixture-v1".into(),
                    kind: TerminalKind::FinalizedCommitted,
                    reason: None,
                    severity_inputs: None,
                    severity: None,
                    attachments: BTreeMap::new(),
                    recovered: false,
                },
            );
        }
        state.transitions.push(TerminalTransition {
            cursor: id,
            action_obligation_id: id,
            kind: TerminalKind::FinalizedCommitted,
        });
    }
    state.next_sequence = feed + 1;
    state.next_cursor = feed + 1;
    state
}

/// Trimming a long feed to a much smaller budget measures each transition
/// once, and keeps exactly what evicting one record at a time keeps.
#[test]
fn bulk_trimming_is_linear_and_keeps_the_newest_history() {
    let feed = 3_000;
    let budget = 20_000;
    let mut state = long_history(feed);
    let mut expected = state.clone();
    trim_one_at_a_time(&mut expected, budget);
    TRANSITION_MEASUREMENTS.with(|count| count.set(0));
    let mut sums = Accounting::of(&state);
    let eviction = trim(&state, &sums, config(budget));
    apply(
        &mut state,
        &mut sums,
        Change {
            eviction,
            ..Change::default()
        },
    );
    let measured = TRANSITION_MEASUREMENTS.with(std::cell::Cell::get);
    assert_eq!(measured, feed as usize);
    assert_eq!(state, expected);
    assert_eq!(sums, Accounting::of(&state));
    assert!(sums.retained() <= budget);
    assert!(!state.entries.is_empty() && !state.transitions.is_empty());
}

/// A step on a full journal measures the transition it publishes and none of
/// the thousands that are there already, although it has to evict.
#[test]
fn a_step_on_a_full_journal_measures_only_its_own_transition() {
    let history = long_history(3_000);
    let budget = retained_bytes(&history);
    let mut journal = journal(&RecordingStorage::holding(history), budget);
    TRANSITION_MEASUREMENTS.with(|count| count.set(0));

    let handle = journal.reserve(identity(), vec![1]).unwrap();
    let token = journal.commit_dispatched(handle, dispatch()).unwrap();
    let (result, context) = completed();
    journal.finalize_dispatched(token, result, context).unwrap();
    journal
        .record_finished(identity(), vec![1], |_| vec![5])
        .unwrap();

    assert_eq!(TRANSITION_MEASUREMENTS.with(std::cell::Cell::get), 2);
    assert!(
        journal.state.transitions[0].cursor > 1,
        "nothing was evicted"
    );
    assert_eq!(journal.sums, Accounting::of(&journal.state));
}

#[test]
fn an_action_is_three_saves_a_rejection_two_and_an_event_one() {
    let storage = RecordingStorage::default();
    let mut journal = journal(&storage, 100_000);
    storage.take_saves();

    let handle = journal.reserve(identity(), vec![1]).unwrap();
    let token = journal.commit_dispatched(handle, dispatch()).unwrap();
    let (result, context) = completed();
    journal.finalize_dispatched(token, result, context).unwrap();
    assert_eq!(storage.take_saves(), 3, "a dispatched action");

    let handle = journal.reserve(identity(), vec![1]).unwrap();
    journal.finalize_rejected(handle, rejection()).unwrap();
    assert_eq!(storage.take_saves(), 2, "a rejected action");

    journal
        .record_finished(identity(), vec![1], |_| vec![5])
        .unwrap();
    assert_eq!(storage.take_saves(), 1, "an event");
}

/// The dispatch has reached storage when its token is returned, which is what
/// an effect waits for.
#[test]
fn a_dispatch_is_saved_before_its_token_is_returned() {
    let storage = RecordingStorage::default();
    let mut journal = journal(&storage, 100_000);
    let committed = identity();
    let handle = journal.reserve(committed.clone(), vec![1]).unwrap();

    storage.fail.store(true, Ordering::SeqCst);
    assert_eq!(
        journal.commit_dispatched(handle, dispatch()),
        Err(JournalError::StorageUnavailable)
    );
    assert!(
        !committed.witness.committed(),
        "a dispatch that wasn't saved marked its request"
    );

    storage.fail.store(false, Ordering::SeqCst);
    journal.commit_dispatched(handle, dispatch()).unwrap();
    let saved = storage.load().unwrap();
    assert_eq!(
        saved.reservations[&handle.sequence()].state,
        crate::journal::LifecycleState::Dispatched
    );
    assert!(committed.witness.committed());
}

/// An event in one save leaves the same journal as one that reserved first.
#[test]
fn a_finished_event_stores_the_record_of_a_reserved_and_rejected_one() {
    let mut reserved = journal(&RecordingStorage::default(), 100_000);
    let handle = reserved.reserve(identity(), vec![7; 8]).unwrap();
    reserved.finalize_rejected(handle, rejection()).unwrap();

    let mut finished = journal(&RecordingStorage::default(), 100_000);
    let mut stamped = None;
    let sequence = finished
        .record_finished(identity(), vec![7; 8], |sequence| {
            stamped = Some(sequence);
            rejection().rejection_material
        })
        .unwrap();

    assert_eq!(stamped, Some(sequence));
    assert_eq!(finished.state, reserved.state);
    assert_eq!(finished.export_bytes(), reserved.export_bytes());
}

/// Each kind of step that can't be saved leaves the state and its sums as they
/// were, evictions included, and the same step works once storage does.
#[test]
fn a_step_that_was_not_saved_changes_nothing() {
    type Step = fn(&mut RecordedJournal, ReservationHandle, DispatchCommitmentToken) -> bool;
    let steps: [Step; 7] = [
        |journal, _, _| journal.allocate_sequence().is_ok(),
        |journal, _, _| journal.reserve(identity(), vec![1; 90]).is_ok(),
        |journal, active, _| journal.commit_dispatched(active, dispatch()).is_ok(),
        |journal, active, _| journal.finalize_rejected(active, rejection()).is_ok(),
        |journal, _, dispatched| {
            let (result, context) = completed();
            journal
                .finalize_dispatched(dispatched, result, context)
                .is_ok()
        },
        |journal, active, _| {
            journal
                .attach_obligation_material(active, "slot", 0, vec![6; 90])
                .is_ok()
        },
        |journal, _, _| {
            journal
                .record_finished(identity(), vec![1], |_| vec![5])
                .is_ok()
        },
    ];
    for (index, step) in steps.into_iter().enumerate() {
        let storage = RecordingStorage::holding(long_history(60));
        let mut open = journal(&storage, 100_000);
        let active = open.reserve(identity(), vec![1]).unwrap();
        let dispatched = open.reserve(identity(), vec![1]).unwrap();
        let dispatched = open.commit_dispatched(dispatched, dispatch()).unwrap();
        // Leave no free byte, so a step that needs one has to evict.
        open.retention_set(config(open.retained_bytes())).unwrap();
        let before = open.state.clone();
        let sums = Accounting::of(&before);

        storage.fail.store(true, Ordering::SeqCst);
        assert!(!step(&mut open, active, dispatched), "step {index}");
        assert_eq!(open.state, before, "step {index}");
        assert_eq!(open.sums, sums, "step {index}");
        assert_eq!(storage.load().unwrap(), before, "step {index}");

        storage.fail.store(false, Ordering::SeqCst);
        assert!(step(&mut open, active, dispatched), "step {index}");
        assert_ne!(open.state, before, "step {index}");
        assert_eq!(open.sums, Accounting::of(&open.state), "step {index}");
        assert_eq!(storage.load().unwrap(), open.state, "step {index}");
    }
}

/// The folder can't be synced after the new file took the old one's place. The
/// step is refused, so the file must lose it again, and its number, which
/// somebody may have read there, isn't given to another record.
#[test]
fn a_step_refused_after_the_file_was_replaced_is_taken_out_of_the_file() {
    let storage = RecordingStorage::default();
    let mut open = journal(&storage, 100_000);
    let active = open.reserve(identity(), vec![1]).unwrap();
    let before = open.state.clone();

    storage.fail_after_replacing.store(true, Ordering::SeqCst);
    assert!(open.commit_dispatched(active, dispatch()).is_err());
    assert_eq!(open.state, before);
    assert_eq!(storage.load().unwrap(), before);

    storage.take_saves();
    storage.fail_after_replacing.store(true, Ordering::SeqCst);
    let mut seen = 0;
    let refused = open.record_finished(identity(), vec![1], |sequence| {
        seen = sequence;
        vec![5]
    });
    assert!(refused.is_err());
    assert_eq!(storage.take_saves(), 2);
    assert_eq!(open.state.entries, before.entries);
    assert_eq!(open.sums, Accounting::of(&open.state));
    assert_eq!(storage.load().unwrap(), open.state);
    let next = open
        .record_finished(identity(), vec![1], |_| vec![5])
        .unwrap();
    assert_eq!(next, seen + 1);
}

/// A journal saved between a marker and the step it announced, as builds with
/// a separate marker step left it: the rejection is completed, the dispatch
/// that never happened is cancelled.
#[test]
fn a_marker_from_an_earlier_build_is_read_and_recovered() {
    let mut open = journal(&RecordingStorage::default(), 100_000);
    for _ in 0..3 {
        open.reserve(identity(), vec![1]).unwrap();
    }
    let mut state = open.state.clone();
    state.reservations.get_mut(&1).unwrap().marker =
        Some(ReservationMarker::Rejection(rejection()));
    state.reservations.get_mut(&2).unwrap().marker = Some(ReservationMarker::DispatchCommitment);
    let file =
        serde_json::to_vec(&serde_json::json!({"schema_version": 3, "state": state})).unwrap();
    let read = crate::journal::FilesystemJournalStorage::decode_snapshot(
        std::path::Path::new("journal.json"),
        &file,
    )
    .unwrap();
    assert_eq!(read, state);

    let mut reopened = journal(&RecordingStorage::holding(read), 100_000);
    let actions: Vec<_> = reopened
        .recover_active()
        .into_iter()
        .map(|outcome| outcome.recovery_action)
        .collect();
    assert_eq!(
        actions,
        [
            RecoveryAction::RejectionCommitted,
            RecoveryAction::Cancelled,
            RecoveryAction::Cancelled,
        ]
    );
    assert_eq!(reopened.export_bytes(), b"r:1");
}

/// Repeatable made-up choices.
pub(in crate::journal) struct Choices(pub(in crate::journal) u64);

impl Choices {
    pub(in crate::journal) fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

/// The actions a made-up run has open.
#[derive(Default)]
pub(in crate::journal) struct Open {
    active: Vec<ReservationHandle>,
    dispatched: Vec<DispatchCommitmentToken>,
}

/// One made-up operation. Any of them may be refused for want of budget.
pub(in crate::journal) fn step(
    journal: &mut RecordedJournal,
    open: &mut Open,
    choices: &mut Choices,
) {
    let descriptor = vec![1; 1 + choices.below(80)];
    let active = (!open.active.is_empty()).then(|| choices.below(open.active.len()));
    let dispatched = (!open.dispatched.is_empty()).then(|| choices.below(open.dispatched.len()));
    match (choices.below(8), active, dispatched) {
        (0, Some(index), _) => {
            if let Ok(token) = journal.commit_dispatched(open.active[index], dispatch()) {
                open.active.remove(index);
                open.dispatched.push(token);
            }
        }
        (1, Some(index), _) => {
            if journal
                .finalize_rejected(open.active[index], rejection())
                .is_ok()
            {
                open.active.remove(index);
            }
        }
        (2 | 3, _, Some(index)) => {
            let (result, context) = completed();
            if journal
                .finalize_dispatched(open.dispatched[index], result, context)
                .is_ok()
            {
                open.dispatched.remove(index);
            }
        }
        (4, Some(index), _) => {
            let _ = journal.attach_obligation_material(open.active[index], "slot", 0, descriptor);
        }
        (5, _, _) => {
            let _ = journal.record_finished(identity(), descriptor, |_| vec![5]);
        }
        (6, Some(index), _) => {
            let sequence = open.active[index].sequence();
            let recovered = if choices.below(2) == 0 {
                journal.recover_record(sequence)
            } else {
                journal.recover_record_preserving_cancelled_evidence(sequence)
            };
            if recovered.is_some() {
                open.active.remove(index);
            }
        }
        _ => {
            if let Ok(handle) = journal.reserve(identity(), descriptor) {
                open.active.push(handle);
            }
        }
    }
}

/// In made-up runs on small budgets, every saved step keeps the sums exact and
/// evicts just what evicting one record at a time evicts.
#[test]
fn every_step_keeps_exact_sums_and_the_order_of_eviction() {
    let mut evictions = 0;
    for seed in 1..=300 {
        let mut choices = Choices(seed);
        let budget = 1_200 + choices.below(3_000) as u64;
        let storage = RecordingStorage::default();
        let mut journal = journal(&storage, budget);
        let mut open = Open::default();
        for _ in 0..40 {
            let before = journal.state.clone();
            step(&mut journal, &mut open, &mut choices);
            let after = &journal.state;
            assert_eq!(journal.sums, Accounting::of(after), "seed {seed}");
            assert_eq!(&storage.load().unwrap(), after, "seed {seed}");
            assert!(journal.retained_bytes() <= budget, "seed {seed}");

            // What the step itself added is not evictable, so the history that
            // was there has the rest of the budget.
            let added: BTreeMap<_, _> = after
                .entries
                .iter()
                .filter(|(sequence, _)| !before.entries.contains_key(*sequence))
                .map(|(sequence, entry)| (*sequence, entry.clone()))
                .collect();
            let published = (after.next_cursor > before.next_cursor)
                .then(|| *after.transitions.last().unwrap());
            let needed = added
                .values()
                .map(|entry| entry.accounted_size)
                .chain(published.iter().map(transition_charge))
                .sum();
            let mut expected = before.clone();
            expected.reservations = after.reservations.clone();
            let unevicted = expected.clone();
            trim_one_at_a_time(&mut expected, budget.saturating_sub(needed));
            evictions += usize::from(expected != unevicted);
            expected.entries.extend(added);
            expected.transitions.extend(published);
            assert_eq!(after.entries, expected.entries, "seed {seed}");
            assert_eq!(after.transitions, expected.transitions, "seed {seed}");
        }
    }
    assert!(evictions > 100, "only {evictions} steps evicted anything");
}
