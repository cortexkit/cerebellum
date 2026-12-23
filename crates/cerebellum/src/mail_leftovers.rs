//! Remembers that a temporary signature may be left in Apple Mail, and tries
//! again to remove it.
//!
//! The Mail commands put an email's text into the message as a signature in the
//! person's own list and delete it a moment later. If Mail quits or is too slow,
//! or this process ends in between, the text stays in that list. So a note on
//! disk says that this may have happened, from before the signature is made
//! until Mail was asked for its signatures and named none of ours.
//!
//! This file knows nothing about Mail's events. The Mail commands bring the
//! [`Remover`] that sends them.

use std::{
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
    time::Duration,
};

use cerebellum_core::format_floor::{DurableFormat, FormatFloor};
use tokio::{task::AbortHandle, time::Instant};

pub(crate) const FORMAT: DurableFormat = DurableFormat::new("mail-temporary-signature", 1);
pub(crate) const FILE: &str = "mail-temporary-signature.json";

/// The tries after a call, counted from its end. The last one is late enough for
/// a Mail that was busy. After it only a start, a withdrawal or the next call
/// tries again, so that nothing asks Mail for ever.
const TRIES: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
    Duration::from_secs(10 * 60),
];

/// What came of one try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attempt {
    /// Mail names no temporary signature any more.
    Removed,
    /// Mail doesn't run, was too slow, or still names one.
    Failed,
    /// macOS doesn't let this program control Mail.
    Refused,
}

/// Deletes the temporary signatures of a running Mail. It blocks, never starts
/// Mail, and calls [`Leftovers::confirm`] with what Mail names afterwards.
pub(crate) type Remover = Arc<dyn Fn(&Leftovers) -> Attempt + Send + Sync>;

enum Note {
    /// For stores that aren't the person's.
    Memory(bool),
    File {
        path: PathBuf,
        floor: FormatFloor,
    },
    /// This process has no data home, so nothing can be remembered.
    Unavailable,
}

impl Note {
    fn write(&mut self) -> io::Result<()> {
        match self {
            Self::Memory(exists) => {
                *exists = true;
                Ok(())
            }
            Self::File { path, floor } => {
                crate::permission_files::check(path)?;
                floor.raise(FORMAT).map_err(io::Error::other)?;
                let note = serde_json::json!({"version": FORMAT.version}).to_string();
                crate::private_content::write_atomically(path, note.as_bytes())
            }
            Self::Unavailable => Err(io::ErrorKind::NotFound.into()),
        }
    }

    /// Only its presence counts, so a note that can't be read counts as well.
    fn exists(&self) -> bool {
        match self {
            Self::Memory(exists) => *exists,
            Self::File { path, .. } => !matches!(
                fs::symlink_metadata(path),
                Err(error) if error.kind() == io::ErrorKind::NotFound
            ),
            Self::Unavailable => false,
        }
    }

    fn remove(&mut self) -> io::Result<()> {
        match self {
            Self::Memory(exists) => *exists = false,
            Self::File { path, .. } => {
                fs::remove_file(&*path)?;
                // If this fails, the note may come back after a crash. It is
                // then checked once more, which does no harm.
                let _ = crate::private_content::sync_directory(
                    path.parent().expect("the note's folder"),
                );
            }
            Self::Unavailable => {}
        }
        Ok(())
    }
}

struct State {
    note: Note,
    /// How many calls may still make a signature. The note stays for them,
    /// although Mail names none yet.
    expected: usize,
    /// The names this process used and Mail may still have.
    names: Vec<String>,
    /// macOS refused control of Mail, so no try can succeed. A call that gets
    /// as far as making a message shows that it no longer refuses.
    refused: bool,
    /// The tries after the last call.
    tries: Option<AbortHandle>,
}

pub(crate) struct Leftovers {
    state: Mutex<State>,
    remover: OnceLock<Remover>,
}

impl Default for Leftovers {
    fn default() -> Self {
        Self::new(Note::Memory(false))
    }
}

