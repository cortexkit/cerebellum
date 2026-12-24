use super::*;
use std::sync::atomic::AtomicBool;

use cerebellum_core::format_floor::FORMAT_FLOOR_FILE;
use cortexkit_test_support::ScratchDir;

pub(crate) const APP: &str = "/System/Applications/Mail.app";
const MAIL: u32 = 172;
const OTHER_APP: u32 = 90;

/// What Mail does with the quit event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum OnQuit {
    EndsAfter(Duration),
    /// Mail asks the person something, says no, and ends when they have answered.
    /// `None` if they never do.
    Refuses(Option<Duration>),
    Stays,
    NotSent,
}

/// What can be seen of the computer. The defaults allow a restart.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub(crate) process: Option<Process>,
    pub(crate) blocked: Option<u32>,
    pub(crate) idle: Option<Duration>,
    pub(crate) in_front: Option<u32>,
    pub(crate) contents: Option<Contents>,
    pub(crate) on_quit: OnQuit,
    /// How many tries to open Mail fail.
    pub(crate) opens_fail: usize,
    /// How long the opened Mail needs until it answers.
    pub(crate) silent_for: Duration,
    ends_at: Option<Duration>,
    answers_at: Duration,
}

impl Default for Seen {
    fn default() -> Self {
        Self {
            process: Some(Process {
                pid: MAIL,
                started: 1,
                app: APP.into(),
            }),
            blocked: Some(48),
            idle: Some(NOBODY_THERE),
            in_front: Some(OTHER_APP),
            contents: windows(&[4], &[4], 0),
            on_quit: OnQuit::EndsAfter(Duration::from_secs(13)),
            opens_fail: 0,
            silent_for: Duration::from_millis(1_500),
            ends_at: None,
            answers_at: Duration::ZERO,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    AskedContents,
    AskedToQuit,
    Ended,
    Opened,
    DidNotOpen,
}

type OnAct = Box<dyn Fn(Act, &mut Seen) + Send + Sync>;
type OnSleep = Box<dyn Fn(Duration) + Send + Sync>;

/// A computer with a clock that only sleeping moves.
#[derive(Default)]
pub(crate) struct Desk {
    seen: Mutex<Seen>,
    lock: Arc<Mutex<()>>,
    clock: Mutex<Duration>,
    acts: Mutex<Vec<Act>>,
    opened: Mutex<Vec<PathBuf>>,
    on_act: Option<OnAct>,
    /// How far the person has set the computer's clock back.
    set_back: Mutex<Duration>,
    /// Sleeping takes no time.
    stands_still: Mutex<bool>,
    /// Gets the time after each sleep.
    on_sleep: Mutex<Option<OnSleep>>,
    pub(crate) rows: Arc<Mutex<Vec<Value>>>,
}

impl Desk {
    pub(crate) fn new(change: impl FnOnce(&mut Seen)) -> Self {
        let desk = Self::default();
        desk.change(change);
        desk
    }

    pub(crate) fn with(
        mut self,
        lock: Arc<Mutex<()>>,
        on_act: impl Fn(Act, &mut Seen) + Send + Sync + 'static,
    ) -> Self {
        self.lock = lock;
        self.on_act = Some(Box::new(on_act));
        self
    }

    pub(crate) fn change(&self, change: impl FnOnce(&mut Seen)) {
        change(&mut self.seen.lock().unwrap());
    }

    pub(crate) fn acts(&self) -> Vec<Act> {
        self.acts.lock().unwrap().clone()
    }

    pub(crate) fn asked_to_quit(&self) -> usize {
        let acts = self.acts();
        acts.iter().filter(|act| **act == Act::AskedToQuit).count()
    }

    fn act(&self, act: Act, seen: &mut Seen) {
        self.acts.lock().unwrap().push(act);
        if let Some(on_act) = &self.on_act {
            on_act(act, seen);
        }
    }

    fn pass(&self, time: Duration) {
        *self.clock.lock().unwrap() += time;
    }

    /// Mail as it is now: one that was asked to quit ends when its time is over.
    fn seen(&self) -> MutexGuard<'_, Seen> {
        let mut seen = self.seen.lock().unwrap();
        if seen.ends_at.is_some_and(|end| self.clock() >= end) {
            seen.ends_at = None;
            seen.process = None;
            self.act(Act::Ended, &mut seen);
        }
        seen
    }

    pub(crate) fn connect(self: &Arc<Self>, restarts: &MailRestarts) {
        let rows = Arc::clone(&self.rows);
        let journal = Arc::new(move |row| rows.lock().unwrap().push(row));
        restarts.connect(Arc::<Self>::clone(self), journal);
    }

    fn row(&self) -> Value {
        let rows = self.rows.lock().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows[0].clone()
    }
}

impl Mail for Desk {
    fn lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.lock)
    }

    fn running(&self) -> Option<Process> {
        self.seen().process.clone()
    }

    fn threads(&self, mail: &Process) -> Option<Threads> {
        let seen = self.seen();
        assert_eq!(seen.process.as_ref(), Some(mail));
        seen.blocked.map(|blocked| Threads { blocked, state: 0 })
    }

    fn idle(&self) -> Option<Duration> {
        self.seen().idle
    }

    fn in_front(&self) -> Option<u32> {
        self.seen().in_front
    }

    fn contents(&self, mail: &Process) -> Option<Contents> {
        let mut seen = self.seen();
        assert_eq!(seen.process.as_ref(), Some(mail));
        self.act(Act::AskedContents, &mut seen);
        seen.contents.clone()
    }

    fn quit(&self, mail: &Process) -> Quit {
        let mut seen = self.seen();
        assert_eq!(seen.process.as_ref(), Some(mail));
        self.act(Act::AskedToQuit, &mut seen);
        match seen.on_quit {
            OnQuit::EndsAfter(time) => {
                seen.ends_at = Some(self.clock() + time);
                Quit::Asked
            }
            OnQuit::Refuses(until) => {
                seen.ends_at = until.map(|until| self.clock() + until);
                Quit::Declined
            }
            OnQuit::Stays => Quit::Asked,
            OnQuit::NotSent => Quit::NotSent,
        }
    }

    fn runs(&self, mail: &Process) -> bool {
        self.seen().process.as_ref() == Some(mail)
    }

    fn open(&self, app: &Path) -> bool {
        self.opened.lock().unwrap().push(app.to_owned());
        let mut seen = self.seen();
        if seen.opens_fail > 0 {
            seen.opens_fail -= 1;
            self.act(Act::DidNotOpen, &mut seen);
            return false;
        }
        seen.process = Some(Process {
            pid: MAIL + 1,
            started: 2,
            app: app.to_owned(),
        });
        seen.blocked = Some(0);
        seen.answers_at = self.clock() + seen.silent_for;
        self.act(Act::Opened, &mut seen);
        true
    }

    fn answers(&self) -> bool {
        self.clock() >= self.seen().answers_at
    }

    fn sleep(&self, time: Duration) {
        if !*self.stands_still.lock().unwrap() {
            self.pass(time);
        }
        if let Some(on_sleep) = &*self.on_sleep.lock().unwrap() {
            on_sleep(self.clock());
        }
        std::thread::yield_now();
    }

    fn clock(&self) -> Duration {
        *self.clock.lock().unwrap()
    }

    fn wall_ms(&self) -> u64 {
        let set_back = *self.set_back.lock().unwrap();
        1_800_000_000_000 + self.clock().as_millis() as u64 - set_back.as_millis() as u64
    }
}

