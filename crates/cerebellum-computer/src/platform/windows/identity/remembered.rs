//! Remember what a running program's file said, for later proofs of the same
//! process.
//!
//! Every proof used to read and hash the whole program file, and Windows hashes
//! it again for each signature lookup. One call makes several proofs, and
//! finding an app by name proves every program with a window, so large
//! programs could use up the time of every call.
//!
//! Only what the file's bytes decide is remembered: their SHA-256, the version
//! fields and the signature. Everything else is read again on every proof: the
//! process's creation time and mapped file, the file's path, stamp and change
//! number, who can write to its folder, the console logon, and every rule that
//! blocks an app.
//!
//! Why an entry can stand for the bytes:
//!
//! - A program's file can change while the program runs
//!   (`windows_image_mapping_observes_an_in_place_write_to_a_running_image`
//!   appends to one). A write moves the file's stamp (its length and times)
//!   and its number in the volume's change journal, so the file is read
//!   again. Anyone who can write to the file can set its times back, but only
//!   an administrator can touch the journal. Where a volume keeps no change
//!   numbers, only programs in folders that the signed-in person can't write
//!   to are remembered.
//! - The first reading of a process is the one closest to what Windows loaded.
//! - Someone who can write to the program's file already runs as the person or
//!   as an administrator, and could change the running program in memory.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};

const CAPACITY: usize = 64;

/// One running program and the state of its file. An entry is used only for an
/// equal key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ImageKey<F, S> {
    pub pid: u32,
    /// The process's creation time.
    pub started: u64,
    /// The file the process maps as its image.
    pub mapped_file: F,
    pub stamp: S,
    /// The file's last entry in its volume's change journal, if it has one.
    pub change_number: Option<i64>,
}

enum Reading<V, P> {
    Complete(V),
    /// A hash that ran out of time, to be continued.
    Interrupted(P),
}

struct Entry<F, S, V, P> {
    key: ImageKey<F, S>,
    reading: Reading<V, P>,
}

type Entries<F, S, V, P> = VecDeque<Entry<F, S, V, P>>;

/// What was read from the files of running programs. It lives in memory only
/// and holds at most one entry per process.
pub(super) struct ImageTable<F, S, V, P> {
    entries: Mutex<Entries<F, S, V, P>>,
}

impl<F: Copy + Eq, S: Copy + Eq, V: Clone, P> ImageTable<F, S, V, P> {
    pub(super) const fn new() -> Self {
        Self {
            entries: Mutex::new(VecDeque::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Entries<F, S, V, P>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The entry for exactly `key`. An entry of the same pid that differs in
    /// anything else is of an earlier process or an earlier state of the file
    /// and is dropped. An interrupted hash is taken out, because its reader
    /// changes it.
    fn look_up(&self, key: &ImageKey<F, S>) -> Option<Reading<V, P>> {
        let mut entries = self.lock();
        entries.retain(|entry| entry.key.pid != key.pid || entry.key == *key);
        let at = entries.iter().position(|entry| entry.key == *key)?;
        if let Reading::Complete(facts) = &entries[at].reading {
            return Some(Reading::Complete(facts.clone()));
        }
        entries.remove(at).map(|entry| entry.reading)
    }

    fn insert(&self, key: ImageKey<F, S>, reading: Reading<V, P>) {
        let mut entries = self.lock();
        entries.retain(|entry| entry.key.pid != key.pid);
        if entries.len() == CAPACITY {
            entries.pop_front();
        }
        entries.push_back(Entry { key, reading });
    }
}

/// The readings of one running program's file. Only [`Self::contents`] and
/// [`Self::signature`] read the file's bytes.
pub(super) trait ImageReads {
    type File: Copy + Eq;
    type Stamp: Copy + Eq;
    type Contents;
    /// The contents together with a signature reading that names the program.
    type Facts: Clone;
    /// A hash that can be continued after an interruption.
    type Prefix: Default;
    type Error;

    fn stamp(&mut self) -> Result<Self::Stamp, Self::Error>;
    /// `None` when the volume keeps no change numbers or gives none.
    fn change_number(&mut self) -> Option<i64>;
    fn contents(&mut self, prefix: &mut Self::Prefix) -> Result<Self::Contents, Self::Error>;
    /// Whether the signed-in person can write to the program or its folder.
    fn folder_writable(&mut self) -> Result<bool, Self::Error>;
    /// A signature that identifies nothing is an error. Windows can't
    /// interrupt this reading, so once started it runs to its end even past
    /// the caller's deadline, and the next proof finds it remembered.
    fn signature(&mut self, contents: Self::Contents) -> Result<Self::Facts, Self::Error>;
    /// The logon that [`Self::folder_writable`] was read for is unchanged.
    fn recheck_logon(&mut self) -> Result<(), Self::Error>;
    fn out_of_time(error: &Self::Error) -> bool;
}

type TableOf<R> = ImageTable<
    <R as ImageReads>::File,
    <R as ImageReads>::Stamp,
    <R as ImageReads>::Facts,
    <R as ImageReads>::Prefix,
>;

/// Read the file that the process `pid`, created at `started`, maps as its
/// image, or take its bytes' facts from `table`. Returns them with whether the
/// signed-in person can write to the program or its folder.
pub(super) fn prove_image<R: ImageReads>(
    table: &TableOf<R>,
    pid: u32,
    started: u64,
    mapped_file: R::File,
    reads: &mut R,
) -> Result<(R::Facts, bool), R::Error> {
    let key = ImageKey {
        pid,
        started,
        mapped_file,
        stamp: reads.stamp()?,
        change_number: reads.change_number(),
    };
    let mut saved = table.look_up(&key);
    let mut writable = None;
    if key.change_number.is_none() {
        // The folder decides whether this file may be remembered at all. An
        // entry was made while only an administrator could write to it, and
        // that may have changed since.
        let now = reads.folder_writable()?;
        writable = Some(now);
        if now {
            saved = None;
        }
    }
    let (facts, session_writable) = match saved {
        Some(Reading::Complete(facts)) => {
            let writable = match writable {
                Some(writable) => writable,
                None => reads.folder_writable()?,
            };
            (facts, writable)
        }
        saved => {
            let mut prefix = match saved {
                Some(Reading::Interrupted(prefix)) => prefix,
                _ => R::Prefix::default(),
            };
            let read = read_file(reads, &mut prefix, &mut writable);
            let may_remember = key.change_number.is_some() || writable == Some(false);
            match &read {
                Ok((facts, _)) => {
                    if may_remember
                        && matches!(reads.stamp(), Ok(stamp) if stamp == key.stamp)
                        && reads.change_number() == key.change_number
                    {
                        table.insert(key, Reading::Complete(facts.clone()));
                    }
                }
                Err(error) if may_remember && R::out_of_time(error) => {
                    table.insert(key, Reading::Interrupted(prefix));
                }
                Err(_) => {}
            }
            read?
        }
    };
    reads.recheck_logon()?;
    Ok((facts, session_writable))
}

fn read_file<R: ImageReads>(
    reads: &mut R,
    prefix: &mut R::Prefix,
    writable: &mut Option<bool>,
) -> Result<(R::Facts, bool), R::Error> {
    let contents = reads.contents(prefix)?;
    let session_writable = match *writable {
        Some(writable) => writable,
        None => *writable.insert(reads.folder_writable()?),
    };
    Ok((reads.signature(contents)?, session_writable))
}

#[cfg(test)]
#[path = "remembered_tests.rs"]
mod tests;
