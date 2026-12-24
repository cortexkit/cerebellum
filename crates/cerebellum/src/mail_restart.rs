//! Restarts Apple Mail by ourselves when an email that the person allowed waits
//! for it and nobody is at the computer.
//!
//! Mail makes only so many messages for programs before it answers none any more
//! (see `mail_threads`). A restart gives them back, but it may never cost a
//! person their words: Mail is only asked to quit while it holds nothing
//! unsaved, never told to throw something away, and never ended by force.
//!
//! A closed Mail has to come back whatever becomes of the call that wanted it.
//! So a restart runs on a thread of its own, one at a time, and a file says from
//! before Mail is asked to quit until it is open again that this is owed. If the
//! module stops in between, its next start opens Mail.
//!
//! This file knows nothing about Mail's events. The Mail commands bring the
//! [`Mail`] that sends them.

mod store;
#[cfg(test)]
pub(crate) mod tests;

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard, OnceLock, TryLockError,
    },
    time::Duration,
};

use cerebellum_core::format_floor::FormatFloor;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::watch;

use crate::mail_threads::Threads;
use store::{Document, Duty, Storage};
pub(crate) use store::{FILE, FORMAT};

/// The outcome of a call whose time ended before Mail was back.
pub(crate) const RESTARTING: &str = "mail_restarting";
/// The outcome of a call when Mail was closed and couldn't be opened again.
pub(crate) const NOT_REOPENED: &str = "mail_not_reopened";

/// Nobody may have touched the computer for this long.
const NOBODY_THERE: Duration = Duration::from_secs(5 * 60);
/// How long a restart waits for Mail commands that are under way.
const OTHERS_LIMIT: Duration = Duration::from_secs(10);
/// Mail took 1 to 20 s to end.
const QUIT_LIMIT: Duration = Duration::from_secs(30);
/// Mail answered 1.2 to 1.5 s after it was opened.
const ANSWER_LIMIT: Duration = Duration::from_secs(20);
/// The longest that a call can have to wait for a restart.
pub(crate) const LONGEST: Duration = OTHERS_LIMIT
    .saturating_add(QUIT_LIMIT)
    .saturating_add(ANSWER_LIMIT);
/// Mail can still end after [`QUIT_LIMIT`], because nothing takes the quit event
/// back. For this long it is then opened again.
const LATE_QUIT: Duration = Duration::from_secs(2 * 60);
/// No second try after a failed one for this long.
const AFTER_A_FAILURE: Duration = Duration::from_secs(60 * 60);
/// The pauses between the tries to open a Mail that didn't open at once. After
/// the last one the next start of the module tries again.
const TRY_AGAIN: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(2 * 60),
    Duration::from_secs(5 * 60),
];
const BETWEEN_LOOKS: Duration = Duration::from_millis(100);

