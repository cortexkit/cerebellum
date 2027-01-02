use std::path::Path;

use super::*;
use crate::journal::step::tests::{journal, step, Choices, Open, RecordingStorage};
use crate::journal::tests::{identity, FixtureCodec};
use crate::journal::{
    FilesystemJournalStorage, InMemoryJournalStorage, JournalBinding, JournalConfig,
    JournalStorage, StorageError,
};

/// The line that describes what one save changed. Worked out from the two
/// states alone, so it shares nothing with the code that made the step.
fn line_between(n: u64, before: &DurableState, after: &DurableState) -> StepLine {
    StepLine {
        n,
        next_sequence: after.next_sequence,
        reservation: after
            .reservations
            .iter()
            .filter(|(sequence, record)| before.reservations.get(*sequence) != Some(*record))
            .map(|(sequence, record)| (*sequence, record.clone()))
            .collect(),
        released: before
            .reservations
            .keys()
            .filter(|sequence| !after.reservations.contains_key(*sequence))
            .copied()
            .collect(),
        entry: after
            .entries
            .iter()
            .filter(|(sequence, _)| !before.entries.contains_key(*sequence))
            .map(|(sequence, entry)| (*sequence, entry.clone()))
            .collect(),
        transition: (after.next_cursor > before.next_cursor)
            .then(|| *after.transitions.last().unwrap()),
        evicted: before
            .entries
            .keys()
            .filter(|sequence| !after.entries.contains_key(*sequence))
            .copied()
            .collect(),
        transitions_evicted: before
            .transitions
            .iter()
            .take_while(|transition| !after.transitions.contains(transition))
            .count(),
    }
}

/// The file that appending a line for each save after the first would leave.
fn appended_file(states: &[DurableState]) -> Vec<u8> {
    let mut file = serde_json::to_vec(&serde_json::json!({
        "schema_version": 5,
        "state": states[0],
    }))
    .unwrap();
    file.push(b'\n');
    for (n, pair) in (1..).zip(states.windows(2)) {
        file.extend(serde_json::to_vec(&line_between(n, &pair[0], &pair[1])).unwrap());
        file.push(b'\n');
    }
    file
}

/// Every state a made-up run saved, the empty journal first.
/// An operation that is refused before it saves anything doesn't count.
fn saved_states(seed: u64, budget: u64, steps: usize) -> Vec<DurableState> {
    let storage = RecordingStorage::default();
    let mut journal = journal(&storage, budget);
    let mut open = Open::default();
    let mut choices = Choices(seed);
    while storage.saved.lock().unwrap().len() <= steps {
        step(&mut journal, &mut open, &mut choices);
    }
    let states = storage.saved.lock().unwrap().clone();
    states
}

fn decode(file: &[u8]) -> Result<DurableState, StorageError> {
    FilesystemJournalStorage::decode_snapshot(Path::new("journal.json"), file)
}

fn is_damage(result: &Result<DurableState, StorageError>) -> bool {
    matches!(result, Err(StorageError::Corrupt { .. }))
}

/// Where each line of the file ends, its newline included.
fn line_ends(file: &[u8]) -> Vec<usize> {
    file.iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .map(|(index, _)| index + 1)
        .collect()
}

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("cerebellum-appended-{name}-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Cut a journal of ten steps at each byte: the steps whose line is complete
/// are there, and the next action gets a number that none of them has. Inside
/// the first line there is no state to fall back to, so that is damage.
#[test]
fn a_file_cut_at_any_byte_holds_every_complete_step() {
    let states = saved_states(11, 100_000, 10);
    assert_eq!(states.len(), 11);
    let file = appended_file(&states);
    let ends = line_ends(&file);
    let first = ends[0];
    for cut in 0..=file.len() {
        let read = decode(&file[..cut]);
        // The first line is whole even without its newline: it's written as
        // one file and never appended.
        if cut + 1 < first {
            assert!(is_damage(&read), "cut at {cut}: {read:?}");
            continue;
        }
        let complete = ends[1..].iter().filter(|end| **end <= cut).count();
        let state = read.unwrap_or_else(|error| panic!("cut at {cut}: {error:?}"));
        assert_eq!(state, states[complete], "cut at {cut}");
        let next = state.next_sequence;
        let mut reopened = JournalBinding::new(
            FixtureCodec,
            JournalConfig {
                journal_retention_bytes: 100_000,
                journal_finished_history_bytes: 100_000,
                journal_max_entry_bytes: 100,
            },
            InMemoryJournalStorage::from_snapshot(state),
        )
        .unwrap();
        let handle = reopened.reserve(identity(), vec![1]).unwrap();
        assert_eq!(handle.sequence(), next, "cut at {cut}");
        assert!(
            !states[complete].entries.contains_key(&next)
                && !states[complete].reservations.contains_key(&next),
            "cut at {cut} reused {next}"
        );
    }
}

/// Opening a file with an unfinished last line changes nothing on disk, and
/// the next step stores the whole journal in the form this build writes.
#[test]
fn the_step_after_an_unfinished_line_writes_the_older_form() {
    let scratch = Scratch::new("torn");
    let path = scratch.0.join("journal.json");
    let states = saved_states(11, 100_000, 10);
    let file = appended_file(&states);
    let torn = &file[..file.len() - 5];
    std::fs::write(&path, torn).unwrap();

    let storage = FilesystemJournalStorage::new(&path);
    let mut journal = JournalBinding::new(
        FixtureCodec,
        JournalConfig {
            journal_retention_bytes: 100_000,
            journal_finished_history_bytes: 100_000,
            journal_max_entry_bytes: 100,
        },
        storage.clone(),
    )
    .unwrap();
    assert_eq!(journal.next_sequence(), states[9].next_sequence);
    assert_eq!(std::fs::read(&path).unwrap(), torn, "opening rewrote it");

    journal.reserve(identity(), vec![1]).unwrap();
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written["schema_version"], 3);
    assert_eq!(
        storage.load().unwrap().next_sequence,
        states[9].next_sequence + 1
    );
}