impl Leftovers {
    fn new(note: Note) -> Self {
        Self {
            state: Mutex::new(State {
                note,
                expected: 0,
                names: Vec::new(),
                refused: false,
                tries: None,
            }),
            remover: OnceLock::new(),
        }
    }

    pub(crate) fn unavailable() -> Self {
        Self::new(Note::Unavailable)
    }

    /// The note lies in the same folder as the email rules at `rules`, which
    /// also share the format floor.
    pub(crate) fn beside(rules: &std::path::Path, floor: FormatFloor) -> Self {
        Self::new(Note::File {
            path: rules.with_file_name(FILE),
            floor,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Each change is complete before the next one can panic.
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Without a remover this program never sends Mail an event.
    pub(crate) fn connect(&self, remover: Remover) {
        let _ = self.remover.set(remover);
    }

    /// Whether a temporary signature may be in Mail.
    pub(crate) fn may_exist(&self) -> bool {
        self.state().note.exists()
    }

    /// Write the note for a call that is going to make a signature. Until the
    /// returned value is dropped, nothing removes it. An error means that the
    /// note may be lost in a crash, and the call must make nothing in Mail.
    pub(crate) fn expect(self: &Arc<Self>) -> io::Result<Expected> {
        let mut state = self.state();
        state.note.write()?;
        state.expected += 1;
        state.refused = false;
        Ok(Expected(Arc::clone(self)))
    }

    /// A signature with this name is about to be made.
    pub(crate) fn making(&self, name: &str) {
        self.state().names.push(name.to_owned());
    }

    /// Mail never got the event that makes the signature with this name.
    pub(crate) fn never_made(&self, name: &str) {
        self.state().names.retain(|other| other != name);
    }

    /// Take over what Mail names now: `left` are the temporary signatures among
    /// its names. Says whether the note is gone, which needs that there is none.
    pub(crate) fn confirm(&self, left: &[String]) -> bool {
        let mut state = self.state();
        state.names.retain(|name| left.contains(name));
        if left.is_empty() && state.expected == 0 && state.note.exists() {
            let _ = state.note.remove();
        }
        !state.note.exists()
    }

    /// Whether the signature with this name may still be in Mail.
    pub(crate) fn may_remain(&self, name: &str) -> bool {
        self.state().names.iter().any(|other| other == name)
    }

    /// Try once more now, without letting the caller wait. For the module's
    /// start and for a withdrawal of the person's permission.
    pub(crate) fn try_now(self: &Arc<Self>) {
        if self.remover.get().is_some() {
            let this = Arc::clone(self);
            drop(tokio::task::spawn_blocking(move || this.attempt()));
        }
    }

    /// Try again some time after a call, if the note is still there. The tries
    /// of an earlier call end.
    pub(crate) fn try_later(self: &Arc<Self>) {
        let mut state = self.state();
        if self.remover.get().is_none() || !state.note.exists() {
            return;
        }
        let this = Arc::clone(self);
        let ended = Instant::now();
        let tries = tokio::spawn(async move {
            for after in TRIES {
                tokio::time::sleep_until(ended + after).await;
                let this = Arc::clone(&this);
                if let Ok(true) | Err(_) = tokio::task::spawn_blocking(move || this.attempt()).await
                {
                    return;
                }
            }
        });
        if let Some(earlier) = state.tries.replace(tries.abort_handle()) {
            earlier.abort();
        }
    }

    /// One try. Returns whether another one would be of no use.
    fn attempt(&self) -> bool {
        let Some(remover) = self.remover.get() else {
            return true;
        };
        {
            let state = self.state();
            if state.refused || !state.note.exists() {
                return true;
            }
        }
        match remover(self) {
            Attempt::Removed => true,
            Attempt::Failed => false,
            Attempt::Refused => {
                self.state().refused = true;
                true
            }
        }
    }
}

/// Held by a call from before it makes anything in Mail until it can no longer
/// make a signature.
pub(crate) struct Expected(Arc<Leftovers>);

impl Drop for Expected {
    fn drop(&mut self) {
        self.0.state().expected -= 1;
    }
}
