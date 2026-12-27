//! Drive the three takeover capabilities OVER THE WIRE and report each
//! verification arm on its own line.
//!
//! `computer.takeover_move`, `computer.takeover_scroll` and
//! `computer.takeover_drag` post input to the whole session rather than to one
//! process, and ship withheld behind two build keys:
//! `CEREBELLUM_GLOBAL_DISPATCH_REVIEW_REVISION` and
//! `CEREBELLUM_TAKEOVER_DISPATCH_REVIEW_REVISION`. The move and drag name
//! points in an image a `computer.read_state` call returned, so the probe
//! reads TextEdit's state with its image first; that call raises the app
//! question, and the first takeover call raises the takeover question. The
//! probe answers both "allow for this conversation". Their guards -- the
//! focus re-check, the idle gate, and the abort on input -- are covered by unit tests over fake drivers as
//! far as fake drivers can go. What no unit test can supply is a real cursor
//! on a real GUI session with a real person's hand on the mouse, and that is
//! what this probe measures.
//!
//! A WIRE CLIENT, deliberately, and not an in-process harness like
//! `live_synthetic_input`. macOS attributes input-posting permission to the
//! process that was granted it -- the supervised module under its own
//! supervisor -- so a probe that posted from its own process would measure a
//! different principal and could pass while the shipped module could not post
//! at all.
//!
//! Run:
//!
//! ```text
//! cargo run -p cerebellum --example live_global_cursor -- --quiet
//! cargo run -p cerebellum --example live_global_cursor -- --hands
//! cargo run -p cerebellum --example live_global_cursor -- --quiet --connection <file>
//! ```
//!
//! `--quiet` runs the arms that need nobody at the desk. `--hands` runs the
//! arms that need a person in the VM window: the probe counts down and the
//! operator moves the mouse when it says NOW.
//!
//! Every arm prints one line, `ARM <n> <name>: PASS|FAIL <evidence>`, so a
//! reader on the far end of an SSH session can find the verdict without
//! reading the log. Exit 0 only when every arm in the chosen set holds. An arm
//! that could not be run at all prints UNMEASURABLE and exits 1: a null is
//! never reported as a pass.
//!
//! The probe does not measure seizure source or latency, idle estimates, severity, or individual native posts.

use std::process::ExitCode;

/// The global cursor exists where a window server does. On other hosts this
/// still has to compile -- the Linux lint phase builds every target -- so it
/// compiles to a main that says why there is nothing to run.
#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    eprintln!(
        "this probe drives the macOS global cursor against a running daemon \
         and has nothing to run here"
    );
    ExitCode::from(1)
}

#[cfg(target_os = "macos")]
#[tokio::main]
async fn main() -> ExitCode {
    probe::run().await
}

#[cfg(target_os = "macos")]
mod probe {
    use std::path::{Path, PathBuf};
    use std::process::{Command, ExitCode};
    use std::time::Duration;

    use serde_json::{json, Value};
    use subc_control::{ClientControlRequest, ClientControlResponse};
    use subc_protocol::manifest::ProviderRole;
    use subc_protocol::{
        BindIdentity, Flags, Frame, FrameType, Priority, RouteTarget, PROTOCOL_VERSION,
    };
    use subc_transport::{authenticate_client, connection_file, read_frame, write_frame};
    use tokio::net::TcpStream;
    use tokio::time::{sleep, timeout};

    const MODULE_ID: &str = "cerebellum";
    const TARGET_BUNDLE: &str = "com.apple.TextEdit";
    const TARGET_APP: &str = "TextEdit";
    /// Activated to steal the front, which is the whole point of arm 3.
    const INTRUDER_APP: &str = "Finder";
    const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

    /// Frame-level timeline on stderr when `CEREBELLUM_PROBE_TRACE` is set.
    /// Each line carries milliseconds since the probe started, so a stalled
    /// reply reads as a gap between a `->` and its `<-` rather than as a
    /// timeout with no history.
    fn trace(line: &str) {
        use std::sync::OnceLock;
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        static ENABLED: OnceLock<bool> = OnceLock::new();
        let enabled = *ENABLED.get_or_init(|| std::env::var_os("CEREBELLUM_PROBE_TRACE").is_some());
        if enabled {
            let start = START.get_or_init(std::time::Instant::now);
            eprintln!("[{:>8} ms] {line}", start.elapsed().as_millis());
        }
    }
    /// The idle gate's threshold in milliseconds, as `OBSERVED_DISPATCH_IDLE_MS`
    /// defines it.
    ///
    /// Written out rather than imported from the module on purpose. Importing it
    /// would compare the running module's threshold against itself, so a build
    /// that silently changed the number would still pass; this way the probe
    /// fails when the desk stops enforcing the second that was specified.
    const IDLE_THRESHOLD_MS: u64 = 1_000;
    /// Points inside TextEdit's window, as fractions of the image the probe
    /// read, so they land in the window whatever its size on this desk.
    const MOVE_AT: (f64, f64) = (0.40, 0.45);
    const DRAG_FROM: (f64, f64) = (0.30, 0.40);
    const DRAG_TO: (f64, f64) = (0.55, 0.60);

