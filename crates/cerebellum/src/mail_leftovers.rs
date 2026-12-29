//! Remembers that a temporary signature may be left in Apple Mail, and tries
//! again to remove it.
//!
//! The Mail commands put an email's text into the message as a signature in the
//! person's own list and delete it a moment later. If Mail quits or is too slow,
//! or this process ends in between, the text stays in that list. So a note on
//! disk says that this may have happened, from before the signature is made
//! until Mail was asked for its signatures and named none of ours. A call removes
//! only a note that it wrote itself, and only if Mail answered when it was asked
//! to make the signature. Mail has to name none twice before any other note
//! goes, without another call in between, and that is the watch's work.
//!
//! As long as the note exists and no call removes the text, a watch looks again
//! every two minutes. While Mail is closed that look sends Mail nothing. Without
//! a note there is no watch and no timer. `ck doctor` can also remove the note,
//! when the person says that no text is left.
//!
//! This file knows nothing about Mail's events. The Mail commands bring the
//! [`Remover`] that sends them.

use std::{
    fs, io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, OnceLock,
    },
    time::Duration,
};

use cerebellum_core::format_floor::{DurableFormat, FormatFloor};
use tokio::{task::AbortHandle, time::Instant};

use crate::health_sentences::Sentence;

pub(crate) const FORMAT: DurableFormat = DurableFormat::new("mail-temporary-signature", 1);
pub(crate) const FILE: &str = "mail-temporary-signature.json";

/// What health says to operators while a text may be left. The product owner hasn't
/// approved the wording yet.
pub(crate) const HEALTH_MESSAGE: &str =
    "An email's text may be left in Mail's signatures as \"Alfonso temporary text\".";

/// What it says instead when macOS refused the last try. The product
/// owner hasn't approved this wording either.
pub(crate) const HEALTH_WITHOUT_PERMISSION: &str =
    "An email's text may be left in Mail's signatures as \"Alfonso temporary text\", and Alfonso isn't allowed to control Mail, so it can't remove it. Allow that in System Settings → Privacy & Security → Automation, or delete the text in Mail's settings under Signatures.";

/// The first tries, counted from the end of a call, a start or a withdrawal.
/// Mail may only have been busy for a moment.
const SOON: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
];
/// The time between two later tries. They go on until the note is gone, because
/// the person may open Mail, or let this program control it, at any time.
const LATER: Duration = Duration::from_secs(2 * 60);
/// A Mail that has just started may answer before it has loaded its signatures,
/// so outside a call it has to name none twice, this long after each other.
const ASK_AGAIN: Duration = Duration::from_secs(5);

/// What came of one try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Attempt {
    /// The note is gone.
    Removed,
    /// Mail names no temporary signature now. The note stays until the same run of
    /// Mail was asked a second time, and no call had it make one in between.
    NamedNone(Makings),
    /// Mail doesn't run, was too slow, still names one, or macOS doesn't let
    /// this program control it.
    Failed,
}

/// One run of Mail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) pid: u32,
    /// The kernel's start time. A later process can get the same id.
    pub(crate) started: u64,
}

/// What a "none" from Mail holds for. Two of them count as one after the other only
/// if both are equal in this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Makings {
    /// How many signatures calls were about to have Mail make since the start. Mail
    /// may make the last one late, so a "none" from before it says nothing about it.
    made: u64,
    /// The Mail that answered. One that was started since then may not have loaded
    /// its signatures yet.
    mail: Run,
}

/// Deletes the temporary signatures of a running Mail. It blocks, never starts
/// Mail and never makes macOS ask the person for permission. It gets the makings
/// when Mail named none a few seconds ago, if it did. Only while they are still the
/// same may it call [`Leftovers::confirm`] for a Mail that names none.
pub(crate) type Remover = Arc<dyn Fn(&Leftovers, Option<Makings>) -> Attempt + Send + Sync>;

/// Whose text may still be in Mail when a call has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Remains {
    /// The text of this call.
    Own,
    /// Only the text of an earlier call.
    Earlier,
}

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
                cerebellum_core::file_replace::write_atomically(path, note.as_bytes())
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
                let _ = cerebellum_core::file_replace::sync_directory(
                    path.parent().expect("the note's folder"),
                );
            }
            Self::Unavailable => {}
        }
        Ok(())
    }
}

struct Name {
    name: String,
    /// The call that uses it hasn't ended, so it isn't left behind yet.
    in_use: bool,
    /// Mail didn't say whether it made it, and hasn't named it since. It can still
    /// make it, so an answer without this name doesn't mean that it is gone.
    may_come: bool,
}