/// One unreadable byte in any step but the last, its newline included, is
/// damage. The file stays as it is for whoever looks into it.
#[test]
fn a_damaged_byte_before_the_last_line_is_refused() {
    let file = appended_file(&saved_states(11, 100_000, 10));
    let ends = line_ends(&file);
    for index in ends[0]..ends[ends.len() - 2] {
        let mut damaged = file.clone();
        damaged[index] = 0;
        let read = decode(&damaged);
        assert!(is_damage(&read), "byte {index}: {read:?}");
    }

    let scratch = Scratch::new("damaged");
    let path = scratch.0.join("journal.json");
    let mut damaged = file;
    damaged[ends[3] + 2] = 0;
    std::fs::write(&path, &damaged).unwrap();
    assert!(is_damage(&FilesystemJournalStorage::new(&path).load()));
    assert_eq!(std::fs::read(&path).unwrap(), damaged);
}

/// Lines that are valid JSON but don't follow from the state before them,
/// even when they are the last line.
#[test]
fn a_line_that_does_not_follow_is_refused() {
    let states = saved_states(11, 100_000, 10);
    let file = appended_file(&states);
    let ends = line_ends(&file);

    let mut missing = file[..ends[4]].to_vec();
    missing.extend(&file[ends[5]..]);
    assert!(is_damage(&decode(&missing)), "a missing line");

    let mut twice = file.clone();
    twice.extend(&file[ends[9]..]);
    assert!(is_damage(&decode(&twice)), "the last line twice");

    let state = states.last().unwrap();
    let next = state.next_sequence;
    let good = serde_json::json!({"n": 11, "next_sequence": next + 1});
    let with = |field: &str, value: serde_json::Value| {
        let mut line = good.clone();
        line[field] = value;
        let mut file = file.clone();
        file.extend(serde_json::to_vec(&line).unwrap());
        file.push(b'\n');
        decode(&file)
    };
    assert_eq!(
        with("n", 11.into()).unwrap().next_sequence,
        next + 1,
        "the line that each of the bad ones differs from"
    );
    for (field, value) in [
        ("n", 12.into()),
        ("next_sequence", (next - 1).into()),
        ("released", serde_json::json!([next])),
        ("evicted", serde_json::json!([next])),
        ("transitions_evicted", (state.transitions.len() + 1).into()),
        (
            "transition",
            serde_json::json!({
                "cursor": state.next_cursor + 1,
                "action_obligation_id": 1,
                "kind": "recovery_cancelled",
            }),
        ),
        ("a_field_this_build_does_not_know", true.into()),
    ] {
        let read = with(field, value);
        assert!(is_damage(&read), "{field}: {read:?}");
    }
}

/// A thousand made-up runs, most of them evicting: the file with a line per
/// step and the file written whole hold the same state.
#[test]
fn both_forms_hold_the_same_state() {
    let mut evicting = 0;
    for seed in 1..=1_000 {
        let states = saved_states(seed, 900 + (seed % 5) * 300, 30);
        let last = states.last().unwrap();
        evicting += usize::from(
            states
                .windows(2)
                .any(|pair| line_between(1, &pair[0], &pair[1]).transitions_evicted > 0),
        );
        let whole = serde_json::to_vec(&serde_json::json!({
            "schema_version": 4,
            "state": last,
        }))
        .unwrap();
        let appended = decode(&appended_file(&states)).unwrap();
        assert_eq!(&appended, last, "seed {seed}");
        assert_eq!(appended, decode(&whole).unwrap(), "seed {seed}");
    }
    assert!(evicting > 300, "only {evicting} runs evicted anything");
}

/// A build that only knows whole files must not take the first line for all
/// of it: read as one JSON value, the file is refused.
#[test]
fn a_reader_of_whole_files_refuses_the_appended_form() {
    let file = appended_file(&saved_states(11, 100_000, 10));
    assert!(serde_json::from_slice::<serde_json::Value>(&file).is_err());
}

/// The version decides before anything in the lines does, so a newer build's
/// file is named as one and not called damaged.
#[test]
fn a_newer_form_with_lines_is_refused_by_name() {
    assert!(matches!(
        decode(b"{\"schema_version\":6,\"state\":{}}\n{\"unknown\":1}\n"),
        Err(StorageError::UnknownSchemaVersion {
            found: 6,
            supported: 5,
            ..
        })
    ));
    assert!(is_damage(&decode(
        b"{\"schema_version\":4,\"state\":{\"next_sequence\":1,\"next_cursor\":1,\"entries\":{},\"reservations\":{},\"transitions\":[],\"oversize_flag\":false}}\n{\"n\":1}\n"
    )));
}
