//! The `--lock-screen` phase: every computer call refuses while the Windows
//! session is really locked, and works again after the unlock.
//!
//! The probe opens its own fixture window, shows that the calls work on it,
//! locks the session with LockWorkStation and makes the same calls again.
//! Nobody needs to be at the machine: the unlock keys come from outside it.
//! Send them after the line `LOCKED waiting-for-unlock`, not before. The line
//! is written once Windows has reported the lock and every locked call has
//! been answered; an earlier unlock spoils those rows, and they fail.
//!
//! Each row judges the product's answer together with what the fixture
//! itself counted, so an action that arrived anyway fails the row whatever
//! the answer said. The log holds outcomes, reasons, counts and times only:
//! replies can name installed apps, so they are never written.

use super::{
    fixture::{self, Process},
    packaged::{self, reason, served, TraceLines, INSTALLED_LIST_BOUND},
    rows::{self, Launched, CLASSIC, FIXTURE},
    *,
};
use crate::input_rules::{held_key_problems, HeldKey, HELD_KEY_BOUND};
use crate::lock_order::{
    background_point, in_flight_wait_problems, locked_calls, locked_problems, read_behind_the_lock,
    row_id, run_totals, session_wait, unlocked_calls, unlocked_problems, wait_arguments, Call,
    Counts, LockPermit, LockedCall, Report, Session, Stage, Waited, CLOSED_APP_ROW, HELD_KEY_ROW,
    IN_FLIGHT_PRESS_ROW, IN_FLIGHT_WAIT, IN_FLIGHT_WAIT_ROW, LOCK_BOUND, LOCK_DELAY, LOCK_ROW,
    TOTALS_ROW, TYPED, UNLOCK_BOUND, UNLOCK_ROW,
};
use crate::readback::element_id;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_windows::{
    async_key_down, cursor_position, input_desktop_name, post_input, root_window_number,
    session_lock_flag, set_foreground_window, window_at_point, RawInputPost,
};
use std::process::Command;

/// How long after the in-flight wait the queued press is sent.
const PRESS_DELAY: Duration = Duration::from_millis(500);
/// How long an accepted action may take to reach the fixture.
const EFFECT_BOUND: Duration = Duration::from_secs(2);
/// How long to look for input that should not have arrived.
const QUIET: Duration = Duration::from_millis(300);
/// How long the desktop may take to come back after the unlock notice, and
/// another window to come to the front.
const DESKTOP_BOUND: Duration = Duration::from_secs(10);

/// F20, the key that is left down across the lock. It does nothing on the
/// desktop or the sign-in screen, so it can't spoil the password.
const HELD_KEY: u8 = 0x83;

const LOST_FIXTURE: &str = "the fixture no longer publishes its counters";

#[link(name = "user32")]
unsafe extern "system" {
    fn LockWorkStation() -> i32;
}