struct State {
    note: Note,
    /// How many calls may still make a signature. The note stays for them,
    /// although Mail names none yet.
    expected: usize,
    /// See [`Makings`].
    made: u64,
    /// The names that this process used or that Mail named, and that Mail may
    /// still have.
    names: Vec<Name>,
    /// An earlier run of the module left the note, and Mail hasn't said since
    /// what it still has.
    unchecked: bool,
    /// One answer of Mail that names none isn't enough to remove the note. Either
    /// it was there before the calls that run now, and a Mail that has just
    /// started can name no signatures although it has some. Or Mail didn't
    /// answer in time when it was asked to make one, and can still make it. A
    /// call asks only once, so the watch, which asks twice, removes this note.
    ask_twice: bool,
    /// The task that tries again until the note is gone.
    watch: Option<AbortHandle>,
}

impl State {
    fn stop_watch(&mut self) {
        if let Some(watch) = self.watch.take() {
            watch.abort();
        }
    }
}

pub(crate) struct Leftovers {
    state: Mutex<State>,
    remover: OnceLock<Remover>,
    /// Whether there is a note that isn't only there for a call that still
    /// runs. The health report reads this, because it must not wait for a lock
    /// or for the disk.
    left_behind: AtomicBool,
    /// Whether macOS refused the last try, because this program may not control
    /// Mail. A closed Mail doesn't change this, because nothing was asked then.
    not_permitted: AtomicBool,
}

impl Default for Leftovers {
    fn default() -> Self {
        Self::new(Note::Memory(false))
    }
}