fn rig(change: impl FnOnce(&mut Seen)) -> (Arc<Desk>, Arc<MailRestarts>) {
    connected(Desk::new(change), MailRestarts::default())
}

fn connected(desk: Desk, restarts: MailRestarts) -> (Arc<Desk>, Arc<MailRestarts>) {
    let (desk, restarts) = (Arc::new(desk), Arc::new(restarts));
    desk.connect(&restarts);
    (desk, restarts)
}

/// For an email that is still wanted.
pub(crate) async fn wanted(wait: Wait) -> Ended {
    let asked = wait.unless(|| async { Ok::<_, ()>(()) });
    asked.await.expect("it is wanted")
}

async fn restart(restarts: &Arc<MailRestarts>) -> Ended {
    wanted(restarts.restart(restarts.ended_runs())).await
}

/// The thread of the restart has done everything, also what no call waits for.
async fn over(restarts: &Arc<MailRestarts>) {
    tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        while Arc::strong_count(restarts) > 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

struct Disk(ScratchDir);

impl Disk {
    fn new() -> Self {
        Self(ScratchDir::new("mail-restart"))
    }

    /// As the module opens it at its start.
    fn open(&self) -> MailRestarts {
        MailRestarts::beside(
            &self.0.join("email-rules.json"),
            FormatFloor::at(self.0.join(FORMAT_FLOOR_FILE)),
        )
    }

    fn file(&self) -> PathBuf {
        self.0.join(FILE)
    }

    fn owed(&self) -> bool {
        let saved = std::fs::read(self.file()).unwrap();
        !serde_json::from_slice::<Value>(&saved).unwrap()["open_again"].is_null()
    }

    /// The module stops when `at` happens for the `nth` time, and `later` it
    /// starts again. What runs on until then changes only the copy of its file.
    async fn stopped_at(&self, at: Act, nth: usize, change: impl FnOnce(&mut Seen)) -> Arc<Desk> {
        let (from, to) = (self.file(), self.0.join("when-it-stopped"));
        let (copy, times) = (to.clone(), AtomicUsize::new(0));
        let desk = Desk::new(change).with(Arc::default(), move |act, _| {
            if act == at && times.fetch_add(1, Ordering::SeqCst) + 1 == nth {
                std::fs::copy(&from, &copy).expect("saved before that");
            }
        });
        let (desk, restarts) = connected(desk, self.open());
        restart(&restarts).await;
        over(&restarts).await;
        std::fs::copy(&to, self.file()).unwrap();
        desk
    }

    /// A new start of the module after `later`, counted from when Mail was asked
    /// to quit.
    async fn starts_again(
        &self,
        later: Duration,
        change: impl FnOnce(&mut Seen),
    ) -> (Arc<Desk>, Arc<MailRestarts>) {
        let desk = Desk::new(change);
        desk.pass(later);
        let (desk, next) = connected(desk, self.open());
        next.resume();
        over(&next).await;
        (desk, next)
    }
}

const SECOND: Duration = Duration::from_secs(1);

fn another_run() -> Option<Process> {
    Some(Process {
        pid: 7,
        started: 9,
        app: APP.into(),
    })
}

#[tokio::test]
async fn nobody_there_and_nothing_open_restarts_mail_once_and_says_so_in_one_row() {
    let (desk, restarts) = rig(|_| {});
    assert_eq!(restarts.possible(), Ok(()));
    assert_eq!(restart(&restarts).await, Ended::Restarted);
    over(&restarts).await;
    assert_eq!(
        desk.acts().split_off(1),
        [
            Act::AskedContents,
            Act::AskedContents,
            Act::AskedToQuit,
            Act::Ended,
            Act::Opened,
        ]
    );
    assert_eq!(*desk.opened.lock().unwrap(), [Path::new(APP)]);
    assert_eq!(
        desk.row(),
        json!({
            "event": "mail_restart", "reason": "limit_of_program_messages",
            "asked_at_ms": 1_800_000_000_000_u64, "outcome": "restarted", "away_ms": 13_000,
        })
    );
    // A call that found the old Mail has a new one now.
    assert_eq!(wanted(restarts.restart(0)).await, Ended::Restarted);
    assert_eq!(desk.asked_to_quit(), 1);
    desk.pass(BETWEEN_RESTARTS);
    // The new Mail has made no message, so there is no reason to end it.
    assert_eq!(restart(&restarts).await, Ended::NotAllowed);
}

type Change = fn(&mut Seen);

/// The ids of all windows and of the main ones.
fn windows(windows: &[i32], main: &[i32], outbox: usize) -> Option<Contents> {
    Some(Contents {
        windows: Some(windows.into()),
        viewer_windows: Some(main.into()),
        window_count: windows.len(),
        outbox,
    })
}

#[tokio::test]
async fn each_condition_alone_keeps_mail_open() {
    let conditions: [(Change, Unmet); 11] = [
        (|seen| seen.process = None, Unmet::NoMail),
        (|seen| seen.blocked = Some(47), Unmet::NotAtTheLimit),
        (|seen| seen.blocked = None, Unmet::NotAtTheLimit),
        (|seen| seen.contents = None, Unmet::NoAnswer),
        (
            |seen| seen.idle = Some(NOBODY_THERE - Duration::from_millis(1)),
            Unmet::PersonThere,
        ),
        (|seen| seen.idle = None, Unmet::PersonThere),
        (|seen| seen.in_front = Some(MAIL), Unmet::MailInFront),
        (|seen| seen.in_front = None, Unmet::MailInFront),
        (
            |seen| seen.contents = windows(&[4, 7], &[4], 0),
            Unmet::OtherWindow,
        ),
        (
            |seen| seen.contents = windows(&[4], &[4], 1),
            Unmet::MailInOutbox,
        ),
        (
            |seen| seen.contents = windows(&[4, 5, 6], &[6, 5, 4], 9),
            Unmet::MailInOutbox,
        ),
    ];
    for (change, unmet) in conditions {
        let (desk, restarts) = rig(change);
        assert_eq!(restarts.possible(), Err(unmet));
        assert_eq!(restart(&restarts).await, Ended::NotAllowed, "{unmet:?}");
        over(&restarts).await;
        assert_eq!(desk.asked_to_quit(), 0, "{unmet:?}");
        assert!(desk.rows.lock().unwrap().is_empty());
        if unmet == Unmet::PersonThere || unmet == Unmet::MailInFront {
            assert_eq!(desk.acts(), [], "Mail gets no event");
        }
    }
}

#[test]
fn only_windows_that_are_known_to_be_main_ones_let_mail_close() {
    let contents = |windows: Option<&[i32]>, main: Option<&[i32]>, window_count| Contents {
        windows: windows.map(<[_]>::to_vec),
        viewer_windows: main.map(<[_]>::to_vec),
        window_count,
        outbox: 0,
    };
    let none: &[i32] = &[];
    for closes in [
        contents(Some(&[4]), Some(&[4]), 1),
        contents(Some(&[4, 5]), Some(&[5, 4]), 2),
        // Mail still counts a main window that was closed.
        contents(Some(&[4]), Some(&[4, 5]), 1),
        // Mail without any window, with and without its error for that.
        contents(Some(none), Some(none), 0),
        contents(None, None, 0),
    ] {
        assert!(closes.only_main_windows(), "{closes:?}");
    }
    for stays in [
        // A message in place of the main window that was closed: one and one.
        contents(Some(&[7]), Some(&[4]), 1),
        contents(Some(&[4, 7]), Some(&[4, 5]), 2),
        // Mail can't find its windows, but counts one.
        contents(None, None, 1),
        contents(None, Some(&[4]), 1),
        contents(Some(none), Some(&[4]), 1),
        // It can't find the main ones.
        contents(Some(&[4]), None, 1),
        // A window opened or closed between the questions.
        contents(Some(&[4]), Some(&[4]), 2),
        contents(Some(&[4]), Some(&[4]), 0),
    ] {
        assert!(!stays.only_main_windows(), "{stays:?}");
    }
}

/// The first look isn't the one that counts: what changes until right before the
/// event keeps Mail open, too.
#[tokio::test]
async fn a_condition_that_ends_during_the_last_look_keeps_mail_open() {
    let changes: [Change; 4] = [
        // A person moves the mouse, or opens Mail, while Mail answers.
        |seen| seen.idle = Some(Duration::ZERO),
        |seen| seen.in_front = Some(MAIL),
        |seen| seen.contents = windows(&[4, 7], &[4], 0),
        |seen| seen.contents = windows(&[4], &[4], 1),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let looks = AtomicUsize::new(0);
        let desk = Desk::new(|_| {}).with(Arc::default(), move |act, seen| {
            if act == Act::AskedContents && looks.fetch_add(1, Ordering::SeqCst) == 1 {
                change(seen);
            }
        });
        let disk = Disk::new();
        let (desk, restarts) = connected(desk, disk.open());
        assert_eq!(restart(&restarts).await, Ended::NotAllowed, "{index}");
        assert_eq!(desk.acts(), [Act::AskedContents; 2]);
        // Mail never closed, so nothing is owed.
        assert!(!disk.owed());
    }
}

#[tokio::test]
async fn a_command_under_way_is_waited_for_and_then_keeps_mail_open() {
    let (desk, restarts) = rig(|_| {});
    let under_way = restarts.under_way();
    assert_eq!(restarts.possible(), Err(Unmet::OthersUnderWay));
    assert_eq!(restart(&restarts).await, Ended::NotAllowed);
    assert!(desk.clock() >= OTHERS_LIMIT);
    drop(under_way);

    // The same for a command that has the lock, on its own thread.
    let lock = Arc::clone(&desk.lock);
    let (has_it, wait_for_it) = std::sync::mpsc::channel();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let command = std::thread::spawn(move || {
        let _held = lock.lock().unwrap();
        has_it.send(()).unwrap();
        let _ = released.recv();
    });
    wait_for_it.recv().unwrap();
    assert_eq!(restarts.possible(), Err(Unmet::OthersUnderWay));
    assert_eq!(restart(&restarts).await, Ended::NotAllowed);
    drop(release);
    command.join().unwrap();
    assert_eq!(desk.acts(), []);
    assert_eq!(restart(&restarts).await, Ended::Restarted);
}

#[tokio::test]
async fn no_command_can_begin_while_mail_restarts() {
    let lock = Arc::<Mutex<()>>::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (free, looks) = (Arc::clone(&lock), Arc::clone(&seen));
    let desk = Desk::new(|_| {}).with(lock, move |act, _| {
        looks.lock().unwrap().push((act, free.try_lock().is_ok()));
    });
    let (_desk, restarts) = connected(desk, MailRestarts::default());
    assert_eq!(restart(&restarts).await, Ended::Restarted);
    let seen = seen.lock().unwrap();
    assert!(seen.iter().all(|(_, free)| !free), "{seen:?}");
}

/// The call can have been cancelled or its permission taken back while other
/// commands were waited for.
#[tokio::test]
async fn an_email_that_is_no_longer_wanted_leaves_mail_open() {
    let disk = Disk::new();
    let (desk, restarts) = connected(Desk::default(), disk.open());
    let refused = restarts.restart(0).unless(|| async { Err("withdrawn") });
    assert_eq!(refused.await, Err("withdrawn"));
    over(&restarts).await;
    // A call that has ended doesn't answer at all, and one that only joined
    // isn't asked.
    drop(restarts.restart(0));
    over(&restarts).await;
    assert_eq!(restarts.restart(0).ended().await, Ended::NotAllowed);
    over(&restarts).await;
    assert_eq!(desk.asked_to_quit(), 0);
    assert!(!disk.owed());
    assert!(desk.rows.lock().unwrap().is_empty());
    // Nothing was tried, so the hour hasn't begun.
    assert_eq!(restart(&restarts).await, Ended::Restarted);
}

/// The question is the last thing before the event but for one more look at the
/// person.
#[tokio::test]
async fn somebody_who_comes_during_the_question_keeps_mail_open() {
    let (desk, restarts) = rig(|_| {});
    let wait = restarts.restart(0).unless(|| async {
        assert_eq!(desk.acts(), [Act::AskedContents; 2]);
        desk.change(|seen| seen.idle = Some(Duration::ZERO));
        Ok::<_, ()>(())
    });
    assert_eq!(wait.await, Ok(Ended::NotAllowed));
    assert_eq!(desk.asked_to_quit(), 0);
}

/// One email isn't wanted any more, but the one that joined the restart is.
#[tokio::test]
async fn one_wanted_email_is_enough() {
    let (hold, held) = std::sync::mpsc::channel::<()>();
    let (desk, restarts) = rig(|_| {});
    let lock = Arc::clone(&desk.lock);
    let (has_it, wait_for_it) = std::sync::mpsc::channel();
    let command = std::thread::spawn(move || {
        let _held = lock.lock().unwrap();
        has_it.send(()).unwrap();
        let _ = held.recv();
    });
    wait_for_it.recv().unwrap();
    // The simulated time doesn't wait for this test, so the lock is free before
    // the limit only if the clock stands still.
    *desk.stands_still.lock().unwrap() = true;
    let first = restarts.restart(0);
    let second = restarts.restart(0);
    drop(hold);
    command.join().unwrap();
    *desk.stands_still.lock().unwrap() = false;
    let first = first.unless(|| async { Err("withdrawn") });
    let (first, second) = tokio::join!(first, wanted(second));
    assert_eq!((first, second), (Err("withdrawn"), Ended::Restarted));
    assert_eq!(desk.asked_to_quit(), 1);
}

#[tokio::test]
async fn mail_is_asked_to_quit_at_most_once_an_hour_whatever_came_of_it() {
    for (on_quit, ended) in [
        (Seen::default().on_quit, Ended::Restarted),
        (OnQuit::Refuses(None), Ended::NotQuit),
        (OnQuit::Stays, Ended::NotQuit),
        (OnQuit::NotSent, Ended::NotQuit),
    ] {
        let disk = Disk::new();
        let desk = Desk::new(|seen| seen.on_quit = on_quit);
        let (desk, restarts) = connected(desk, disk.open());
        assert_eq!(restart(&restarts).await, ended);
        over(&restarts).await;
        assert!(!disk.owed(), "{on_quit:?}");
        // Mail is at its limit again, or still.
        desk.change(|seen| {
            seen.on_quit = Seen::default().on_quit;
            seen.blocked = Some(48);
        });

        // Also after the module was started again.
        let restarts = Arc::new(disk.open());
        desk.connect(&restarts);
        desk.pass(BETWEEN_RESTARTS - SECOND - desk.clock());
        assert_eq!(restarts.possible(), Err(Unmet::AskedLately), "{on_quit:?}");
        assert_eq!(restart(&restarts).await, Ended::NotAllowed);
        assert_eq!(desk.asked_to_quit(), 1);
        desk.pass(SECOND);
        assert_eq!(restarts.possible(), Ok(()));
        assert_eq!(restart(&restarts).await, Ended::Restarted);
    }
}

#[tokio::test]
async fn a_clock_that_was_set_back_far_does_not_forbid_restarts() {
    let (desk, restarts) = rig(|seen| seen.on_quit = OnQuit::NotSent);
    assert_eq!(restart(&restarts).await, Ended::NotQuit);
    over(&restarts).await;
    *desk.set_back.lock().unwrap() = BETWEEN_RESTARTS / 2;
    assert_eq!(restarts.possible(), Err(Unmet::AskedLately));
    *desk.set_back.lock().unwrap() = BETWEEN_RESTARTS * 24 * 365;
    assert_eq!(restarts.possible(), Ok(()));
}

#[tokio::test]
async fn a_mail_that_ends_too_late_is_opened_again_all_the_same() {
    let after = |seconds| OnQuit::EndsAfter(Duration::from_secs(seconds));
    let refuses = |seconds| OnQuit::Refuses(Some(Duration::from_secs(seconds)));
    for (on_quit, ended, outcome) in [
        (after(29), Ended::Restarted, "restarted"),
        (after(31), Ended::NotQuit, "quit_late"),
        (after(151), Ended::NotQuit, "quit_late"),
        (after(625), Ended::NotQuit, "quit_late"),
        // The person comes back and answers Mail's question.
        (refuses(1), Ended::NotQuit, "quit_late"),
        (refuses(595), Ended::NotQuit, "quit_late"),
    ] {
        let (desk, restarts) = rig(|seen| seen.on_quit = on_quit);
        let mut wait = restarts.restart(0);
        let question = wait.questions.as_mut().unwrap().recv().await;
        question.unwrap().send(true).unwrap();
        // This call looks only when the thread has opened Mail again, too. What
        // it is told must still be how the restart ended for the calls.
        over(&restarts).await;
        assert_eq!(wait.ended().await, ended, "{on_quit:?}");
        assert_eq!(desk.row()["outcome"], outcome, "{on_quit:?}");
        assert_eq!(desk.acts().last(), Some(&Act::Opened));
        assert_eq!(restarts.ended_runs(), 1);
    }
    for on_quit in [
        after(640),
        refuses(610),
        OnQuit::Refuses(None),
        OnQuit::Stays,
        OnQuit::NotSent,
    ] {
        let (desk, restarts) = rig(|seen| seen.on_quit = on_quit);
        assert_eq!(restart(&restarts).await, Ended::NotQuit);
        over(&restarts).await;
        assert_eq!(desk.row()["outcome"], "not_quit", "{on_quit:?}");
        assert_eq!(desk.asked_to_quit(), 1);
        assert_eq!(*desk.opened.lock().unwrap(), Vec::<PathBuf>::new());
    }
}

/// A Mail that never got the event isn't watched: if the person closes it, they
/// want it closed.
#[tokio::test]
async fn a_mail_that_was_never_asked_may_be_closed_by_the_person() {
    let (desk, restarts) = rig(|seen| seen.on_quit = OnQuit::NotSent);
    assert_eq!(restart(&restarts).await, Ended::NotQuit);
    over(&restarts).await;
    assert_eq!(desk.clock(), Duration::ZERO);
}

#[tokio::test]
async fn a_mail_that_does_not_open_is_tried_again_and_stays_owed() {
    let disk = Disk::new();
    let (desk, restarts) = connected(Desk::new(|seen| seen.opens_fail = 2), disk.open());
    assert_eq!(restart(&restarts).await, Ended::NotReopened);
    over(&restarts).await;
    assert_eq!(desk.row()["outcome"], "reopened_late");
    assert!(!disk.owed());

    let disk = Disk::new();
    let desk = disk
        .stopped_at(Act::DidNotOpen, 5, |seen| seen.opens_fail = 5)
        .await;
    assert_eq!(desk.row()["outcome"], "not_reopened");
    assert!(disk.owed());
    let (desk, _) = disk
        .starts_again(OWED_FOR / 2, |seen| seen.process = None)
        .await;
    assert_eq!(desk.acts(), [Act::Opened]);
    assert_eq!(desk.row()["outcome"], "module_stopped");
    assert!(!disk.owed());
}

/// The person opens Mail and closes it again. It stays closed, also at the next
/// start of the module.
#[tokio::test]
async fn a_mail_that_somebody_else_has_opened_is_not_owed_any_more() {
    let disk = Disk::new();
    let desk = Arc::new(Desk::new(|seen| seen.opens_fail = 5));
    let person = Arc::downgrade(&desk);
    *desk.on_sleep.lock().unwrap() = Some(Box::new(move |clock| {
        if clock >= Duration::from_secs(2 * 60 * 60) {
            let desk = person.upgrade().unwrap();
            desk.change(|seen| seen.process = another_run());
        }
    }));
    let restarts = Arc::new(disk.open());
    desk.connect(&restarts);
    assert_eq!(restart(&restarts).await, Ended::NotReopened);
    over(&restarts).await;
    assert!(desk.clock() < Duration::from_secs(2 * 60 * 60 + 120));
    assert!(!disk.owed());
    assert_eq!(desk.row()["outcome"], "not_reopened");
    let (desk, _) = disk
        .starts_again(3 * BETWEEN_RESTARTS, |seen| seen.process = None)
        .await;
    assert_eq!(desk.acts(), []);
}

#[tokio::test]
async fn nobody_waits_for_a_closed_mail_after_a_day() {
    // While the module runs.
    let disk = Disk::new();
    let (desk, restarts) = connected(Desk::new(|seen| seen.opens_fail = 5), disk.open());
    assert_eq!(restart(&restarts).await, Ended::NotReopened);
    over(&restarts).await;
    assert!(!disk.owed());
    assert!(desk.clock() < OWED_FOR + 2 * BETWEEN_LOOKS_FOR_ANOTHER);

    // And at its next start, whether Mail was closed or never asked.
    for (process, outcome) in [
        (None, "not_reopened"),
        (Seen::default().process, "not_quit"),
    ] {
        let disk = Disk::new();
        disk.stopped_at(Act::AskedToQuit, 1, |_| {}).await;
        assert!(disk.owed());
        let (desk, _) = disk
            .starts_again(OWED_FOR, |seen| seen.process = process)
            .await;
        assert_eq!(desk.acts(), []);
        assert_eq!(*desk.opened.lock().unwrap(), Vec::<PathBuf>::new());
        assert_eq!(desk.row()["outcome"], outcome);
        assert!(!disk.owed());
    }
}

/// A row waits for the disk, and that can take long.
#[tokio::test]
async fn neither_the_calls_nor_the_commands_wait_for_the_journal() {
    let changes: [Change; 6] = [
        |_| {},
        |seen| seen.on_quit = OnQuit::EndsAfter(Duration::from_secs(60)),
        |seen| seen.on_quit = OnQuit::Refuses(None),
        |seen| seen.on_quit = OnQuit::NotSent,
        |seen| seen.opens_fail = 1,
        |seen| seen.silent_for = ANSWER_LIMIT * 2,
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let desk = Arc::new(Desk::new(change));
        let restarts = Arc::<MailRestarts>::default();
        let (written, writes) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let journal = Arc::new(move |_| {
            written.send(()).unwrap();
            let _ = gate.lock().unwrap().recv();
        });
        restarts.connect(Arc::<Desk>::clone(&desk), journal);
        let guard = crate::test_support::HANG_GUARD;
        let told = tokio::time::timeout(guard, restart(&restarts)).await;
        assert!(told.is_ok(), "{index}: the call waits for the row");
        writes.recv_timeout(guard).unwrap();
        assert!(restarts.running().is_none(), "{index}");
        assert!(desk.lock.try_lock().is_ok(), "{index}");
        drop(go);
    }
}

#[tokio::test]
async fn a_mail_that_is_open_but_silent_is_not_called_closed() {
    let (desk, restarts) = rig(|seen| seen.silent_for = ANSWER_LIMIT * 2);
    assert_eq!(restart(&restarts).await, Ended::Slow);
    over(&restarts).await;
    assert_eq!(desk.row()["outcome"], "no_answer");
    assert_eq!(desk.row()["away_ms"], 13_000);
}

/// The module stops right after the event: only the file knows what is owed. The
/// next start looks for what is left of the time.
#[tokio::test]
async fn the_next_start_of_the_module_opens_the_mail_that_it_closed() {
    // When Mail ends, and when the module starts again, both counted from the
    // event.
    for (ends, starts, opens) in [
        (0, 5, true),
        (20, 5, true),
        (40, 5, true),
        (300, 200, true),
        (620, 200, true),
        (640, 200, false),
        // The time is over at the start. A Mail that has ended is still opened.
        (900, 700, false),
        (690, 700, true),
    ] {
        let disk = Disk::new();
        disk.stopped_at(Act::AskedToQuit, 1, |_| {}).await;
        assert!(disk.owed());
        let ends = Duration::from_secs(ends);
        let (desk, next) = disk
            .starts_again(Duration::from_secs(starts), |seen| {
                seen.ends_at = Some(ends);
            })
            .await;
        assert!(!disk.owed());
        assert_eq!(desk.asked_to_quit(), 0);
        let opened = desk.opened.lock().unwrap().clone();
        if opens {
            assert_eq!(opened, [Path::new(APP)], "{ends:?} {starts}");
            assert_eq!(desk.row()["outcome"], "module_stopped");
        } else {
            // It was never asked, or it said no.
            assert_eq!(opened, Vec::<PathBuf>::new(), "{ends:?} {starts}");
            assert_eq!(desk.row()["outcome"], "not_quit");
        }

        // The hour goes on, too.
        desk.change(|seen| *seen = Seen::default());
        desk.pass(BETWEEN_RESTARTS - SECOND - desk.clock());
        assert_eq!(next.possible(), Err(Unmet::AskedLately));
        desk.pass(SECOND);
        assert_eq!(next.possible(), Ok(()));
    }
}

#[tokio::test]
async fn a_mail_that_the_person_opened_meanwhile_is_not_opened_twice() {
    let disk = Disk::new();
    disk.stopped_at(Act::AskedToQuit, 1, |_| {}).await;
    let (desk, _) = disk
        .starts_again(SECOND, |seen| seen.process = another_run())
        .await;
    assert_eq!(*desk.opened.lock().unwrap(), Vec::<PathBuf>::new());
    assert!(!disk.owed());
}

#[tokio::test]
async fn without_a_record_of_what_is_owed_mail_stays_open() {
    let newer = format!(r#"{{"version":{},"owed":"more"}}"#, FORMAT.version + 1);
    for saved in [newer.as_str(), "not a record"] {
        let disk = Disk::new();
        crate::private_content::write_atomically(&disk.file(), saved.as_bytes()).unwrap();
        let (desk, restarts) = connected(Desk::default(), disk.open());
        restarts.resume();
        assert_eq!(restarts.possible(), Err(Unmet::NoRecord));
        assert_eq!(restart(&restarts).await, Ended::NotAllowed);
        assert_eq!(desk.acts(), []);
        assert_eq!(std::fs::read_to_string(disk.file()).unwrap(), saved);
    }
    let (_, restarts) = connected(Desk::default(), MailRestarts::unavailable());
    assert_eq!(restart(&restarts).await, Ended::NotAllowed);
    // A program that never connected a Mail.
    assert_eq!(
        restart(&Arc::<MailRestarts>::default()).await,
        Ended::NotAllowed
    );
}

/// The file can be read but not written. Mail would stay closed if the module
/// stopped now, so it is never asked to quit.
#[tokio::test]
async fn a_mail_whose_return_cannot_be_written_down_is_not_asked_to_quit() {
    let disk = Disk::new();
    // Before the first write, the module notes in another file which version of
    // the format it writes. With a folder in that file's place this fails.
    std::fs::create_dir(disk.0.join(FORMAT_FLOOR_FILE)).unwrap();
    let (desk, restarts) = connected(Desk::default(), disk.open());
    assert_eq!(restarts.possible(), Ok(()), "only the write fails");
    assert_eq!(restart(&restarts).await, Ended::NotAllowed);
    over(&restarts).await;
    assert_eq!(desk.asked_to_quit(), 0);
    assert!(!disk.file().exists());
}

#[tokio::test]
async fn calls_that_come_meanwhile_join_the_one_restart() {
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let asked = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&asked);
    let desk = Desk::new(|_| {}).with(Arc::default(), move |act, _| {
        if act == Act::AskedToQuit {
            seen.store(true, Ordering::SeqCst);
            gate.lock().unwrap().recv().unwrap();
        }
    });
    let (desk, restarts) = connected(desk, MailRestarts::default());
    let first = tokio::spawn(wanted(restarts.restart(0)));
    while !asked.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }
    let second = tokio::spawn(wanted(restarts.restart(0)));
    let third = restarts.running().unwrap();
    go.send(()).unwrap();
    for wait in [first, second] {
        assert_eq!(wait.await.unwrap(), Ended::Restarted);
    }
    assert_eq!(third.ended().await, Ended::Restarted);
    assert_eq!(desk.asked_to_quit(), 1);
    assert!(restarts.running().is_none());
}