/// One run of Mail, and the app that it was started from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Process {
    pub(crate) pid: u32,
    /// The kernel's start time. A later process can get the same id.
    pub(crate) started: u64,
    pub(crate) app: PathBuf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Contents {
    pub(crate) windows: usize,
    /// Mail's main windows.
    pub(crate) viewers: usize,
    pub(crate) outbox: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Quit {
    /// Mail may have got the event. Whether it ends shows only its process.
    Asked,
    /// Mail said no, or never got the event.
    Refused,
}

/// The real Mail and the computer around it, or those of a test. Everything
/// here blocks. `None` always means that it couldn't be read.
pub(crate) trait Mail: Send + Sync {
    /// The lock that every Mail command holds while it makes a message.
    fn lock(&self) -> Arc<Mutex<()>>;
    /// The Mail that runs now. Its signature and that of its app were checked.
    fn running(&self) -> Option<Process>;
    fn threads(&self, mail: &Process) -> Option<Threads>;
    /// How long ago a person last used the computer.
    fn idle(&self) -> Option<Duration>;
    /// The process of the app in front.
    fn in_front(&self) -> Option<u32>;
    /// `None` also when Mail doesn't answer.
    fn contents(&self, mail: &Process) -> Option<Contents>;
    /// Ask this process, and no other, to quit. Never by force, and never with a
    /// word about unsaved text.
    fn quit(&self, mail: &Process) -> Quit;
    fn runs(&self, mail: &Process) -> bool;
    /// Check the signature of this app once more and open it without bringing it
    /// to the front.
    fn open(&self, app: &Path) -> bool;
    /// Whether the Mail that runs now names its accounts.
    fn answers(&self) -> bool;
    fn sleep(&self, time: Duration);
    /// Time since any fixed moment.
    fn clock(&self) -> Duration;
    fn wall_ms(&self) -> u64;
}

/// Writes one row. It blocks.
pub(crate) type Journal = Arc<dyn Fn(Value) + Send + Sync>;

/// Write the rows into the module's journal. They belong to no Fonso.
pub(crate) fn journal(
    browser: Arc<crate::browser::BrowserPlane>,
    runtime: tokio::runtime::Handle,
) -> Journal {
    use crate::journal::{JournalIdentity, SessionKind};

    Arc::new(move |detail| {
        let identity = JournalIdentity {
            principal: "reserved:cerebellum".into(),
            conversation_key: "mail_restart".into(),
            agent_project_id: "cerebellum".into(),
            session_kind: SessionKind::Primary,
            profile_uuid: None,
            profile_name: None,
            origin: Default::default(),
            witness: Default::default(),
        };
        // The restart itself doesn't depend on its row.
        let _ = runtime.block_on(crate::ability_use::commit_audit(&browser, identity, detail));
    })
}

/// Why Mail isn't restarted now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unmet {
    /// This program never got a [`Mail`], or no Mail is open.
    NoMail,
    /// The file couldn't be read or written.
    NoRecord,
    FailedLately,
    OthersUnderWay,
    NotAtTheLimit,
    PersonThere,
    MailInFront,
    NoAnswer,
    /// A window that isn't a main one, such as a message that the person writes.
    OtherWindow,
    MailInOutbox,
}

/// How a restart ended, for the calls that waited for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    Restarted,
    /// Mail wasn't asked to quit.
    NotAllowed,
    /// Mail is still open.
    NotQuit,
    /// Mail is open again, but doesn't answer yet.
    Slow,
    NotReopened,
}

/// The end of a restart that is under way.
pub(crate) struct Wait(watch::Receiver<Option<Ended>>);

impl Wait {
    pub(crate) async fn ended(mut self) -> Ended {
        match self.0.wait_for(Option::is_some).await {
            Ok(ended) => ended.unwrap_or(Ended::Slow),
            // The thread is gone and didn't say how far it came.
            Err(_) => Ended::Slow,
        }
    }
}

struct Connected {
    mail: Arc<dyn Mail>,
    journal: Journal,
}

struct State {
    storage: Storage,
    running: Option<watch::Receiver<Option<Ended>>>,
}

pub(crate) struct MailRestarts {
    state: Mutex<State>,
    connected: OnceLock<Connected>,
    /// How many runs of Mail this ended. A call that found its Mail before that
    /// has to look for the new one.
    ended_runs: AtomicU64,
    /// Calls that make, save or send a message now.
    under_way: AtomicUsize,
    #[cfg(feature = "desk-probe")]
    nobody_there_ms: AtomicU64,
}

impl Default for MailRestarts {
    fn default() -> Self {
        Self::new(Storage::Memory(Document::default()))
    }
}

/// Held by a call from before it makes a message until Mail has no more work
/// for it.
pub(crate) struct UnderWay(Arc<MailRestarts>);

impl Drop for UnderWay {
    fn drop(&mut self) {
        self.0.under_way.fetch_sub(1, Ordering::AcqRel);
    }
}

impl MailRestarts {
    fn new(storage: Storage) -> Self {
        Self {
            state: Mutex::new(State {
                storage,
                running: None,
            }),
            connected: OnceLock::new(),
            ended_runs: AtomicU64::new(0),
            under_way: AtomicUsize::new(0),
            #[cfg(feature = "desk-probe")]
            nobody_there_ms: AtomicU64::new(NOBODY_THERE.as_millis() as u64),
        }
    }

    pub(crate) fn unavailable() -> Self {
        Self::new(Storage::Unavailable)
    }