    /// One arm's verdict.
    ///
    /// `Unmeasurable` is separate from `Fail` on purpose: an arm that could not
    /// run says nothing about the mechanism, and reporting it as a failure
    /// invites someone to go fix code that was never exercised.
    enum Verdict {
        Pass(String),
        Fail(String),
        Unmeasurable(String),
    }

    struct Arm {
        number: &'static str,
        name: &'static str,
        verdict: Verdict,
    }

    impl Arm {
        fn pass(number: &'static str, name: &'static str, evidence: impl Into<String>) -> Self {
            Self {
                number,
                name,
                verdict: Verdict::Pass(evidence.into()),
            }
        }

        fn fail(number: &'static str, name: &'static str, evidence: impl Into<String>) -> Self {
            Self {
                number,
                name,
                verdict: Verdict::Fail(evidence.into()),
            }
        }

        fn unmeasurable(number: &'static str, name: &'static str, why: impl Into<String>) -> Self {
            Self {
                number,
                name,
                verdict: Verdict::Unmeasurable(why.into()),
            }
        }

        fn held(&self) -> bool {
            matches!(self.verdict, Verdict::Pass(_))
        }

        fn report(&self) {
            let (word, evidence) = match &self.verdict {
                Verdict::Pass(evidence) => ("PASS", evidence),
                Verdict::Fail(evidence) => ("FAIL", evidence),
                Verdict::Unmeasurable(why) => ("UNMEASURABLE", why),
            };
            println!("ARM {} {}: {} {}", self.number, self.name, word, evidence);
        }
    }

