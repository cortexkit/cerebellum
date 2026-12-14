//! Operator-run X11 desk checks for Linux app launch, fronting, and typing.
//!
//! Run from the desktop session, with `CK_DESK_PROBE_APPROVED=1` and
//! `XDG_DATA_HOME` set to a private, pre-created directory under `/tmp/cereb-desk`.
//! Install a packaged editor (GNOME Text Editor, Kate or KWrite), `pkexec`,
//! `sudo`, the desktop's terminal, `zenity`, `xmessage`, and optionally `xdotool`.
//! Enable accessibility in the desktop session. In the VM's active X Keyboard Extension group,
//! map exact EuroSign/Lstroke and the legacy `topleftradical` keysym (but not
//! the exact U+250C keysym). The probe only reads the map; it never changes it.
//! Pass `--repeat N` to measure background typing of 20 characters in Zenity
//! (GTK 3), GNOME Text Editor (GTK 4), Kate and KWrite (Qt) rather than the numbered rows.
//! Install the `kwrite` package on Plasma to include KWrite in the sweep.
//! Install the `dolphin` package for the Qt file-list refusal. Close any existing
//! Dolphin windows first so the scratch launch cannot reuse their process.
//! Use `--grab-popup` for the operator-assisted keyboard-grab row. Open a menu
//! in the scratch editor when the run log prompts, then leave input idle.
//! On an X11 desktop with a systemd user manager, use `--k3-launch` to run only
//! the editor launch row and leave the editor running when the probe exits.
//! Then, in the same login session with the same `XDG_DATA_HOME`, run
//! `--k3-verify` to check that the original process and scope survived the
//! restart, clean up the proven editor, and remove the saved launch record.

#[cfg(not(all(target_os = "linux", feature = "desk-probe")))]
fn main() {
    eprintln!("linux_desk_check requires Linux and --features desk-probe");
    std::process::exit(2);
}

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
fn main() {
    // Debug builds put several copies of the desk harness's composed future on
    // the stack before polling it. Keep that overhead off the initial thread.
    std::thread::Builder::new()
        .name("linux-desk-check".into())
        .stack_size(32 * 1024 * 1024)
        .spawn(linux::main)
        .expect("start Linux desk check thread")
        .join()
        .expect("Linux desk check thread panicked");
}

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
#[path = "support/allowing_cingulate.rs"]
mod allowing_cingulate;

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
#[path = "support/linux_desk_observation.rs"]
mod linux_desk_observation;

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
mod linux {
    use std::{
        cell::Cell,
        collections::{BTreeMap, HashSet, VecDeque},
        env, fs,
        future::Future,
        io::{self, Write},
        os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        path::{Path, PathBuf},
        process,
        sync::{atomic::Ordering, Arc},
        time::{Duration, Instant, SystemTime, UNIX_EPOCH},
    };

    use cerebellum::{
        cingulate_client::{
            desk::ConsentDesk,
            live_call::{LiveCall, NotLive},
        },
        computer_grants::{AlwaysOpenRoute, ConsentContext, GrantCaller, QuestionCarrier},
        desk_probe::{DeskProbeCalls, LINUX_LAUNCH_DISCOVERY_TIMEOUT},
    };
    use cerebellum_computer::platform::linux::{
        launch::program_from_readings, pointer::DeskProbeWindowExtents,
    };
    use cerebellum_core::{
        clock::SystemClock,
        dispatch::{DispatchTimingState, InFlightGuard},
        identity::SessionKind,
        journal::JournalIdentity,
    };
    use cerebellum_linux::{
        atspi::{Bus, Object},
        bridge::PidFd,
        desk_step,
        desk_trace::Trace,
        desktop_entry::{desk_probe as discovery, LaunchRefusal},
        identity::IdentityReader,
        process_generation,
        session::{self, Environment},
        x11, ProcessGeneration, ProcessGenerationReading,
    };
    use serde::{Deserialize, Serialize};
    use serde_json::{json, Value};
    use subc_protocol::{
        scope::{ScopeAttributes, ScopeKind, ScopeStamp},
        Principal,
    };

    use crate::linux_desk_observation::{KeyEvents, Reconnect};

    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
    const DESK_ROOT: &str = "/tmp/cereb-desk";
    const CALLER: &str = "linux-desk-check";
    const TIMEOUT: Duration = Duration::from_secs(8);
    const QT_EDITOR_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
    const K3_STATE_FILE: &str = "k3-launch.json";

    const REVIEWS: [(&str, Option<&str>, &str); 6] = [
        (
            "K1 app identity",
            option_env!("CEREBELLUM_LINUX_APP_IDENTITY_REVIEW_REVISION"),
            "linux-app-identity-review/v1@1712e5bb",
        ),
        (
            "K2 semantic",
            option_env!("CEREBELLUM_LINUX_SEMANTIC_REVIEW_REVISION"),
            "linux-semantic-review/v1@4e651d93",
        ),
        (
            "K3 launch",
            option_env!("CEREBELLUM_LINUX_LAUNCH_REVIEW_REVISION"),
            "desk-check-only/k3",
        ),
        (
            "K4 X11 capture",
            option_env!("CEREBELLUM_LINUX_X11_CAPTURE_REVIEW_REVISION"),
            "linux-x11-capture-review/v1@05717486",
        ),
        (
            "K5 X11 fronting",
            option_env!("CEREBELLUM_LINUX_X11_FRONTING_REVIEW_REVISION"),
            "desk-check-only/k5",
        ),
        (
            "K7 X11 takeover",
            option_env!("CEREBELLUM_LINUX_X11_TAKEOVER_REVIEW_REVISION"),
            "linux-x11-takeover-review/v1@3789dfb7",
        ),
    ];

    struct Run {
        log: fs::File,
        scratch: PathBuf,
        failures: u8,
        trace: Trace,
        editor: Option<LaunchedEditor>,
    }

    impl Run {
        fn prepare() -> Result<Self> {
            if env::var("CK_DESK_PROBE_APPROVED").as_deref() != Ok("1") {
                return Err(
                    "set CK_DESK_PROBE_APPROVED=1 only for an approved live desk run".into(),
                );
            }
            let scratch = PathBuf::from(
                env::var_os("XDG_DATA_HOME")
                    .filter(|value| !value.is_empty())
                    .ok_or(
                        "set XDG_DATA_HOME to an existing 0700 directory under /tmp/cereb-desk",
                    )?,
            );
            let root = Path::new(DESK_ROOT);
            let uid = fs::metadata("/proc/self")?.uid();
            private_directory(root, uid)?;
            if scratch == root || !scratch.starts_with(root) {
                return Err("XDG_DATA_HOME must be a child of /tmp/cereb-desk".into());
            }
            private_directory(&scratch, uid)?;
            if env::var("XDG_SESSION_TYPE").as_deref() != Ok("x11")
                || env::var_os("DISPLAY").is_none_or(|value| value.is_empty())
            {
                return Err("start the check inside the X11 desktop session, not over SSH".into());
            }
            for (row, actual, expected) in REVIEWS {
                if actual != Some(expected) {
                    return Err(
                        format!("wrong build binding for {row}: expected {expected}").into(),
                    );
                }
            }

            let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
            let run_id = format!("linux-{}-{stamp}", process::id());
            let scratch = scratch.join(&run_id);
            fs::DirBuilder::new().mode(0o700).create(&scratch)?;
            let path = root.join(format!("run-{run_id}.log"));
            let log = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)?;
            let mut run = Self {
                log,
                scratch,
                failures: 0,
                trace: Trace::default(),
                editor: None,
            };
            run.line(format_args!("log: {}", path.display()))?;
            for (row, _, review) in REVIEWS {
                run.detail(format_args!("build {row}: {review}"))?;
            }
            Ok(run)
        }

        fn line(&mut self, message: std::fmt::Arguments<'_>) -> io::Result<()> {
            self.detail(message)?;
            let mut output = io::stdout().lock();
            writeln!(output, "{message}")?;
            output.flush()
        }

        fn detail(&mut self, message: std::fmt::Arguments<'_>) -> io::Result<()> {
            writeln!(self.log, "{message}")?;
            self.log.flush()
        }

        fn trace_details(&mut self) -> io::Result<()> {
            self.typing_trace().map(drop)
        }

        fn typing_trace(&mut self) -> io::Result<TypingTrace> {
            let (omitted, events) = self.trace.drain();
            let mut trace = TypingTrace::default();
            if omitted != 0 {
                writeln!(self.log, "trace: {omitted} older records omitted")?;
            }
            for event in events {
                trace.observe(&event);
                writeln!(self.log, "{event}")?;
            }
            self.log.flush()?;
            Ok(trace)
        }

        fn cleanup_editor(&mut self) -> Result<()> {
            if let Some(editor) = self.editor.take() {
                let result = editor.stop();
                self.detail(format_args!(
                    "launched editor cleanup: pid={} start_ticks={} result={result:?}",
                    editor.process.pid, editor.process.start_ticks
                ))?;
                result?;
            }
            Ok(())
        }

        fn k3_state_path(&self) -> PathBuf {
            self.scratch.with_file_name(K3_STATE_FILE)
        }

        fn handoff_editor(&mut self) -> Result<()> {
            let editor = self
                .editor
                .as_ref()
                .ok_or("no verified editor to hand off")?;
            K3State::new(editor.process).write(&self.scratch, &self.k3_state_path())?;
            self.editor = None;
            Ok(())
        }