    /// The file lies in the same folder as the email rules at `rules`, which
    /// also share the format floor.
    pub(crate) fn beside(rules: &Path, floor: FormatFloor) -> Self {
        Self::new(Storage::File {
            path: rules.with_file_name(FILE),
            floor,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        // Each change is complete before the next one can panic.
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Without this, Mail is never restarted.
    pub(crate) fn connect(&self, mail: Arc<dyn Mail>, journal: Journal) {
        let _ = self.connected.set(Connected { mail, journal });
    }

    /// Let an attended program count less time as "nobody is there". The time
    /// since the last input can't be faked, and the person has to start the
    /// program.
    #[cfg(feature = "desk-probe")]
    pub(crate) fn shorten_for_attended_check(&self, nobody_there: Duration) {
        let time = nobody_there.min(NOBODY_THERE).as_millis() as u64;
        self.nobody_there_ms.store(time, Ordering::Relaxed);
    }

    fn nobody_there(&self) -> Duration {
        #[cfg(feature = "desk-probe")]
        return Duration::from_millis(self.nobody_there_ms.load(Ordering::Relaxed));
        #[cfg(not(feature = "desk-probe"))]
        NOBODY_THERE
    }

    pub(crate) fn ended_runs(&self) -> u64 {
        self.ended_runs.load(Ordering::Acquire)
    }

    /// Take this while holding [`Mail::lock`]: a restart holds that lock and
    /// then sees everything that is under way.
    pub(crate) fn under_way(self: &Arc<Self>) -> UnderWay {
        self.under_way.fetch_add(1, Ordering::AcqRel);
        UnderWay(Arc::clone(self))
    }

    /// The restart that is under way, if there is one.
    pub(crate) fn running(&self) -> Option<Wait> {
        self.state().running.clone().map(Wait)
    }

    /// Whether Mail could be restarted at this moment. It asks Mail, so it
    /// blocks. A restart checks everything again itself.
    pub(crate) fn possible(&self) -> Result<(), Unmet> {
        let Connected { mail, .. } = self.connected.get().ok_or(Unmet::NoMail)?;
        let lock = mail.lock();
        let _held = free(&lock).ok_or(Unmet::OthersUnderWay)?;
        if self.under_way.load(Ordering::Acquire) > 0 {
            return Err(Unmet::OthersUnderWay);
        }
        self.no_failure_lately(&**mail)?;
        let process = mail.running().ok_or(Unmet::NoMail)?;
        self.met(&**mail, &process)
    }

    fn no_failure_lately(&self, mail: &dyn Mail) -> Result<(), Unmet> {
        let document = self.state().storage.load().map_err(|_| Unmet::NoRecord)?;
        // Counted in both directions, so that a clock that was set back can't
        // forbid restarts for years.
        let lately = document.failed_at_ms.is_some_and(|failed| {
            mail.wall_ms().abs_diff(failed) < AFTER_A_FAILURE.as_millis() as u64
        });
        if lately {
            Err(Unmet::FailedLately)
        } else {
            Ok(())
        }
    }

    /// Everything that has to be true of the computer and of Mail. What a person
    /// can change in a moment is read last. It is also read first, so that Mail
    /// gets no event while somebody is there.
    fn met(&self, mail: &dyn Mail, process: &Process) -> Result<(), Unmet> {
        if !mail.threads(process).is_some_and(Threads::nearly_used_up) {
            return Err(Unmet::NotAtTheLimit);
        }
        self.nobody_uses_mail(mail, process)?;
        let contents = mail.contents(process).ok_or(Unmet::NoAnswer)?;
        if contents.windows != contents.viewers {
            return Err(Unmet::OtherWindow);
        }
        if contents.outbox != 0 {
            return Err(Unmet::MailInOutbox);
        }
        self.nobody_uses_mail(mail, process)
    }

    fn nobody_uses_mail(&self, mail: &dyn Mail, process: &Process) -> Result<(), Unmet> {
        if !mail.idle().is_some_and(|idle| idle >= self.nobody_there()) {
            return Err(Unmet::PersonThere);
        }
        if mail.in_front().is_none_or(|front| front == process.pid) {
            return Err(Unmet::MailInFront);
        }
        Ok(())
    }

    /// Restart Mail for a call that found its Mail when [`Self::ended_runs`] was
    /// `seen`, or join the restart that is under way.
    pub(crate) fn restart(self: &Arc<Self>, seen: u64) -> Wait {
        self.start(Some(seen), |this, connected| {
            this.restart_now(connected);
        })
    }

    /// Open Mail again if an earlier run of the module owes it.
    pub(crate) fn resume(self: &Arc<Self>) {
        let owed = self.state().storage.load();
        let Some(duty) = owed.ok().and_then(|document| document.open_again) else {
            return;
        };
        self.start(None, |this, connected| this.go_on(connected, duty));
    }

    fn start(
        self: &Arc<Self>,
        seen: Option<u64>,
        work: impl FnOnce(&Running, &Connected) + Send + 'static,
    ) -> Wait {
        let mut state = self.state();
        if let Some(running) = &state.running {
            return Wait(running.clone());
        }
        let (tell, ended) = watch::channel(None);
        if seen.is_some_and(|seen| seen != self.ended_runs()) {
            let _ = tell.send(Some(Ended::Restarted));
            return Wait(ended);
        }
        if self.connected.get().is_none() {
            let _ = tell.send(Some(Ended::NotAllowed));
            return Wait(ended);
        }
        state.running = Some(ended.clone());
        drop(state);
        let running = Running {
            restarts: Arc::clone(self),
            tell,
        };
        // Not a task of the runtime: its shutdown would wait for this, and the
        // next start of the module goes on with it anyway.
        let spawned = std::thread::Builder::new()
            .name("mail-restart".into())
            .spawn(crate::thread_entry::protect(move || {
                let connected = running.restarts.connected.get();
                work(
                    &running,
                    connected.expect("checked before the thread began"),
                );
            }));
        if spawned.is_err() {
            // The thread's work was dropped and with it `Running`, which has
            // told the calls that nothing is under way any more.
            let (tell, ended) = watch::channel(Some(Ended::NotAllowed));
            drop(tell);
            return Wait(ended);
        }
        Wait(ended)
    }
}

/// Whether no command holds this lock now.
fn free(lock: &Mutex<()>) -> Option<MutexGuard<'_, ()>> {
    match lock.try_lock() {
        Ok(held) => Some(held),
        // The lock guards no value.
        Err(TryLockError::Poisoned(held)) => Some(held.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

fn wait_until(mail: &dyn Mail, limit: Duration, done: impl Fn() -> bool) -> bool {
    let end = mail.clock() + limit;
    loop {
        if done() {
            return true;
        }
        if mail.clock() >= end {
            return false;
        }
        mail.sleep(BETWEEN_LOOKS);
    }
}

/// The restart that is under way. Dropping it lets the next one begin.
struct Running {
    restarts: Arc<MailRestarts>,
    tell: watch::Sender<Option<Ended>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.over();
    }
}

impl Running {
    fn over(&self) {
        let mut state = self.restarts.state();
        let own = |running: &watch::Receiver<_>| self.tell.subscribe().same_channel(running);
        if state.running.as_ref().is_some_and(own) {
            state.running = None;
        }
    }

    /// Tell the calls. Only the first end counts: what this thread still does
    /// comes too late for them, also for one that hasn't looked yet.
    fn end(&self, ended: Ended) {
        self.over();
        self.tell.send_if_modified(|told| {
            let first = told.is_none();
            if first {
                *told = Some(ended);
            }
            first
        });
    }

    fn save(&self, open_again: Option<Duty>, failed_at_ms: Option<u64>) -> std::io::Result<()> {
        let document = Document::new(open_again, failed_at_ms);
        self.restarts.state().storage.save(document)
    }

    fn restart_now(&self, connected: &Connected) {
        let mail = &*connected.mail;
        let lock = mail.lock();
        let asked = self.ask_to_quit(mail, &lock);
        match asked {
            Ok((held, duty, quit)) => self.after_quit(connected, held, duty, quit),
            Err(_) => self.end(Ended::NotAllowed),
        }
    }

    fn ask_to_quit<'a>(
        &self,
        mail: &dyn Mail,
        lock: &'a Mutex<()>,
    ) -> Result<(MutexGuard<'a, ()>, Duty, Quit), Unmet> {
        let restarts = &self.restarts;
        restarts.no_failure_lately(mail)?;
        let held = self
            .wait_for_others(mail, lock)
            .ok_or(Unmet::OthersUnderWay)?;
        let process = mail.running().ok_or(Unmet::NoMail)?;
        restarts.met(mail, &process)?;
        let duty = Duty {
            process,
            asked_at_ms: mail.wall_ms(),
        };
        // From here on the next start of the module would open Mail again.
        self.save(Some(duty.clone()), None)
            .map_err(|_| Unmet::NoRecord)?;
        // Once more, because the disk may have been slow. Nothing comes between
        // this and the event.
        if let Err(unmet) = restarts.met(mail, &duty.process) {
            let _ = self.save(None, None);
            return Err(unmet);
        }
        let quit = mail.quit(&duty.process);
        Ok((held, duty, quit))
    }

    /// The lock, once no command works in Mail. With the lock held none can
    /// begin.
    fn wait_for_others<'a>(
        &self,
        mail: &dyn Mail,
        lock: &'a Mutex<()>,
    ) -> Option<MutexGuard<'a, ()>> {
        let end = mail.clock() + OTHERS_LIMIT;
        loop {
            if let Some(held) = free(lock) {
                if self.restarts.under_way.load(Ordering::Acquire) == 0 {
                    return Some(held);
                }
            }
            if mail.clock() >= end {
                return None;
            }
            mail.sleep(BETWEEN_LOOKS);
        }
    }

    fn after_quit(&self, connected: &Connected, held: MutexGuard<'_, ()>, duty: Duty, quit: Quit) {
        let mail = &*connected.mail;
        let gone = || !mail.runs(&duty.process);
        let limit = match quit {
            Quit::Asked => QUIT_LIMIT,
            Quit::Refused => Duration::ZERO,
        };
        if wait_until(mail, limit, gone) {
            self.open_again(connected, Some(held), &duty, "restarted");
            return;
        }
        let failed_at = Some(mail.wall_ms());
        let still_owed = (quit == Quit::Asked).then(|| duty.clone());
        let _ = self.save(still_owed, failed_at);
        drop(held);
        self.end(Ended::NotQuit);
        if quit == Quit::Asked && wait_until(mail, LATE_QUIT, gone) {
            self.open_again(connected, None, &duty, "quit_late");
            return;
        }
        self.row(connected, &duty, "not_quit", None);
        let _ = self.save(None, failed_at);
    }

    /// What an earlier run of the module left. It may have stopped right before
    /// Mail got the event, so Mail can still be open.
    fn go_on(&self, connected: &Connected, duty: Duty) {
        let mail = &*connected.mail;
        let lock = mail.lock();
        let held = self.wait_for_others(mail, &lock);
        if wait_until(mail, QUIT_LIMIT, || !mail.runs(&duty.process)) {
            self.open_again(connected, held, &duty, "module_stopped");
            return;
        }
        self.row(connected, &duty, "not_quit", None);
        let _ = self.save(None, None);
        drop(held);
        self.end(Ended::NotQuit);
    }

    /// Mail is closed. `outcome` is what the journal says if it opens again.
    fn open_again(
        &self,
        connected: &Connected,
        held: Option<MutexGuard<'_, ()>>,
        duty: &Duty,
        outcome: &str,
    ) {
        let mail = &*connected.mail;
        self.restarts.ended_runs.fetch_add(1, Ordering::AcqRel);
        // The person or macOS may have opened it meanwhile.
        let open = || mail.running().is_some() || mail.open(&duty.process.app);
        let away = || Some(mail.wall_ms().saturating_sub(duty.asked_at_ms));
        if open() {
            let away = away();
            if wait_until(mail, ANSWER_LIMIT, || mail.answers()) {
                self.row(connected, duty, outcome, away);
                let _ = self.save(None, None);
                drop(held);
                self.end(Ended::Restarted);
            } else {
                self.row(connected, duty, "no_answer", away);
                let _ = self.save(None, Some(mail.wall_ms()));
                drop(held);
                self.end(Ended::Slow);
            }
            return;
        }
        let _ = self.save(Some(duty.clone()), Some(mail.wall_ms()));
        drop(held);
        self.end(Ended::NotReopened);
        for pause in TRY_AGAIN {
            mail.sleep(pause);
            if open() {
                self.row(connected, duty, "reopened_late", away());
                let _ = self.save(None, Some(mail.wall_ms()));
                return;
            }
        }
        self.row(connected, duty, "not_reopened", None);
    }

    /// The one row of a restart. It names nobody and nothing of an email.
    fn row(&self, connected: &Connected, duty: &Duty, outcome: &str, away_ms: Option<u64>) {
        (connected.journal)(json!({
            "event": "mail_restart",
            "reason": "limit_of_program_messages",
            "asked_at_ms": duty.asked_at_ms,
            "outcome": outcome,
            "away_ms": away_ms,
        }));
    }
}
