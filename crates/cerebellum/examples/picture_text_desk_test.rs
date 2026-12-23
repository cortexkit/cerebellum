//! Attended desk test: Browser and Computer Use reads text from the picture
//! of a real, disposable window. Desk-only: never run in CI, and run only
//! with the person present, after they have approved it.
//!
//! The driver is its own scratch module: it builds the module's planes in
//! this process with isolated storage and calls `computer_use` on a bound
//! tool route whose consumer reads tool-result/v1 results, exactly as an
//! agent's session would. It never talks to the running module or daemon,
//! and never reads the operator's settings or journal.
//!
//! It launches its own window program (`picture_text_window`) and checks the
//! rows below. On macOS each test app is launched in the background and then
//! brought to the front through LaunchServices just before its picture is
//! read, and the log records how long that took and the read's own fronting
//! and capture timings.
//!
//! - a: window A's picture yields the approved header for the returned
//!   picture and a row reading "Save copy";
//! - b: the header's picture is the reply's only picture, and the module's
//!   record of where it came from matches window A's process id, start time
//!   and window number as the driver itself reads them;
//! - c: with A and B open in separate apps, each read recognizes its own
//!   label but never mentions the other app's label;
//! - d: the blank window adds no rows and leaves the plain reply unchanged;
//! - e: a read without a picture runs no recognition;
//! - f: the window program's input counter stays zero throughout.
//!
//! Requirements: `CK_DESK_PROBE_APPROVED=1` and an explicit scratch
//! `XDG_DATA_HOME`. On macOS that is an owner-only (0700) folder directly
//! under `/tmp/cereb-desk`; `CK_DESK_PROBE_LOG` names a new
//! `/tmp/cereb-desk/run-*.log`. On Windows the protected
//! `%ProgramData%\cereb-desk\<name>` folder holds the driver, window program
//! and log. If a requirement is missing, the driver exits 2 before
//! launching anything.
//!
//! Standard output shows only row names, PASS or FAIL and timings. The log
//! holds each row's detail and every reply with image bytes replaced by
//! their length and hash. Exit codes: 0 all rows passed, 1 a row failed,
//! 2 refused or not measurable (including a window left running).

#[path = "support/picture_text_desk/protocol.rs"]
#[allow(dead_code)]
mod protocol;

#[path = "support/picture_text_desk/checks.rs"]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod checks;

#[path = "support/picture_text_desk/consent.rs"]
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
mod consent;

#[cfg(any(target_os = "macos", windows))]
#[path = "support/picture_text_desk/wire.rs"]
mod wire;

#[cfg(target_os = "macos")]
#[path = "support/picture_text_desk/macos.rs"]
mod platform;

#[cfg(target_os = "macos")]
#[path = "support/picture_text_desk/timing.rs"]
mod timing;

#[cfg(windows)]
#[path = "support/windows_private_directory.rs"]
mod private_directory;

#[cfg(windows)]
#[path = "support/picture_text_desk/windows.rs"]
mod platform;

fn main() {
    let code = run();
    #[cfg(target_os = "macos")]
    eprintln!("exit: {code}");
    std::process::exit(code);
}

#[cfg(not(any(target_os = "macos", windows)))]
fn run() -> i32 {
    checks::Refusal::EXIT_CODE
}

#[cfg(any(target_os = "macos", windows))]
fn run() -> i32 {
    use checks::Refusal;
    if std::env::var("CK_DESK_PROBE_APPROVED").as_deref() != Ok("1") {
        eprintln!("REFUSED: set CK_DESK_PROBE_APPROVED=1 only with the person's approval");
        return Refusal::EXIT_CODE;
    }
    #[cfg(windows)]
    {
        // The capture worker needs physical pixels for the window bounds.
        // Match module startup before creating the worker threads.
        cerebellum_windows::set_process_per_monitor_v2();
        if !cerebellum_windows::per_monitor_v2() {
            eprintln!("REFUSED: Windows capture requires Per-Monitor V2 DPI awareness");
            return Refusal::EXIT_CODE;
        }
    }
    let scratch = match platform::scratch() {
        Ok(scratch) => scratch,
        Err(Refusal(why)) => {
            eprintln!("REFUSED: {why}");
            return Refusal::EXIT_CODE;
        }
    };
    // The serve path polls deep futures; give it a thread with room to spare
    // instead of the main thread's platform default (1 MiB on Windows).
    std::thread::Builder::new()
        .name("picture-text-desk".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || desk::run(&scratch))
        .and_then(|thread| thread.join().map_err(|_| std::io::Error::other("panicked")))
        .unwrap_or_else(|error| {
            eprintln!("UNMEASURABLE: {error}");
            Refusal::EXIT_CODE
        })
}