impl Leftovers {
    fn new(note: Note) -> Self {
        let exists = note.exists();
        Self {
            state: Mutex::new(State {
                note,
                expected: 0,
                made: 0,
                names: Vec::new(),
                unchecked: exists,
                ask_twice: exists,
                watch: None,
            }),
            remover: OnceLock::new(),
            left_behind: AtomicBool::new(exists),
            not_permitted: AtomicBool::new(false),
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

    /// Whether an email's text may be left in Mail and no running call will
    /// remove it.
    pub(crate) fn left_behind(&self) -> bool {
        self.left_behind.load(Ordering::Relaxed)
    }

    /// What health says about a text that is left, for operators and for the person, or
    /// `None` if none is.
    pub(crate) fn health_message(&self) -> Option<(&'static str, Sentence)> {
        self.left_behind()
            .then(|| match self.not_permitted.load(Ordering::Relaxed) {
                true => (
                    HEALTH_WITHOUT_PERMISSION,
                    Sentence::MailTextLeftWithoutPermission,
                ),
                false => (HEALTH_MESSAGE, Sentence::MailTextLeft),
            })
    }

    /// Whether macOS let this program ask Mail for its signatures.
    pub(crate) fn asked(&self, permitted: bool) {
        self.not_permitted.store(!permitted, Ordering::Relaxed);
    }

    /// Write the note for a call that is going to make a signature. Until the
    /// returned value is dropped, nothing here removes it. An error means that
    /// the note may be lost in a crash, and the call must make nothing in Mail.
    pub(crate) fn expect(self: &Arc<Self>) -> io::Result<Expected> {
        let mut state = self.state();
        // Without another call that expects one, a note is left from before.
        if state.expected == 0 {
            state.ask_twice = state.note.exists();
        }
        state.note.write()?;
        state.expected += 1;
        Ok(Expected(Arc::clone(self)))
    }

    /// A signature with this name is about to be made.
    pub(crate) fn making(&self, name: &str) {
        let mut state = self.state();
        state.made += 1;
        state.names.push(Name {
            name: name.to_owned(),
            in_use: true,
            may_come: false,
        });
    }

    /// The makings so far, for an answer of this Mail.
    pub(crate) fn makings(&self, mail: Run) -> Makings {
        let made = self.state().made;
        Makings { made, mail }
    }

    /// Mail never got the event that makes the signature with this name.
    pub(crate) fn never_made(&self, name: &str) {
        self.state().names.retain(|other| other.name != name);
    }

    /// Mail was asked to make this signature and didn't say whether it did. It can
    /// still do so after it has answered later questions.
    pub(crate) fn may_come_late(&self, name: &str) {
        let mut state = self.state();
        state.ask_twice = true;
        let made = state.names.iter_mut().find(|known| known.name == name);
        if let Some(made) = made {
            made.may_come = true;
        }
    }

    /// A call has asked Mail once: `left` are the temporary signatures among the
    /// names it answered with. If there is none, the call's own note goes, unless
    /// Mail has to be asked twice.
    pub(crate) fn named_in_call(&self, left: &[String]) {
        let mut state = self.state();
        self.take_over(&mut state, left);
        if !state.ask_twice {
            self.remove_note(&mut state, left);
        }
    }

    /// The same for a Mail that has named none twice, or that still names one.
    /// Says whether the note is gone.
    pub(crate) fn confirm(&self, left: &[String]) -> bool {
        let mut state = self.state();
        self.take_over(&mut state, left);
        self.remove_note(&mut state, left)
    }

    fn take_over(&self, state: &mut State, left: &[String]) {
        self.asked(true);
        state.unchecked = false;
        state
            .names
            .retain(|known| known.may_come || left.contains(&known.name));
        for name in left {
            match state.names.iter_mut().find(|known| known.name == *name) {
                Some(known) => known.may_come = false,
                None => state.names.push(Name {
                    name: name.clone(),
                    in_use: false,
                    may_come: false,
                }),
            }
        }
    }

    fn remove_note(&self, state: &mut State, left: &[String]) -> bool {
        if left.is_empty() && state.expected == 0 && state.note.exists() {
            let _ = state.note.remove();
        }
        let gone = !state.note.exists();
        if gone {
            self.nothing_left(state);
        }
        gone
    }

    fn nothing_left(&self, state: &mut State) {
        state.unchecked = false;
        state.ask_twice = false;
        state.names.retain(|known| known.in_use);
        self.asked(true);
        state.stop_watch();
        self.left_behind.store(false, Ordering::Relaxed);
    }

    /// A call has ended, and `name` is the signature it made, if it got that
    /// far. Says what may still be in Mail, and sees to it that it doesn't stay
    /// there.
    pub(crate) fn call_ended(self: &Arc<Self>, name: Option<&str>) -> Option<Remains> {
        let remains = {
            let mut state = self.state();
            let exists = state.note.exists();
            // The names in use belong to other calls, which remove them.
            let earlier =
                exists && (state.unchecked || state.names.iter().any(|known| !known.in_use));
            let own = state
                .names
                .iter_mut()
                .find(|known| Some(known.name.as_str()) == name);
            let remains = match own {
                Some(own) => {
                    own.in_use = false;
                    Some(Remains::Own)
                }
                None => earlier.then_some(Remains::Earlier),
            };
            if exists && (state.expected == 0 || remains.is_some()) {
                self.left_behind.store(true, Ordering::Relaxed);
            }
            remains
        };
        self.watch(false);
        remains
    }

    /// Try now and again later, without letting the caller wait. For the
    /// module's start and for a withdrawal of the person's permission.
    pub(crate) fn try_now(self: &Arc<Self>) {
        self.watch(true);
    }

    /// Try until the note is gone, if there is one. This replaces an earlier
    /// watch, whose next try may be two minutes away.
    fn watch(self: &Arc<Self>, now: bool) {
        let mut state = self.state();
        state.stop_watch();
        if self.remover.get().is_none() || !state.note.exists() {
            return;
        }
        let this = Arc::clone(self);
        let from = Instant::now();
        let watch = tokio::spawn(async move {
            if now && this.attempt().await {
                return;
            }
            for after in SOON {
                tokio::time::sleep_until(from + after).await;
                if this.attempt().await {
                    return;
                }
            }
            loop {
                tokio::time::sleep(LATER).await;
                if this.attempt().await {
                    return;
                }
            }
        });
        state.watch = Some(watch.abort_handle());
    }

    /// One try. Says whether the note is gone.
    async fn attempt(self: &Arc<Self>) -> bool {
        // A question that finds a text and deletes it isn't the second "none",
        // and neither is one after a call that had Mail make another text. So a
        // third question follows. More would not end if another device of the
        // person kept putting the text back.
        let mut named_none = None;
        for _ in 0..3 {
            if named_none.is_some() {
                // Calls can use Mail meanwhile: nothing is locked now.
                tokio::time::sleep(ASK_AGAIN).await;
            }
            let this = Arc::clone(self);
            let tried = tokio::task::spawn_blocking(move || this.ask_mail(named_none)).await;
            match tried {
                Ok(Attempt::Removed) => return true,
                Ok(Attempt::NamedNone(makings)) => named_none = Some(makings),
                Ok(Attempt::Failed) | Err(_) => return false,
            }
        }
        false
    }

    fn ask_mail(&self, named_none: Option<Makings>) -> Attempt {
        let Some(remover) = self.remover.get() else {
            return Attempt::Failed;
        };
        {
            let mut state = self.state();
            if !state.note.exists() {
                self.nothing_left(&mut state);
                return Attempt::Removed;
            }
        }
        remover(self, named_none)
    }

    /// Whether a watch, and so a timer, exists.
    #[cfg(test)]
    pub(crate) fn watches(&self) -> bool {
        let state = self.state();
        state
            .watch
            .as_ref()
            .is_some_and(|watch| !watch.is_finished())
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