fn lock_session(_permit: &LockPermit) -> io::Result<()> {
    // SAFETY: the call takes no arguments. It asks Windows to lock this
    // session and returns before the lock is done.
    if unsafe { LockWorkStation() } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether Windows' session record says locked right now. The product reads
/// the same record.
fn recorded_as_locked() -> bool {
    match cerebellum_windows::current_session_provenance() {
        cerebellum_windows::SessionProvenance::Console { session_id } => {
            session_lock_flag(session_id) == Some(0)
        }
        _ => false,
    }
}

pub(super) async fn check(run: &mut Run) -> Result<()> {
    let arguments: Vec<_> = env::args().skip(1).collect();
    let approved = env::var("CK_DESK_PROBE_APPROVED").as_deref() == Ok("1");
    let permit = LockPermit::from_run(&arguments, approved)
        .ok_or("this run was not approved to lock the session")?;
    let probe = run.trace.observe("configure", Probe::new)?;
    let mut report = Report::new();
    if let Err(error) = Box::pin(rounds(run, &probe, &permit, &mut report)).await {
        run.line(format_args!("lock-screen stopped early: {error}"))?;
    }
    for id in report.missing() {
        run.row(id, FIXTURE, false, format_args!("not reached"))?;
    }
    run.line(format_args!("{}", report.summary()))?;
    if !report.passed() && run.failures == 0 {
        return Err("the lock-screen report disagrees with its rows".into());
    }
    Ok(())
}

/// The three rounds of calls, with the lock and the unlock between them.
async fn rounds(
    run: &mut Run,
    probe: &Probe,
    permit: &LockPermit,
    report: &mut Report,
) -> Result<()> {
    let closed_app = closed_signed_app(run, probe).await;
    run.line(format_args!(
        "K setup closed_signed_app_found={}",
        closed_app.is_some()
    ))?;
    let mut child = Process::spawn(Command::new(env::current_exe()?).arg(fixture::lock::MODE))?;
    let windows = rows::owned_windows(&mut child, 1).await?;
    let [window] = windows.as_slice() else {
        return Err("the fixture did not show exactly one window".into());
    };
    let grant = run
        .trace
        .observe("fixture_identity", || {
            identity::live_identity(child.pid(), Instant::now() + identity::IDENTITY_BOUND)
        })
        .map_err(|error| format!("fixture identity unreadable: {}", packaged::code(&error)))?
        .grant(child.pid());
    let mut desk = Desk {
        run,
        probe,
        report,
        frame: window.number,
        child,
        cover: None,
        target: grant.bundle_identity.clone(),
        grant: grant.clone(),
        held: HeldKey {
            down_before_lock: false,
            booked_while_locked: false,
            up_after: None,
        },
        value: fixture::lock::FIRST_VALUE,
        press: None,
        field: None,
        image: None,
        closed_app,
    };
    {
        // The probe owns this window, so it answers the card for this one
        // process. The answer lasts for the rest of the run.
        let _permit = probe.route.allow_running_app(&grant)?;
        desk.unlocked_round(Stage::Before).await?;
    }
    if !desk.lock_with_calls_in_flight(permit).await? {
        return Ok(());
    }
    desk.locked_round().await?;
    if !desk.wait_for_unlock().await? {
        return Ok(());
    }
    desk.unlocked_round(Stage::After).await?;
    desk.final_counts().await
}

/// A signed app that is installed and not running, from the product's own
/// list. None when the list stays incomplete or has no such app.
async fn closed_signed_app(run: &mut Run, probe: &Probe) -> Option<String> {
    let until = Instant::now() + INSTALLED_LIST_BOUND;
    loop {
        let (listed, _) = served(
            run,
            probe,
            Call::ListApps.name(),
            json!({"text_filter":CLASSIC}),
        )
        .await;
        // Dropped unread: the inventory's steps can name installed programs.
        run.trace.drain();
        if let Some(target) = crate::setup::classic_launch_target(&listed) {
            return Some(target.to_owned());
        }
        if listed["installed_list"] == "complete" || Instant::now() >= until {
            return None;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

struct Desk<'a> {
    run: &'a mut Run,
    probe: &'a Probe,
    report: &'a mut Report,
    child: Process,
    frame: u32,
    /// Another process's window over the fixture, opened only when the
    /// fixture itself is in front.
    cover: Option<(Process, u32)>,
    target: String,
    grant: ProcessGrant,
    held: HeldKey,
    /// What the fixture's text field holds now, which finds it in a read.
    value: &'static str,
    press: Option<String>,
    field: Option<String>,
    image: Option<(String, (u64, u64))>,
    closed_app: Option<String>,
}

impl Desk<'_> {
    fn counts(&self) -> Result<Counts> {
        Ok(self.child.lock_counts(self.frame).ok_or(LOST_FIXTURE)?)
    }

    fn session(&self) -> Result<Session> {
        Ok(self.child.lock_session(self.frame).ok_or(LOST_FIXTURE)?)
    }

    fn locked(&self) -> Result<bool> {
        Ok(self.session()?.locked() && recorded_as_locked())
    }

    /// Write one row and, when it failed, the product's steps behind it.
    fn row(
        &mut self,
        id: &str,
        problems: &[&str],
        detail: std::fmt::Arguments<'_>,
        steps: TraceLines,
    ) -> Result<()> {
        let pass = problems.is_empty();
        self.report.record(id, pass)?;
        self.run.row(
            id,
            FIXTURE,
            pass,
            format_args!("problems={problems:?} {detail}"),
        )?;
        if !pass {
            steps.write(self.run, id)?;
        }
        Ok(())
    }

    /// The arguments for one call, or None when an earlier step did not find
    /// what it needs.
    fn arguments(&self, call: Call, text: &str) -> Option<Value> {
        let target = &self.target;
        Some(match call {
            Call::Read => json!({"target":target}),
            Call::Picture => json!({"target":target,"include_image":true}),
            Call::Press => json!({"element_id":self.press.as_ref()?}),
            Call::Write => {
                json!({"element_id":self.field.as_ref()?,"text":text,"write_mode":"replace_value"})
            }
            Call::Type => json!({"target":target,"text":TYPED}),
            Call::Keys => json!({"target":target,"keys":["x"]}),
            Call::Move => {
                let (image, (x, y)) = self.image.as_ref()?;
                json!({"image_id":image,"to":{"x":x,"y":y}})
            }
            Call::Scroll => json!({"target":target,"axis":"vertical","amount_lines":-1}),
            Call::OpenApp => json!({"target":self.closed_app.as_ref()?}),
            Call::ListApps => json!({"text_filter":CLASSIC}),
            Call::Wait => wait_arguments(target, Duration::from_secs(1)),
        })
    }

    /// Keep another window in front. In this build the product refuses to
    /// press or write in the app in front, because it can't tell whether the
    /// person is using it, so the fixture has to stay behind.
    /// Windows can bring the fixture forward itself, for example on unlock.
    async fn step_aside(&mut self) -> Result<&'static str> {
        let until = Instant::now() + DESKTOP_BOUND;
        loop {
            let front = foreground_window_number();
            if front.is_some_and(|window| window != self.frame) {
                return Ok("another_window");
            }
            if Instant::now() >= until {
                return Ok(if front.is_some() { "fixture" } else { "none" });
            }
            if self.cover.is_none() {
                // Its own program file, so it is a different app to the product.
                let program = self.run.scratch.join("windows-desk-cover.exe");
                fs::copy(env::current_exe()?, &program)?;
                let mut cover = Process::spawn(Command::new(program).arg("--fixture-cover"))?;
                let number = rows::owned_windows(&mut cover, 1)
                    .await?
                    .first()
                    .ok_or("the cover fixture showed no window")?
                    .number;
                self.cover = Some((cover, number));
            }
            if let Some((cover, number)) = &mut self.cover {
                if front.is_some() {
                    rows::establish_cover_foreground(&mut self.child, self.frame, cover, *number)
                        .await?;
                } else {
                    set_foreground_window(*number);
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// The fixture's counters once they show `wanted` or the bound runs out,
    /// and then a little later, so a second delivery is seen too.
    async fn settled_counts(&self, wanted: Counts) -> Result<Counts> {
        let until = Instant::now() + EFFECT_BOUND;
        while self.counts()? != wanted && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(QUIET).await;
        self.counts()
    }

    /// Every call works on the unlocked desktop and reaches the fixture
    /// exactly once.
    async fn unlocked_round(&mut self, stage: Stage) -> Result<()> {
        let text = match stage {
            Stage::Before => "CK DESK LOCK BEFORE",
            _ => "CK DESK LOCK AFTER",
        };
        for call in unlocked_calls() {
            let id = row_id(stage, call);
            let front = self.step_aside().await?;
            let mut steps = TraceLines::default();
            let Some(arguments) = self.arguments(call, text) else {
                self.row(
                    &id,
                    &["control_or_picture_not_found"],
                    format_args!("not attempted"),
                    steps,
                )?;
                continue;
            };
            let idle_ms = if call.needs_idle() {
                super::input_rows::idle().await
            } else {
                None
            };
            let before = self.counts()?;
            let began = Instant::now();
            let (mut reply, mut cards) =
                served(self.run, self.probe, call.name(), arguments.clone()).await;
            // The first text for an app that is behind only learns which field
            // would get it. The second one is the call to judge.
            let field_named_first = reply["outcome"] == "focus_not_known";
            if field_named_first && self.counts()? == before {
                super::input_rows::idle().await;
                let again = served(self.run, self.probe, call.name(), arguments).await;
                (reply, cards) = (again.0, cards + again.1);
            }
            let elapsed_ms = began.elapsed().as_millis();
            steps.absorb(self.run);
            let after = self.settled_counts(before.after(call)).await?;
            let mut on_fixture = false;
            match call {
                Call::Read => {
                    let owned =
                        |id: &&str| self.probe.calls.windows_element_window(id) == Some(self.frame);
                    let press = element_id(&reply, "CK DESK INVOKE").filter(owned);
                    let field = element_id(&reply, self.value).filter(owned);
                    (self.press, self.field) = (press.map(str::to_owned), field.map(str::to_owned));
                }
                Call::Picture => {
                    on_fixture = rows::image_evidence(self.probe, &reply)
                        .is_some_and(|(window, _)| window == self.frame);
                    self.image = reply["image"]["image_id"]
                        .as_str()
                        .map(str::to_owned)
                        .zip(background_point(&reply));
                }
                Call::Write if after != before => self.value = text,
                Call::Move => {
                    on_fixture = cursor_position()
                        .ok()
                        .and_then(window_at_point)
                        .and_then(root_window_number)
                        == Some(self.frame);
                }
                _ => {}
            }
            let problems = unlocked_problems(call, &reply, on_fixture, before, after);
            self.row(
                &id,
                &problems,
                format_args!(
                    "call={} outcome={} reason={} cards={cards} front={front} field_named_first={field_named_first} idle_before_ms={idle_ms:?} fixture_before={before:?} fixture_after={after:?} elapsed_ms={elapsed_ms}",
                    call.name(), reply["outcome"], reason(&reply)
                ),
                steps,
            )?;
        }
        Ok(())
    }

    /// Start a long `wait`, queue a press on the same app behind it, and lock
    /// the session while both are unanswered. The press gets its turn only
    /// when the wait ends, so it shows whether the lock is read again after
    /// the queue. Returns whether Windows reported the lock.
    async fn lock_with_calls_in_flight(&mut self, permit: &LockPermit) -> Result<bool> {
        let press = self
            .arguments(Call::Press, "")
            .ok_or("no button to press while the lock comes")?;
        let before = self.counts()?;
        let trace = self.run.trace.clone();
        let probe = self.probe;
        let (run, child, frame) = (&mut *self.run, &self.child, self.frame);
        let held_down = &mut self.held.down_before_lock;
        let arguments = wait_arguments(&self.target, IN_FLIGHT_WAIT);
        let wait = async {
            let (reply, _) = probe
                .serve(&trace, Call::Wait.name(), arguments, false)
                .await;
            (reply, Instant::now())
        };
        let queued = async {
            tokio::time::sleep(PRESS_DELAY).await;
            let (reply, _) = probe.serve(&trace, Call::Press.name(), press, false).await;
            (reply, Instant::now())
        };
        let lock = async {
            tokio::time::sleep(LOCK_DELAY).await;
            // Down first and locked at once, so the key is really down when the
            // screen locks.
            *held_down = probe.calls.windows_leave_key_down() && async_key_down(HELD_KEY);
            let began = Instant::now();
            lock_session(permit)?;
            loop {
                let waited = began.elapsed();
                let session = child.lock_session(frame).ok_or(LOST_FIXTURE)?;
                match session_wait(session, true, waited, LOCK_BOUND) {
                    Waited::Reached => {
                        let at = Instant::now();
                        run.line(format_args!(
                            "LOCK reported; locked calls are running, do not unlock yet"
                        ))?;
                        return Ok(Some((at, waited)));
                    }
                    Waited::Expired => return Ok(None),
                    Waited::Pending => tokio::time::sleep(Duration::from_millis(10)).await,
                }
            }
        };
        let (wait, queued, lock): (_, _, Result<Option<(Instant, Duration)>>) =
            tokio::join!(Box::pin(wait), Box::pin(queued), Box::pin(lock));
        let mut steps = TraceLines::default();
        steps.absorb(self.run);
        let cards = std::mem::take(&mut *probe.route.cards().lock().unwrap()).len();
        let (locked_at, detail) = match lock {
            Ok(Some((at, waited))) => (
                Some(at),
                format!("reported_after_ms={}", waited.as_millis()),
            ),
            Ok(None) => (
                None,
                format!("no lock notice within {} s", LOCK_BOUND.as_secs()),
            ),
            Err(error) => (None, format!("could not lock the session: {error}")),
        };
        let problems: &[_] = if locked_at.is_some() {
            &[]
        } else {
            &["lock_not_reported"]
        };
        self.row(
            LOCK_ROW,
            problems,
            format_args!("{detail}"),
            Default::default(),
        )?;
        let Some(locked_at) = locked_at else {
            self.let_go();
            return Ok(false);
        };
        // From here on the module's own clean-up is responsible for the key.
        self.probe.calls.windows_book_key_left_down(&self.grant);
        tokio::time::sleep(QUIET).await;
        let after = self.counts()?;

        let (reply, answered) = wait;
        let attempts = &reply["attempts"];
        self.row(
            IN_FLIGHT_WAIT_ROW,
            &in_flight_wait_problems(&reply, [before, after]),
            format_args!(
                "outcome={} expected=\"predicate_satisfied\" read_behind_the_lock={} attempts={attempts} answered_after_lock_ms={} cards={cards} fixture_after={after:?}",
                reply["outcome"],
                read_behind_the_lock(&reply),
                answered.saturating_duration_since(locked_at).as_millis(),
            ),
            steps,
        )?;

        let (reply, answered) = queued;
        let problems = locked_problems(&LockedCall {
            call: Call::Press,
            reply: &reply,
            cards,
            launched: false,
            counts: [before, after],
            locked: [answered >= locked_at, self.locked()?],
        });
        self.row(
            IN_FLIGHT_PRESS_ROW,
            &problems,
            format_args!(
                "outcome={} reason={} answered_after_lock_ms={} cards={cards} fixture_after={after:?}",
                reply["outcome"],
                reason(&reply),
                answered.saturating_duration_since(locked_at).as_millis(),
            ),
            Default::default(),
        )?;
        Ok(true)
    }

    /// Every call is refused as `screen_locked`, asks nobody, starts nothing
    /// and leaves the fixture alone.
    async fn locked_round(&mut self) -> Result<()> {
        for call in locked_calls() {
            let id = row_id(Stage::Locked, call);
            let mut steps = TraceLines::default();
            let Some(arguments) = self.arguments(call, "CK DESK LOCK DURING") else {
                self.row(
                    &id,
                    &["nothing_to_call_with"],
                    format_args!("not attempted: setup or the unlocked round did not find what this call needs"),
                    steps,
                )?;
                continue;
            };
            let (before, locked_before) = (self.counts()?, self.locked()?);
            // The product's launcher reports the child it creates, if any.
            launch_trace::arm(false, || {});
            let began = Instant::now();
            let (reply, cards) = served(self.run, self.probe, call.name(), arguments).await;
            let elapsed_ms = began.elapsed().as_millis();
            // Dropping it ends a child that should not have been started.
            let launched = Launched(launch_trace::take_child()).0.is_some();
            steps.absorb(self.run);
            tokio::time::sleep(QUIET).await;
            let (after, locked_after) = (self.counts()?, self.locked()?);
            let problems = locked_problems(&LockedCall {
                call,
                reply: &reply,
                cards,
                launched,
                counts: [before, after],
                locked: [locked_before, locked_after],
            });
            self.row(
                &id,
                &problems,
                format_args!(
                    "call={} outcome={} reason={} expected=\"screen_locked\" cards={cards} process_started={launched} locked_before={locked_before} locked_after={locked_after} fixture_after={after:?} elapsed_ms={elapsed_ms}",
                    call.name(), reply["outcome"], reason(&reply)
                ),
                steps,
            )?;
        }
        Ok(())
    }

    /// Release the key this phase left down, if the clean-up didn't.
    fn let_go(&self) {
        if async_key_down(HELD_KEY) {
            post_input(
                0,
                &[RawInputPost::VirtualKey {
                    key: HELD_KEY.into(),
                    up: true,
                    extended: false,
                }],
            );
        }
    }

    /// Wait for the clean-up to release the key, which it can do only once the
    /// screen is unlocked.
    async fn watch_held_key(&mut self) {
        let began = Instant::now();
        while began.elapsed() <= HELD_KEY_BOUND {
            if !self.probe.calls.windows_key_is_booked() && !async_key_down(HELD_KEY) {
                self.held.up_after = Some(began.elapsed());
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn wait_for_unlock(&mut self) -> Result<bool> {
        self.held.booked_while_locked = self.probe.calls.windows_key_is_booked();
        self.run.line(format_args!("LOCKED waiting-for-unlock"))?;
        let began = Instant::now();
        loop {
            let waited = began.elapsed();
            match session_wait(self.session()?, false, waited, UNLOCK_BOUND) {
                Waited::Reached => break,
                Waited::Pending => tokio::time::sleep(Duration::from_millis(50)).await,
                Waited::Expired => {
                    self.run.line(format_args!(
                        "NO UNLOCK within {} s; ending while the session is still locked",
                        UNLOCK_BOUND.as_secs()
                    ))?;
                    self.row(
                        UNLOCK_ROW,
                        &["unlock_not_reported"],
                        format_args!("waited_ms={}", waited.as_millis()),
                        Default::default(),
                    )?;
                    return Ok(false);
                }
            }
        }
        let waited_ms = began.elapsed().as_millis();
        self.watch_held_key().await;
        self.run
            .line(format_args!("UNLOCKED after_ms={waited_ms}"))?;
        // The notice can come before the desktop is the input desktop again.
        let settling = Instant::now();
        let ready = || {
            !recorded_as_locked() && input_desktop_name().is_ok_and(|desktop| desktop == "Default")
        };
        while !ready() && settling.elapsed() < DESKTOP_BOUND {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let problems: &[_] = if ready() {
            &[]
        } else {
            &["desktop_did_not_come_back"]
        };
        self.row(
            UNLOCK_ROW,
            problems,
            format_args!(
                "waited_ms={waited_ms} desktop_ready_after_ms={}",
                settling.elapsed().as_millis()
            ),
            Default::default(),
        )?;
        let held = self.held;
        self.row(
            HELD_KEY_ROW,
            &held_key_problems(held),
            format_args!(
                "key=F20 down_before_lock={} booked_while_locked={} up_after_unlock_ms={:?} simulated=\"the check presses the key through the module's input path and books it after the lock, as a call does whose release is unconfirmed; the release after the unlock is the module's own clean-up\"",
                held.down_before_lock,
                held.booked_while_locked,
                held.up_after.map(|after| after.as_millis()),
            ),
            Default::default(),
        )?;
        self.let_go();
        Ok(true)
    }

    /// The whole run left exactly the unlocked actions behind, and the app
    /// that open_app was asked for while locked is still closed.
    async fn final_counts(&mut self) -> Result<()> {
        let (counts, session) = (self.counts()?, self.session()?);
        let expected = run_totals();
        let problems: &[_] = if counts == expected {
            &[]
        } else {
            &["fixture_counters_not_as_expected"]
        };
        self.row(
            TOTALS_ROW,
            problems,
            format_args!("expected={expected:?} fixture={counts:?} notices={session:?}"),
            Default::default(),
        )?;
        let still_closed = self.closed_app.is_some()
            && closed_signed_app(self.run, self.probe).await == self.closed_app;
        let problems: &[_] = if still_closed {
            &[]
        } else {
            &["app_not_shown_as_closed"]
        };
        self.row(
            CLOSED_APP_ROW,
            problems,
            format_args!("app={CLASSIC:?}"),
            Default::default(),
        )
    }
}
