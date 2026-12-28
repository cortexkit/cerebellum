//! The typing, shortcut and pointer rows, on two windows of our own: the
//! fixture that gets the input, and a second program that is in front of it.
//! What arrived is read from Windows and from the fixture, never from the
//! product's reply alone. `input_rules.rs` decides what passes.

use super::{
    fixture::{
        self,
        input::{give_front, hand_front_to, Surface},
        Process,
    },
    front,
    handoff::Foreground,
    rows::{self, FIXTURE},
    *,
};
use crate::input_rules::{
    self as rules, FrontTimes, Owed, Person, Problems, Seen, PERSON_BOUND, SENTENCE,
};
use cerebellum_computer::dispatch::OBSERVED_DISPATCH_IDLE_MS;
use cerebellum_windows::{
    async_key_down, cursor_position, gui_thread_windows, input_tick, last_input_tick, post_input,
    retain_process_handle_for_image, window_state_facts, HotKey, InputHooks, RawInputEvent,
    RawInputPost, RegisteredHotKey, RetainedProcessHandle,
};
use std::{
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc, Mutex,
    },
};

mod web;

/// How long one product call may take. Each has a shorter limit of its own.
const CALL_BOUND: Duration = Duration::from_secs(60);
/// The product acts only once nobody has used the machine for a moment.
const IDLE_BOUND: Duration = Duration::from_secs(10);
const FRONT_BOUND: Duration = Duration::from_secs(2);
/// How long to look for something that should not happen after a reply.
const QUIET: Duration = Duration::from_millis(500);
/// Shift, Control, Alt and the Windows keys, each side, and every other key
/// these rows press.
const KEYS: [u8; 16] = [
    0x10, 0x11, 0x12, 0x5B, 0x5C, 0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, b'A', 0x27, 0x2E, 0x82, 0xE7,
];

/// A shortcut that some program has registered with Windows for itself. It is
/// held on a thread of its own, as another program would hold it.
struct TakenShortcut {
    end: Option<mpsc::Sender<()>>,
    thread: Option<std::thread::JoinHandle<bool>>,
}

impl TakenShortcut {
    fn register(hot_key: HotKey) -> Result<Self> {
        let (end, ended) = mpsc::channel::<()>();
        let (started, ready) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let held = RegisteredHotKey::register(hot_key);
            let _ = started.send(held.as_ref().map(|_| ()).map_err(ToString::to_string));
            held.is_ok_and(|held| {
                let _ = ended.recv();
                held.was_pressed()
            })
        });
        let held = Self {
            end: Some(end),
            thread: Some(thread),
        };
        ready.recv()??;
        Ok(held)
    }

    /// Give the shortcut back and say whether it was pressed meanwhile.
    fn give_back(mut self) -> bool {
        self.end()
    }

    fn end(&mut self) -> bool {
        drop(self.end.take());
        self.thread
            .take()
            .is_some_and(|thread| thread.join().unwrap_or(true))
    }
}

impl Drop for TakenShortcut {
    fn drop(&mut self) {
        self.end();
    }
}

/// The keys of `KEYS` that Windows says are down.
fn keys_down() -> Vec<u8> {
    KEYS.into_iter()
        .filter(|key| async_key_down(*key))
        .collect()
}

/// Lets go of every key these rows may have pressed, however they end.
struct ReleaseKeys;

impl Drop for ReleaseKeys {
    fn drop(&mut self) {
        for key in keys_down() {
            post_input(
                0,
                &[RawInputPost::VirtualKey {
                    key: key.into(),
                    up: true,
                    extended: matches!(key, 0x27 | 0x2E | 0x5B | 0x5C | 0xA3 | 0xA5),
                }],
            );
        }
    }
}