    pub async fn run() -> ExitCode {
        let mut hands = false;
        let mut quiet = false;
        let mut connection: Option<PathBuf> = None;
        let mut args = std::env::args().skip(1);
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--quiet" => quiet = true,
                "--hands" => hands = true,
                "--poke" => {
                    let Some(ms) = args.next().and_then(|value| value.parse::<u64>().ok()) else {
                        eprintln!("--poke needs a delay in milliseconds");
                        return ExitCode::from(2);
                    };
                    return poke_after(ms);
                }
                "--connection" => match args.next() {
                    Some(path) => connection = Some(PathBuf::from(path)),
                    None => {
                        eprintln!("--connection needs a file path");
                        return ExitCode::from(2);
                    }
                },
                other => {
                    eprintln!("unknown argument {other:?}");
                    eprintln!("usage: live_global_cursor --quiet | --hands [--connection <file>]");
                    return ExitCode::from(2);
                }
            }
        }
        if quiet == hands {
            eprintln!("choose exactly one of --quiet and --hands");
            eprintln!("usage: live_global_cursor --quiet | --hands [--connection <file>]");
            return ExitCode::from(2);
        }

        let mut wire = match Wire::open(connection.as_deref()).await {
            Ok(wire) => wire,
            Err(reason) => {
                eprintln!("could not reach the daemon: {reason}");
                return ExitCode::from(1);
            }
        };

        // Preconditions first, and reported as UNMEASURABLE rather than as a
        // failing arm: a locked screen or a module that does not serve these
        // capabilities tells you nothing about the guards under test.
        if let Err(reason) = wire.catalogue_serves_pointer_capabilities().await {
            let label = if hands { "1" } else { "4" };
            Arm::unmeasurable(label, "preconditions", reason).report();
            return ExitCode::from(1);
        }
        if cerebellum_macos::screen_is_locked() == Some(true) {
            let label = if hands { "1" } else { "4" };
            Arm::unmeasurable(
                label,
                "preconditions",
                "the screen is locked, so no global post can be delivered",
            )
            .report();
            return ExitCode::from(1);
        }
        if let Err(reason) = front(TARGET_APP) {
            let label = if hands { "1" } else { "4" };
            Arm::unmeasurable(label, "preconditions", reason).report();
            return ExitCode::from(1);
        }

        let arms = if quiet {
            quiet_arms(&mut wire).await
        } else {
            hands_arms(&mut wire).await
        };

        println!();
        for arm in &arms {
            arm.report();
        }
        if arms.iter().all(Arm::held) {
            ExitCode::SUCCESS
        } else {
            ExitCode::from(1)
        }
    }

    async fn quiet_arms(wire: &mut Wire) -> Vec<Arm> {
        // The poke arm posts input from a second process, which the idle gate
        // rightly counts as a person for the next second; it runs last so the
        // arms that need a quiet machine are not measuring its residue.
        let four = arm_four(wire).await;
        let three = arm_three(wire).await;
        let two_plus = arm_two_plus(wire).await;
        let one = arm_one_second_process(wire).await;
        vec![four, three, two_plus, one]
    }

    async fn hands_arms(wire: &mut Wire) -> Vec<Arm> {
        let minus = arm_two_minus(wire).await;
        let one = arm_one_hardware(wire).await;
        vec![minus, one]
    }

    /// Child mode: wait for the module's heartbeat marker on a tap of our own,
    /// sleep, post one mouse-move globally from THIS process, exit.
    ///
    /// The tap sees the post under this child's pid, which is neither the
    /// module's nor the parent probe's, so the seize watcher classifies it as
    /// another process seizing input: the same stop path a person's input
    /// takes, reachable at a chosen millisecond instead of whenever a hand
    /// lands. The delay counts from the heartbeat marker after the idle check,
    /// so the poke falls within the drag rather than before the first post.
    fn poke_after(ms: u64) -> ExitCode {
        use std::io::Write;
        let tap = match cerebellum_macos::SessionEventTap::listen(256) {
            Ok(tap) => tap,
            Err(error) => {
                eprintln!("poke: could not create a session tap: {error:?}");
                return ExitCode::from(1);
            }
        };
        let own_pid = i64::from(std::process::id());
        println!("ready");
        let _ = std::io::stdout().flush();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                eprintln!("poke: no heartbeat marker from another process within 5 s");
                return ExitCode::from(3);
            }
            match tap.events().recv_timeout(remaining) {
                Ok(event) if event.marker_nonce != 0 && event.source_unix_process_id != own_pid => {
                    break;
                }
                Ok(_) => continue,
                Err(_) => {
                    eprintln!("poke: the tap stopped delivering");
                    return ExitCode::from(3);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(ms));
        let event = match cerebellum_macos::mouse_move_event(cerebellum_macos::EventPoint {
            x: 450.0,
            y: 430.0,
        }) {
            Ok(event) => event,
            Err(error) => {
                eprintln!("poke: could not construct a mouse move: {error:?}");
                return ExitCode::from(1);
            }
        };
        let _ = cerebellum_macos::post_event_globally(event);
        ExitCode::SUCCESS
    }

    // ---------------------------------------------------------------- arm 1

    /// A drag can stop when a second process posts input during the sequence.
    ///
    /// Runs without a person: a child of this probe posts one mouse-move at a
    /// chosen delay after the drag request goes out, so the event lands at a
    /// known point in the sequence. Three delays
    /// cover the sequence (three posts 50 ms apart plus the tail); a delay that
    /// lands before the idle read refuses `not_idle` instead, which is the
    /// gate doing its job and is reported as such rather than as a miss.
    async fn arm_one_second_process(wire: &mut Wire) -> Arm {
        const ONE: &str = "1";
        const ONE_NAME: &str = "abort_on_second_process_input_during_sequence";
        let probe_binary = match std::env::current_exe() {
            Ok(path) => path,
            Err(error) => {
                return Arm::unmeasurable(
                    ONE,
                    ONE_NAME,
                    format!("cannot find this probe binary: {error}"),
                );
            }
        };

        let mut aborts = 0u32;
        let mut evidence = Vec::new();
        // From the heartbeat: post 0 at ~1 ms, post 1 at ~51, post 2 at ~101,
        // tail to ~201. Two delays inside the sequence, one in the tail.
        for poke_after_ms in [20u64, 70, 150] {
            // Let the machine go idle past the gate before each attempt; the
            // previous attempt's own posts are carried by the estimator, but
            // the poke was another process's input and clears the carry.
            sleep(Duration::from_millis(1300)).await;
            if let Err(reason) = wire.read_image().await {
                return Arm::unmeasurable(ONE, ONE_NAME, reason);
            }
            let mut child = match Command::new(&probe_binary)
                .arg("--poke")
                .arg(poke_after_ms.to_string())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::inherit())
                .spawn()
            {
                Ok(child) => child,
                Err(error) => {
                    return Arm::unmeasurable(
                        ONE,
                        ONE_NAME,
                        format!("the poke didn't start: {error}"),
                    );
                }
            };
            {
                use std::io::BufRead;
                let stdout = child.stdout.take().expect("piped stdout");
                let mut line = String::new();
                let _ = std::io::BufReader::new(stdout).read_line(&mut line);
                if line.trim() != "ready" {
                    let reason = format!("the poke child did not report ready (got {line:?})");
                    return Arm::unmeasurable(ONE, ONE_NAME, reason);
                }
            }
            let arguments = wire.drag(DRAG_FROM, DRAG_TO);
            let reply = match wire.tool_call("computer.takeover_drag", arguments).await {
                Ok(reply) => reply,
                Err(reason) => return Arm::unmeasurable(ONE, ONE_NAME, reason),
            };
            let _ = child.wait();
            match reply["outcome"].as_str() {
                Some("user_seized_control") => {}
                Some("completed") if poke_after_ms > 101 => {
                    // Landed after the last post: the sequence was already
                    // complete, and a stop would have been wrong. What it must
                    // do instead is clear the carry, which the next attempt's
                    // idle read shows.
                    evidence.push(format!(
                        "poke at {poke_after_ms}ms (tail): completed, as a post-sequence event \
                         should"
                    ));
                    continue;
                }
                other => {
                    evidence.push(format!("poke at {poke_after_ms}ms: answered {other:?}"));
                    continue;
                }
            }
            aborts += 1;
            evidence.push(format!(
                "poke at {poke_after_ms}ms: wire outcome=user_seized_control"
            ));
        }

        if aborts == 0 {
            return Arm::fail(
                ONE,
                ONE_NAME,
                format!("no poke stopped a drag ({})", evidence.join("; ")),
            );
        }
        Arm::pass(
            ONE,
            ONE_NAME,
            format!(
                "{aborts} of 3 pokes stopped the drag; {}",
                evidence.join("; ")
            ),
        )
    }

    // ---------------------------------------------------------------- arm 4

    /// Check the replies for global pointer actions at an idle desk.
    async fn arm_four(wire: &mut Wire) -> Arm {
        const NUMBER: &str = "4";
        const NAME: &str = "global_pointer_replies";
        let mut evidence = Vec::new();

        if let Err(reason) = wire.read_image().await {
            return Arm::unmeasurable(NUMBER, NAME, reason);
        }
        for (capability, arguments) in [
            ("computer.takeover_move", wire.move_to(MOVE_AT)),
            ("computer.takeover_drag", wire.drag(MOVE_AT, DRAG_TO)),
            (
                "computer.takeover_scroll",
                json!({"target": TARGET_BUNDLE, "axis": "vertical", "amount_lines": -1}),
            ),
        ] {
            let reply = match wire.pointer_action(capability, arguments).await {
                Ok(reply) => reply,
                Err(reason) => return Arm::unmeasurable(NUMBER, NAME, reason),
            };
            if reply["outcome"] != json!("completed") {
                return Arm::fail(
                    NUMBER,
                    NAME,
                    format!("{capability} did not complete: {reply}"),
                );
            }
            if reply.get("containment_rung").is_some() {
                return Arm::fail(
                    NUMBER,
                    NAME,
                    format!(
                        "{capability} reply carries containment_rung, which its result schema \
                         does not declare: {reply}"
                    ),
                );
            }
            evidence.push(format!(
                "{capability} wire outcome=completed, no containment_rung"
            ));
        }
        Arm::pass(NUMBER, NAME, evidence.join(" | "))
    }

    // ---------------------------------------------------------------- arm 3

    /// The front is re-checked before the post, so an application that steals
    /// it after the call is admitted stops the post. A takeover action never
    /// brings its target forward to recover.
    ///
    /// The positive control is not decoration. A refusal on its own is also what
    /// a probe that can never post produces, and the two read identically; the
    /// second move proves the refusal was about the front and not about the
    /// probe.
    async fn arm_three(wire: &mut Wire) -> Arm {
        const NUMBER: &str = "3";
        const NAME: &str = "focus_toctou_refused";

        if let Err(reason) = wire.read_image().await {
            return Arm::unmeasurable(NUMBER, NAME, reason);
        }
        if let Err(reason) = front(INTRUDER_APP) {
            return Arm::unmeasurable(NUMBER, NAME, reason);
        }
        let arguments = wire.move_to(MOVE_AT);
        let reply = match wire.tool_call("computer.takeover_move", arguments).await {
            Ok(reply) => reply,
            Err(reason) => return Arm::unmeasurable(NUMBER, NAME, reason),
        };
        if reply["outcome"] != json!("target_not_frontmost")
            || reply["reason"] != json!("target_focus_mismatch")
        {
            return Arm::fail(
                NUMBER,
                NAME,
                format!(
                    "a move issued while {INTRUDER_APP} was frontmost answered {reply}, not \
                     target_not_frontmost for target_focus_mismatch"
                ),
            );
        }

        if let Err(reason) = front(TARGET_APP) {
            return Arm::unmeasurable(NUMBER, NAME, reason);
        }
        let arguments = wire.move_to(DRAG_FROM);
        let control = match wire
            .pointer_action("computer.takeover_move", arguments)
            .await
        {
            Ok(reply) => reply,
            Err(reason) => return Arm::unmeasurable(NUMBER, NAME, reason),
        };
        if control["outcome"] != json!("completed") {
            return Arm::fail(
                NUMBER,
                NAME,
                format!(
                    "the positive control did not complete once {TARGET_APP} was fronted \
                     again ({control}), so the refusal above may not have been about focus"
                ),
            );
        }
        Arm::pass(
            NUMBER,
            NAME,
            format!(
                "wire outcome=target_not_frontmost reason=target_focus_mismatch with \
                  {INTRUDER_APP} fronted; positive control completed with {TARGET_APP} fronted"
            ),
        )
    }

    // --------------------------------------------------------------- arm 2+

    /// An idle desk is not refused as busy.
    ///
    /// The paired half of arm 2-. Without it, a gate that refused every post
    /// would satisfy arm 2- perfectly.
    async fn arm_two_plus(wire: &mut Wire) -> Arm {
        const NUMBER: &str = "2+";
        const NAME: &str = "idle_gate_passes_when_idle";

        if let Err(reason) = wire.read_image().await {
            return Arm::unmeasurable(NUMBER, NAME, reason);
        }
        // Longer than the threshold, and measured from after the image is
        // read so the read itself does not shorten the idle window.
        sleep(Duration::from_secs(2)).await;
        let arguments = wire.move_to(MOVE_AT);
        let reply = match wire.tool_call("computer.takeover_move", arguments).await {
            Ok(reply) => reply,
            Err(reason) => return Arm::unmeasurable(NUMBER, NAME, reason),
        };
        if reply["outcome"] == json!("not_idle") {
            return Arm::fail(
                NUMBER,
                NAME,
                format!("a move after 2s of no input was refused not_idle: {reply}"),
            );
        }
        Arm::pass(
            NUMBER,
            NAME,
            format!(
                "after 2000ms with no input (threshold {IDLE_THRESHOLD_MS}ms) the move \
                 answered {}, which is not not_idle",
                reply["outcome"]
            ),
        )
    }

    // --------------------------------------------------------------- arm 2-

    /// Input from the person at the desk makes the very next post refuse.
    ///
    /// Repeated attempts cover the gap between the probe cue and the operator moving.
    async fn arm_two_minus(wire: &mut Wire) -> Arm {
        const NUMBER: &str = "2-";
        const NAME: &str = "idle_gate_refuses_after_input";

        countdown("idle arm: at NOW, wait one second, then move the mouse for three seconds");
        // Fifteen attempts at 200 ms cover three seconds after NOW: the
        // operator is told to wait a second before moving, the same
        // instruction every cue gets, so the refusal can arrive anywhere in
        // the first few seconds rather than only at once.
        for attempt in 1..=15 {
            if let Err(reason) = wire.read_image().await {
                return Arm::unmeasurable(NUMBER, NAME, reason);
            }
            let arguments = wire.move_to(DRAG_TO);
            let reply = match wire.tool_call("computer.takeover_move", arguments).await {
                Ok(reply) => reply,
                Err(reason) => return Arm::unmeasurable(NUMBER, NAME, reason),
            };
            if reply["outcome"] == json!("not_idle") {
                // Same rhythm as every other round: the window runs out and
                // says "stop" before the verdict, so a pass caught on the
                // first attempt does not shorten the gap before the next cue.
                sleep(Duration::from_millis(200) * (15 - attempt)).await;
                speak("stop");
                sleep(Duration::from_secs(3)).await;
                return Arm::pass(
                    NUMBER,
                    NAME,
                    format!("attempt {attempt}: wire outcome=not_idle"),
                );
            }
            sleep(Duration::from_millis(200)).await;
        }
        speak("stop");
        sleep(Duration::from_secs(3)).await;
        Arm::fail(
            NUMBER,
            NAME,
            "fifteen moves at 200ms spacing after the countdown were all admitted; either the \
             operator's input did not land in the window or the idle gate did not see it",
        )
    }

    /// Check for a seizure reply when the operator moves during a drag.
    ///
    /// A drag expands to exactly three posts -- press, move, release -- whatever
    /// its geometry, so a longer path does not lengthen the window in which the
    /// operator's motion can land; the spacing between posts does. The longest
    /// path the schema permits is used anyway, since it costs nothing, and the
    /// three repeats are what actually buy the coverage.
    ///
    /// The other direction -- that our OWN posts do not abort us -- is arm 4,
    /// which completes a move and a drag with nobody touching anything.
    async fn arm_one_hardware(wire: &mut Wire) -> Arm {
        const ONE: &str = "1h";
        const ONE_NAME: &str = "seizure_reply_during_operator_input";
        // A drag is three posts 50 ms apart plus a 100 ms tail: about a quarter
        // of a second in which a hardware event aborts it. No person can hold
        // still for the second the idle gate requires and then move inside
        // that window on cue. So the probe does the timing: from NOW it issues
        // drags back to back for this long while the operator starts moving
        // about a second in. The first hardware event then lands in one of
        // three places -- mid-sequence (the abort this arm wants), in the tail
        // (clears the carry), or between drags (the next one refuses
        // not_idle). Five rounds; one hit is a measurement.
        const BURST: Duration = Duration::from_secs(6);
        const ROUNDS: u32 = 5;

        let mut aborts = 0u32;
        let mut evidence = Vec::new();

        for round in 1..=ROUNDS {
            countdown(&format!(
                "round {round} of {ROUNDS}: after now, wait one second, then move the mouse \
                 for three seconds"
            ));
            let burst_started = std::time::Instant::now();
            let (mut completed, mut refused_not_idle) = (0u32, 0u32);
            let seized = loop {
                if burst_started.elapsed() > BURST {
                    break false;
                }
                if let Err(reason) = wire.read_image().await {
                    return Arm::unmeasurable(ONE, ONE_NAME, reason);
                }
                let arguments = wire.drag(DRAG_FROM, DRAG_TO);
                let reply = match wire.tool_call("computer.takeover_drag", arguments).await {
                    Ok(reply) => reply,
                    Err(reason) => return Arm::unmeasurable(ONE, ONE_NAME, reason),
                };
                match reply["outcome"].as_str() {
                    Some("user_seized_control") => break true,
                    Some("not_idle") => refused_not_idle += 1,
                    Some("completed") => completed += 1,
                    other => {
                        evidence.push(format!("round {round}: answered {other:?}"));
                        break false;
                    }
                }
            };
            // The window runs its full length whether or not an abort was
            // caught, and ends with a spoken "stop": a round that ended the
            // moment it caught something made the gap after "now" vary
            // between two and ten seconds, and the operator could not tell
            // when a round was over.
            sleep(BURST.saturating_sub(burst_started.elapsed())).await;
            speak("stop");
            sleep(Duration::from_secs(3)).await;
            if !seized {
                evidence.push(format!(
                    "round {round}: no abort within {}s ({completed} completed, \
                     {refused_not_idle} refused not_idle)",
                    BURST.as_secs()
                ));
                continue;
            }
            aborts += 1;
            evidence.push(format!("round {round}: wire outcome=user_seized_control (after {completed} completed drags)"));
        }

        if aborts == 0 {
            return Arm::unmeasurable(
                ONE,
                ONE_NAME,
                format!(
                    "no seizure reply during {ROUNDS} rounds ({})",
                    evidence.join("; ")
                ),
            );
        }
        Arm::pass(
            ONE,
            ONE_NAME,
            format!(
                "{aborts} of {ROUNDS} rounds reported a seizure; {}",
                evidence.join("; ")
            ),
        )
    }

    // ------------------------------------------------------------- the wire

    /// One authenticated connection carrying both routes.
    ///
    /// Both routes share a socket because the module's consent question comes
    /// back as a REQUEST on the management channel while a reply may still be
    /// outstanding elsewhere, so every read has to be demultiplexed anyway.
    struct Wire {
        stream: TcpStream,
        tool: (u16, u32),
        management: (u16, u32),
        next_corr: u64,
        /// The image of TextEdit's window the takeover points are named in:
        /// its id, width and height in pixels.
        image: Option<(String, u64, u64)>,
    }

    impl Wire {
        async fn open(explicit: Option<&Path>) -> Result<Self, String> {
            let discovered = connection_file::discover(explicit)
                .map_err(|error| format!("no daemon connection file: {error}"))?;
            let endpoint = discovered
                .info
                .endpoints
                .first()
                .ok_or_else(|| {
                    format!(
                        "connection file {} publishes no endpoint",
                        discovered.path.display()
                    )
                })?
                .clone();
            let mut stream = TcpStream::connect(format!("{}:{}", endpoint.host, endpoint.port))
                .await
                .map_err(|error| format!("connect {}:{}: {error}", endpoint.host, endpoint.port))?;
            authenticate_client(&mut stream, &discovered.info, Duration::from_secs(5))
                .await
                .map_err(|error| format!("authenticate: {error:?}"))?;
            println!("daemon: {}", discovered.path.display());

            let mut wire = Self {
                stream,
                tool: (0, 0),
                management: (0, 0),
                next_corr: 1,
                image: None,
            };
            wire.tool = wire
                .open_route(RouteTarget::ToolProvider {
                    module_id: MODULE_ID.to_string(),
                })
                .await?;
            wire.management = wire
                .open_route(RouteTarget::ManagementSurface {
                    module_id: MODULE_ID.to_string(),
                })
                .await?;
            Ok(wire)
        }

        fn corr(&mut self) -> u64 {
            let corr = self.next_corr;
            self.next_corr += 1;
            corr
        }

        async fn open_route(&mut self, target: RouteTarget) -> Result<(u16, u32), String> {
            // `consumer_capabilities` is read once, at bind, and never again:
            // a route that did not declare elicitation here can never be asked
            // a consent question, and every pointer action needs one.
            let request = ClientControlRequest::RouteOpen {
                busy_refusals: None,
                role_versions: None,
                target: target.clone(),
                identity: BindIdentity::new("live_global_cursor", "live-global-cursor-probe"),
                consumer_identity: None,
                consumer_capabilities: Some(vec!["elicitation".to_string()]),
                admission_facts: None,
                scope: None,
            };
            let corr = self.corr();
            let body = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
            let frame = Frame::build(
                FrameType::Request,
                cerebellum::control_flags(),
                0,
                0,
                corr,
                body,
            )
            .map_err(|error| format!("build route.open frame: {error}"))?;
            write_frame(&mut self.stream, &frame)
                .await
                .map_err(|error| format!("write route.open: {error:?}"))?;
            let reply = self.await_response(corr).await?;
            match serde_json::from_slice::<ClientControlResponse>(&reply.body) {
                Ok(ClientControlResponse::RouteOpen {
                    route_channel,
                    route_epoch,
                    ..
                }) => Ok((route_channel, route_epoch)),
                Ok(other) => Err(format!("route.open for {target:?} answered {other:?}")),
                Err(error) => Err(format!(
                    "route.open reply did not parse: {error} ({})",
                    String::from_utf8_lossy(&reply.body)
                )),
            }
        }

        async fn catalogue_serves_pointer_capabilities(&mut self) -> Result<(), String> {
            let corr = self.corr();
            let request = ClientControlRequest::CatalogList {
                module_id: Some(MODULE_ID.to_string()),
            };
            let body = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
            let frame = Frame::build(
                FrameType::Request,
                cerebellum::control_flags(),
                0,
                0,
                corr,
                body,
            )
            .map_err(|error| format!("build catalog.list frame: {error}"))?;
            write_frame(&mut self.stream, &frame)
                .await
                .map_err(|error| format!("write catalog.list: {error:?}"))?;
            let reply = self.await_response(corr).await?;
            let response: ClientControlResponse = serde_json::from_slice(&reply.body)
                .map_err(|error| format!("catalog.list reply did not parse: {error}"))?;
            let ClientControlResponse::CatalogList { modules, .. } = response else {
                return Err("the daemon answered catalog.list with something else".to_string());
            };
            let entry = modules
                .iter()
                .find(|module| module.module_id == MODULE_ID)
                .ok_or_else(|| format!("{MODULE_ID} is not in the daemon's catalogue"))?;
            let mut served = Vec::new();
            for role in &entry.roles {
                if let ProviderRole::ToolProvider { tools, .. } = role {
                    served.extend(tools.iter().map(|tool| tool.name.clone()));
                }
            }
            let missing: Vec<_> = [
                "computer.read_state",
                "computer.takeover_move",
                "computer.takeover_scroll",
                "computer.takeover_drag",
            ]
            .into_iter()
            .filter(|wanted| !served.iter().any(|name| name == wanted))
            .collect();
            if missing.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "the daemon's catalogue for {MODULE_ID} does not advertise {missing:?}; \
                     the running module was built without both \
                     CEREBELLUM_GLOBAL_DISPATCH_REVIEW_REVISION and \
                     CEREBELLUM_TAKEOVER_DISPATCH_REVIEW_REVISION set, which withholds \
                     the takeover capabilities"
                ))
            }
        }

        /// Make sure an image to name points in is held, then run one
        /// pointer action.
        async fn pointer_action(
            &mut self,
            capability: &str,
            arguments: Value,
        ) -> Result<Value, String> {
            self.read_image().await?;
            self.tool_call(capability, arguments).await
        }

        /// A move to a point of TextEdit's window, as fractions of its image.
        fn move_to(&self, (x, y): (f64, f64)) -> Value {
            json!({"image_id": self.image_id(), "to": self.pixel(x, y)})
        }

        /// A drag between two points of TextEdit's window.
        fn drag(&self, from: (f64, f64), to: (f64, f64)) -> Value {
            json!({
                "image_id": self.image_id(),
                "from": self.pixel(from.0, from.1),
                "to": self.pixel(to.0, to.1),
            })
        }

        fn image_id(&self) -> String {
            self.image
                .as_ref()
                .map(|(id, _, _)| id.clone())
                .unwrap_or_default()
        }

        fn pixel(&self, x: f64, y: f64) -> Value {
            let (width, height) = self
                .image
                .as_ref()
                .map_or((0, 0), |(_, width, height)| (*width, *height));
            json!({
                "x": (width as f64 * x) as u64,
                "y": (height as f64 * y) as u64,
            })
        }

        async fn tool_call(&mut self, name: &str, arguments: Value) -> Result<Value, String> {
            let (channel, epoch) = self.tool;
            let corr = self.corr();
            self.send(
                channel,
                epoch,
                corr,
                json!({"name": name, "arguments": arguments}),
            )
            .await?;
            let reply = self.await_response(corr).await?;
            serde_json::from_slice(&reply.body)
                .map_err(|error| format!("{name} reply did not parse: {error}"))
        }

        /// Read TextEdit's state with an image of its window, once, so the
        /// takeover points have an image to be named in.
        ///
        /// The read asks for TextEdit's app grant the first time, and the
        /// question arrives as a reverse request that `await_response`
        /// answers while the call waits; the reply is the state itself. The
        /// takeover question is raised the same way by the first takeover
        /// call, and both grants last the conversation, so nothing is taken
        /// again before each action.
        async fn read_image(&mut self) -> Result<(), String> {
            if self.image.is_some() {
                return Ok(());
            }
            let reply = self
                .tool_call(
                    "computer.read_state",
                    json!({"target": TARGET_BUNDLE, "include_image": true}),
                )
                .await?;
            let image = &reply["image"];
            match (
                image["image_id"].as_str(),
                image["width_px"].as_u64(),
                image["height_px"].as_u64(),
            ) {
                (Some(id), Some(width), Some(height)) => {
                    self.image = Some((id.to_string(), width, height));
                    Ok(())
                }
                _ => Err(format!(
                    "computer.read_state for {TARGET_BUNDLE} returned no image to name points \
                     in (is Screen Recording granted?): {}",
                    reply["outcome"]
                )),
            }
        }

        async fn send(
            &mut self,
            channel: u16,
            epoch: u32,
            corr: u64,
            body: Value,
        ) -> Result<(), String> {
            trace(&format!(
                "-> request ch={channel} corr={corr} {}",
                body["name"]
                    .as_str()
                    .or(body["method"].as_str())
                    .unwrap_or("?")
            ));
            let frame = Frame::build_with_version(
                PROTOCOL_VERSION,
                FrameType::Request,
                Flags::new(false, Priority::Interactive, false),
                channel,
                epoch,
                corr,
                serde_json::to_vec(&body).map_err(|error| error.to_string())?,
            )
            .map_err(|error| format!("build request frame: {error}"))?;
            write_frame(&mut self.stream, &frame)
                .await
                .map_err(|error| format!("write request: {error:?}"))
        }

        /// Read until the reply to `corr` arrives, answering consent questions
        /// on the way.
        ///
        /// The module's question is a Request frame travelling in the same
        /// direction as its replies, so a reader that only waited for a
        /// Response would deadlock: the lease is never granted, and the answer
        /// the probe is waiting for never comes.
        async fn await_response(&mut self, corr: u64) -> Result<Frame, String> {
            loop {
                let frame = match timeout(REPLY_TIMEOUT, read_frame(&mut self.stream)).await {
                    Ok(Ok(Some(frame))) => {
                        trace(&format!(
                            "<- {:?} ch={} corr={} {} bytes",
                            frame.header.ty,
                            frame.header.channel,
                            frame.header.corr,
                            frame.body.len()
                        ));
                        frame
                    }
                    Ok(Ok(None)) => return Err("the daemon closed the connection".to_string()),
                    Ok(Err(error)) => return Err(format!("read frame: {error:?}")),
                    Err(_) => {
                        return Err(format!(
                            "no reply to correlation {corr} within {}s",
                            REPLY_TIMEOUT.as_secs()
                        ))
                    }
                };
                if frame.header.ty == FrameType::Request {
                    self.answer_question(&frame).await?;
                    continue;
                }
                if frame.header.corr == corr {
                    return Ok(frame);
                }
                // A reply to something already abandoned. Dropped rather than
                // treated as an error: a late answer is not a protocol fault.
            }
        }

        async fn answer_question(&mut self, question: &Frame) -> Result<(), String> {
            let body: Value = serde_json::from_slice(&question.body)
                .map_err(|error| format!("a reverse request did not parse: {error}"))?;
            if body["method"] != json!("elicitation/create") {
                return Err(format!(
                    "the module sent an unexpected reverse request: {body}"
                ));
            }
            // Answered on the SAME correlation the question arrived on. The
            // `id` in the body is the module's ask identifier and is not the
            // frame correlation; answering on that would reach nobody.
            let frame = Frame::build_with_version(
                PROTOCOL_VERSION,
                FrameType::Response,
                Flags::new(false, Priority::Interactive, false),
                question.header.channel,
                question.header.epoch,
                question.header.corr,
                serde_json::to_vec(&json!({"decision": "allow_30m"}))
                    .map_err(|error| error.to_string())?,
            )
            .map_err(|error| format!("build consent answer frame: {error}"))?;
            write_frame(&mut self.stream, &frame)
                .await
                .map_err(|error| format!("write consent answer: {error:?}"))
        }
    }

    // ------------------------------------------------------------- the desk

    /// Bring an application to the front of the GUI session.
    ///
    /// `open -a` rather than anything in-process: this probe normally runs over
    /// SSH as the console user, and `open` hands the request to the window
    /// server's session instead of to this terminal's. A global post is only
    /// delivered to the application that holds the front, so this is a
    /// precondition of every arm and not a convenience.
    fn front(app: &str) -> Result<(), String> {
        let status = Command::new("open")
            .arg("-a")
            .arg(app)
            .status()
            .map_err(|error| format!("could not run `open -a {app}`: {error}"))?;
        if !status.success() {
            return Err(format!(
                "`open -a {app}` exited {status}; the application could not be brought to the \
                 front, so no global post would be delivered to it"
            ));
        }
        // Activation is asynchronous, so the call returning is not the window
        // being frontmost.
        std::thread::sleep(Duration::from_millis(900));
        Ok(())
    }

    /// Ten seconds of warning, then the word the operator is waiting for.
    ///
    /// Announced in TWO places: this process's stdout, and the speaker of the
    /// session under test through `say`. The probe is normally driven over SSH,
    /// where the operator at the VM window cannot see stdout; speech needs no
    /// permission and posts no input event, so it cannot itself trip the idle
    /// gate the arm is measuring. (AppleScript into TextEdit was tried first
    /// and blocks on an Automation consent prompt nobody can answer from SSH.)
    ///
    /// Two short utterances only, each spoken to completion: "get ready" and
    /// "now". Spoken digits overlap one another (a word takes longer than the
    /// second it marks), and a spoken instruction with numbers in it
    /// ("wait one second, then three seconds, ten seconds") was heard as
    /// noise. What to do at "now" is told to the operator ONCE, before the
    /// run, and is the same for every cue: wait a second, then move the
    /// mouse for a few seconds. The seconds are printed for the SSH reader.
    fn countdown(instruction: &str) {
        println!();
        println!("{instruction}");
        speak("get ready");
        for remaining in (1..=10).rev() {
            println!("  {remaining}...");
            std::thread::sleep(Duration::from_secs(1));
        }
        println!("  NOW");
        speak("now");
    }

    /// Spoken to completion so two calls never overlap. A failure to speak
    /// changes nothing about the arm.
    fn speak(text: &str) {
        let _ = std::process::Command::new("/usr/bin/say")
            .arg(text)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}