#[cfg(any(target_os = "macos", windows))]
mod desk {
    use super::checks::{self, reply_facts, Row, SourceWindow};
    use super::platform::{self, Desk, Launch};
    use super::protocol::{Counter, Mode};
    use super::wire::Wire;
    use std::io::Write;
    use std::path::Path;
    use std::time::Instant;

    struct Log(std::fs::File);

    impl Log {
        fn line(&mut self, text: &str) {
            // A failed detail-log write must not hide a row from stdout.
            let _ = writeln!(self.0, "{text}");
            let _ = self.0.flush();
        }
    }

    struct Run {
        desk: Desk,
        wire: Wire,
        log: Log,
        rows: Vec<Row>,
        counters: Vec<(String, Option<Counter>)>,
    }

    impl Run {
        fn row(&mut self, row: Row) {
            println!("{}", row.stdout_line());
            self.log.line(&row.log_line());
            self.rows.push(row);
        }

        fn sample(&mut self, when: &str, launch: &Launch) {
            let counter = self.desk.counter(launch);
            self.log.line(&format!("counter {when}: {counter:?}"));
            self.counters.push((when.to_owned(), counter));
        }

        fn launch(&mut self, mode: Mode) -> Result<(Launch, String), String> {
            let launch = self.desk.launch(mode)?;
            self.log.line(&format!(
                "launched {mode:?}: pid {} start {} windows {:?}",
                launch.ready.pid, launch.start, launch.ready.windows
            ));
            let target = match self.desk.target(&launch) {
                Ok(target) => target,
                Err(error) => {
                    let closed = self.desk.close(launch);
                    return Err(format!("{error}; close: {closed:?}"));
                }
            };
            Ok((launch, target))
        }

        fn close(&mut self, launch: Launch) -> Result<(), String> {
            let closed = self.desk.close(launch)?;
            self.log.line(&format!("closed: {closed}"));
            let cards = std::mem::take(&mut *self.wire.cards.lock().unwrap());
            self.log
                .line(&format!("cards: {}", serde_json::json!(cards)));
            Ok(())
        }

        /// One read; the full reply goes to the log with image bytes hashed.
        async fn read(
            &mut self,
            label: &str,
            target: &str,
            picture: bool,
        ) -> (Result<checks::ReplyFacts, String>, std::time::Duration) {
            *self.wire.target.lock().unwrap() = Some(target.to_owned());
            let began = Instant::now();
            let reply = self.wire.read(target, picture).await;
            let elapsed = began.elapsed();
            match &reply {
                Ok(body) => self.log.line(&format!(
                    "reply {label} picture={picture} {}ms: {}",
                    elapsed.as_millis(),
                    checks::redact(body)
                )),
                Err(error) => self.log.line(&format!("reply {label} failed: {error}")),
            }
            (reply.map(|body| reply_facts(&body)), elapsed)
        }