/// Looks once a millisecond whether a window is in front.
struct FrontWatch {
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<FrontTimes>>,
    began: Instant,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FrontWatch {
    fn start(window: u32) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(FrontTimes::default()));
        let began = Instant::now();
        let (stopping, times) = (Arc::clone(&stop), Arc::clone(&seen));
        let thread = std::thread::Builder::new()
            .name("desk-front-watch".into())
            .spawn(move || {
                while !stopping.load(Ordering::Acquire) {
                    let in_front = foreground_window_number() == Some(window);
                    times.lock().unwrap().look(began.elapsed(), in_front);
                    std::thread::sleep(Duration::from_millis(1));
                }
            })?;
        Ok(Self {
            stop,
            seen,
            began,
            thread: Some(thread),
        })
    }

    fn finish(mut self) -> FrontTimes {
        self.halt();
        self.seen.lock().unwrap().end(self.began.elapsed())
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for FrontWatch {
    fn drop(&mut self) {
        self.halt();
    }
}

/// Wait until nobody, this check included, has used the machine for long
/// enough. Returns the idle time, or None when the machine stayed busy.
pub(super) async fn idle() -> Option<u64> {
    let until = Instant::now() + IDLE_BOUND;
    // A margin, so the product's own reading a little later agrees.
    let wanted = OBSERVED_DISPATCH_IDLE_MS + 200;
    loop {
        let idle = last_input_tick().map(|last| u64::from(input_tick().wrapping_sub(last)));
        if idle.is_some_and(|idle| idle >= wanted) {
            return idle;
        }
        if Instant::now() >= until {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_foreground(
    accepts: impl Fn(u32, &RetainedProcessHandle) -> bool,
) -> Option<(u32, RetainedProcessHandle)> {
    let until = Instant::now() + PERSON_BOUND;
    while Instant::now() < until {
        if let Some((hwnd, pid)) = Foreground::observe().window_and_process() {
            if let Ok(process) = retain_process_handle_for_image(pid) {
                if accepts(hwnd, &process)
                    && process.wait_for_exit_signal(0).ok() == Some(false)
                    && Foreground::observe().matches(hwnd, pid)
                {
                    return Some((hwnd, process));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// Everything known about one call.
struct Call {
    reply: Value,
    front: [Option<u32>; 2],
    keys_down: Vec<u8>,
    times: FrontTimes,
    took: Duration,
    ticks: [Option<u32>; 2],
}

impl Call {
    fn seen(&self) -> Seen<'_> {
        Seen {
            reply: &self.reply,
            front: self.front,
            keys_down: &self.keys_down,
        }
    }

    fn describe(&self) -> String {
        format!(
            "outcome={} reason={} pieces_confirmed={:?} front_before={:?} front_after={:?} keys_down={:x?} {} call_ms={}",
            self.reply["outcome"],
            self.reply["reason"],
            rules::confirmed_pieces(&self.reply),
            self.front[0],
            self.front[1],
            self.keys_down,
            self.times.describe(),
            self.took.as_millis(),
        )
    }
}

struct Desk<'a> {
    run: &'a mut Run,
    probe: &'a Probe,
    owed: Owed,
    child: Process,
    window: Surface,
    sibling: u32,
    cover: Process,
    covering: u32,
    target: String,
}

pub(super) async fn check(run: &mut Run, probe: &Probe) -> Result<()> {
    let _release = ReleaseKeys;
    let mut owed = Owed::default();
    if let Err(error) = Box::pin(open_and_check(run, probe, &mut owed)).await {
        run.line(format_args!(
            "typing and pointer rows stopped early: {error}"
        ))?;
    }
    // The fixtures are gone here, and Windows puts another window in front.
    tokio::time::sleep(QUIET).await;
    for id in owed.missing().to_vec() {
        owed.write(id)?;
        match id {
            "I.keys_up" => {
                let down = keys_down();
                run.row(
                    id,
                    FIXTURE,
                    down.is_empty(),
                    format_args!("keys_down={down:x?}"),
                )?;
            }
            "I.clean_end" => {
                let front = foreground_window_number()
                    .and_then(|number| window_identity_facts(number).ok());
                let ours = front
                    .as_ref()
                    .is_some_and(|window| window.class == fixture::CLASS);
                run.row(
                    id,
                    FIXTURE,
                    !ours,
                    format_args!("fixture_in_front={ours} hooks=dropped_with_their_rows"),
                )?;
            }
            _ => run.row(id, FIXTURE, false, format_args!("not reached"))?,
        }
    }
    Ok(())
}

async fn open_and_check(run: &mut Run, probe: &Probe, owed: &mut Owed) -> Result<()> {
    let mut child = Process::spawn(Command::new(env::current_exe()?).arg(fixture::input::MODE))?;
    let windows = rows::owned_windows(&mut child, 2).await?;
    let numbered = |title| {
        windows
            .iter()
            .find(|window| window.title == title)
            .map(|window| window.number)
            .ok_or("an input fixture window is absent")
    };
    let (window, sibling) = (numbered(fixture::FIRST)?, numbered(fixture::SECOND)?);
    // A program file of its own makes it another app to the product.
    let program = run.scratch.join("windows-desk-input-cover.exe");
    fs::copy(env::current_exe()?, &program)?;
    let mut cover = Process::spawn(Command::new(program).arg("--fixture-cover"))?;
    let covering = rows::owned_windows(&mut cover, 1)
        .await?
        .first()
        .ok_or("the cover fixture showed no window")?
        .number;
    let grant = identity::live_identity(child.pid(), Instant::now() + identity::IDENTITY_BOUND)
        .map_err(|error| format!("fixture identity unreadable: {}", packaged::code(&error)))?
        .grant(child.pid());

    let in_front = front::get_front(run, &mut child, window, sibling).await?;
    owed.write("I.front")?;
    run.row(
        "I.front",
        FIXTURE,
        in_front,
        format_args!(
            "wanted_hwnd={window} {}; the rows below need it",
            Foreground::observe().describe()
        ),
    )?;
    if !in_front {
        return Err("no window of ours could get the front".into());
    }
    let mut desk = Desk {
        run,
        probe,
        owed: std::mem::take(owed),
        child,
        window: Surface(window),
        sibling,
        cover,
        covering,
        target: grant.bundle_identity.clone(),
    };
    let result = async {
        // The first call asks for consent to use the app. The window is the
        // check's own, so the check allows it, for this one process. The answer
        // lasts for the rest of the run.
        let _permit = desk.probe.route.allow_running_app(&grant)?;
        desk.call("computer.read_state", json!({"target": desk.target}), true)
            .await?;
        drop(_permit);
        desk.all_rows().await
    }
    .await;
    *owed = desk.owed;
    result
}

impl Desk<'_> {
    async fn all_rows(&mut self) -> Result<()> {
        self.typed("I.type.front", SENTENCE, false).await?;
        self.first_behind().await?;
        self.typed("I.type.behind", SENTENCE, true).await?;
        Box::pin(self.administrator_windows()).await?;
        if !matches!(foreground_window_number(), Some(hwnd) if hwnd == self.window.0 || hwnd == self.covering)
            && !front::get_front(self.run, &mut self.child, self.window.0, self.sibling).await?
        {
            return Err("click the typing fixture to return the check to its own windows".into());
        }
        let long = rules::long_text();
        self.typed("I.type.long", &long, true).await?;
        self.tab("I.type.tab", false).await?;
        self.tab("I.type.tab.dialog", true).await?;
        self.password("I.type.password", false).await?;
        self.password("I.type.password.behind", true).await?;
        self.bare_window("I.type.window", false).await?;
        self.bare_window("I.type.window.inner", true).await?;
        self.keys("I.keys", false).await?;
        self.keys("I.keys.behind", true).await?;
        self.blocked_chord().await?;
        self.registered_shortcut().await?;
        self.person("I.person.key", "key", &long).await?;
        self.person("I.person.mouse", "mouse", &long).await?;
        self.place(false).await?;
        self.moved().await?;
        self.scrolled("T.scroll").await?;
        self.scrolled("T.scroll.own").await?;
        self.withheld("T.click", "computer.takeover_click").await?;
        self.withheld("T.drag", "computer.takeover_drag").await?;
        self.web().await
    }

    fn row(&mut self, id: &str, problems: &Problems, detail: String) -> Result<()> {
        self.owed.write(id)?;
        self.run.row(
            id,
            FIXTURE,
            problems.is_empty(),
            format_args!("problems={problems:?} {detail}"),
        )?;
        Ok(())
    }

    /// Put the fixture in front, or behind the other program's window.
    async fn place(&mut self, behind: bool) -> Result<()> {
        let input = (&self.child, self.window.0);
        let other = (&self.cover, self.covering);
        let (from, to) = if behind {
            (input, other)
        } else {
            (other, input)
        };
        let until = Instant::now() + FRONT_BOUND;
        while foreground_window_number() != Some(to.1) {
            if foreground_window_number() == Some(from.1) {
                give_front(from, to)?;
            }
            if Instant::now() >= until {
                return Err(format!(
                    "wanted hwnd={} in front; {}",
                    to.1,
                    Foreground::observe().describe()
                )
                .into());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(())
    }

    /// Place the fixture and read it, as an agent does. Without the read the
    /// product takes a window that came forward or went back for the person's
    /// doing and refuses. Returns the element the read shows as focused.
    async fn place_and_read(&mut self, behind: bool) -> Result<Value> {
        self.place(behind).await?;
        // The frame hands the focus to its field as it comes forward.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let args = json!({"target": self.target});
        let read = self.call("computer.read_state", args, false).await?;
        Ok(read.reply["focused_element_id"].clone())
    }

    /// What Windows says about the focus of the fixture's thread. The product
    /// reads the same before it brings the fixture forward.
    fn native_focus(&self) -> String {
        match window_owner(self.window.0).and_then(|(_, thread)| gui_thread_windows(thread)) {
            Ok(facts) => format!(
                "fixture_thread_active={:?} fixture_thread_focus={:?}",
                facts.active, facts.focus
            ),
            Err(error) => format!("fixture_thread_unreadable={error}"),
        }
    }

    async fn call(&mut self, name: &'static str, args: Value, log: bool) -> Result<Call> {
        let idle_ms = idle()
            .await
            .ok_or("the machine didn't become idle, so the product would refuse")?;
        let front = foreground_window_number();
        let tick = last_input_tick();
        let watch = FrontWatch::start(self.window.0)?;
        let began = Instant::now();
        let work = Box::pin(self.probe.reply(self.run, name, args, false));
        let reply = tokio::time::timeout(CALL_BOUND, work).await;
        let took = began.elapsed();
        let mut call = Call {
            reply: Value::Null,
            front: [front, foreground_window_number()],
            keys_down: keys_down(),
            times: watch.finish(),
            took,
            ticks: [tick, last_input_tick()],
        };
        let Ok(reply) = reply else {
            self.run.trace_lines()?;
            return Err(format!("{name} didn't answer within {CALL_BOUND:?}").into());
        };
        call.reply = reply;
        self.probe.route.cards().lock().unwrap().clear();
        let mut shown = call.reply.clone();
        if let Some(fields) = shown.as_object_mut() {
            fields.remove("state_text");
            fields.remove("image");
        }
        self.run.line(format_args!(
            "  {name} idle_before_ms={idle_ms} call_ms={} reply={shown}",
            took.as_millis()
        ))?;
        if log {
            self.run.trace_lines()?;
        } else {
            self.run.trace.drain();
        }
        Ok(call)
    }

    /// Type for a person row. Of the trace it keeps the steps that tell what was
    /// heard of the person; the rest would be over a thousand lines per text.
    async fn call_noting_input(&mut self, args: Value) -> Result<Call> {
        self.run.only_input_steps = true;
        let call = self.call("computer.type", args, true).await;
        self.run.only_input_steps = false;
        call
    }

    async fn typed(&mut self, id: &str, text: &str, behind: bool) -> Result<()> {
        self.window.reset(&self.child, false)?;
        self.place_and_read(behind).await?;
        let focus = self.native_focus();
        let args = json!({"target": self.target, "text": text});
        let call = self.call("computer.type", args, true).await?;
        let field = self.window.text(&self.child)?;
        let problems = rules::typed_problems(&call.seen(), &field, text);
        self.row(
            id,
            &problems,
            format!(
                "behind={behind} characters={} field={field:?} {focus} {}",
                text.chars().count(),
                call.describe()
            ),
        )
    }

    fn skip_administrator(&mut self, id: &str, why: &str) -> Result<()> {
        self.owed.write(id)?;
        self.run.line(format_args!(
            "{id} SKIP commit={COMMIT} app={FIXTURE} {why}"
        ))?;
        Ok(())
    }

    async fn administrator_windows(&mut self) -> Result<()> {
        const FRONT: &str = "I.type.admin_front";
        const BEHIND: &str = "I.type.admin_behind";
        self.window.reset(&self.child, false)?;
        self.place_and_read(true).await?;
        self.run
            .line(format_args!("PERSON waiting-for-admin-window"))?;
        let Some((admin_window, administrator)) = wait_for_foreground(|hwnd, process| {
            process.pid() != self.child.pid()
                && process.pid() != self.cover.pid()
                && process.pid() != std::process::id()
                && hwnd != self.window.0
                && process
                    .token_facts()
                    .is_some_and(|token| token.integrity_rid >= 0x3000)
        })
        .await
        else {
            self.skip_administrator(
                FRONT,
                "No high-integrity window came to the front within 60 seconds.",
            )?;
            return self.skip_administrator(
                BEHIND,
                "No administrator process was observed to leave open behind the typing fixture.",
            );
        };

        let args = json!({"target": self.target, "text": SENTENCE});
        let call = self.call("computer.type", args.clone(), true).await?;
        let mut problems = Problems::new();
        if !self.window.text(&self.child)?.is_empty() {
            problems.push("unexpected_text");
        }
        if call.reply["reason"] != "administrator_window_in_front" {
            problems.push("wrong_reason");
        }
        if call.front != [Some(admin_window); 2]
            || call.times.times != 0
            || !Foreground::observe().matches(admin_window, administrator.pid())
        {
            problems.push("foreground_changed");
        }
        self.row(FRONT, &problems, call.describe())?;

        self.window.reset(&self.child, false)?;
        self.run
            .line(format_args!("PERSON waiting-for-admin-window-minimized"))?;
        let administrator_running = || administrator.wait_for_exit_signal(0).ok() == Some(false);
        let Some((ordinary_window, ordinary)) = wait_for_foreground(|_, process| {
            administrator_running()
                && process.pid() != self.child.pid()
                && process
                    .token_facts()
                    .is_some_and(|token| !token.elevated && token.integrity_rid <= 0x2000)
        })
        .await
        else {
            return self.skip_administrator(BEHIND, "No ordinary window came to the front within 60 seconds while the administrator process was still running.");
        };
        let Some(image) = ordinary.image_path().ok().and_then(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        }) else {
            return self.skip_administrator(
                BEHIND,
                "The ordinary foreground window's process image could not be read.",
            );
        };
        let call = self.call("computer.type", args, true).await?;
        let mut problems = Problems::new();
        if self.window.text(&self.child)? != SENTENCE {
            problems.push("sentence_missing");
        }
        if call.front[0] != Some(ordinary_window) || !administrator_running() {
            problems.push("foreground_or_administrator_changed");
        }
        self.row(
            BEHIND,
            &problems,
            format!("foreground_image={image:?} {}", call.describe()),
        )
    }

    /// The first text for the app while it is behind. Nothing has named its
    /// text field to this conversation yet: reads before this one saw the app
    /// without a focus, or in front, where typing doesn't ask.
    async fn first_behind(&mut self) -> Result<()> {
        self.window.reset(&self.child, false)?;
        // A read of the app behind shows no focus, so no field is known.
        let read_focus = self.place_and_read(true).await?;
        let focus = self.native_focus();
        let args = json!({"target": self.target, "text": SENTENCE});
        let call = self.call("computer.type", args, true).await?;
        let field = self.window.text(&self.child)?;
        let problems = rules::first_behind_problems(&call.seen(), &field);
        self.row(
            "I.type.behind.first",
            &problems,
            format!(
                "focus_in_the_read={read_focus} field={field:?} remedy={} {focus} {}",
                call.reply["remedy"],
                call.describe()
            ),
        )
    }

    /// A text with a Tab, in a plain window and in one whose keys go through the
    /// dialog manager. Says how many characters went into which field, never
    /// which ones.
    async fn tab(&mut self, id: &str, dialog: bool) -> Result<()> {
        self.window.reset(&self.child, false)?;
        self.window.dialog_keys(&self.child, dialog)?;
        self.place_and_read(false).await?;
        let args = json!({"target": self.target, "text": rules::TAB_TEXT});
        let call = self.call("computer.type", args, true).await?;
        tokio::time::sleep(QUIET).await;
        let field = self.window.text(&self.child)?;
        let password = self.window.password_length(&self.child)?;
        let problems = rules::tab_problems(&call.seen(), &field, password);
        self.window.dialog_keys(&self.child, false)?;
        self.window.reset(&self.child, false)?;
        let before = rules::TAB_TEXT.find('\t').unwrap_or_default();
        let count = field.chars().count();
        self.row(
            id,
            &problems,
            format!(
                "dialog_manager={dialog} characters={} before_the_tab={before} in_the_ordinary_field={count} in_the_password_field={password} {}",
                rules::TAB_TEXT.chars().count(),
                call.describe()
            ),
        )
    }

    async fn password(&mut self, id: &str, behind: bool) -> Result<()> {
        self.window.reset(&self.child, true)?;
        self.place(false).await?;
        self.place_and_read(behind).await?;
        let before = self.window.password_changes()?;
        let args = json!({"target": self.target, "text": "not a secret"});
        let call = self.call("computer.type", args, true).await?;
        tokio::time::sleep(QUIET).await;
        let changes = self.window.password_changes()?.saturating_sub(before);
        let field = self.window.text(&self.child)?;
        let problems = rules::password_problems(&call.seen(), changes, &field);
        let detail = format!(
            "password_changes={changes} {} {}",
            self.native_focus(),
            call.describe()
        );
        self.window.reset(&self.child, false)?;
        self.row(id, &problems, format!("behind={behind} {detail}"))
    }

    /// Type into an app that draws its own fields and tells Windows nothing about
    /// them, then press a shortcut there. Such an app gives the focus to its
    /// window, as Java does, or to a window inside it, as Tk does.
    async fn bare_window(&mut self, id: &str, inner: bool) -> Result<()> {
        self.window.focus_window(&self.child, inner)?;
        self.place_and_read(false).await?;
        let focus = self.native_focus();
        let before = self.window.frame_input()?;
        let args = json!({"target": self.target, "text": SENTENCE});
        let typed = self.call("computer.type", args, true).await?;
        let args = json!({"target": self.target, "keys": ["control", "s"]});
        let pressed = self.call("computer.keys", args, true).await?;
        tokio::time::sleep(QUIET).await;
        let after = self.window.frame_input()?;
        let arrived = [0, 1].map(|index| after[index].saturating_sub(before[index]));
        let problems = rules::bare_window_problems(&typed.seen(), &pressed.seen(), arrived);
        self.window.reset(&self.child, false)?;
        self.row(
            id,
            &problems,
            format!(
                "characters_and_shortcuts={arrived:?} {focus} remedy={} typed=[{}] pressed=[{}]",
                typed.reply["remedy"],
                typed.describe(),
                pressed.describe()
            ),
        )
    }

    async fn keys(&mut self, id: &str, behind: bool) -> Result<()> {
        const TEXT: &str = "abcdef";
        self.window.reset(&self.child, false)?;
        self.window.set_text(&self.child, TEXT)?;
        self.place_and_read(behind).await?;
        let mut problems = Problems::new();
        let mut details = Vec::new();
        for (keys, wanted) in [
            (["shift", "right_arrow"].as_slice(), (TEXT, (0, 1))),
            (&["shift", "right_arrow"], (TEXT, (0, 2))),
            // One word further, so to the end. A plain Win32 field knows no
            // Ctrl+A.
            (&["control", "shift", "right_arrow"], (TEXT, (0, 6))),
            (&["forward_delete"], ("", (0, 0))),
        ] {
            let args = json!({"target": self.target, "keys": keys});
            let call = self.call("computer.keys", args, true).await?;
            // The reply can come before the field has handled its last key.
            tokio::time::sleep(Duration::from_millis(100)).await;
            let field = self.window.text(&self.child)?;
            let selection = self.window.selection(&self.child)?;
            problems.extend(rules::keys_problems(
                &call.seen(),
                (&field, selection),
                wanted,
            ));
            details.push(format!(
                "[{} field={field:?} selection={selection:?} {}]",
                keys.join("+"),
                call.describe()
            ));
        }
        self.row(
            id,
            &problems,
            format!("behind={behind} {}", details.join(" ")),
        )
    }

    async fn blocked_chord(&mut self) -> Result<()> {
        // A program can't send this one to Windows even when it tries, so a
        // mistake here couldn't end the session.
        let keys = ["control", "option", "forward_delete"];
        let args = json!({"target": self.target, "keys": keys});
        let call = self.call("computer.keys", args, false).await?;
        let problems = rules::blocked_chord_problems(&call.seen(), call.ticks);
        self.row(
            "I.keys.refused",
            &problems,
            format!(
                "keys={keys:?} last_input_ticks={:?} {}",
                call.ticks,
                call.describe()
            ),
        )
    }

    /// Press a shortcut that nobody has, and press it again once a program has
    /// registered it. The app's own permission covers only the first press.
    async fn registered_shortcut(&mut self) -> Result<()> {
        self.window.reset(&self.child, false)?;
        self.place_and_read(false).await?;
        let keys = ["control", "option", "shift", "f19"];
        let args = json!({"target": self.target, "keys": keys});
        let free = self.call("computer.keys", args.clone(), true).await?;
        // The first press can have changed what the app shows.
        self.place_and_read(false).await?;
        let taken = TakenShortcut::register(HotKey {
            key: 0x82,
            control: true,
            alt: true,
            shift: true,
        })?;
        let call = self.call("computer.keys", args, true).await?;
        let pressed = taken.give_back();
        let problems = rules::registered_shortcut_problems(&free.reply, &call.seen(), pressed);
        self.row(
            "I.keys.registered",
            &problems,
            format!(
                "keys={keys:?} while_free=[{}] pressed_while_taken={pressed} remedy={} {}",
                free.describe(),
                call.reply["remedy"],
                call.describe()
            ),
        )
    }

    /// Type a long text again and again until somebody outside presses a key
    /// or moves the mouse in the middle of one.
    async fn person(&mut self, id: &str, what: &str, text: &str) -> Result<()> {
        self.place_and_read(true).await?;
        let real = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&real);
        // When the first real event of the current text came, in milliseconds
        // since the wait began.
        let first = Arc::new(AtomicU64::new(u64::MAX));
        let first_seen = Arc::clone(&first);
        let began = Instant::now();
        let wants_key = what == "key";
        // Only listens: it passes every event on. The product's own hooks come
        // first and may keep an event from this one.
        let hooks = InputHooks::start(None, Duration::from_secs(2), move |event| {
            let by_person = match event {
                RawInputEvent::Keyboard { injected, .. } => wants_key && !injected,
                RawInputEvent::Mouse { injected, .. } => !wants_key && !injected,
                _ => false,
            };
            if by_person {
                counted.fetch_add(1, Ordering::Relaxed);
                first_seen.fetch_min(began.elapsed().as_millis() as u64, Ordering::Relaxed);
            }
            false
        })?;
        self.run.line(format_args!("PERSON waiting-for-{what}"))?;
        let until = Instant::now() + PERSON_BOUND;
        let mut texts = 0;
        // Real events that came while no text was typed, and those during one.
        let (mut between, mut during) = (0, 0);
        while Instant::now() < until {
            self.window.reset(&self.child, false)?;
            idle().await;
            between += real.swap(0, Ordering::Relaxed);
            first.store(u64::MAX, Ordering::Relaxed);
            let text_began = began.elapsed().as_millis() as u64;
            let args = json!({"target": self.target, "text": text});
            let call = match self.call_noting_input(args).await {
                Ok(call) => call,
                Err(error) => {
                    self.run
                        .line(format_args!("  {id} text {texts}: {error}"))?;
                    break;
                }
            };
            texts += 1;
            let field = self.window.text(&self.child)?;
            let events = real.swap(0, Ordering::Relaxed);
            during += events;
            let seen = rules::person_seen(&call.reply, events);
            if events != 0 {
                let after = first.load(Ordering::Relaxed).saturating_sub(text_began);
                self.run.line(format_args!(
                    "  {id} text {texts}: real_{what}_events_that_passed={events} first_after_ms={after} call_ms={} outcome={}",
                    call.took.as_millis(),
                    call.reply["outcome"]
                ))?;
            }
            if seen == Person::Nothing {
                if call.reply["outcome"] != "completed" {
                    // Without a finished text there is nothing to interrupt.
                    self.run.line(format_args!(
                        "  {id} text {texts} didn't finish by itself: {}",
                        call.describe()
                    ))?;
                    // The input between two texts can have changed the app.
                    self.place_and_read(true).await?;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            drop(hooks);
            let watch = FrontWatch::start(self.window.0)?;
            tokio::time::sleep(QUIET).await;
            let afterwards = watch.finish();
            let front = [call.front[0], foreground_window_number()];
            let down = keys_down();
            let problems = rules::person_problems(
                &Seen {
                    reply: &call.reply,
                    front,
                    keys_down: &down,
                },
                &field,
                text,
                afterwards.times,
            );
            let typed = field.encode_utf16().count();
            return self.row(
                id,
                &problems,
                format!("seen={seen:?} texts={texts} typed_utf16={typed} front_after_reply_times={} remedy={} {}", afterwards.times, call.reply["remedy"], call.describe()),
            );
        }
        drop(hooks);
        self.owed.write(id)?;
        self.run.line(format_args!(
            "{id} SKIP commit={COMMIT} app={FIXTURE} no real {what} input arrived while a text was typed; texts={texts} real_events_between_texts={} real_events_during_texts={during} waited_s={}",
            between + real.load(Ordering::Relaxed),
            PERSON_BOUND.as_secs()
        ))?;
        Ok(())
    }

    /// A picture of the fixture, which a pointer move takes its point from.
    async fn picture(&mut self) -> Result<Value> {
        let args = json!({"target": self.target, "include_image": true});
        let call = self.call("computer.read_state", args, true).await?;
        if rows::image_evidence(self.probe, &call.reply)
            .is_none_or(|(window, _)| window != self.window.0)
        {
            return Err(format!(
                "no picture of the fixture, so no pointer row can run: {}",
                call.reply["image_unavailable"]
            )
            .into());
        }
        Ok(call.reply)
    }

    async fn point_at(&mut self, area: [i32; 4]) -> Result<Call> {
        // Waited for first, so the picture is fresh when the move uses it.
        idle().await;
        let picture = self.picture().await?;
        let bounds = window_state_facts(self.window.0)?.bounds;
        let outer = [bounds.left, bounds.top, bounds.right, bounds.bottom];
        let (x, y) = rules::picture_point(&picture, outer, area)
            .ok_or("the control isn't inside the fixture's picture")?;
        let image = &picture["image"]["image_id"];
        let args = json!({"image_id": image, "to": {"x": x, "y": y}});
        self.call("computer.takeover_move", args, true).await
    }

    async fn moved(&mut self) -> Result<()> {
        let button = self.window.button(&self.child)?;
        let before = cursor_position().ok();
        let call = self.point_at(button).await?;
        let after = cursor_position().ok();
        let problems = rules::move_problems(&call.seen(), button, after);
        self.row(
            "T.move",
            &problems,
            format!("element=\"CK DESK INVOKE\" element_rect={button:?} pointer_before={before:?} pointer_after={after:?} pointer_returns=not_by_design front_changes=not_by_design {}", call.describe()),
        )
    }

    async fn scrolled(&mut self, id: &str) -> Result<()> {
        let child_list = id == "T.scroll";
        let area = if child_list {
            self.window.child_list(&self.child)?
        } else {
            self.window.own_list()?
        };
        let placed = self.point_at(area).await?;
        let lists = |desk: &Self| -> Result<[usize; 2]> {
            let (child, own) = (
                desk.window.child_list_top(&desk.child)?,
                desk.window.own_list_top()?,
            );
            Ok(if child_list {
                [child, own]
            } else {
                [own, child]
            })
        };
        let (before, from) = (lists(self)?, cursor_position().ok());
        let args = json!({"target": self.target, "axis": "vertical", "amount_lines": -3});
        let call = self.call("computer.takeover_scroll", args, true).await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let (after, to) = (lists(self)?, cursor_position().ok());
        let problems = rules::scroll_problems(
            &call.seen(),
            [from, to],
            [[before[0], after[0]], [before[1], after[1]]],
        );
        self.row(
            id,
            &problems,
            format!("list_is_a_child_window={child_list} list_rect={area:?} pointer={from:?}..{to:?} first_row={}..{} other_list_first_row={}..{} wheel_setting={:?} placed={} {}", before[0], after[0], before[1], after[1], cerebellum_windows::mouse_wheel_routing().ok(), placed.reply["outcome"], call.describe()),
        )
    }

    async fn withheld(&mut self, id: &str, name: &'static str) -> Result<()> {
        let call = self.call(name, json!({}), false).await?;
        let why = self.probe.calls.windows_withheld_reason(name);
        let problems = rules::withheld_problems(
            &call.seen(),
            cerebellum::CapabilityWithheld::NotAdmitted.reason_code(),
            why,
        );
        self.row(
            id,
            &problems,
            format!("capability={name} why={why:?} exact_reply={}", call.reply),
        )
    }
}