        fn row(&mut self, number: u8, outcome: Result<String>) -> io::Result<()> {
            match outcome {
                Ok(evidence) => self.line(format_args!("{number} PASS {evidence}")),
                Err(error) => {
                    self.failures += 1;
                    self.line(format_args!("{number} FAIL {error}"))
                }
            }
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            // Explicit cleanup records failures on normal exit; this also
            // covers unwinding before the run reaches that point.
            let _ = self.cleanup_editor();
        }
    }

    struct Probe {
        calls: DeskProbeCalls,
        carrier: Arc<Carrier>,
        _drain: tokio::sync::watch::Sender<bool>,
        drain: tokio::sync::watch::Receiver<bool>,
    }

    struct Carrier {
        desk: Arc<ConsentDesk>,
        guard: Arc<InFlightGuard>,
        stamp: ScopeStamp,
    }

    impl QuestionCarrier for Carrier {
        fn desk(&self) -> Arc<ConsentDesk> {
            Arc::clone(&self.desk)
        }

        fn live(&self) -> std::result::Result<LiveCall, NotLive> {
            LiveCall::from_inbound(Some(&self.stamp), &self.guard, Arc::new(AlwaysOpenRoute))
        }
    }

    impl Probe {
        fn new() -> Self {
            let desk = Arc::new(ConsentDesk::new(Arc::new(
                crate::allowing_cingulate::AllowingCingulate::new("el_linux_desk_"),
            )));
            let clock = SystemClock::new();
            let timing = Arc::new(DispatchTimingState::new(&clock));
            let carrier = Arc::new(Carrier {
                desk: Arc::clone(&desk),
                guard: Arc::new(timing.enter(&clock)),
                stamp: ScopeStamp::new(
                    Principal::Reserved {
                        module_id: "prefrontal-core".into(),
                    },
                    CALLER,
                    1,
                    ScopeKind::Ephemeral,
                )
                .with_attributes(ScopeAttributes::new().with_agent_id(Some(CALLER.into())))
                .with_owner_authorized(true),
            });
            let (_drain, drain) = tokio::sync::watch::channel(false);
            Self {
                calls: DeskProbeCalls::default().with_consent_desk(desk),
                carrier,
                _drain,
                drain,
            }
        }

        async fn call(&self, name: &'static str, args: Value) -> Value {
            let identity = JournalIdentity {
                witness: cerebellum_core::dispatch_witness::DispatchWitness::armed(),
                principal: CALLER.into(),
                conversation_key: CALLER.into(),
                agent_project_id: CALLER.into(),
                session_kind: SessionKind::Primary,
                origin: Default::default(),
                computer_order: None,
            };
            let consent = ConsentContext::new(
                GrantCaller::new(CALLER.into(), CALLER.into(), false),
                Some(self.carrier.clone()),
                Arc::new(AlwaysOpenRoute),
                self.drain.clone(),
                None,
            );
            self.calls.serve_linux(name, args, identity, consent).await
        }
    }

    async fn check(run: &mut Run, stalls: &Cell<usize>, mode: Mode) -> Result<()> {
        let (desktop, logind) = observed(desk_step!(
            "check",
            "resolve logind/AT-SPI session",
            session::resolve_with_logind(true).await
        ))?;
        if desktop.locked || desktop.kind != session::SessionKind::X11 {
            return Err("a live, unlocked logind X11 seat is required".into());
        }
        let proof = session::X11ProofCache::default();
        let server = observed(logind.bind_x11_display(&proof).await)?;
        let (latest, selected) = observed(session::resolve_with_logind(true).await)?;
        if latest.locked
            || selected.identity() != logind.identity()
            || observed(selected.cached_x11_server(&proof))?.as_ref() != Some(&server)
        {
            return Err("the logind session or X11 peer changed during binding".into());
        }
        let environment = &desktop.environment;
        let flavor = environment
            .get("XDG_CURRENT_DESKTOP")
            .map_or("", String::as_str);
        let plasma = flavor
            .split(':')
            .any(|name| name.eq_ignore_ascii_case("KDE"));
        run.detail(format_args!(
            "logind session {} desktop={flavor:?}",
            desktop.id
        ))?;
        let reader = observed(desk_step!(
            "check",
            "initialize Linux app identity reader",
            IdentityReader::new()
        ))?;
        if let Mode::Repeat(repeat) = mode {
            return repeat_keyboard(run, &desktop, &server, &reader, stalls, repeat).await;
        }
        if mode == Mode::GrabPopup {
            return keyboard_grab_popup_row(run, &desktop, &server, stalls, plasma).await;
        }
        let probe = Probe::new();
        match mode {
            Mode::K3Verify => return verify_k3(run),
            Mode::K3Launch => {
                return launch_editor_row(run, &probe, &reader, environment, plasma)
                    .await
                    .map(drop)
            }
            _ => launch_rows(run, &probe, &reader, environment, plasma).await?,
        }
        run.trace_details()?;
        keyboard_rows(run, &probe, &desktop, &server, &reader, stalls).await
    }

    async fn keyboard_grab_popup_row(
        run: &mut Run,
        desktop: &session::DesktopSession,
        server: &x11::ProvenX11Server,
        stalls: &Cell<usize>,
        plasma: bool,
    ) -> Result<()> {
        let (row, executable, args, startup) = if plasma {
            (10, "/usr/bin/kwrite", &[][..], QT_EDITOR_STARTUP_TIMEOUT)
        } else {
            (
                9,
                "/usr/bin/gnome-text-editor",
                &["--standalone"][..],
                TIMEOUT,
            )
        };
        let title = format!("scratch-grab-menu-{}", process::id());
        let document = run.scratch.join(format!("{title}.txt"));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&document)?
            .write_all(b"Cerebellum scratch menu check\n")?;
        let mut command = process::Command::new(executable);
        command
            .args(args)
            .arg(&document)
            .env("GTK_A11Y", "atspi")
            .env("GSETTINGS_BACKEND", "memory")
            .env("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1")
            .env("QT_QPA_PLATFORM", "xcb");
        for (variable, name) in [
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "cache"),
        ] {
            let directory = run.scratch.join(name);
            fs::DirBuilder::new().mode(0o700).create(&directory)?;
            command.env(variable, directory);
        }
        let x = X11Observer {
            server,
            connection: Reconnect::new(stalls),
        };
        let target = OwnedWindow::start(&x, &mut command, title, startup).await?;
        target.activate(&x).await?;
        let bus = observed(
            Bus::connect(
                desktop
                    .accessibility
                    .as_ref()
                    .ok_or("AT-SPI is unavailable")?,
            )
            .await,
        )?;
        let wire = observed(x11::Connection::open_proven(server))?;
        let devices = observed(wire.begin_input_observation())?;
        let pid = target.generation.pid;
        let snapshot =
            || async { tokio::time::timeout(TIMEOUT, shown_editor_menus(&bus, pid)).await? };
        let closed = snapshot().await?;
        run.detail(format_args!(
            "row {row}: open a menu in the scratch editor now, then leave input idle (20 seconds)"
        ))?;
        let until = Instant::now() + Duration::from_secs(20);
        let open = loop {
            if Instant::now() >= until {
                return Err("no new showing scratch editor menu was observed".into());
            }
            let now = snapshot().await?;
            if now
                .iter()
                .any(|entry| !closed.iter().any(|(object, _)| object == &entry.0))
            {
                break now;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        };
        target.check(&x).await?;
        let before_focus = observed(wire.input_focus())?;
        let began = Instant::now();
        let grab_deadline = began + Duration::from_millis(75);
        let grab = {
            let _scope = x11::bracket_scope(grab_deadline);
            observed(wire.grab_keyboard_server())?
        };
        let probed = (|| {
            let _scope = x11::bracket_scope(grab_deadline);
            let focus = observed(wire.input_focus())?.ok_or("no X input focus")?;
            if observed(wire.active_window())? != Some(target.xid)
                || observed(wire.window_generation(target.xid))?
                    != (pid, target.generation.start_ticks.to_string())
                || observed(wire.owner_pid(focus))? != Some(pid)
                || observed(wire.resource_client(focus))?
                    != observed(wire.resource_client(target.xid))?
                || Some(focus) != before_focus
            {
                return Err("the scratch editor no longer owns X input focus".into());
            }
            observed(
                grab.probe_active_keyboard(target.xid, (devices.keyboard, devices.keyboard_master)),
            )
        })();
        observed(grab.finish())?;
        let elapsed = began.elapsed();
        // Give the toolkit a chance to process the X focus notifications.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let after = snapshot().await?;
        let unchanged = open == after && observed(wire.input_focus())? == before_focus;
        run.detail(format_args!("row {row}: successful_probe={} menu_and_focus_unchanged={unchanged} grab_elapsed={elapsed:?}; zero key posts", probed.is_ok()))?;
        probed?;
        if !unchanged {
            return Err(
                "the successful grab probe changed the scratch editor menu or focus".into(),
            );
        }
        run.detail(format_args!(
            "{row} PASS scratch editor menu and focus unchanged"
        ))?;
        Ok(())
    }

    async fn shown_editor_menus(
        bus: &Bus,
        pid: u32,
    ) -> Result<std::collections::HashSet<(Object, Vec<u32>)>> {
        let mut pending = Vec::new();
        for root in observed(bus.applications().await)? {
            if observed(bus.pid(&root).await).ok() == Some(pid) {
                pending.push(root);
            }
        }
        if pending.is_empty() {
            return Err("the scratch editor did not register on the selected AT-SPI bus".into());
        }
        let mut seen = std::collections::HashSet::new();
        let mut showing = std::collections::HashSet::new();
        while let Some(node) = pending.pop() {
            if !seen.insert(node.clone()) || seen.len() > 512 {
                return Err("scratch editor menu tree is cyclic or exceeds its read bound".into());
            }
            let (_, role) = observed(bus.role(&node).await)?;
            if matches!(role.as_str(), "menu" | "popup menu" | "list box") {
                let state = observed(bus.state(&node).await)?;
                const SHOWING: u32 = 1 << 25;
                if state.first().is_some_and(|bits| bits & SHOWING != 0) {
                    showing.insert((node.clone(), state));
                }
            }
            for child in observed(bus.children(&node).await)?.into_iter().flatten() {
                if child.peer != node.peer {
                    return Err("scratch editor menu tree crosses an AT-SPI peer".into());
                }
                pending.push(child);
            }
        }
        Ok(showing)
    }

    type LaunchCandidate = (&'static str, usize, u64, Duration);

    async fn launch_editor_row(
        run: &mut Run,
        probe: &Probe,
        reader: &IdentityReader,
        environment: &Environment,
        plasma: bool,
    ) -> Result<Option<LaunchCandidate>> {
        let candidates = if plasma {
            ["org.kde.kate", "org.kde.kwrite", "org.gnome.TextEditor"]
        } else {
            ["org.gnome.TextEditor", "org.kde.kate", "org.kde.kwrite"]
        };
        let mut selected = None;
        let mut looked = Vec::new();
        for id in candidates {
            let started = Instant::now();
            let deadline = started + LINUX_LAUNCH_DISCOVERY_TIMEOUT;
            let (outcome, entries, bytes) = discovery::resolve(
                reader,
                environment,
                id,
                &|| Instant::now() >= deadline,
                program_from_readings,
            );
            let elapsed = started.elapsed();
            let label = match &outcome {
                Ok(snapshot) => format!(
                    "{} ({})",
                    snapshot.executable().display(),
                    snapshot.subject()
                ),
                Err(reason) => reason.reason().into(),
            };
            looked.push(format!("{id}={label}"));
            run.detail(format_args!(
                "discovery {id}: {label}; entries={entries} bytes_read={bytes} elapsed={elapsed:?}"
            ))?;
            if outcome.is_ok() {
                selected = Some((id, entries, bytes, elapsed));
                break;
            }
        }
        let looked = looked.join(", ");
        if let Some((id, ..)) = selected {
            let reply = probe.call("computer.open_app", json!({"target":id})).await;
            let logged = run.detail(format_args!("computer.open_app: {reply}"));
            let evidence =
                launch_scope(run, &reply).map(|scope| format!("looked_for=[{looked}] {scope}"));
            logged?;
            run.row(
                1,
                evidence.map_err(|error| {
                    format!(
                        "looked_for=[{looked}] boot_id={} {error}",
                        machine_boot_id()
                    )
                    .into()
                }),
            )?;
        } else {
            run.row(
                1,
                Err(format!(
                    "no launchable editor; looked_for=[{looked}] boot_id={}",
                    machine_boot_id()
                )
                .into()),
            )?;
        }
        Ok(selected)
    }

    async fn launch_rows(
        run: &mut Run,
        probe: &Probe,
        reader: &IdentityReader,
        environment: &Environment,
        plasma: bool,
    ) -> Result<()> {
        let selected = launch_editor_row(run, probe, reader, environment, plasma).await?;
        let terminal = if plasma {
            "/usr/bin/konsole"
        } else {
            "/usr/bin/gnome-terminal"
        };
        run.row(2, refused_programs(reader, terminal))?;

        if let Some((id, entries, bytes, elapsed)) = selected {
            let deadline = LINUX_LAUNCH_DISCOVERY_TIMEOUT;
            let headroom = deadline.saturating_sub(elapsed);
            let numbers = format!(
                "entries={entries} bytes_read={bytes} elapsed={elapsed:?} deadline={deadline:?} headroom={headroom:?} rule=elapsed_at_most_half_deadline"
            );
            run.row(
                3,
                if elapsed <= deadline / 2 {
                    Ok(numbers)
                } else {
                    Err(numbers.into())
                },
            )?;
            let over_budget = incomplete_discovery(&run.scratch, reader, environment, id);
            run.row(4, over_budget)?;
        } else {
            run.row(3, Err("no complete discovery of a launchable candidate; see per-candidate counts in log".into()))?;
            run.row(
                4,
                Err("no verified baseline candidate for the budget comparison".into()),
            )?;
        }
        Ok(())
    }

    fn launch_scope(run: &mut Run, reply: &Value) -> Result<String> {
        if reply["outcome"] != "launched_no_window" {
            return Err(format!("launch did not return a running child: {reply}").into());
        }
        let pid = reply["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .ok_or("no launch PID")?;
        let process = generation(pid)?;
        scope_evidence(run, process, &scope_unit(process))
    }

    fn scope_unit(process: ProcessGeneration) -> String {
        format!(
            "app-cerebellum-{}-{}.scope",
            process.pid, process.start_ticks
        )
    }

    fn scope_evidence(run: &mut Run, process: ProcessGeneration, unit: &str) -> Result<String> {
        let pid = process.pid;
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
        let in_scope = cgroup.lines().any(|line| {
            line.strip_prefix("0::")
                .is_some_and(|path| path.ends_with(&format!("/{unit}")))
        });
        if in_scope {
            // Retain the proven child before any further evidence or log writes
            // can fail. The cleanup descriptor never follows a recycled PID.
            run.editor = Some(LaunchedEditor::record(process)?);
        }
        run.detail(format_args!("/proc/{pid}/cgroup: {cgroup:?}"))?;
        let status = process::Command::new("/usr/bin/systemctl")
            .args([
                "--user",
                "status",
                "--no-pager",
                "--full",
                "--lines=0",
                "--",
                unit,
            ])
            .env("SYSTEMD_COLORS", "0")
            .output()?;
        let text = String::from_utf8_lossy(&status.stdout);
        run.detail(format_args!(
            "systemctl --user status {unit}:\n{text}{}",
            String::from_utf8_lossy(&status.stderr)
        ))?;
        if !in_scope {
            return Err(format!("PID {pid} is not in {unit}").into());
        }
        let pid_string = pid.to_string();
        let line = text.lines().find(|line| {
            let trimmed =
                line.trim_start_matches(|ch: char| ch.is_whitespace() || "├─└│".contains(ch));
            trimmed.split_whitespace().next() == Some(pid_string.as_str())
        });
        if generation(pid)? != process || !status.status.success() {
            return Err(format!("could not verify live PID {pid} in {unit}").into());
        }
        let line = line.ok_or("systemctl status did not show the PID in the scope")?;
        Ok(format_k3_evidence(
            unit,
            pid,
            process.start_ticks,
            &machine_boot_id(),
            line.trim(),
        ))
    }

    fn verify_k3(run: &mut Run) -> Result<()> {
        let path = run.k3_state_path();
        let outcome = K3State::read(&path).and_then(|state| {
            // Read the machine boot ID once for this row so the launch and
            // verify logs can be compared for a single boot. An unreadable
            // boot ID cannot prove the reboot check, so verify must fail.
            let boot_id = machine_boot_id();
            if boot_id == "unreadable" {
                return Err(format_k3_verify_error(
                    &state.unit,
                    state.pid,
                    state.start_ticks,
                    &boot_id,
                    "machine boot ID is unreadable",
                )
                .into());
            }
            state
                .require_current()
                .and_then(|process| scope_evidence(run, process, &state.unit))
                .map_err(|error| {
                    format_k3_verify_error(
                        &state.unit,
                        state.pid,
                        state.start_ticks,
                        &boot_id,
                        error,
                    )
                    .into()
                })
        });
        let logged = run.row(1, outcome);
        let cleaned = run.cleanup_editor();
        let removed = match fs::remove_file(path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
        logged?;
        cleaned?;
        removed?;
        Ok(())
    }

    fn refused_programs(reader: &IdentityReader, terminal: &str) -> Result<String> {
        let mut passed = true;
        let terminal_exec = format!("{terminal} -e /usr/bin/true");
        let evidence = ["/usr/bin/pkexec", "/usr/bin/sudo", &terminal_exec]
            .map(|exec| {
                let path = exec.split_ascii_whitespace().next().unwrap_or_default();
                let outcome = discovery::check_program(reader, exec, program_from_readings);
                let installed = Path::new(path).is_file();
                passed &= installed && outcome.is_err();
                let outcome = match outcome {
                    Ok(()) => "ADMITTED",
                    Err(reason) => reason.reason(),
                };
                format!("{exec:?}={outcome} installed={installed}")
            })
            .join("; ");
        if passed {
            Ok(evidence)
        } else {
            Err(evidence.into())
        }
    }

    fn incomplete_discovery(
        scratch: &Path,
        reader: &IdentityReader,
        environment: &Environment,
        id: &str,
    ) -> Result<String> {
        let extra = scratch.join("over-budget");
        let apps = extra.join("applications");
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&apps)?;
        // Each entry fits on its own. Together they exceed the 16 MiB scan budget.
        for index in 0..17 {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(apps.join(format!("padding-{index}.desktop")))?
                .set_len(1024 * 1024)?;
        }
        let mut over = environment.clone();
        let original = environment
            .get("XDG_DATA_DIRS")
            .filter(|dirs| !dirs.is_empty())
            .map_or("/usr/local/share:/usr/share", String::as_str);
        over.insert(
            "XDG_DATA_DIRS".into(),
            format!("{}:{original}", extra.display()),
        );
        let (outcome, entries, bytes) =
            discovery::resolve(reader, &over, id, &|| false, program_from_readings);
        match outcome {
            Err(
                reason @ LaunchRefusal::Identity(
                    cerebellum_linux::identity::Refusal::AppIdentityUnproven,
                ),
            ) if bytes == 16 * 1024 * 1024 => Ok(format!(
                "{} with extra 17 MiB root; entries={entries} bytes_read={bytes}",
                reason.reason()
            )),
            result => Err(format!(
                "expected a byte-budget refusal; result={} entries={entries} bytes_read={bytes}",
                result.err().map_or("ADMITTED", LaunchRefusal::reason)
            )
            .into()),
        }
    }

    fn generation(pid: u32) -> Result<ProcessGeneration> {
        match process_generation(pid) {
            ProcessGenerationReading::Started {
                boot_id,
                start_ticks,
            } => Ok(ProcessGeneration {
                pid,
                boot_id,
                start_ticks,
            }),
            _ => Err(format!("could not prove the generation of PID {pid}").into()),
        }
    }

    // The kernel boot identity names the current boot. Both restart rows print
    // it beside the PID so a reader can confirm launch and verify ran without
    // a reboot in between. The file holds one hyphenated UUID plus a newline.
    fn format_boot_id(reading: io::Result<String>) -> String {
        match reading {
            Ok(contents) => {
                let trimmed = contents.trim();
                if trimmed.is_empty() {
                    "unreadable".to_owned()
                } else {
                    trimmed.to_owned()
                }
            }
            Err(_) => "unreadable".to_owned(),
        }
    }

    fn machine_boot_id() -> String {
        format_boot_id(fs::read_to_string("/proc/sys/kernel/random/boot_id"))
    }

    // Keep the established scope row shape and add the boot ID next to the
    // PID fields, so the launch and verify logs stay comparable by eye.
    fn format_k3_evidence(
        unit: &str,
        pid: u32,
        start_ticks: u64,
        boot_id: &str,
        status_line: &str,
    ) -> String {
        format!(
            "scope={unit} pid={pid} start_ticks={start_ticks} boot_id={boot_id} status_line={status_line:?}"
        )
    }

    fn format_k3_verify_error(
        unit: &str,
        pid: u32,
        start_ticks: u64,
        boot_id: &str,
        error: impl std::fmt::Display,
    ) -> String {
        format!("scope={unit} pid={pid} start_ticks={start_ticks} boot_id={boot_id}: {error}")
    }

    #[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
    struct K3State {
        pid: u32,
        boot_id: [u8; 16],
        start_ticks: u64,
        unit: String,
    }

    impl K3State {
        fn new(process: ProcessGeneration) -> Self {
            Self {
                pid: process.pid,
                boot_id: process.boot_id,
                start_ticks: process.start_ticks,
                unit: scope_unit(process),
            }
        }

        fn process(&self) -> ProcessGeneration {
            ProcessGeneration {
                pid: self.pid,
                boot_id: self.boot_id,
                start_ticks: self.start_ticks,
            }
        }

        fn write(&self, scratch: &Path, path: &Path) -> Result<()> {
            let staged = scratch.join(K3_STATE_FILE);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&staged)?;
            let published = (|| -> Result<()> {
                serde_json::to_writer(&mut file, self)?;
                file.flush()?;
                // Publish a complete record without replacing an earlier launch.
                fs::hard_link(&staged, path).map_err(|error| {
                    format!("could not publish K3 state at {}: {error}", path.display())
                })?;
                Ok(())
            })();
            let unstaged = fs::remove_file(staged);
            published?;
            if let Err(error) = unstaged {
                let _ = fs::remove_file(path);
                return Err(error.into());
            }
            Ok(())
        }

        fn read(path: &Path) -> Result<Self> {
            let metadata = fs::symlink_metadata(path).map_err(|error| {
                format!("could not read K3 state at {}: {error}", path.display())
            })?;
            if !metadata.is_file()
                || metadata.mode() & 0o7777 != 0o600
                || metadata.uid() != fs::metadata("/proc/self")?.uid()
                || metadata.len() > 1024
            {
                return Err("K3 state must be a small, owned, non-symlink 0600 file".into());
            }
            let state: Self = serde_json::from_slice(&fs::read(path)?)?;
            if state.unit != scope_unit(state.process()) {
                return Err(
                    "K3 state has a scope unit that does not match the recorded generation".into(),
                );
            }
            Ok(state)
        }

        fn require_current(&self) -> Result<ProcessGeneration> {
            let live = generation(self.pid)?;
            if live != self.process() {
                return Err(format!(
                    "saved generation does not match the live process (live start_ticks={}, same_boot={})",
                    live.start_ticks,
                    live.boot_id == self.boot_id
                )
                .into());
            }
            Ok(live)
        }
    }

    struct LaunchedEditor {
        process: ProcessGeneration,
        descriptor: PidFd,
    }

    impl LaunchedEditor {
        fn record(process: ProcessGeneration) -> Result<Self> {
            let descriptor = PidFd::open_process(process.pid)?;
            if descriptor.read_pid()? != Some(i32::try_from(process.pid)?)
                || generation(process.pid)? != process
            {
                return Err("could not retain the exact launched editor process".into());
            }
            Ok(Self {
                process,
                descriptor,
            })
        }

        fn stop(&self) -> Result<&'static str> {
            if !editor_generation_is_current(self.process, process_generation(self.process.pid))? {
                return Ok("already exited or replaced");
            }
            if self.descriptor.read_pid()? != Some(i32::try_from(self.process.pid)?) {
                if self.descriptor.read_ready()? {
                    return Ok("already exited");
                }
                return Err("retained editor descriptor no longer proves the recorded PID".into());
            }
            if !self.descriptor.desk_probe_kill()? {
                return Ok("already exited");
            }
            let deadline = Instant::now() + TIMEOUT;
            while !self.descriptor.read_ready()? {
                if Instant::now() >= deadline {
                    return Err("launched editor did not exit after cleanup signal".into());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok("terminated")
        }
    }

    fn editor_generation_is_current(
        expected: ProcessGeneration,
        live: ProcessGenerationReading,
    ) -> Result<bool> {
        match live {
            ProcessGenerationReading::Started {
                boot_id,
                start_ticks,
            } => Ok(boot_id == expected.boot_id && start_ticks == expected.start_ticks),
            ProcessGenerationReading::NoSuchProcess => Ok(false),
            _ => Err("cannot recheck the launched editor generation; no signal sent".into()),
        }
    }

    fn observed<T, E: std::fmt::Debug>(reading: std::result::Result<T, E>) -> Result<T> {
        reading.map_err(|error| format!("desktop observation failed: {error:?}").into())
    }

    struct Child(process::Child);

    impl Child {
        fn start(command: &mut process::Command) -> Result<Self> {
            Ok(Self(
                command
                    .stdin(process::Stdio::null())
                    .stdout(process::Stdio::null())
                    .stderr(process::Stdio::null())
                    .spawn()?,
            ))
        }
    }

    impl Drop for Child {
        fn drop(&mut self) {
            // These are direct, unreaped child processes, not PIDs from window titles.
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct X11Observer<'a> {
        server: &'a x11::ProvenX11Server,
        connection: Reconnect<'a, X11Subscription>,
    }

    struct X11Subscription {
        wire: x11::Connection,
        devices: x11::InputDevices,
    }

    impl X11Observer<'_> {
        fn open(&self) -> std::result::Result<X11Subscription, x11::Error> {
            let wire = desk_step!(
                "Connection::open_proven",
                "X11 setup and extension discovery",
                x11::Connection::open_proven(self.server)
            )?;
            let devices = desk_step!(
                "Connection::begin_input_observation",
                "XI2 and XKB setup",
                wire.begin_input_observation()
            )?;
            Ok(X11Subscription { wire, devices })
        }

        async fn sample<T>(
            &self,
            deadline: Instant,
            read: impl FnMut(&X11Subscription) -> std::result::Result<T, x11::Error>,
        ) -> Result<T> {
            observed(
                self.connection
                    .observe(deadline, || self.open(), read)
                    .await,
            )
        }

        async fn read<T>(
            &self,
            deadline: Instant,
            mut read: impl FnMut(&x11::Connection) -> std::result::Result<T, x11::Error>,
        ) -> Result<T> {
            self.sample(deadline, |subscription| read(&subscription.wire))
                .await
        }

        async fn active_window(&self) -> Result<Option<u32>> {
            self.read(Instant::now() + TIMEOUT, x11::Connection::active_window)
                .await
        }
    }

    struct OwnedWindow {
        _child: Child,
        generation: ProcessGeneration,
        xid: u32,
        title: String,
    }

    impl OwnedWindow {
        async fn start(
            x: &X11Observer<'_>,
            command: &mut process::Command,
            title: String,
            startup_timeout: Duration,
        ) -> Result<Self> {
            let mut child = Child::start(command)?;
            let pid = child.0.id();
            let check_running = |child: &mut Child| -> Result<()> {
                if let Some(status) = child.0.try_wait()? {
                    return Err(format!(
                        "PID {pid} exited before owning the scratch window ({title}): {status}"
                    )
                    .into());
                }
                Ok(())
            };
            check_running(&mut child)?;
            let process = generation(pid)?;
            let until = Instant::now() + startup_timeout;
            let no_window = |last_seen: Option<usize>| {
                format!(
                    "PID {pid} did not settle on exactly one owned X11 window with the scratch title ({title}) within {startup_timeout:?}; last viewable windows owned by PID: {last_seen:?}"
                )
            };
            let mut last_seen = None;
            loop {
                check_running(&mut child)?;
                if Instant::now() >= until {
                    return Err(no_window(last_seen).into());
                }
                let sample = x
                    .read(until, |wire| {
                        let Some(windows) = startup_owned_xids(wire.client_stack()?, pid, |id| {
                            owned_viewable(wire, pid, id)
                        })?
                        else {
                            return Ok(None);
                        };
                        let ready = if let [xid] = windows.as_slice() {
                            // An editor can map a window before publishing the scratch title.
                            match wire.desk_probe_window_title(*xid) {
                                Ok(current) if current.contains(&title) => Some(*xid),
                                Err(x11::Error::WindowGone) => {
                                    note_gone_startup_window(pid, *xid);
                                    return Ok(None);
                                }
                                Ok(_) | Err(x11::Error::Unreadable) => None,
                                Err(error) => return Err(error),
                            }
                        } else {
                            None
                        };
                        Ok(Some((windows.len(), ready)))
                    })
                    .await;
                let ready = match sample {
                    Err(_) if Instant::now() >= until => {
                        check_running(&mut child)?;
                        return Err(no_window(last_seen).into());
                    }
                    Ok(Some((window_count, ready))) => {
                        last_seen = Some(window_count);
                        ready
                    }
                    Ok(None) => None,
                    Err(error) => return Err(error),
                };
                if generation(pid)? != process {
                    return Err(
                        format!("PID {pid} changed generation before mapping ({title})").into(),
                    );
                }
                if let Some(xid) = ready {
                    return Ok(Self {
                        _child: child,
                        generation: process,
                        xid,
                        title,
                    });
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        async fn check(&self, x: &X11Observer<'_>) -> Result<()> {
            self.check_and_read(x, Instant::now() + TIMEOUT, |_| Ok(()))
                .await
        }

        async fn check_and_read<T>(
            &self,
            x: &X11Observer<'_>,
            deadline: Instant,
            mut read: impl FnMut(&x11::Connection) -> std::result::Result<T, x11::Error>,
        ) -> Result<T> {
            let pid = self.generation.pid;
            let refusal = || {
                format!(
                    "refusing input: PID {pid} XID {:#x} is no longer the probe's own window",
                    self.xid
                )
            };
            if generation(pid)? != self.generation {
                return Err(refusal().into());
            }
            // Restart the whole window reading after a transport failure. A
            // concrete ownership or title mismatch is a result, not a stall.
            let sample = x
                .read(deadline, |wire| {
                    if owned_xids(wire, pid)? != [self.xid]
                        || !wire
                            .desk_probe_window_title(self.xid)?
                            .contains(&self.title)
                    {
                        return Ok(None);
                    }
                    read(wire).map(Some)
                })
                .await?;
            if generation(pid)? != self.generation {
                return Err(refusal().into());
            }
            sample.ok_or_else(|| refusal().into())
        }

        async fn activate(&self, x: &X11Observer<'_>) -> Result<()> {
            let prior = self
                .check_and_read(x, Instant::now() + TIMEOUT, x11::Connection::active_window)
                .await?;
            // A failed send may already have reached the window manager.
            observed(
                x.connection
                    .send_once(|sub| sub.wire.request_active(self.xid, prior)),
            )?;
            wait_active(x, self.xid).await?;
            self.check(x).await
        }
    }

    fn owned_xids(x: &x11::Connection, pid: u32) -> std::result::Result<Vec<u32>, x11::Error> {
        scan_owned_xids(x.client_stack()?, |id| owned_viewable(x, pid, id))
            .map_err(|(_, error)| error)
    }

    fn owned_viewable(
        x: &x11::Connection,
        pid: u32,
        id: u32,
    ) -> std::result::Result<bool, x11::Error> {
        Ok(x.owner_pid(id)? == Some(pid) && x.facts(id)?.viewable)
    }

    fn scan_owned_xids(
        stack: Vec<u32>,
        mut owned_viewable: impl FnMut(u32) -> std::result::Result<bool, x11::Error>,
    ) -> std::result::Result<Vec<u32>, (u32, x11::Error)> {
        let mut owned = Vec::new();
        for id in stack {
            if owned_viewable(id).map_err(|error| (id, error))? {
                owned.push(id);
            }
        }
        Ok(owned)
    }

    fn startup_owned_xids(
        stack: Vec<u32>,
        pid: u32,
        owned_viewable: impl FnMut(u32) -> std::result::Result<bool, x11::Error>,
    ) -> std::result::Result<Option<Vec<u32>>, x11::Error> {
        match scan_owned_xids(stack, owned_viewable) {
            // Before selecting a target, a stale stack entry invalidates this
            // sample, not the launch. Re-read the stack before trusting any XID.
            Err((id, x11::Error::WindowGone)) => {
                note_gone_startup_window(pid, id);
                Ok(None)
            }
            result => result.map(Some).map_err(|(_, error)| error),
        }
    }

    fn note_gone_startup_window(pid: u32, id: u32) {
        cerebellum_linux::desk_trace::note(
            "OwnedWindow::start",
            "retry startup X11 stack scan",
            format_args!("XID {id:#x} vanished while looking for child PID {pid}"),
        );
    }

    async fn wait_active(x: &X11Observer<'_>, target: u32) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        while Instant::now() < deadline {
            if x.read(deadline, x11::Connection::active_window).await? == Some(target) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
        Err("timed out waiting for the owned window to become active".into())
    }

    async fn read_entry(bus: &Bus, window: &OwnedWindow) -> Result<Object> {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let mut queue = Vec::new();
            for root in observed(desk_step!(
                "Bus::applications",
                "AT-SPI GetChildren",
                bus.applications().await
            ))? {
                if desk_step!(
                    "Bus::pid",
                    "D-Bus GetConnectionCredentials",
                    bus.pid(&root).await
                )
                .is_ok_and(|pid| pid == window.generation.pid)
                {
                    queue.push(root);
                }
            }
            let mut entry = None;
            for _ in 0..64 {
                let Some(node) = queue.pop() else { break };
                let interfaces = observed(desk_step!(
                    "Bus::interfaces",
                    "AT-SPI GetInterfaces",
                    bus.interfaces(&node).await
                ))?;
                if interfaces
                    .iter()
                    .any(|name| name == "org.a11y.atspi.EditableText")
                {
                    if entry.replace(node).is_some() {
                        return Err("the scratch dialog has more than one editable object".into());
                    }
                    continue;
                }
                queue.extend(
                    observed(desk_step!(
                        "Bus::children",
                        "AT-SPI GetChildren",
                        bus.children(&node).await
                    ))?
                    .into_iter()
                    .flatten(),
                );
            }
            if !queue.is_empty() {
                return Err(
                    "scratch dialog accessibility tree exceeded the observation budget".into(),
                );
            }
            if let Some(entry) = entry {
                return Ok(entry);
            }
            if Instant::now() >= deadline {
                return Err("no AT-SPI editable object owned by the probe's zenity PID".into());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn entry_window(bus: &Bus, entry: &Object) -> Result<Object> {
        let mut visited = vec![entry.clone()];
        for _ in 0..64 {
            let current = visited.last().expect("starts with the entry");
            let parent = observed(bus.parent(current).await)?
                .filter(|parent| parent.peer == entry.peer && !visited.contains(parent))
                .ok_or("entry has no same-application window ancestor")?;
            let (role, _) = observed(bus.role(&parent).await)?;
            // AT-SPI alert, dialog, file chooser, frame or window.
            if matches!(role, 2 | 16 | 19 | 23 | 69) {
                return Ok(parent);
            }
            visited.push(parent);
        }
        Err("entry window search exceeded its ancestry budget".into())
    }

    fn focus_states(bits: Result<Vec<u32>>) -> String {
        match bits {
            Ok(bits) => {
                let bit = |index: usize| {
                    bits.get(index / 32)
                        .map(|word| word & (1 << (index % 32)) != 0)
                };
                // AT-SPI state enum indexes: ACTIVE, FOCUSABLE, FOCUSED, SENSITIVE.
                format!(
                    "active={:?} focusable={:?} focused={:?} sensitive={:?} raw={bits:#x?}",
                    bit(1),
                    bit(11),
                    bit(12),
                    bit(24)
                )
            }
            Err(error) => format!("unreadable ({error})"),
        }
    }

    async fn log_atspi_focus(
        run: &mut Run,
        x: &X11Observer<'_>,
        bus: &Bus,
        target: &OwnedWindow,
        entry: &Object,
        phase: &str,
    ) -> Result<()> {
        if !bus
            .pid(entry)
            .await
            .is_ok_and(|pid| pid == target.generation.pid)
        {
            run.detail(format_args!("AT-SPI focus {phase}: entry PID unverified"))?;
            return Ok(());
        }
        let entry_states = observed(desk_step!(
            "Bus::state",
            "AT-SPI entry GetState",
            bus.state(entry).await
        ));
        let window_states = match entry_window(bus, entry).await {
            Ok(window) => observed(desk_step!(
                "Bus::state",
                "AT-SPI window GetState",
                bus.state(&window).await
            )),
            Err(error) => Err(error),
        };
        let x11_active = x.active_window().await.map(|id| id == Some(target.xid));
        run.detail(format_args!(
            "AT-SPI focus {phase}: x11_active_after={x11_active:?} entry=[{}] window=[{}]",
            focus_states(entry_states),
            focus_states(window_states),
        ))?;
        Ok(())
    }

    async fn target_read_reply(
        run: &mut Run,
        probe: &Probe,
        subject: &str,
        phase: &str,
    ) -> Result<Value> {
        let read = probe
            .call("computer.read_state", json!({"target":subject}))
            .await;
        run.detail(format_args!(
            "{phase} computer.read_state: outcome={} reason={}",
            read["outcome"], read["reason"],
        ))?;
        Ok(read)
    }

    fn check_target_read(read: &Value, phase: &str) -> Result<()> {
        if read["outcome"] != "completed" {
            return Err(format!(
                "{phase}: the Linux plane could not read the owned input window; see the log"
            )
            .into());
        }
        Ok(())
    }

    async fn refresh_target_read(
        run: &mut Run,
        probe: &Probe,
        subject: &str,
        phase: &str,
    ) -> Result<()> {
        check_target_read(&target_read_reply(run, probe, subject, phase).await?, phase)
    }

    async fn wait_for_repeat_target_read(
        run: &mut Run,
        probe: &Probe,
        subject: &str,
        toolkit: &str,
        x: &X11Observer<'_>,
        target: &OwnedWindow,
        startup_timeout: Duration,
    ) -> Result<()> {
        let deadline = Instant::now() + startup_timeout;
        let phase = format!("{toolkit} startup");
        loop {
            target.check_and_read(x, deadline, |_| Ok(())).await?;
            let reply = target_read_reply(run, probe, subject, &phase).await?;
            run.trace_details()?;
            // A mapped window can precede its accessibility tree. Retry only
            // during startup, never to recover a refused input attempt.
            let retry_delay = Duration::from_millis(50);
            if reply["outcome"] != "targets_unreadable"
                || reply["reason"] != "accessibility_tree_unavailable"
                || Instant::now() + retry_delay >= deadline
            {
                return check_target_read(&reply, &phase);
            }
            tokio::time::sleep(retry_delay).await;
        }
    }

    async fn after_fresh_target_read<T>(
        read: impl Future<Output = Result<()>>,
        action: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        read.await?;
        action.await
    }

    async fn repeat_typing_attempt<T>(
        prepare: impl Future<Output = Result<()>>,
        read: impl Future<Output = Result<()>>,
        type_text: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        // Moving focus after a read makes the harness look like person input.
        prepare.await?;
        after_fresh_target_read(read, type_text).await
    }

    async fn key_events(x: &X11Observer<'_>) -> Result<KeyEvents> {
        let events = x
            .read(Instant::now() + TIMEOUT, |wire| {
                desk_step!(
                    "Connection::drain_input",
                    "GetInputFocus barrier and poll queued X11 events",
                    wire.drain_input()
                )
            })
            .await?;
        Ok(x.connection.key_events(
            events
                .into_iter()
                .filter(|event| {
                    matches!(event, x11::InputReading::Raw(_, x11::RawInput::Key(..), _))
                })
                .count(),
        ))
    }

    fn pointer_driver() -> Result<Option<Child>> {
        let executable = Path::new("/usr/bin/xdotool");
        if !executable.is_file() {
            return Ok(None);
        }
        // A single child runs the command chain, so stopping it leaves no loop or grandchild.
        let mut command = process::Command::new(executable);
        for _ in 0..250 {
            command.args([
                "mousemove_relative",
                "--",
                "1",
                "0",
                "sleep",
                "0.02",
                "mousemove_relative",
                "--",
                "-1",
                "0",
                "sleep",
                "0.02",
            ]);
        }
        Child::start(&mut command).map(Some)
    }

    async fn idle() {
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }

    const REPEAT_TEXT: &str = "abcdefghijklmnopqrst";
    const REPEAT_LENGTHS: [usize; 3] = [4, 8, REPEAT_TEXT.len()];

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Mode {
        Rows,
        Repeat(usize),
        GrabPopup,
        K3Launch,
        K3Verify,
    }

    fn parse_mode(mut arguments: impl Iterator<Item = String>) -> Result<Mode> {
        match (
            arguments.next().as_deref(),
            arguments.next(),
            arguments.next(),
        ) {
            (None, None, None) => Ok(Mode::Rows),
            (Some("--grab-popup"), None, None) => Ok(Mode::GrabPopup),
            (Some("--k3-launch"), None, None) => Ok(Mode::K3Launch),
            (Some("--k3-verify"), None, None) => Ok(Mode::K3Verify),
            (Some("--repeat"), Some(count), None) => count
                .parse::<std::num::NonZeroUsize>()
                .map(|count| Mode::Repeat(count.get()))
                .map_err(|_| "--repeat requires a positive integer".into()),
            _ => Err(
                "usage: linux_desk_check [--repeat N | --grab-popup | --k3-launch | --k3-verify]"
                    .into(),
            ),
        }
    }

    #[derive(Default)]
    struct TypingTrace {
        grabs: Vec<Duration>,
        posts: Option<u64>,
    }

    impl TypingTrace {
        fn observe(&mut self, event: &cerebellum_linux::desk_trace::Event) {
            match event.request() {
                "hold X11 server grab" => self.grabs.push(event.elapsed()),
                "typing posts returned" => self.posts = event.detail().and_then(|n| n.parse().ok()),
                _ => {}
            }
        }

        fn posts(&self, reply: &Value) -> Option<u64> {
            // Successful replies omit the post count. The bracket trace has
            // the count of requests that actually returned, not an estimate.
            reply["posts_returned"].as_u64().or(self.posts)
        }
    }

    fn repeat_succeeded(reply: &Value, posts: Option<u64>, length: usize) -> bool {
        posts == Some(2 * length as u64)
            && matches!(
                reply["outcome"].as_str(),
                Some("delivery_unconfirmed" | "completed")
            )
            && reply["fronting"]["restore"] == "restored"
    }

    #[derive(Default)]
    struct RepeatStats {
        succeeded: usize,
        refusals: BTreeMap<String, usize>,
        calls: Vec<Duration>,
        grabs: Vec<Duration>,
    }

    fn median_and_max(samples: &mut [Duration]) -> (Option<Duration>, Option<Duration>) {
        if samples.is_empty() {
            return (None, None);
        }
        samples.sort_unstable();
        let middle = samples.len() / 2;
        let median = if samples.len().is_multiple_of(2) {
            samples[middle - 1] + (samples[middle] - samples[middle - 1]) / 2
        } else {
            samples[middle]
        };
        (Some(median), samples.last().copied())
    }

    fn log_qt_launch_environment(
        run: &mut Run,
        program: &str,
        command: &process::Command,
    ) -> Result<()> {
        let value = |key| {
            command
                .get_envs()
                .find(|(name, _)| *name == std::ffi::OsStr::new(key))
                .map_or_else(
                    || env::var_os(key),
                    |(_, value)| value.map(ToOwned::to_owned),
                )
        };
        run.detail(format_args!(
            "Qt ({program}) launch environment: AT_SPI_BUS_ADDRESS={:?} QT_LINUX_ACCESSIBILITY_ALWAYS_ON present={} QT_ACCESSIBILITY present={} DBUS_SESSION_BUS_ADDRESS present={}",
            value("AT_SPI_BUS_ADDRESS"),
            value("QT_LINUX_ACCESSIBILITY_ALWAYS_ON").is_some(),
            value("QT_ACCESSIBILITY").is_some(),
            value("DBUS_SESSION_BUS_ADDRESS").is_some(),
        ))?;
        Ok(())
    }

    async fn log_qt_registry(
        run: &mut Run,
        desktop: &session::DesktopSession,
        toolkit: &str,
        x: &X11Observer<'_>,
        target: &OwnedWindow,
    ) -> Result<()> {
        let deadline = Instant::now() + TIMEOUT;
        let xres = target
            .check_and_read(x, deadline, |wire| wire.owner_pid(target.xid))
            .await;
        let x_address = x
            .read(deadline, x11::Connection::desk_probe_atspi_bus_address)
            .await;
        let pid = target.generation.pid;
        let geometry = target
            .check_and_read(x, deadline, |wire| {
                DeskProbeWindowExtents::read(wire, target.xid, pid)
            })
            .await;
        let selected = desktop.accessibility.as_ref();
        run.detail(format_args!(
            "{toolkit} startup AT-SPI: child pid={pid} xid={:#x} XRes pid={xres:?}; cerebellum address={:?} (AT_SPI_BUS_ADDRESS override={} else org.a11y.Bus.GetAddress); X root AT_SPI_BUS={x_address:?}; X geometry={geometry:?}",
            target.xid,
            selected.map(|bus| &bus.address),
            desktop.environment.contains_key("AT_SPI_BUS_ADDRESS"),
        ))?;
        let read = async {
            let bus = observed(Bus::connect(selected.ok_or("no selected AT-SPI bus")?).await)?;
            let apps = observed(bus.applications().await)?;
            run.detail(format_args!(
                "{toolkit} startup AT-SPI registry children={}",
                apps.len()
            ))?;
            for root in apps {
                let (unix_pid, credentials_pid, name, toolkit_name) = tokio::join!(
                    bus.unix_pid(&root),
                    bus.pid(&root),
                    bus.name(&root),
                    bus.toolkit_name(&root),
                );
                run.detail(format_args!(
                    "{toolkit} startup AT-SPI app peer={:?} ToolkitName={toolkit_name:?} Name={name:?} GetConnectionUnixProcessID={unix_pid:?} credentials pid={credentials_pid:?} matches XRes={}",
                    root.peer,
                    unix_pid.as_ref().is_ok_and(|pid| xres.as_ref().is_ok_and(|xres| xres.as_ref() == Some(pid))),
                ))?;
                if unix_pid == Ok(pid) || credentials_pid == Ok(pid) {
                    log_qt_peer_children(run, toolkit, &bus, &root, geometry.as_ref().ok()).await?;
                }
            }
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        match tokio::time::timeout_at(deadline.into(), read).await {
            Ok(Ok(())) => (),
            Ok(Err(error)) => run.detail(format_args!(
                "{toolkit} startup AT-SPI registry unreadable: {error}"
            ))?,
            Err(_) => run.detail(format_args!(
                "{toolkit} startup AT-SPI registry diagnostic timed out"
            ))?,
        }
        Ok(())
    }

    async fn log_qt_peer_children(
        run: &mut Run,
        toolkit: &str,
        bus: &Bus,
        root: &Object,
        geometry: Option<&DeskProbeWindowExtents>,
    ) -> Result<()> {
        let children = match bus.children(root).await {
            Ok(children) => children,
            Err(error) => {
                run.detail(format_args!(
                    "{toolkit} startup AT-SPI peer={:?} root children unreadable: {error:?}",
                    root.peer
                ))?;
                return Ok(());
            }
        };
        run.detail(format_args!(
            "{toolkit} startup AT-SPI peer={:?} root child count={}",
            root.peer,
            children.len()
        ))?;
        for (index, child) in children.into_iter().enumerate() {
            let Some(child) = child.filter(|child| child.peer == root.peer) else {
                run.detail(format_args!(
                    "{toolkit} startup AT-SPI peer={:?} root child[{index}] missing or foreign; target match=unreadable",
                    root.peer
                ))?;
                continue;
            };
            let (role, name_bytes, state, extents) = tokio::join!(
                bus.role(&child),
                async { bus.name(&child).await.map(|name| name.len()) },
                bus.state(&child),
                bus.screen_extents(&child),
            );
            let target_match =
                geometry
                    .zip(role.as_ref().ok())
                    .map_or("unreadable", |(geometry, role)| {
                        geometry
                            .match_child(
                                role,
                                state.as_deref().ok(),
                                extents.as_ref().ok().copied(),
                            )
                            .map_or("unreadable", |matched| matched.unwrap_or("no"))
                    });
            run.detail(format_args!(
                "{toolkit} startup AT-SPI peer={:?} root child[{index}]: role={role:?} name_bytes={name_bytes:?} state={state:x?} extents={extents:?} target match={target_match}",
                root.peer
            ))?;
        }
        Ok(())
    }

    type ScreenRect = (i32, i32, i32, i32);

    async fn dolphin_target_frame(
        bus: &Bus,
        pid: u32,
        matches_window: impl Fn(&(u32, String), Option<&[u32]>, Option<ScreenRect>) -> Result<bool>,
    ) -> Result<Option<Object>> {
        let mut matched = None;
        for root in observed(bus.applications().await)? {
            if bus.pid(&root).await != Ok(pid) {
                continue;
            }
            for child in observed(bus.children(&root).await)?
                .into_iter()
                .flatten()
                .filter(|child| child.peer == root.peer)
            {
                let (role, state, extents) = tokio::join!(
                    bus.role(&child),
                    bus.state(&child),
                    bus.screen_extents(&child),
                );
                if matches_window(&observed(role)?, state.as_deref().ok(), extents.ok())?
                    && matched.replace((root.clone(), child)).is_some()
                {
                    return Err("multiple AT-SPI frames match Dolphin's owned window".into());
                }
            }
        }
        let Some((root, frame)) = matched else {
            return Ok(None);
        };
        // A theme integration can register its own peer without owning the window.
        if observed(bus.toolkit_name(&root).await)? != "Qt" {
            return Err("Dolphin's window peer did not report the Qt toolkit".into());
        }
        Ok(Some(frame))
    }

    async fn owned_dolphin_frame(
        bus: &Bus,
        x: &X11Observer<'_>,
        target: &OwnedWindow,
    ) -> Result<Option<Object>> {
        let pid = target.generation.pid;
        let geometry = target
            .check_and_read(x, Instant::now() + TIMEOUT, |wire| {
                DeskProbeWindowExtents::read(wire, target.xid, pid)
            })
            .await?;
        dolphin_target_frame(bus, pid, |role, state, rect| {
            Ok(observed(geometry.match_child(role, state, rect))?.is_some())
        })
        .await
    }

    // Menus can occupy hundreds of shallow nodes ahead of the central file view.
    const DOLPHIN_VIEW_NODE_LIMIT: usize = 2048;
    const DOLPHIN_VIEW_DEPTH_LIMIT: usize = 16;

    fn dolphin_view_role(role: &str) -> bool {
        matches!(
            role,
            "table" | "tree table" | "list" | "tree" | "layered pane"
        )
    }

    async fn find_dolphin_file_cell(
        frame: Object,
        filename: &str,
        mut inspect: impl AsyncFnMut(&Object) -> Result<(String, Vec<Option<Object>>)>,
        mut describe: impl AsyncFnMut(&Object) -> Option<(String, String)>,
    ) -> Result<Option<(Object, Object)>> {
        let mut seen = HashSet::from([frame.clone()]);
        let mut queue = VecDeque::from([(frame, 0)]);
        // Check the window's shallow branches before descending through toolbars and menus.
        while let Some((node, depth)) = queue.pop_front() {
            let (role, children) = inspect(&node).await?;
            if dolphin_view_role(&role) {
                if let Some(cell) =
                    dolphin_named_cell(&node, &children, filename, &mut describe).await
                {
                    return Ok(Some((cell, node)));
                }
            }
            // A view-like role can also be a wrapper or an unrelated sidebar.
            if depth < DOLPHIN_VIEW_DEPTH_LIMIT {
                for child in children.into_iter().flatten() {
                    if seen.len() == DOLPHIN_VIEW_NODE_LIMIT {
                        break;
                    }
                    if child.peer == node.peer && seen.insert(child.clone()) {
                        queue.push_back((child, depth + 1));
                    }
                }
            }
        }
        Ok(None)
    }

    async fn dolphin_named_cell(
        view: &Object,
        children: &[Option<Object>],
        filename: &str,
        mut describe: impl AsyncFnMut(&Object) -> Option<(String, String)>,
    ) -> Option<Object> {
        let mut matched = None;
        // A one-file folder can still expose headers or metadata cells.
        for child in children
            .iter()
            .flatten()
            .filter(|child| child.peer == view.peer)
        {
            if describe(child)
                .await
                .is_some_and(|(role, name)| role == "cell" && name == filename)
                && matched.replace(child).is_some()
            {
                return None;
            }
        }
        matched.cloned()
    }

    async fn dolphin_file_cell(
        bus: &Bus,
        frame: Object,
        filename: &str,
    ) -> Result<Option<(Object, Object)>> {
        find_dolphin_file_cell(
            frame,
            filename,
            async |node| {
                let (role, children) = tokio::try_join!(bus.role(node), bus.children(node))
                    .map_err(|error| format!("Dolphin's AT-SPI view was unreadable: {error:?}"))?;
                Ok((role.1, children))
            },
            async |child| {
                let (role, name) = tokio::join!(bus.role(child), bus.name(child));
                Some((role.ok()?.1, name.ok()?))
            },
        )
        .await
    }

    const DOLPHIN_INVENTORY_CHILD_LIMIT: usize = 20;

    async fn log_dolphin_views(
        run: &mut Run,
        bus: &Bus,
        frame: Object,
        filename: &str,
    ) -> Result<()> {
        run.detail(format_args!(
            "Qt (dolphin) AT-SPI inventory of owned frame: depth limit={DOLPHIN_VIEW_DEPTH_LIMIT} node limit={DOLPHIN_VIEW_NODE_LIMIT} view child detail limit={DOLPHIN_INVENTORY_CHILD_LIMIT}"
        ))?;
        let mut view_count = 0;
        let mut node_count = 0;
        let mut queue = VecDeque::from([(frame.clone(), 0, None)]);
        let mut seen = HashSet::from([frame]);
        while let Some((node, depth, parent)) = queue.pop_front() {
            let index = node_count;
            node_count += 1;
            let (role, children) = tokio::join!(bus.role(&node), bus.children(&node));
            let child_count = children.as_ref().map(Vec::len);
            run.detail(format_args!(
                "Qt (dolphin) AT-SPI node[{index}]: parent={parent:?} depth={depth} role={role:?} child_count={child_count:?}"
            ))?;
            if role.as_ref().is_ok_and(|(_, name)| dolphin_view_role(name)) {
                let view_index = view_count;
                view_count += 1;
                run.detail(format_args!(
                    "Qt (dolphin) AT-SPI candidate view[{view_index}] at node[{index}]: role={role:?} child_count={child_count:?}"
                ))?;
                if let Ok(children) = &children {
                    log_dolphin_view_children(run, bus, &node, view_index, filename, children)
                        .await?;
                }
            }
            if depth < DOLPHIN_VIEW_DEPTH_LIMIT {
                for child in children.unwrap_or_default().into_iter().flatten() {
                    if seen.len() == DOLPHIN_VIEW_NODE_LIMIT {
                        break;
                    }
                    if child.peer == node.peer && seen.insert(child.clone()) {
                        queue.push_back((child, depth + 1, Some(index)));
                    }
                }
            }
        }
        run.detail(format_args!(
            "Qt (dolphin) AT-SPI inventory: found {view_count} candidate views in {node_count} nodes under the owned frame"
        ))?;
        Ok(())
    }

    async fn log_dolphin_view_children(
        run: &mut Run,
        bus: &Bus,
        view: &Object,
        view_index: usize,
        filename: &str,
        children: &[Option<Object>],
    ) -> Result<()> {
        for (index, child) in children
            .iter()
            .enumerate()
            .take(DOLPHIN_INVENTORY_CHILD_LIMIT)
        {
            let Some(child) = child.as_ref().filter(|child| child.peer == view.peer) else {
                continue;
            };
            let (role, name, children) =
                tokio::join!(bus.role(child), bus.name(child), bus.children(child));
            let name_bytes = name.as_ref().map(String::len);
            let name_equals = name.as_deref().map(|name| name == filename);
            let name_contains = name.as_deref().map(|name| name.contains(filename));
            let child_count = children.as_ref().map(Vec::len);
            run.detail(format_args!(
                "Qt (dolphin) AT-SPI view[{view_index}] child[{index}]: role={role:?} name_bytes={name_bytes:?} name_equals={name_equals:?} name_contains={name_contains:?} child_count={child_count:?}"
            ))?;
            for (subindex, subchild) in children
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .take(DOLPHIN_INVENTORY_CHILD_LIMIT)
            {
                let Some(subchild) = subchild.filter(|subchild| subchild.peer == child.peer) else {
                    continue;
                };
                let name = bus.name(&subchild).await;
                let name_bytes = name.as_ref().map(String::len);
                let name_equals = name.as_deref().map(|name| name == filename);
                run.detail(format_args!(
                    "Qt (dolphin) AT-SPI view[{view_index}] child[{index}][{subindex}]: name_bytes={name_bytes:?} name_equals={name_equals:?}"
                ))?;
            }
        }
        Ok(())
    }

    fn dolphin_blank_point(view: ScreenRect, cell: ScreenRect) -> Option<(i16, i16)> {
        let (x, y, width, height) = view;
        let (cell_x, cell_y, cell_width, cell_height) = cell;
        if width < 24 || height < 24 || cell_width <= 0 || cell_height <= 0 {
            return None;
        }
        // The private directory has one item. Click below its rectangle so
        // Dolphin's single-click setting cannot open the file.
        let point = (x.checked_add(width / 2)?, y.checked_add(height - 12)?);
        if point.1 < cell_y.checked_add(cell_height)?
            || cell_x < x
            || cell_y < y
            || cell_x.checked_add(cell_width)? > x.checked_add(width)?
        {
            return None;
        }
        Some((point.0.try_into().ok()?, point.1.try_into().ok()?))
    }

    fn dolphin_selection_state(state: u32, selected: bool) -> bool {
        const EDITABLE: u32 = 1 << 7;
        const FOCUSED: u32 = 1 << 12;
        const SELECTED: u32 = 1 << 23;
        if selected {
            state & (EDITABLE | FOCUSED | SELECTED) == FOCUSED | SELECTED
        } else {
            state & (EDITABLE | SELECTED) == 0
        }
    }

    async fn dolphin_selection(bus: &Bus, cell: &Object, selected: bool) -> Result<u32> {
        let deadline = Instant::now() + TIMEOUT;
        let read = async {
            loop {
                let bits = observed(bus.state(cell).await)?;
                if let Some(&state) = bits
                    .first()
                    .filter(|&&state| dolphin_selection_state(state, selected))
                {
                    return Ok(state);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout_at(deadline.into(), read)
            .await
            .map_err(|_| {
                if selected {
                    "Dolphin did not select and focus the file after Home"
                } else {
                    "Dolphin did not clear the selection after clicking its file view"
                }
            })?
    }

    async fn dolphin_input(
        x: &X11Observer<'_>,
        target: &OwnedWindow,
        input: impl FnOnce(&x11::Connection) -> std::result::Result<(), x11::Error>,
    ) -> Result<()> {
        target.check(x).await?;
        observed(x.connection.send_once(|sub| {
            let wire = &sub.wire;
            let _scope = x11::bracket_scope(Instant::now() + Duration::from_secs(1));
            let _grab = wire.grab_server()?;
            if wire.active_window()? != Some(target.xid)
                || wire.owner_pid(target.xid)? != Some(target.generation.pid)
            {
                return Err(x11::Error::Unreadable);
            }
            input(wire)
        }))
    }

    async fn arrange_dolphin_file_focus(
        run: &mut Run,
        desktop: &session::DesktopSession,
        x: &X11Observer<'_>,
        target: &OwnedWindow,
        filename: &str,
    ) -> Result<()> {
        let a11y = desktop
            .accessibility
            .as_ref()
            .ok_or("AT-SPI is unavailable")?;
        let mut waiting_for = "a shown AT-SPI frame matching its owned X11 window";
        let lookup = tokio::time::timeout(TIMEOUT, async {
            let bus = observed(Bus::connect(a11y).await)?;
            loop {
                let frame = owned_dolphin_frame(&bus, x, target).await?;
                let cell = match frame {
                    Some(frame) => {
                        waiting_for = "a file view with a unique cell named for the scratch file";
                        dolphin_file_cell(&bus, frame, filename).await?
                    }
                    None => None,
                };
                if let Some((cell, view)) = cell {
                    waiting_for = "a safe blank point below the scratch file cell inside its view";
                    let view = observed(bus.screen_extents(&view).await)?;
                    let bounds = observed(bus.screen_extents(&cell).await)?;
                    if let Some(point) = dolphin_blank_point(view, bounds) {
                        return Ok::<_, Box<dyn std::error::Error>>((bus, cell, point));
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        if !matches!(&lookup, Ok(Ok(_))) {
            // Inventory after the lookup, so the extra reads do not delay finding the cell.
            let inventory = tokio::time::timeout(TIMEOUT, async {
                let bus = observed(Bus::connect(a11y).await)?;
                if let Some(frame) = owned_dolphin_frame(&bus, x, target).await? {
                    log_dolphin_views(run, &bus, frame, filename).await?;
                } else {
                    run.detail(format_args!(
                        "Qt (dolphin) AT-SPI view inventory: no owned frame"
                    ))?;
                }
                Ok::<_, Box<dyn std::error::Error>>(())
            })
            .await;
            match inventory {
                Ok(Ok(())) => (),
                Ok(Err(error)) => run.detail(format_args!(
                    "Qt (dolphin) AT-SPI view inventory failed: {error}"
                ))?,
                Err(_) => run.detail(format_args!(
                    "Qt (dolphin) AT-SPI view inventory timed out; entries may be incomplete"
                ))?,
            }
        }
        let (bus, cell, point) =
            lookup.map_err(|_| format!("Dolphin did not expose {waiting_for}"))??;

        dolphin_input(x, target, |wire| {
            let path = wire.window_path_at(point)?;
            let leaf = *path.last().ok_or(x11::Error::Unreadable)?;
            let keyboard = wire.keyboard_state()?;
            if !path.contains(&target.xid)
                || wire.owner_pid(leaf)? != Some(target.generation.pid)
                || keyboard.base != 0
                || keyboard.latched != 0
                || wire
                    .all_master_pointer_buttons()?
                    .iter()
                    .any(|(_, words)| words.iter().any(|&word| word != 0))
            {
                return Err(x11::Error::Unreadable);
            }
            wire.probe_active_pointer()?;
            wire.post_pointer_motion(point)?;
            if wire.pointer_position()? != point {
                return Err(x11::Error::Unreadable);
            }
            let down = wire.post_pointer_button(1, true);
            let up = wire.post_pointer_button(1, false);
            down.and(up)
        })
        .await?;
        let cleared = dolphin_selection(&bus, &cell, false).await?;

        dolphin_input(x, target, |wire| {
            const XK_HOME: u32 = 0xff50;
            let focus = wire.input_focus()?.ok_or(x11::Error::Unreadable)?;
            if wire.owner_pid(focus)? != Some(target.generation.pid)
                || wire.keymap_pressed()?.iter().any(|&byte| byte != 0)
            {
                return Err(x11::Error::Unreadable);
            }
            wire.probe_active_keyboard()?;
            let state = wire.keyboard_state()?;
            if state.latched != 0 || state.latched_group != 0 {
                return Err(x11::Error::Unreadable);
            }
            let map = wire.keyboard_map()?;
            let code = (8..=u8::MAX)
                .find(|&code| {
                    map.level(code, state.group, state.effective)
                        .is_some_and(|level| {
                            level.keysym == XK_HOME && level.sets_modifiers == Some(0)
                        })
                })
                .ok_or(x11::Error::Unreadable)?;
            // A passive grab on an ancestor can take Home before Dolphin sees it.
            let mut in_target = false;
            let mut window = focus;
            for _ in 0..64 {
                in_target |= window == target.xid;
                wire.probe_passive_key(window, code, state.effective)?;
                if window == wire.root() && in_target {
                    let down = wire.post_key(code, true);
                    let up = wire.post_key(code, false);
                    return down.and(up).map(|_| ());
                }
                window = wire.tree(window)?.parent;
                if window == 0 {
                    break;
                }
            }
            Err(x11::Error::Unreadable)
        })
        .await?;
        // A cell can report FOCUSED just because it is current. The selection
        // change from the Home key proves that the file list got keyboard input.
        let selected = dolphin_selection(&bus, &cell, true).await?;
        run.detail(format_args!(
            "Qt (dolphin) file list setup: view/cell; scratch cell state after blank click={cleared:#x}; after Home={selected:#x} (focused, selected, not editable)"
        ))?;
        Ok(())
    }

    async fn repeat_keyboard(
        run: &mut Run,
        desktop: &session::DesktopSession,
        server: &x11::ProvenX11Server,
        reader: &IdentityReader,
        stalls: &Cell<usize>,
        count: usize,
    ) -> Result<()> {
        let display = desktop
            .environment
            .get("DISPLAY")
            .ok_or("logind has no DISPLAY")?;
        if env::var("DISPLAY").as_deref() != Ok(display.as_str()) {
            return Err("the terminal DISPLAY does not match the live desktop session".into());
        }
        let x = X11Observer {
            server,
            connection: Reconnect::new(stalls),
        };
        for (toolkit, executable, file_args, startup_timeout) in [
            ("GTK 3 (zenity)", "/usr/bin/zenity", None, TIMEOUT),
            (
                "GTK 4 (gnome-text-editor)",
                "/usr/bin/gnome-text-editor",
                Some(&["--standalone"][..]),
                TIMEOUT,
            ),
            (
                "Qt (kate)",
                "/usr/bin/kate",
                Some(&["--startanon"][..]),
                QT_EDITOR_STARTUP_TIMEOUT,
            ),
            (
                "Qt (kwrite)",
                "/usr/bin/kwrite",
                Some(&[][..]),
                QT_EDITOR_STARTUP_TIMEOUT,
            ),
            (
                "Qt (dolphin)",
                "/usr/bin/dolphin",
                Some(&["--new-window"][..]),
                QT_EDITOR_STARTUP_TIMEOUT,
            ),
        ] {
            let mut sweep = REPEAT_LENGTHS.map(|length| (length, RepeatStats::default()));
            let result = async {
                let title = run.scratch.file_name().and_then(|name| name.to_str()).ok_or("invalid scratch name")?;
                let program = Path::new(executable).file_name().and_then(|name| name.to_str()).ok_or("invalid scratch program")?;
                let title = format!("scratch-{program}-{title}");
                let mut command = process::Command::new(executable);
                let list_file = (program == "dolphin").then(|| format!("{title}-item"));
                if let Some(args) = file_args {
                    let (document, directory) = if let Some(filename) = &list_file {
                        let directory = run.scratch.join(&title);
                        fs::DirBuilder::new().mode(0o700).create(&directory)?;
                        run.detail(format_args!(
                            "Qt (dolphin) opening scratch folder {directory:?}; expected file name {filename:?}"
                        ))?;
                        (directory.join(filename), Some(directory))
                    } else {
                        (run.scratch.join(format!("{title}.txt")), None)
                    };
                    fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&document)?;
                    // Open Dolphin's fresh one-file directory directly, rather than asking it
                    // to find the file's parent and select the file at startup.
                    command.args(args).arg(directory.unwrap_or(document));
                } else {
                    command.args(["--entry", "--title", &title, "--text", "Cerebellum scratch input only"]);
                }
                command.env("GTK_A11Y", "atspi").env("QT_LINUX_ACCESSIBILITY_ALWAYS_ON", "1");
                if program == "kate" {
                    // Kate otherwise forks before opening its window, leaving
                    // the child we launched unable to prove window ownership.
                    command.arg("--block");
                }
                if matches!(program, "kate" | "kwrite" | "dolphin") {
                    // This sweep proves window ownership on X11. Do not let an
                    // inherited Qt setting put the scratch window on Wayland.
                    command.env("QT_QPA_PLATFORM", "xcb");
                }
                for (variable, name) in [("XDG_CONFIG_HOME", "config"), ("XDG_STATE_HOME", "state"), ("XDG_CACHE_HOME", "cache")] {
                    let scratch = run.scratch.join(format!("{program}-{name}"));
                    fs::DirBuilder::new().mode(0o700).create(&scratch)?;
                    command.env(variable, scratch);
                }
                command.env("GSETTINGS_BACKEND", "memory");
                let qt = matches!(program, "kate" | "kwrite" | "dolphin");
                if qt {
                    log_qt_launch_environment(run, program, &command)?;
                }
                let target = OwnedWindow::start(&x, &mut command, title, startup_timeout)
                    .await.map_err(|error| format!("start owned target window: {error}"))?;
                let app = observed(reader.prove(target.generation.pid))?;
                if app.generation != target.generation {
                    return Err("the scratch editor changed process generation".into());
                }
                let probe = Probe::new();
                let mismatch = probe.calls.require_linux_target(target.xid, target.generation)?;
                // Finish starting the editor and warming its accessibility
                // tree before choosing the previous window for the sweep. The
                // warm-up read is not the baseline for typing.
                let startup = wait_for_repeat_target_read(run, &probe, &app.subject, toolkit, &x, &target, startup_timeout).await;
                if qt {
                    log_qt_registry(run, desktop, toolkit, &x, &target).await?;
                }
                startup?;
                if let Some(filename) = &list_file {
                    target.activate(&x).await?;
                    arrange_dolphin_file_focus(run, desktop, &x, &target, filename).await?;
                }
                let previous_title = format!("Cerebellum previous {}", target.generation.pid);
                let previous = OwnedWindow::start(
                    &x,
                    process::Command::new("/usr/bin/xmessage").args(["-title", &previous_title, "Cerebellum desk check: previous window"]),
                    previous_title,
                    TIMEOUT,
                ).await.map_err(|error| format!("start owned previous window: {error}"))?;
                if list_file.is_some() {
                    previous.activate(&x).await?;
                    idle().await;
                    refresh_target_read(run, &probe, &app.subject, toolkit).await?;
                    run.trace_details()?;
                    target.check(&x).await?;
                    if previous.check_and_read(&x, Instant::now() + TIMEOUT, x11::Connection::active_window).await? != Some(previous.xid) {
                        return Err("Dolphin's owned previous window is not active".into());
                    }
                    let reply = probe.call("computer.type", json!({"target":&app.subject,"text":"a"})).await;
                    let posts = run.typing_trace()?.posts(&reply);
                    let reason = reply["reason"].as_str().unwrap_or("no_reason");
                    let restore = reply["fronting"]["restore"].as_str().unwrap_or("not_reported");
                    run.detail(format_args!("{toolkit} file list: reason={reason} posts={posts:?} restore={restore}"))?;
                    if mismatch.load(Ordering::Acquire)
                        || reason != "focus_unreadable" || posts != Some(0) || restore != "restored" {
                        return Err("Dolphin file-list check did not refuse typing and restore the owned window".into());
                    }
                    return Ok(());
                }
                for attempt in 1..=count {
                    for (length, stats) in &mut sweep {
                        let phase = format!("{toolkit} attempt {attempt}, {length} characters");
                        let require_previous = async || -> Result<()> {
                            let active = previous.check_and_read(
                                &x, Instant::now() + TIMEOUT, x11::Connection::active_window,
                            ).await?;
                            if active != Some(previous.xid) {
                                return Err("refusing to repeat: the owned previous window is not active".into());
                            }
                            Ok(())
                        };
                        let (reply, elapsed) = repeat_typing_attempt(
                            async {
                                // Later attempts rely on restoration; do not
                                // take focus back if the desk has moved on.
                                if attempt == 1 && *length == REPEAT_LENGTHS[0] {
                                    previous.activate(&x).await?;
                                }
                                idle().await;
                                target.check(&x).await?;
                                require_previous().await
                            },
                            async {
                                let result = refresh_target_read(run, &probe, &app.subject, &phase).await;
                                run.trace_details()?;
                                result
                            },
                            async {
                                require_previous().await?;
                                let began = Instant::now();
                                let reply = probe.call("computer.type", json!({"target":&app.subject,"text":&REPEAT_TEXT[..*length]})).await;
                                Ok((reply, began.elapsed()))
                            },
                        ).await?;
                        stats.calls.push(elapsed);
                        let trace = run.typing_trace()?;
                        stats.grabs.extend(&trace.grabs);
                        if mismatch.load(Ordering::Acquire) {
                            return Err("the served typing target was not the owned scratch window".into());
                        }
                        let outcome = reply["outcome"].as_str().unwrap_or("missing_outcome");
                        let reason = reply["reason"].as_str().unwrap_or("no_reason");
                        let restore = reply["fronting"]["restore"].as_str().unwrap_or("not_reported");
                        let person_input_reported = reply["fronting"]["person_input_during_fronting"] == true;
                        let posts = trace.posts(&reply);
                        let balanced = posts.map_or_else(|| "unknown".to_owned(), |n| (n / 2).to_string());
                        let post_count = posts.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
                        run.detail(format_args!("{toolkit} attempt {attempt}: {balanced}/{length} balanced lowercase taps in {elapsed:?}; per-unit grab holds={:?}; outcome={outcome} reason={reason} posts={post_count} restore={restore} person_input_reported={person_input_reported}", trace.grabs))?;
                        if repeat_succeeded(&reply, posts, *length) {
                            stats.succeeded += 1;
                        } else {
                            *stats.refusals.entry(format!("{outcome}/{reason} (restore={restore})")).or_default() += 1;
                        }
                    }
                }
                Ok::<_, Box<dyn std::error::Error>>(())
            }.await;
            if let Err(error) = result {
                run.trace_details()?;
                run.detail(format_args!("{toolkit} repeat stopped: {error}"))?;
                run.failures += 1;
            }
            if executable == "/usr/bin/dolphin" {
                continue;
            }
            for (length, mut stats) in sweep {
                let (grab_median, grab_max) = median_and_max(&mut stats.grabs);
                let (call_median, call_max) = median_and_max(&mut stats.calls);
                run.detail(format_args!(
                    "{toolkit}, {length} characters: attempted {}/{count}; succeeded={} (all posts and restored, not proof of receipt); refused={} reasons={:?}; grab samples={} median={grab_median:?} max={grab_max:?}; end-to-end median={call_median:?} max={call_max:?}",
                    stats.calls.len(), stats.succeeded, stats.refusals.values().sum::<usize>(), stats.refusals,
                    stats.grabs.len(),
                ))?;
            }
        }
        Ok(())
    }

    async fn keyboard_rows(
        run: &mut Run,
        probe: &Probe,
        desktop: &session::DesktopSession,
        server: &x11::ProvenX11Server,
        reader: &IdentityReader,
        stalls: &Cell<usize>,
    ) -> Result<()> {
        let display = desktop
            .environment
            .get("DISPLAY")
            .ok_or("logind has no DISPLAY")?;
        if env::var("DISPLAY").as_deref() != Ok(display.as_str()) {
            return Err("the terminal DISPLAY does not match the live desktop session".into());
        }
        let x = X11Observer {
            server,
            connection: Reconnect::new(stalls),
        };
        let (map, state) = x
            .sample(Instant::now() + TIMEOUT, |sub| {
                let map = desk_step!(
                    "Connection::keyboard_map_for",
                    "XkbGetMap and validate keymap",
                    sub.wire.keyboard_map_for(sub.devices.keyboard)
                )?;
                Ok((map, sub.wire.keyboard_state()?))
            })
            .await?;
        let symbols = [
            0x20ac,
            0x0100_20ac,
            0x01a3,
            0x0100_0141,
            0x08a2,
            0x0100_250c,
        ];
        let present = symbols.map(|symbol| {
            map.codes().any(|code| {
                (0..=u8::MAX).any(|mods| {
                    map.level(code, state.group, mods)
                        .is_some_and(|level| level.keysym == symbol)
                })
            })
        });
        run.detail(format_args!(
            "X11 keysym visibility: {symbols:x?} present={present:?}"
        ))?;
        run.trace_details()?;
        let run_name = run
            .scratch
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("invalid scratch name")?;
        let target_title = format!("Cerebellum scratch text {run_name}");
        let target = OwnedWindow::start(
            &x,
            process::Command::new("/usr/bin/zenity")
                .args([
                    "--entry",
                    "--title",
                    &target_title,
                    "--text",
                    "Cerebellum desk check: scratch input only",
                ])
                .env("GTK_A11Y", "atspi"),
            target_title.clone(),
            TIMEOUT,
        )
        .await?;
        let app = observed(desk_step!(
            "IdentityReader::prove",
            "prove owned dialog process",
            reader.prove(target.generation.pid)
        ))?;
        if app.generation != target.generation {
            return Err("the entry dialog changed process generation".into());
        }
        let subject = app.subject;
        let mismatch = probe
            .calls
            .require_linux_target(target.xid, target.generation)?;
        let previous_title = format!("Cerebellum previous {run_name}");
        let previous = OwnedWindow::start(
            &x,
            process::Command::new("/usr/bin/xmessage").args([
                "-title",
                &previous_title,
                "Cerebellum desk check: previous window",
            ]),
            previous_title.clone(),
            TIMEOUT,
        )
        .await?;
        previous.activate(&x).await?;

        let a11y = desktop
            .accessibility
            .as_ref()
            .ok_or("AT-SPI is unavailable")?;
        let bus = observed(desk_step!(
            "Bus::connect",
            "connect to the selected AT-SPI bus",
            Bus::connect(a11y).await
        ))?;
        let entry = read_entry(&bus, &target).await?;
        if !read_text(&bus, &entry).await?.is_empty() {
            return Err("scratch input was not initially empty".into());
        }
        run.detail(format_args!(
            "target={subject} pid={} xid={:#x}",
            target.generation.pid, target.xid
        ))?;
        refresh_target_read(run, probe, &subject, "keyboard baseline").await?;
        idle().await;

        let arrow = || json!({"target":&subject,"keys":["left_arrow"]});
        let check_served_target = || -> Result<()> {
            if mismatch.load(Ordering::Acquire) {
                return Err("aborting: the served Linux keyboard target was not the probe's own XID/PID/generation".into());
            }
            Ok(())
        };
        let check_guard = async || -> Result<()> {
            check_served_target()?;
            target.check(&x).await?;
            check_served_target()
        };

        check_served_target()?;
        let before = target
            .check_and_read(&x, Instant::now() + TIMEOUT, x11::Connection::active_window)
            .await?;
        check_served_target()?;
        if before != Some(previous.xid) {
            return Err(
                "the probe's previous window is not active; leave the desk idle before row 5"
                    .into(),
            );
        }
        log_atspi_focus(run, &x, &bus, &target, &entry, "before row 5 keys").await?;
        check_guard().await?;
        let call = probe.call("computer.keys", arrow());
        let witness = wait_active(&x, target.xid);
        tokio::pin!(call, witness);
        let (reply, during) = tokio::select! {
            sampled = &mut witness => (call.await, sampled.map(|()| Some(target.xid))),
            reply = &mut call => (reply, Ok(None)),
        };
        run.detail(format_args!("row 5 computer.keys: {reply}"))?;
        let during = during?;
        check_guard().await?;
        let after = x.active_window().await?;
        let fronting = format!(
            "before={} during={} after={} restore={}",
            describe_window(&x, before, &previous, &target).await?,
            describe_window(&x, during, &previous, &target).await?,
            describe_window(&x, after, &previous, &target).await?,
            reply["fronting"]["restore"]
        );
        run.row(
            5,
            if during == Some(target.xid)
                && after == before
                && reply["fronting"]["restore"] == "restored"
            {
                Ok(fronting)
            } else {
                Err(fronting.into())
            },
        )?;

        previous.activate(&x).await?;
        idle().await;
        check_guard().await?;
        let driver = pointer_driver()?;
        if driver.is_some() {
            tokio::time::sleep(Duration::from_millis(150)).await;
        } else {
            run.line(format_args!("*** 10-SECOND OPERATOR PROMPT: xdotool not installed; move the mouse now without clicking ***"))?;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let mut seized = probe.call("computer.keys", arrow()).await;
        let simulated = driver.is_some();
        drop(driver);
        run.detail(format_args!("row 6 computer.keys: {seized}"))?;
        check_guard().await?;
        if simulated && seized["fronting"]["restore"] != "skipped_person" {
            // Moving before the call can trip the idle gate. Try again, starting
            // the same independent movement as soon as X11 shows the real front.
            previous.activate(&x).await?;
            idle().await;
            check_guard().await?;
            let call = probe.call("computer.type", json!({"target":&subject,"text":"    "}));
            let during = wait_active(&x, target.xid);
            tokio::pin!(call, during);
            seized = tokio::select! {
                reply = &mut call => reply,
                active = &mut during => {
                    // Settle the product call even if starting the motion process fails.
                    let driver = active.and_then(|()| pointer_driver());
                    let reply = call.await;
                    drop(driver?);
                    reply
                }
            };
            run.detail(format_args!(
                "row 6 during-front retry, computer.type: {seized}"
            ))?;
            check_guard().await?;
            let spaces = read_text(&bus, &entry).await?;
            if !spaces.is_empty()
                && (!spaces.bytes().all(|byte| byte == b' ')
                    || !observed(desk_step!(
                        "Bus::set_text",
                        "AT-SPI SetTextContents",
                        bus.set_text(&entry, "").await
                    ))?)
            {
                return Err("could not restore the known-empty scratch field after row 6".into());
            }
        }
        let outcome = format!(
            "input={} outcome={} reason={} restore={}",
            if simulated {
                "independent_xdotool"
            } else {
                "operator"
            },
            seized["outcome"],
            seized["reason"],
            seized["fronting"]["restore"]
        );
        run.row(
            6,
            if seized["fronting"]["restore"] == "skipped_person" {
                Ok(outcome)
            } else {
                Err(format!(
                    "{outcome}; expected restore=skipped_person (not_idle is an earlier refusal)"
                )
                .into())
            },
        )?;
        if !simulated {
            tokio::time::sleep(Duration::from_secs(9)).await;
        }

        target.activate(&x).await?;
        log_atspi_focus(
            run,
            &x,
            &bus,
            &target,
            &entry,
            "after activating zenity before row 7",
        )
        .await?;
        idle().await;
        check_guard().await?;
        // The movement in row 6 can invalidate the earlier computer.read_state even
        // when this harness produced the movement itself.
        let typed = after_fresh_target_read(
            refresh_target_read(run, probe, &subject, "before row 7"),
            async {
                check_guard().await?;
                Ok(probe
                    .call("computer.type", json!({"target":&subject,"text":"€Ł"}))
                    .await)
            },
        )
        .await?;
        run.detail(format_args!("row 7 computer.type: {typed}"))?;
        check_guard().await?;
        let text = read_text(&bus, &entry).await?;
        let evidence = format!(
            "AT-SPI text={text:?} outcome={} reason={}",
            typed["outcome"], typed["reason"]
        );
        run.row(
            7,
            if text == "€Ł" {
                Ok(evidence)
            } else {
                Err(evidence.into())
            },
        )?;

        idle().await;
        check_guard().await?;
        let (baseline, approximate) = after_fresh_target_read(
            refresh_target_read(run, probe, &subject, "before row 8"),
            async {
                check_guard().await?;
                let baseline = key_events(&x).await?;
                let reply = probe
                    .call("computer.type", json!({"target":&subject,"text":"┌"}))
                    .await;
                Ok((baseline, reply))
            },
        )
        .await?;
        run.detail(format_args!("row 8 computer.type: {approximate}"))?;
        check_guard().await?;
        let posts = match key_events(&x).await {
            Ok(events) => events.count_since(&baseline),
            Err(error) => {
                run.row(8, Err(format!("raw-key witness failed: {error}").into()))?;
                return Ok(());
            }
        };
        let Some(posts) = posts else {
            run.row(
                8,
                Err("raw-key witness lost across X11 observation reconnect".into()),
            )?;
            return Ok(());
        };
        let unchanged = read_text(&bus, &entry).await? == text;
        let evidence = format!(
            "reason={} posts_returned={} raw_key_events={posts} text_unchanged={unchanged} approximate_mapped={} exact_mapped={}",
            approximate["reason"], approximate["posts_returned"], present[4], present[5],
        );
        run.row(
            8,
            if approximate["reason"] == "character_not_typable"
                && approximate["posts_returned"] == 0
                && posts == 0
                && unchanged
                && present[4]
                && !present[5]
            {
                Ok(evidence)
            } else {
                Err(evidence.into())
            },
        )?;
        Ok(())
    }

    async fn read_text(bus: &Bus, entry: &Object) -> Result<String> {
        observed(desk_step!(
            "Bus::text",
            "AT-SPI CharacterCount / GetText / CharacterCount",
            bus.text(entry).await
        ))
    }

    async fn describe_window(
        x: &X11Observer<'_>,
        id: Option<u32>,
        previous: &OwnedWindow,
        target: &OwnedWindow,
    ) -> Result<String> {
        match id {
            Some(id) if [previous.xid, target.xid].contains(&id) => {
                let window = if id == previous.xid { previous } else { target };
                window.check(x).await?;
                Ok(format!("{id:#x}:{:?}", window.title))
            }
            Some(id) => Ok(format!("{id:#x}:not_owned")),
            None => Ok("none".into()),
        }
    }

    fn private_directory(path: &Path, uid: u32) -> Result<()> {
        let metadata = fs::symlink_metadata(path)?;
        if !metadata.is_dir()
            || metadata.mode() & 0o7777 != 0o700
            || metadata.uid() != uid
            || fs::canonicalize(path)? != path
        {
            return Err(format!(
                "{} must be an owned, non-symlink 0700 directory",
                path.display()
            )
            .into());
        }
        Ok(())
    }

    #[tokio::main]
    pub async fn main() {
        let mode = parse_mode(env::args().skip(1)).unwrap_or_else(|error| {
            eprintln!("linux_desk_check: {error}");
            process::exit(2);
        });
        let mut run = match Run::prepare() {
            Ok(run) => run,
            Err(error) => {
                eprintln!("linux_desk_check: {error}");
                process::exit(2);
            }
        };
        let trace = run.trace.clone();
        let stalls = Cell::new(0);
        let result = trace
            .scope("probe observation", check(&mut run, &stalls, mode))
            .await;
        let result = if mode == Mode::K3Launch && run.failures == 0 {
            match result.and_then(|()| {
                run.trace_details()?;
                run.handoff_editor()
            }) {
                Ok(()) => return,
                Err(error) => Err(error),
            }
        } else {
            result
        };
        let cleaned = run.cleanup_editor();
        let flushed = run
            .trace_details()
            .and_then(|()| run.detail(format_args!("x11 observation stalls={}", stalls.get())))
            .map_err(Into::into);
        if let Err(error) = result.and(cleaned).and(flushed) {
            let _ = run.line(format_args!("ABORT: {error}"));
            process::exit(1);
        }
        if run.failures != 0 {
            process::exit(1);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[tokio::test]
        async fn dolphin_toolkit_comes_from_the_peer_owning_the_window() {
            use cerebellum_linux::atspi::fixture::{
                EditorContainer, KeyboardEditorView, TestAtspiBus,
            };

            let fixture = TestAtspiBus::start().await;
            let gtk = fixture.app("Dolphin theme").await;
            gtk.effects.empty_root.store(true, Ordering::SeqCst);
            let qt = fixture.app("Dolphin").await;
            assert!(qt
                .effects
                .keyboard_editor_view
                .set(KeyboardEditorView {
                    toolkit: "Qt",
                    container: EditorContainer::Panel,
                })
                .is_ok());
            let rect = (116, 129, 682, 512);
            *qt.effects.pointer_window.lock().unwrap() = Some(rect);
            let bus = Bus::connect(&fixture.selected).await.unwrap();
            let matched = dolphin_target_frame(&bus, process::id(), |role, _, extents| {
                Ok(role.1 == "frame" && extents == Some(rect))
            })
            .await
            .unwrap()
            .unwrap();
            assert_eq!(matched.peer, qt.peer());
        }

        #[tokio::test]
        async fn dolphin_setup_reads_the_shallow_file_table_before_toolbar_descendants() {
            let object = |path: &str| Object {
                peer: ":1.5".into(),
                path: path.into(),
            };
            let frame = object("/frame");
            let view = object("/file_view");
            let cell = object("/scratch_file");
            let mut visits = Vec::new();
            let matched = find_dolphin_file_cell(
                frame,
                "scratch",
                async |node| {
                    visits.push(node.path.clone());
                    let (role, children) = match node.path.as_str() {
                        "/frame" => (
                            "frame",
                            vec![
                                Some(Object {
                                    peer: ":1.6".into(),
                                    path: "/foreign".into(),
                                }),
                                Some(view.clone()),
                                Some(object("/toolbar")),
                            ],
                        ),
                        "/file_view" => ("table", vec![Some(cell.clone())]),
                        "/toolbar" => ("tool bar", vec![Some(object("/toolbar/menu"))]),
                        "/toolbar/menu" => ("menu", Vec::new()),
                        _ => panic!("visited a foreign peer"),
                    };
                    Ok((role.into(), children))
                },
                async |child| {
                    assert_eq!(child, &cell);
                    Some(("cell".into(), "scratch".into()))
                },
            )
            .await
            .unwrap();
            assert_eq!(matched, Some((cell, view)));
            assert_eq!(visits, ["/frame", "/file_view"]);
        }

        #[tokio::test]
        async fn dolphin_setup_finds_exact_cells_in_views_beyond_the_old_node_cap() {
            let object = |path: &str| Object {
                peer: ":1.5".into(),
                path: path.into(),
            };
            let filename = "scratch-dolphin-item";
            let view = object("/file_view");
            let cell = object("/scratch_file");
            for view_role in ["table", "tree table", "list", "tree", "layered pane"] {
                let matched = find_dolphin_file_cell(
                    object("/frame"),
                    filename,
                    async |node| {
                        let (role, children) = match node.path.as_str() {
                            "/frame" => (
                                "frame",
                                ["/places", "/menus", "/layers"]
                                    .map(|path| Some(object(path)))
                                    .to_vec(),
                            ),
                            "/places" => ("list", vec![Some(object("/similar_name"))]),
                            "/menus" => (
                                "menu bar",
                                (0..256)
                                    .map(|i| Some(object(&format!("/menu_{i}"))))
                                    .collect(),
                            ),
                            "/layers" => ("layered pane", vec![Some(object("/container"))]),
                            "/container" => ("filler", vec![Some(view.clone())]),
                            "/file_view" => (view_role, vec![Some(cell.clone())]),
                            _ => ("menu item", Vec::new()),
                        };
                        Ok((role.into(), children))
                    },
                    async |child| match child.path.as_str() {
                        "/similar_name" => Some(("cell".into(), format!("{filename}.bak"))),
                        "/scratch_file" => Some(("cell".into(), filename.into())),
                        _ => None,
                    },
                )
                .await
                .unwrap();
                assert_eq!(matched, Some((cell.clone(), view.clone())), "{view_role}");
            }
        }

        #[tokio::test]
        async fn dolphin_setup_finds_the_named_file_among_extra_cells() {
            let object = |path: &str| Object {
                peer: ":1.5".into(),
                path: path.into(),
            };
            let filename = "scratch-dolphin-item";
            let table = object("/table");
            let cell = object("/file");
            let children = vec![
                Some(object("/header")),
                Some(object("/size")),
                Some(cell.clone()),
                None,
                Some(Object {
                    peer: ":1.6".into(),
                    path: "/foreign".into(),
                }),
            ];
            let matched = dolphin_named_cell(&table, &children, filename, async |child| {
                let (role, name) = match child.path.as_str() {
                    "/header" => ("column header", filename),
                    "/size" => ("cell", "0 B"),
                    "/file" => ("cell", filename),
                    _ => panic!("read a foreign peer"),
                };
                Some((role.into(), name.into()))
            })
            .await;
            assert_eq!(matched, Some(cell));
        }

        #[tokio::test]
        async fn dolphin_setup_refuses_two_cells_with_the_scratch_filename() {
            let object = |path: &str| Object {
                peer: ":1.5".into(),
                path: path.into(),
            };
            let filename = "scratch-dolphin-item";
            let cells = vec![Some(object("/first")), Some(object("/second"))];
            let matched = dolphin_named_cell(&object("/table"), &cells, filename, async |_| {
                Some(("cell".into(), filename.into()))
            })
            .await;
            assert!(matched.is_none());
        }

        #[test]
        fn dolphin_setup_requires_selection_to_clear_before_home() {
            let current = 1 << 12;
            let selected = 1 << 23;
            let editable = 1 << 7;
            assert!(!dolphin_selection_state(current | selected, false));
            assert!(dolphin_selection_state(current, false));
            assert!(!dolphin_selection_state(selected, true));
            assert!(!dolphin_selection_state(
                current | selected | editable,
                true
            ));
            assert!(dolphin_selection_state(current | selected, true));
        }

        #[test]
        fn dolphin_setup_clicks_below_the_only_file_or_refuses() {
            let view = (20, 40, 100, 200);
            assert_eq!(dolphin_blank_point(view, (25, 45, 80, 50)), Some((70, 228)));
            assert_eq!(dolphin_blank_point(view, (25, 45, 80, 190)), None);
            assert_eq!(dolphin_blank_point(view, (0, 0, 0, 0)), None);
        }
        use cerebellum::cingulate_client::route::CingulateOpener;

        #[test]
        fn repeat_requires_a_positive_count() {
            let parse =
                |values: &[&str]| parse_mode(values.iter().map(|value| (*value).to_owned()));
            assert_eq!(parse(&[]).unwrap(), Mode::Rows);
            assert_eq!(parse(&["--repeat", "2"]).unwrap(), Mode::Repeat(2));
            assert!(parse(&["--repeat"]).is_err());
            assert!(parse(&["--repeat", "0"]).is_err());
            assert!(parse(&["--repeat", "2", "unused"]).is_err());
        }

        #[test]
        fn k3_modes_must_run_separately() {
            let parse =
                |values: &[&str]| parse_mode(values.iter().map(|value| (*value).to_owned()));
            assert_eq!(parse(&["--k3-launch"]).unwrap(), Mode::K3Launch);
            assert_eq!(parse(&["--k3-verify"]).unwrap(), Mode::K3Verify);
            assert!(parse(&["--k3-launch", "--k3-verify"]).is_err());
            assert!(parse(&["--k3-verify", "--repeat", "2"]).is_err());
        }

        #[test]
        fn repeat_grab_trace_reports_the_middle_and_longest_samples() {
            use std::time::Duration;
            let mut samples = [11, 3, 5, 1].map(Duration::from_millis);
            assert_eq!(
                median_and_max(&mut samples),
                (
                    Some(Duration::from_millis(4)),
                    Some(Duration::from_millis(11))
                )
            );
            assert_eq!(median_and_max(&mut []), (None, None));
        }

        #[tokio::test]
        #[ignore = "requires a private Xvfb display"]
        async fn repeat_observation_reopen_leaves_new_x_clients_unblocked() {
            let display = env::var("DISPLAY").unwrap();
            let authority = env::var_os("XAUTHORITY").map(std::path::PathBuf::from);
            let server = x11::ProvenX11Server::for_fixture(&display, authority.as_deref()).unwrap();
            let stalls = Cell::new(0);
            let observer = X11Observer {
                server: &server,
                connection: Reconnect::new(&stalls),
            };
            observer
                .read(Instant::now() + TIMEOUT, x11::Connection::check)
                .await
                .unwrap();

            // Prove the fresh-connection witness detects a retained grab.
            let blocker = x11::Connection::open_proven(&server).unwrap();
            let trace = Trace::default();
            let blocked = trace
                .scope("held grab fixture", async {
                    let _grab = blocker.grab_server().unwrap();
                    let _bound = x11::bracket_scope(Instant::now() + Duration::from_millis(40));
                    x11::Connection::open_proven(&server)
                })
                .await;
            assert!(matches!(blocked, Err(x11::Error::Connection)));
            assert_eq!(
                trace.drain().1.back().unwrap().request(),
                "X11 setup/authentication"
            );

            let mut first = true;
            observer
                .read(Instant::now() + TIMEOUT, |wire| {
                    if std::mem::take(&mut first) {
                        Err(x11::Error::Connection)
                    } else {
                        wire.check()
                    }
                })
                .await
                .unwrap();
            assert_eq!(stalls.get(), 1);
            x11::Connection::open_proven(&server)
                .unwrap()
                .check()
                .unwrap();
        }

        #[tokio::test]
        async fn startup_retries_the_stack_if_a_window_vanishes() {
            let trace = Trace::default();
            trace
                .scope("startup fixture", async {
                    let stale = startup_owned_xids(vec![0x10, 0x20], 42, |id| match id {
                        0x10 => Ok(true),
                        0x20 => Err(x11::Error::WindowGone),
                        _ => unreachable!(),
                    });
                    assert_eq!(stale, Ok(None), "cannot use a partial stack scan");
                    let fresh = startup_owned_xids(vec![0x30, 0x40], 42, |id| Ok(id == 0x40));
                    assert_eq!(fresh, Ok(Some(vec![0x40])));
                    let unreadable =
                        startup_owned_xids(vec![0x40], 42, |_| Err(x11::Error::Unreadable));
                    assert_eq!(unreadable, Err(x11::Error::Unreadable));
                })
                .await;
            let (omitted, events) = trace.drain();
            assert_eq!(omitted, 0);
            assert_eq!(events.len(), 1);
            assert_eq!(
                events[0].detail(),
                Some("XID 0x20 vanished while looking for child PID 42")
            );
        }

        #[tokio::test]
        async fn repeat_counts_completed_using_returned_posts_from_the_trace() {
            let trace = Trace::default();
            trace
                .scope("typing fixture", async {
                    cerebellum_linux::desk_trace::note(
                        "keyboard",
                        "typing posts returned",
                        format_args!("8"),
                    );
                })
                .await;
            let mut typing = TypingTrace::default();
            for event in trace.drain().1 {
                typing.observe(&event);
            }
            let mut reply = json!({"outcome": "completed", "fronting": {"restore": "restored"}});
            assert_eq!(typing.posts(&reply), Some(8));
            assert!(repeat_succeeded(&reply, typing.posts(&reply), 4));
            assert!(!repeat_succeeded(&reply, typing.posts(&reply), 8));
            reply["posts_returned"] = json!(2);
            assert_eq!(typing.posts(&reply), Some(2));
            assert!(!repeat_succeeded(&reply, typing.posts(&reply), 4));
        }

        #[tokio::test]
        async fn repeat_typing_uses_a_read_after_window_arrangement() {
            let active = Cell::new(1);
            let read_active = Cell::new(None);
            repeat_typing_attempt(
                async {
                    active.set(2);
                    Ok(())
                },
                async {
                    read_active.set(Some(active.get()));
                    Ok(())
                },
                async {
                    assert_eq!(
                        read_active.get(),
                        Some(active.get()),
                        "typing used a read from before the previous window was active"
                    );
                    Ok(())
                },
            )
            .await
            .unwrap();
        }

        #[tokio::test]
        async fn typing_waits_for_a_successful_fresh_read() {
            let fresh = Cell::new(false);
            let typed = after_fresh_target_read(
                async {
                    fresh.set(true);
                    Ok(())
                },
                async {
                    assert!(fresh.get(), "typing started before the fresh read finished");
                    Ok("typed")
                },
            )
            .await
            .unwrap();
            assert_eq!(typed, "typed");

            let typed_when_blocked = Cell::new(false);
            let blocked = after_fresh_target_read(async { Err("read refused".into()) }, async {
                typed_when_blocked.set(true);
                Ok(())
            })
            .await
            .unwrap_err();
            assert_eq!(blocked.to_string(), "read refused");
            assert!(!typed_when_blocked.get());
        }

        #[test]
        fn focus_log_distinguishes_a_missing_state_word_from_a_clear_bit() {
            let sampled = focus_states(Ok(vec![(1 << 11) | (1 << 12)]));
            assert!(sampled.contains("active=Some(false)"));
            assert!(sampled.contains("focusable=Some(true) focused=Some(true)"));
            assert!(focus_states(Ok(Vec::new())).contains("focused=None"));
        }

        #[tokio::test]
        async fn execution_reports_do_not_consume_the_scripted_grant() {
            let probe = Probe::new();
            let live = probe.carrier.live().unwrap();
            let service = crate::allowing_cingulate::AllowingCingulate::new("el_test_");
            let mut route = service.open(&live).await.unwrap();
            let report = json!({"elicitation_id":"el_earlier", "execution":"executed"});
            let acknowledged = route
                .call("consent.report_execution", report.clone())
                .await
                .unwrap();
            assert_eq!(
                acknowledged,
                json!({"elicitation_id":"el_earlier", "state":"answered", "execution":"executed"})
            );

            let request = route
                .call(
                    "consent.request",
                    json!({
                        "message":"Use the scratch app",
                        "options":[{"id":"deny"}, {"id":"allow_30m"}]
                    }),
                )
                .await
                .unwrap();
            assert_eq!(request["elicitation_id"], "el_test_1");
            assert_eq!(
                route
                    .call("consent.report_execution", report)
                    .await
                    .unwrap(),
                acknowledged
            );
            let answered = route.call("consent.await", request).await.unwrap();
            assert_eq!(answered["answered_choice_id"], "allow_30m");
        }

        #[test]
        fn k3_state_round_trip_and_refusal_of_wrong_start_ticks() {
            let live = generation(process::id()).unwrap();
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = env::temp_dir().join(format!("linux-desk-check-k3-{}-{stamp}", live.pid));
            let scratch = root.join("run");
            fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
            fs::DirBuilder::new().mode(0o700).create(&scratch).unwrap();
            let path = root.join(K3_STATE_FILE);

            let current = K3State::new(live);
            current.write(&scratch, &path).unwrap();
            let loaded = K3State::read(&path).unwrap();
            assert_eq!(loaded, current);
            assert_eq!(loaded.require_current().unwrap(), live);

            let stale = K3State::new(ProcessGeneration {
                start_ticks: live.start_ticks ^ 1,
                ..live
            });
            assert!(stale.write(&scratch, &path).is_err());
            assert_eq!(K3State::read(&path).unwrap(), current);
            fs::remove_file(&path).unwrap();
            stale.write(&scratch, &path).unwrap();
            let loaded = K3State::read(&path).unwrap();
            fs::remove_dir_all(&root).unwrap();

            let refused = loaded.require_current().unwrap_err().to_string();
            assert!(
                refused.starts_with("saved generation does not match"),
                "{refused}"
            );
        }

        #[test]
        fn k3_rows_report_the_machine_boot_id() {
            // The restart rows keep their scope/PID/ticks shape with the boot
            // ID beside them, so launch and verify logs compare for one boot.
            let boot = "3f1c2a4e-9b7d-4c21-8e0f-a1b2c3d4e5f6";
            let evidence = format_k3_evidence("app-unit.scope", 123, 456, boot, "MainThread");
            assert!(
                evidence.contains(
                    "pid=123 start_ticks=456 boot_id=3f1c2a4e-9b7d-4c21-8e0f-a1b2c3d4e5f6"
                ),
                "{evidence}"
            );
            assert!(evidence.contains("scope=app-unit.scope"), "{evidence}");
            let failure = format_k3_verify_error("app-unit.scope", 123, 456, boot, "mismatch");
            assert!(
                failure.contains(
                    "pid=123 start_ticks=456 boot_id=3f1c2a4e-9b7d-4c21-8e0f-a1b2c3d4e5f6"
                ),
                "{failure}"
            );
            assert_eq!(format_boot_id(Ok(format!("{boot}\n"))), boot,);
            assert_eq!(
                format_boot_id(Err(io::Error::from(io::ErrorKind::NotFound))),
                "unreadable"
            );
            assert_eq!(format_boot_id(Ok("   \n".to_owned())), "unreadable");
            assert_eq!(
                format_k3_verify_error("app-unit.scope", 123, 456, "unreadable", "mismatch"),
                "scope=app-unit.scope pid=123 start_ticks=456 boot_id=unreadable: mismatch"
            );
        }

        #[test]
        fn cleanup_requires_an_exact_editor_generation() {
            let expected = ProcessGeneration {
                pid: 7,
                boot_id: [1; 16],
                start_ticks: 42,
            };
            let started = |boot_id, start_ticks| ProcessGenerationReading::Started {
                boot_id,
                start_ticks,
            };
            assert!(editor_generation_is_current(expected, started([1; 16], 42)).unwrap());
            assert!(!editor_generation_is_current(expected, started([1; 16], 43)).unwrap());
            assert!(!editor_generation_is_current(expected, started([2; 16], 42)).unwrap());
            assert!(!editor_generation_is_current(
                expected,
                ProcessGenerationReading::NoSuchProcess
            )
            .unwrap());
            assert!(
                editor_generation_is_current(expected, ProcessGenerationReading::NotPermitted)
                    .is_err()
            );
        }
    }
}