        /// One read with a picture of `mode`'s window in `launch`.
        ///
        /// On macOS the driver first brings the test app to the front, so the
        /// read finds it already there and needs no front of its own, and the
        /// log gets a timing line for the read from the product's probe hooks.
        async fn picture(
            &mut self,
            label: &str,
            target: &str,
            launch: &Launch,
            mode: Mode,
        ) -> (Result<checks::ReplyFacts, String>, std::time::Duration) {
            #[cfg(windows)]
            {
                let _ = (launch, mode);
                self.read(label, target, true).await
            }
            #[cfg(target_os = "macos")]
            {
                use cerebellum::desk_probe::{
                    begin_passive_picture_bracket_probe, take_fronting_timings,
                    take_picture_bracket_probe,
                };
                use cerebellum_macos::{
                    begin_picture_timing_for_probe, take_picture_timing_for_probe,
                };
                let driver_front = match self.desk.front(launch) {
                    Ok(took) => {
                        self.log.line(&format!(
                            "fronted {label}: pid {} frontmost after {}ms",
                            launch.ready.pid,
                            took.as_millis()
                        ));
                        Some(took)
                    }
                    Err(error) => {
                        // Still read: the row then shows what the module
                        // does with a test app left in the background.
                        self.log.line(&format!("front {label} failed: {error}"));
                        None
                    }
                };
                let _ = take_fronting_timings();
                if let Some(window) = launch
                    .ready
                    .window(mode)
                    .and_then(|number| u32::try_from(number).ok())
                {
                    begin_picture_timing_for_probe(window);
                }
                begin_passive_picture_bracket_probe();
                let origin = Instant::now();
                let read = self.read(label, target, true).await;
                let bracket = take_picture_bracket_probe().unwrap_or_default();
                // A restore can be confirmed after the reply; wait as long as
                // the module watches for a late activation before collecting.
                tokio::time::sleep(std::time::Duration::from_millis(
                    cerebellum::budgets::LATE_ACTIVATION_WATCH_MS + 100,
                ))
                .await;
                let mut stamps = take_picture_timing_for_probe();
                stamps.sort_by_key(|&(_, at)| at);
                let timings = take_fronting_timings();
                // The last: a call may front once before only to measure the
                // restore, and the picture is taken in the front after it.
                let fronting = timings
                    .iter()
                    .rfind(|timing| timing.target_pid == launch.ready.pid);
                let report = bracket.bracket.as_ref();
                let line = super::timing::PictureTiming {
                    origin,
                    driver_front,
                    bound_ms: cerebellum::budgets::FRONTING_BRACKET_MS,
                    previous_frontmost: report.and_then(|report| report.previous_frontmost),
                    longest_fronted_interval_ms: report
                        .map(|report| report.longest_fronted_interval_ms),
                    restore: report.map(|report| format!("{:?}", report.restore)),
                    stop: report
                        .and_then(|report| report.stop.as_ref())
                        .map(|stop| format!("{stop:?}")),
                    restore_started_by_cutoff: report
                        .map(|report| report.restore_started_by_cutoff),
                    cutoff: bracket.cutoff,
                    deadline: bracket.deadline,
                    front_requested_at: fronting.and_then(|timing| timing.front_requested_at),
                    confirmed_front_ms: fronting.and_then(|timing| timing.confirmed_front_ms),
                    restore_confirmed_ms: fronting.and_then(|timing| timing.restore_confirmed_ms),
                    stamps: &stamps,
                }
                .json();
                self.log.line(&format!("timing {label}: {line}"));
                read
            }
        }

        fn recorded(&self, facts: &checks::ReplyFacts) -> Option<SourceWindow> {
            facts
                .image_id
                .as_deref()
                .and_then(|id| self.wire.recorded_source(id))
        }

        async fn window_a(&mut self) -> Result<(), String> {
            let (launch, target) = self.launch(Mode::A)?;
            self.sample("A launched", &launch);
            let (facts, elapsed) = self.picture("A", &target, &launch, Mode::A).await;
            let expected = self.desk.window(&launch, Mode::A);
            self.log.line(&format!("driver window A: {expected:?}"));
            let rectangle_allowed = cfg!(target_os = "macos");
            let verdict = facts
                .clone()
                .and_then(|facts| checks::judge_save_copy(&facts, rectangle_allowed));
            self.row(Row::new(checks::ROW_A, verdict, elapsed));
            let verdict = facts.and_then(|facts| {
                let recorded = self.recorded(&facts);
                self.log.line(&format!("module record: {recorded:?}"));
                checks::judge_source(&facts, recorded.as_ref(), &expected?)
            });
            self.row(Row::new(checks::ROW_B, verdict, elapsed));
            let (facts, elapsed) = self.read("A plain", &target, false).await;
            let verdict = facts.and_then(|facts| checks::judge_no_picture(&facts));
            self.row(Row::new(checks::ROW_E, verdict, elapsed));
            self.sample("A after reads", &launch);
            self.close(launch)
        }

        async fn check_exclusion(
            &mut self,
            launch: &Launch,
            target: &str,
            mode: Mode,
            other: &Launch,
            other_mode: Mode,
            name: &'static str,
        ) -> Result<(), String> {
            let peer = self.desk.window(other, other_mode)?;
            let (facts, elapsed) = self.picture(mode.word(), target, launch, mode).await;
            let expected = self.desk.window(launch, mode);
            self.log
                .line(&format!("driver window {mode:?}: {expected:?}"));
            let verdict = facts.and_then(|facts| {
                if self.desk.window(other, other_mode)? != peer {
                    return Err("the other app's window changed during the read".into());
                }
                let recorded = self.recorded(&facts);
                self.log.line(&format!("module record: {recorded:?}"));
                checks::judge_exclusion(
                    &facts,
                    recorded.as_ref(),
                    &expected?,
                    mode.label().expect("target window draws a label"),
                    other_mode.label().expect("other window draws a label"),
                )
            });
            self.row(Row::new(name, verdict, elapsed));
            Ok(())
        }

