//! Operator-run X11 desk checks for Linux app launch, fronting, and typing.
//!
//! Run from the desktop session, with `CK_DESK_PROBE_APPROVED=1` and
//! `XDG_DATA_HOME` set to a private, pre-created directory under `/tmp/cereb-desk`.
//! Install a packaged editor (GNOME Text Editor, Kate or KWrite), `pkexec`,
//! `sudo`, the desktop's terminal, `zenity`, `x11-utils`, and optionally `xdotool`.
//! Enable accessibility in the desktop session. In the VM's active X Keyboard Extension group,
//! map exact EuroSign/Lstroke and the legacy `topleftradical` keysym (but not
//! the exact U+250C keysym). The probe only reads the map; it never changes it.

#[cfg(not(all(target_os = "linux", feature = "desk-probe")))]
fn main() {
    eprintln!("linux_desk_check requires Linux and --features desk-probe");
    std::process::exit(2);
}

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
fn main() {
    linux::main();
}

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
#[path = "support/allowing_cingulate.rs"]
mod allowing_cingulate;

#[cfg(all(target_os = "linux", feature = "desk-probe"))]
mod linux {
    use std::{
        env, fs,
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
    use cerebellum_core::{
        clock::SystemClock,
        dispatch::{DispatchTimingState, InFlightGuard},
        identity::SessionKind,
        journal::JournalIdentity,
    };
    use cerebellum_linux::{
        atspi::{Bus, Object},
        desk_step,
        desk_trace::Trace,
        desktop_entry::{desk_probe as discovery, LaunchRefusal},
        identity::IdentityReader,
        process_generation,
        session::{self, Environment},
        x11, ProcessGeneration, ProcessGenerationReading,
    };
    use serde_json::{json, Value};
    use subc_protocol::{
        scope::{ScopeAttributes, ScopeKind, ScopeStamp},
        Principal,
    };

    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
    const DESK_ROOT: &str = "/tmp/cereb-desk";
    const CALLER: &str = "linux-desk-check";
    const TIMEOUT: Duration = Duration::from_secs(8);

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
            let (omitted, events) = self.trace.drain();
            if omitted != 0 {
                writeln!(self.log, "trace: {omitted} older records omitted")?;
            }
            for event in events {
                writeln!(self.log, "{event}")?;
            }
            self.log.flush()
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

    async fn check(run: &mut Run) -> Result<()> {
        let desktop = observed(desk_step!(
            "check",
            "resolve logind/AT-SPI session",
            session::resolve(true).await
        ))?;
        if desktop.locked || desktop.kind != session::SessionKind::X11 {
            return Err("a live, unlocked logind X11 seat is required".into());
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
        let probe = Probe::new();
        launch_rows(run, &probe, &reader, environment, plasma).await?;
        run.trace_details()?;
        keyboard_rows(run, &probe, &desktop, &reader).await
    }

    async fn launch_rows(
        run: &mut Run,
        probe: &Probe,
        reader: &IdentityReader,
        environment: &Environment,
        plasma: bool,
    ) -> Result<()> {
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
            let (outcome, entries, bytes) =
                discovery::resolve(reader, environment, id, &|| Instant::now() >= deadline);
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
            run.detail(format_args!("computer.open_app: {reply}"))?;
            let evidence =
                launch_scope(run, &reply).map(|scope| format!("looked_for=[{looked}] {scope}"));
            run.row(
                1,
                evidence.map_err(|error| format!("looked_for=[{looked}] {error}").into()),
            )?;
        } else {
            run.row(
                1,
                Err(format!("no launchable editor; looked_for=[{looked}]").into()),
            )?;
        }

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
        let unit = format!("app-cerebellum-{pid}-{}.scope", process.start_ticks);
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup"))?;
        run.detail(format_args!("/proc/{pid}/cgroup: {cgroup:?}"))?;
        if !cgroup.lines().any(|line| {
            line.strip_prefix("0::")
                .is_some_and(|path| path.ends_with(&format!("/{unit}")))
        }) {
            return Err(format!("PID {pid} is not in {unit}").into());
        }
        let status = process::Command::new("/usr/bin/systemctl")
            .args([
                "--user",
                "status",
                "--no-pager",
                "--full",
                "--lines=0",
                "--",
                &unit,
            ])
            .env("SYSTEMD_COLORS", "0")
            .output()?;
        let text = String::from_utf8_lossy(&status.stdout);
        run.detail(format_args!(
            "systemctl --user status {unit}:\n{text}{}",
            String::from_utf8_lossy(&status.stderr)
        ))?;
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
        Ok(format!(
            "scope={unit} pid={pid} status_line={:?}",
            line.trim()
        ))
    }

    fn refused_programs(reader: &IdentityReader, terminal: &str) -> Result<String> {
        let mut passed = true;
        let terminal_exec = format!("{terminal} -e /usr/bin/true");
        let evidence = ["/usr/bin/pkexec", "/usr/bin/sudo", &terminal_exec]
            .map(|exec| {
                let path = exec.split_ascii_whitespace().next().unwrap_or_default();
                let outcome = discovery::check_program(reader, exec);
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
        let (outcome, entries, bytes) = discovery::resolve(reader, &over, id, &|| false);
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

    struct OwnedWindow {
        _child: Child,
        generation: ProcessGeneration,
        xid: u32,
        title: String,
    }

    impl OwnedWindow {
        async fn start(
            x: &x11::Connection,
            command: &mut process::Command,
            title: String,
        ) -> Result<Self> {
            let child = Child::start(command)?;
            let pid = child.0.id();
            let process = generation(pid)?;
            let until = Instant::now() + TIMEOUT;
            loop {
                let windows = owned_xids(x, pid)?;
                if let [xid] = windows.as_slice() {
                    let window = Self {
                        _child: child,
                        generation: process,
                        xid: *xid,
                        title,
                    };
                    window.check(x)?;
                    return Ok(window);
                }
                if Instant::now() >= until || generation(pid)? != process {
                    return Err(format!(
                        "PID {pid} did not create exactly one owned X11 window ({title})"
                    )
                    .into());
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        fn check(&self, x: &x11::Connection) -> Result<()> {
            let pid = self.generation.pid;
            if generation(pid)? != self.generation
                || owned_xids(x, pid)? != [self.xid]
                || !title_of(self.xid)?.contains(&self.title)
            {
                return Err(format!(
                    "refusing input: PID {pid} XID {:#x} is no longer the probe's own window",
                    self.xid
                )
                .into());
            }
            Ok(())
        }

        async fn activate(&self, x: &x11::Connection) -> Result<()> {
            self.check(x)?;
            let prior = observed(x.active_window())?;
            observed(x.request_active(self.xid, prior))?;
            tokio::time::timeout(TIMEOUT, wait_active(x, self.xid)).await??;
            self.check(x)
        }
    }

    fn owned_xids(x: &x11::Connection, pid: u32) -> Result<Vec<u32>> {
        let mut owned = Vec::new();
        for id in observed(x.client_stack())? {
            if observed(x.owner_pid(id))? == Some(pid) && observed(x.facts(id))?.viewable {
                owned.push(id);
            }
        }
        Ok(owned)
    }

    fn title_of(xid: u32) -> Result<String> {
        let step = cerebellum_linux::desk_trace::Step::start(
            "title_of",
            "xprop GetProperty _NET_WM_NAME / WM_NAME",
        );
        step.result(read_title(xid))
    }

    fn read_title(xid: u32) -> Result<String> {
        let output = process::Command::new("/usr/bin/xprop")
            .args([
                "-notype",
                "-id",
                &format!("{xid:#x}"),
                "_NET_WM_NAME",
                "WM_NAME",
            ])
            .output()?;
        if !output.status.success() {
            return Err(format!("xprop could not read XID {xid:#x}").into());
        }
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .find_map(|line| line.split_once(" = ").map(|(_, title)| title.to_owned()))
            .ok_or_else(|| format!("XID {xid:#x} has no readable title").into())
    }

    async fn wait_active(x: &x11::Connection, target: u32) -> Result<()> {
        loop {
            if observed(x.active_window())? == Some(target) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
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

    fn key_events(x: &x11::Connection) -> Result<usize> {
        Ok(observed(desk_step!(
            "Connection::drain_input",
            "GetInputFocus barrier and poll queued X11 events",
            x.drain_input()
        ))?
        .into_iter()
        .filter(|event| matches!(event, x11::InputReading::Raw(_, x11::RawInput::Key(..), _)))
        .count())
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

    async fn keyboard_rows(
        run: &mut Run,
        probe: &Probe,
        desktop: &session::DesktopSession,
        reader: &IdentityReader,
    ) -> Result<()> {
        let display = desktop
            .environment
            .get("DISPLAY")
            .ok_or("logind has no DISPLAY")?;
        if env::var("DISPLAY").as_deref() != Ok(display.as_str()) {
            return Err("the terminal DISPLAY does not match the live desktop session".into());
        }
        let authority = desktop.environment.get("XAUTHORITY").map(Path::new);
        let x = observed(desk_step!(
            "Connection::open",
            "X11 setup and extension discovery",
            x11::Connection::open(display, authority)
        ))?;
        let devices = observed(desk_step!(
            "Connection::begin_input_observation",
            "XI2 and XKB setup",
            x.begin_input_observation()
        ))?;
        let map = observed(desk_step!(
            "Connection::keyboard_map_for",
            "XkbGetMap and validate keymap",
            x.keyboard_map_for(devices.keyboard)
        ))?;
        let state = observed(x.keyboard_state())?;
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
        let read = probe
            .call("computer.read_state", json!({"target":&subject}))
            .await;
        run.detail(format_args!(
            "computer.read_state: outcome={} reason={}",
            read["outcome"], read["reason"]
        ))?;
        if read["outcome"] != "completed" {
            return Err(
                "the Linux plane could not read the owned input window; see the log".into(),
            );
        }
        idle().await;

        let arrow = || json!({"target":&subject,"keys":["left_arrow"]});
        let check_guard = || -> Result<()> {
            if mismatch.load(Ordering::Acquire) {
                return Err("aborting: the served Linux keyboard target was not the probe's own XID/PID/generation".into());
            }
            target.check(&x)
        };

        check_guard()?;
        let before = observed(x.active_window())?;
        if before != Some(previous.xid) {
            return Err(
                "the probe's previous window is not active; leave the desk idle before row 5"
                    .into(),
            );
        }
        let call = probe.call("computer.keys", arrow());
        let witness = wait_active(&x, target.xid);
        tokio::pin!(call, witness);
        let (reply, during) = tokio::select! {
            sampled = &mut witness => (call.await, sampled.map(|()| Some(target.xid))?),
            reply = &mut call => (reply, None),
        };
        check_guard()?;
        let after = observed(x.active_window())?;
        run.detail(format_args!("row 5 computer.keys: {reply}"))?;
        let fronting = format!(
            "before={} during={} after={} restore={}",
            describe_window(before, &previous, &target)?,
            describe_window(during, &previous, &target)?,
            describe_window(after, &previous, &target)?,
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
        check_guard()?;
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
        check_guard()?;
        run.detail(format_args!("row 6 computer.keys: {seized}"))?;
        if simulated && seized["fronting"]["restore"] != "skipped_person" {
            // Moving before the call can trip the idle gate. Try again, starting
            // the same independent movement as soon as X11 shows the real front.
            previous.activate(&x).await?;
            idle().await;
            check_guard()?;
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
            check_guard()?;
            run.detail(format_args!(
                "row 6 during-front retry, computer.type: {seized}"
            ))?;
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
        idle().await;
        check_guard()?;
        let typed = probe
            .call("computer.type", json!({"target":&subject,"text":"€Ł"}))
            .await;
        check_guard()?;
        run.detail(format_args!("row 7 computer.type: {typed}"))?;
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
        check_guard()?;
        let _ = key_events(&x)?;
        let approximate = probe
            .call("computer.type", json!({"target":&subject,"text":"┌"}))
            .await;
        check_guard()?;
        let posts = key_events(&x)?;
        let unchanged = read_text(&bus, &entry).await? == text;
        run.detail(format_args!("row 8 computer.type: {approximate}"))?;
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

    fn describe_window(
        id: Option<u32>,
        previous: &OwnedWindow,
        target: &OwnedWindow,
    ) -> Result<String> {
        match id {
            Some(id) if [previous.xid, target.xid].contains(&id) => {
                Ok(format!("{id:#x}:{:?}", title_of(id)?))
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
        let mut run = match Run::prepare() {
            Ok(run) => run,
            Err(error) => {
                eprintln!("linux_desk_check: {error}");
                process::exit(2);
            }
        };
        let trace = run.trace.clone();
        let result = trace.scope("probe observation", check(&mut run)).await;
        let flushed = run.trace_details().map_err(Into::into);
        if let Err(error) = result.and(flushed) {
            let _ = run.line(format_args!("ABORT: {error}"));
            process::exit(1);
        }
        if run.failures != 0 {
            process::exit(1);
        }
    }
}
