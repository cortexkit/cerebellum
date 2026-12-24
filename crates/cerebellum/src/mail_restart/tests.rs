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
    Refuses,
    Stays,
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
            contents: Some(Contents {
                windows: 1,
                viewers: 1,
                outbox: 0,
            }),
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
}

type OnAct = Box<dyn Fn(Act, &mut Seen) + Send + Sync>;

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
        seen.contents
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
            OnQuit::Refuses => Quit::Refused,
            OnQuit::Stays => Quit::Asked,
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
        self.pass(time);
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

async fn restart(restarts: &Arc<MailRestarts>) -> Ended {
    restarts.restart(restarts.ended_runs()).ended().await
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
    assert_eq!(restarts.restart(0).ended().await, Ended::Restarted);
    assert_eq!(desk.asked_to_quit(), 1);
    // The new Mail has made no message, so there is no reason to end it.
    assert_eq!(restart(&restarts).await, Ended::NotAllowed);
}

type Change = fn(&mut Seen);

fn windows(windows: usize, viewers: usize, outbox: usize) -> Option<Contents> {
    Some(Contents {
        windows,
        viewers,
        outbox,
    })
}

#[tokio::test]
async fn each_condition_alone_keeps_mail_open() {
    let conditions: [(Change, Unmet); 13] = [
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
        (|seen| seen.contents = windows(2, 1, 0), Unmet::OtherWindow),
        (|seen| seen.contents = windows(1, 0, 0), Unmet::OtherWindow),
        // Fewer windows than main ones: what Mail says can't be trusted.
        (|seen| seen.contents = windows(0, 1, 0), Unmet::OtherWindow),
        (|seen| seen.contents = windows(1, 1, 1), Unmet::MailInOutbox),
        (|seen| seen.contents = windows(3, 3, 9), Unmet::MailInOutbox),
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
    // Mail without any window is fine.
    let (_, restarts) = rig(|seen| seen.contents = windows(0, 0, 0));
    assert_eq!(restart(&restarts).await, Ended::Restarted);
}

/// The first look isn't the one that counts: what changes until right before the
/// event keeps Mail open, too.
#[tokio::test]
async fn a_condition_that_ends_during_the_last_look_keeps_mail_open() {
    let changes: [Change; 4] = [
        // A person moves the mouse, or opens Mail, while Mail answers.
        |seen| seen.idle = Some(Duration::ZERO),
        |seen| seen.in_front = Some(MAIL),
        |seen| seen.contents = windows(2, 1, 0),
        |seen| seen.contents = windows(1, 1, 1),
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

#[tokio::test]
async fn a_mail_that_refuses_stays_open_and_is_left_alone_for_an_hour() {
    let disk = Disk::new();
    let (desk, restarts) = connected(
        Desk::new(|seen| seen.on_quit = OnQuit::Refuses),
        disk.open(),
    );
    assert_eq!(restart(&restarts).await, Ended::NotQuit);
    over(&restarts).await;
    assert_eq!(desk.row()["outcome"], "not_quit");
    assert_eq!(desk.row()["away_ms"], Value::Null);
    assert!(!disk.owed());
    desk.change(|seen| seen.on_quit = Seen::default().on_quit);

    // Also after the module was started again.
    let restarts = Arc::new(disk.open());
    desk.connect(&restarts);
    desk.pass(AFTER_A_FAILURE - Duration::from_secs(1));
    assert_eq!(restarts.possible(), Err(Unmet::FailedLately));
    assert_eq!(restart(&restarts).await, Ended::NotAllowed);
    assert_eq!(desk.asked_to_quit(), 1);
    desk.pass(Duration::from_secs(1));
    assert_eq!(restarts.possible(), Ok(()));
    assert_eq!(restart(&restarts).await, Ended::Restarted);
}

#[tokio::test]
async fn a_clock_that_was_set_back_far_does_not_forbid_restarts() {
    let (desk, restarts) = rig(|seen| seen.on_quit = OnQuit::Refuses);
    assert_eq!(restart(&restarts).await, Ended::NotQuit);
    over(&restarts).await;
    *desk.set_back.lock().unwrap() = AFTER_A_FAILURE / 2;
    assert_eq!(restarts.possible(), Err(Unmet::FailedLately));
    *desk.set_back.lock().unwrap() = AFTER_A_FAILURE * 24 * 365;
    assert_eq!(restarts.possible(), Ok(()));
}

#[tokio::test]
async fn a_mail_that_ends_too_late_is_opened_again_all_the_same() {
    for (seconds, ended, outcome) in [
        (29, Ended::Restarted, "restarted"),
        (31, Ended::NotQuit, "quit_late"),
        (100, Ended::NotQuit, "quit_late"),
    ] {
        let time = Duration::from_secs(seconds);
        let (desk, restarts) = rig(|seen| seen.on_quit = OnQuit::EndsAfter(time));
        let wait = restarts.restart(0);
        // This call looks only when the thread has opened Mail again, too. What
        // it is told must still be how the restart ended for the calls.
        over(&restarts).await;
        assert_eq!(wait.ended().await, ended, "{seconds}");
        assert_eq!(desk.row()["outcome"], outcome);
        assert_eq!(desk.acts().last(), Some(&Act::Opened));
        assert_eq!(restarts.ended_runs(), 1);
    }
    let (desk, restarts) = rig(|seen| seen.on_quit = OnQuit::Stays);
    assert_eq!(restart(&restarts).await, Ended::NotQuit);
    over(&restarts).await;
    assert_eq!(desk.row()["outcome"], "not_quit");
    assert_eq!(desk.asked_to_quit(), 1);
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
    let (desk, restarts) = connected(Desk::new(|seen| seen.opens_fail = 5), disk.open());
    assert_eq!(restart(&restarts).await, Ended::NotReopened);
    over(&restarts).await;
    assert_eq!(desk.row()["outcome"], "not_reopened");
    assert!(disk.owed());
    let next = Arc::new(disk.open());
    desk.connect(&next);
    next.resume();
    over(&next).await;
    assert_eq!(desk.acts().last(), Some(&Act::Opened));
    assert!(!disk.owed());
}

#[tokio::test]
async fn a_mail_that_is_open_but_silent_is_not_called_closed() {
    let (desk, restarts) = rig(|seen| seen.silent_for = ANSWER_LIMIT * 2);
    assert_eq!(restart(&restarts).await, Ended::Slow);
    over(&restarts).await;
    assert_eq!(desk.row()["outcome"], "no_answer");
    assert_eq!(desk.row()["away_ms"], 13_000);
}

/// The module stops right after the event: only the file knows what is owed.
#[tokio::test]
async fn the_next_start_of_the_module_opens_the_mail_that_it_closed() {
    for (still_open_for, asked_again) in [(0, true), (20, true), (40, false)] {
        let disk = Disk::new();
        let file = disk.file();
        let copy = disk.0.join("at-the-event");
        let (from, to) = (file.clone(), copy.clone());
        let desk = Desk::new(|_| {}).with(Arc::default(), move |act, _| {
            if act == Act::AskedToQuit {
                std::fs::copy(&from, &to).expect("saved before the event");
            }
        });
        let (_desk, restarts) = connected(desk, disk.open());
        restart(&restarts).await;
        over(&restarts).await;
        std::fs::copy(&copy, &file).unwrap();
        assert!(disk.owed());

        let desk = Desk::new(|_| {});
        desk.change(|seen| {
            seen.ends_at = Some(Duration::from_secs(still_open_for));
        });
        let (desk, next) = connected(desk, disk.open());
        next.resume();
        over(&next).await;
        assert!(!disk.owed());
        assert_eq!(desk.asked_to_quit(), 0);
        let opened = desk.opened.lock().unwrap().clone();
        if asked_again {
            assert_eq!(opened, [Path::new(APP)]);
            assert_eq!(desk.row()["outcome"], "module_stopped");
        } else {
            // It was never asked, or it said no.
            assert_eq!(opened, Vec::<PathBuf>::new());
            assert_eq!(desk.row()["outcome"], "not_quit");
        }
    }
}

#[tokio::test]
async fn a_mail_that_the_person_opened_meanwhile_is_not_opened_twice() {
    let disk = Disk::new();
    let (desk, restarts) = connected(Desk::new(|seen| seen.opens_fail = 5), disk.open());
    restart(&restarts).await;
    over(&restarts).await;
    let tries = desk.opened.lock().unwrap().len();
    desk.change(|seen| {
        seen.process = Some(Process {
            pid: 7,
            started: 9,
            app: APP.into(),
        })
    });
    let next = Arc::new(disk.open());
    desk.connect(&next);
    next.resume();
    over(&next).await;
    assert_eq!(desk.opened.lock().unwrap().len(), tries);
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
    let first = restarts.restart(0);
    while !asked.load(Ordering::SeqCst) {
        tokio::task::yield_now().await;
    }
    let (second, third) = (restarts.restart(0), restarts.running().unwrap());
    go.send(()).unwrap();
    for wait in [first, second, third] {
        assert_eq!(wait.ended().await, Ended::Restarted);
    }
    assert_eq!(desk.asked_to_quit(), 1);
    assert!(restarts.running().is_none());
}