        async fn both(&mut self) -> Result<(), String> {
            let (a, target_a) = self.launch(Mode::A)?;
            let (b, target_b) = self.launch(Mode::B)?;
            if target_a == target_b {
                return Err("windows A and B resolved to the same app".into());
            }
            self.sample("A with B launched", &a);
            self.sample("B with A launched", &b);
            self.check_exclusion(&a, &target_a, Mode::A, &b, Mode::B, checks::ROW_C_A)
                .await?;
            self.check_exclusion(&b, &target_b, Mode::B, &a, Mode::A, checks::ROW_C_B)
                .await?;
            self.sample("A after both reads", &a);
            self.sample("B after both reads", &b);
            self.close(a)?;
            self.close(b)
        }

        async fn blank(&mut self) -> Result<(), String> {
            let (launch, target) = self.launch(Mode::Blank)?;
            self.sample("blank launched", &launch);
            let (facts, elapsed) = self.picture("blank", &target, &launch, Mode::Blank).await;
            let verdict = facts.and_then(|facts| checks::judge_blank(&facts));
            self.row(Row::new(checks::ROW_D, verdict, elapsed));
            self.sample("blank after read", &launch);
            self.close(launch)
        }

        async fn all(&mut self) -> Result<(), String> {
            self.window_a().await?;
            self.both().await?;
            self.blank().await?;
            let verdict = checks::judge_counter(&self.counters);
            self.row(Row::new(checks::ROW_F, verdict, std::time::Duration::ZERO));
            Ok(())
        }
    }

    pub fn run(scratch: &Path) -> i32 {
        #[cfg(target_os = "macos")]
        let opened = platform::open_log().inspect_err(|error| eprintln!("{error}"));
        #[cfg(windows)]
        let opened = platform::open_log(scratch);
        let Ok((log_path, log)) = opened else {
            eprintln!("UNMEASURABLE: cannot create the private log");
            return 2;
        };
        let mut log = Log(log);
        log.line(&format!(
            "picture-text desk test; scratch {}; isolated planes",
            scratch.display()
        ));
        let (desk, wire) = match Desk::new(scratch).and_then(|desk| {
            let wire = Wire::new(scratch.join("cingulate-raised.json"))?;
            Ok((desk, wire))
        }) {
            Ok(setup) => setup,
            Err(error) => {
                log.line(&format!("UNMEASURABLE: {error}"));
                eprintln!("UNMEASURABLE: see {}", log_path.display());
                return 2;
            }
        };
        let Ok(runtime) = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
        else {
            return 2;
        };
        let mut run = Run {
            desk,
            wire,
            log,
            rows: Vec::new(),
            counters: Vec::new(),
        };
        // macOS's `open` launches the app outside the terminal's foreground
        // job. Handle SIGTERM so an abort still closes the test windows.
        #[cfg(target_os = "macos")]
        let outcome = runtime.block_on(async {
            use tokio::signal::unix::{signal, SignalKind};
            let mut terminate = signal(SignalKind::terminate())
                .map_err(|error| format!("cannot watch for SIGTERM: {error}"))?;
            run.log.line(&format!("driver PID: {}", std::process::id()));
            tokio::select! {
                outcome = run.all() => outcome,
                _ = terminate.recv() => Err("interrupted".to_string()),
            }
        });
        #[cfg(windows)]
        let outcome = runtime.block_on(run.all());
        // After an interrupt or an early stop, close whatever is still open.
        let mut code = match &outcome {
            Ok(()) if run.rows.iter().all(|row| row.pass) => 0,
            Ok(()) => 1,
            Err(_) => 2,
        };
        if let Err(error) = outcome {
            run.log.line(&format!("stopped: {error}"));
        }
        for closed in run.desk.close_all() {
            run.log.line(&format!("cleanup: {closed}"));
            if closed.starts_with("LEFT RUNNING") {
                code = 2;
            }
        }
        if let Err(error) = run.desk.remove_data() {
            run.log.line(&format!("scratch data not removed: {error}"));
            code = 2;
        }
        let _ = std::fs::remove_file(scratch.join("cingulate-raised.json"));
        runtime.shutdown_timeout(std::time::Duration::from_secs(2));
        eprintln!("log: {}", log_path.display());
        code
    }
}
