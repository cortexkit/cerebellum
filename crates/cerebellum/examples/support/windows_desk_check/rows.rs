use super::{
    fixture::{self, Process},
    front_by_keys,
    handoff::{self, Foreground},
    *,
};
use crate::readback::{
    app_state_readback, element_id, fixture_root_element_ids, fixture_zoom_matches,
    foreground_press_delivered, password_element_id, stall_recovered, text, EDGE_FOCUS_MARKER,
};
use crate::setup::Checkpoint;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_windows::{
    desktop_window_numbers, desktop_z_order, input_tick, last_input_tick, post_input,
    retain_process_handle_for_image, set_foreground_window, window_state_facts, ProcessStartTime,
    RawInputPost,
};
use std::{process::Command, sync::OnceLock};

pub(super) const CLASSIC: &str = "Character Map";
pub(super) const FIXTURE: &str = "Win32 fixture";
const INVENTORY_WARMUP_BOUND: Duration = Duration::from_secs(30);
const EDGE_FOCUS_BOUND: Duration = Duration::from_secs(2);
const EDGE_OPERATOR_FOCUS_BOUND: Duration = Duration::from_secs(90);
const BRACKET_SETUP_BOUND: Duration = Duration::from_secs(5);

pub(super) async fn check(run: &mut Run) -> Result<()> {
    let probe = run.trace.observe("configure", Probe::new)?;
    run.trace_lines()?;
    launch(run, &probe).await?;
    if cfg!(test) {
        // The stack-budget test ends here: the rows below start real
        // applications on the desktop.
        return Ok(());
    }
    app_state(
        run,
        &probe,
        CLASSIC,
        &system_program("System32/charmap.exe")?,
        &[],
    )
    .await?;
    explorer_shell_refusal(run)?;
    for row in ["A", "S"] {
        run.line(format_args!(
            "{row} SKIP commit={COMMIT} app=Settings (UWP) spawned launcher hands off and exits; the --packaged-apps phase opens, verifies, reads and presses Settings and Calculator"
        ))?;
    }
    edge(run, &probe).await?;
    match fixture_rows(run, &probe).await {
        Ok(()) => {}
        Err(error) => {
            run.skip_checkpoint(Checkpoint::FixtureTitleBar, format_args!("{error}"))?;
            run.row(
                "S/E/C/F",
                FIXTURE,
                false,
                format_args!("fixture check could not continue: {error}"),
            )?;
        }
    }
    input_rows::check(run, &probe).await
}

fn system_program(relative: &str) -> Result<PathBuf> {
    Ok(cerebellum_windows::system_windows_directory()?.join(relative))
}

#[derive(Default)]
pub(super) struct Launched(pub(super) Option<launch_trace::Child>);

impl Drop for Launched {
    fn drop(&mut self) {
        if let Some(child) = &self.0 {
            // The retained object is from the production launch's own CreateProcess.
            if child.process.wait_for_exit_signal(0).ok() == Some(false) {
                let _ = child.process.terminate();
                let _ = child.process.wait_for_exit_signal(1000);
            }
        }
    }
}

async fn warm_launch_inventory(run: &mut Run, probe: &Probe) -> Result<Option<String>> {
    let until = Instant::now() + INVENTORY_WARMUP_BOUND;
    let mut last_reply = Value::Null;
    let mut timed_out = false;
    while Instant::now() < until {
        let call = probe.call(
            run,
            "L inventory warm-up",
            "computer.list_apps",
            json!({"text_filter":CLASSIC}),
            false,
        );
        let Ok(listed) = tokio::time::timeout_at(until.into(), call).await else {
            timed_out = true;
            break;
        };
        last_reply = listed?;
        if let Some(target) = crate::setup::classic_launch_target(&last_reply) {
            return Ok(Some(target.to_owned()));
        }
        if last_reply["outcome"] != "completed" || last_reply["installed_list"] != "partial" {
            break;
        }
        tokio::time::sleep_until((Instant::now() + Duration::from_secs(1)).min(until).into()).await;
    }
    run.row(
        "L.setup",
        CLASSIC,
        false,
        format_args!(
            "inventory setup miss: no stopped, signed Character Map in a complete snapshot; launch rows not attempted; outcome={} installed_list={} warm_up_expired={}",
            last_reply["outcome"], last_reply["installed_list"], timed_out || Instant::now() >= until,
        ),
    )?;
    Ok(None)
}

async fn launch(run: &mut Run, probe: &Probe) -> Result<()> {
    if let Some(target) = warm_launch_inventory(run, probe).await? {
        for (row, force_refusal, stop) in [
            ("L.a/d", false, false),
            ("L.b", true, false),
            ("L.c", false, true),
        ] {
            if !stop {
                launch_trace::arm(force_refusal, || {});
            }
            let began = Instant::now();
            let reply = probe
                .call(
                    run,
                    row,
                    "computer.open_app",
                    json!({"target":target}),
                    stop,
                )
                .await?;
            let owned = Launched(launch_trace::take_child());
            let Some(child) = &owned.0 else {
                let rows: &[_] = if row == "L.a/d" {
                    &["L.a", "L.d"]
                } else {
                    &[row]
                };
                for id in rows {
                    run.row(
                        id,
                        CLASSIC,
                        false,
                        format_args!("no real suspended child; reply={reply}"),
                    )?;
                }
                continue;
            };
            let pid = child.process.pid();
            let creation = child.process.creation_time();
            if force_refusal || stop {
                let gone = child.process.wait_for_exit_signal(750).ok() == Some(true);
                let pass = gone
                    && if stop {
                        reply["outcome"] == "cancelled" && reply["detail"]["dispatched"] == false
                    } else {
                        reply["outcome"] == "launch_failed"
                            && reply["detail"]["reason"] == "identity_indeterminate"
                    };
                run.row(row, CLASSIC, pass, format_args!("suspended_pid={pid} generation={creation:?} gone_before_probe_cleanup={gone} forced_negative_image_evidence={force_refusal} stop_at_suspension={stop} reply={reply}"))?;
            } else {
                run.row("L.a", CLASSIC, child.in_job == Some(true), format_args!("expected inside the module job before ResumeThread: pid={pid} generation={creation:?} IsProcessInJob={:?}", child.in_job))?;
                let hwnd = desktop_window_numbers()?.into_iter().find(|number| {
                    window_identity_facts(*number)
                        .is_ok_and(|window| window.pid == pid && window.visible_style)
                });
                run.row(
                    "L.d",
                    CLASSIC,
                    reply["outcome"] == "launched" && reply["pid"] == pid && hwnd.is_some(),
                    format_args!(
                        "console_hwnd={hwnd:?} elapsed_through_terminal_ms={} reply={reply}",
                        began.elapsed().as_millis()
                    ),
                )?;
                let _ = record_identity(run, CLASSIC, pid)?;
            }
        }
    }

    for (app, family) in [
        ("Calculator", "Microsoft.WindowsCalculator_"),
        ("Notepad (Store)", "Microsoft.WindowsNotepad_"),
    ] {
        let Some(target) = registered_package_target(family) else {
            run.row(
                "L.e",
                app,
                false,
                format_args!("could not bind a unique registered package application"),
            )?;
            continue;
        };
        let reply = probe
            .call(
                run,
                "L.e",
                "computer.open_app",
                json!({"target":target}),
                false,
            )
            .await?;
        run.row(
            "L.e",
            app,
            reply["outcome"] == "no_installed_app_named",
            format_args!("registered_package={target} reply={reply}"),
        )?;
    }
    Ok(())
}

fn record_identity(run: &mut Run, app: &'static str, pid: u32) -> Result<Option<ProcessGrant>> {
    let evidence = run.trace.observe(app, || {
        identity::live_identity(pid, Instant::now() + identity::IDENTITY_BOUND)
    });
    record_identity_result(run, app, pid, evidence)
}

fn record_identity_result(
    run: &mut Run,
    app: &'static str,
    pid: u32,
    evidence: std::result::Result<identity::LiveIdentity, identity::IdentityError>,
) -> Result<Option<ProcessGrant>> {
    let classified = evidence.as_ref().is_ok_and(|live| {
        live.session_writable
            || matches!(
                live.principal,
                identity::Principal::Signed { .. } | identity::Principal::Packaged { .. }
            )
    }) || (app != "Edge"
        && matches!(evidence, Err(identity::IdentityError::SessionWritable)));
    run.row(
        "A",
        app,
        classified,
        format_args!(
            "pid={pid} live_identity={evidence:?}; any offered cards are recorded on served calls"
        ),
    )?;
    run.trace_lines()?;
    Ok(evidence.ok().map(|live| live.grant(pid)))
}

fn explorer_shell_refusal(run: &mut Run) -> Result<()> {
    const APP: &str = "Explorer shell refusal (negative)";
    let program = system_program("explorer.exe")?;
    let result =
        Process::spawn(Command::new(program).arg(format!("/separate,{}", run.scratch.display())));
    match result {
        Ok(child) => {
            let pid = child.pid();
            let evidence = run.trace.observe(APP, || {
                identity::live_identity(pid, Instant::now() + identity::IDENTITY_BOUND)
            });
            run.row("A", APP, matches!(evidence, Err(identity::IdentityError::Shell)),
                format_args!("expected Err(Shell) from owned shell image pid={pid}; live_identity={evidence:?}"))?;
            run.trace_lines()?;
        }
        Err(error) => run.row(
            "A",
            APP,
            false,
            format_args!("could not start owned shell instance: {error}"),
        )?,
    }
    run.line(format_args!(
        "S SKIP commit={COMMIT} app={APP} no served state read in the shell-refusal check"
    ))?;
    Ok(())
}

fn owned_generation(child: &mut Process) -> Option<u64> {
    if child.wait_for(Duration::ZERO).ok()?.is_some() {
        return None;
    }
    let handle = retain_process_handle_for_image(child.pid()).ok()?;
    match handle.creation_time() {
        ProcessStartTime::Started(generation)
            if handle.wait_for_exit_signal(0).ok() == Some(false)
                && matches!(child.wait_for(Duration::ZERO), Ok(None)) =>
        {
            Some(generation)
        }
        _ => None,
    }
}

async fn edge_identity(run: &mut Run, child: &mut Process) -> Result<Option<ProcessGrant>> {
    use identity::IdentityError;

    let pid = child.pid();
    let Some(generation) = owned_generation(child) else {
        return record_identity_result(run, "Edge", pid, Err(IdentityError::ProcessChanged));
    };
    // Edge has just started, and on a busy machine its program file comes from
    // the disk slowly. A reading that runs out of time keeps what it has hashed,
    // and the product says so and is asked again. This asks again as well.
    const ATTEMPTS: usize = 5;
    let mut evidence = Err(IdentityError::Deadline);
    for attempt in 1..=ATTEMPTS {
        let worker;
        (evidence, worker) = run.trace.observe("Edge identity", || {
            identity::live_identity_for_desk_probe(pid, Instant::now() + identity::IDENTITY_BOUND)
        });
        run.line(format_args!(
            "  Edge identity attempt={attempt} pid={pid} generation={generation} result={evidence:?}"
        ))?;
        run.trace_lines()?;
        if !matches!(evidence, Err(IdentityError::Deadline)) {
            break;
        }
        let end = tokio::time::Instant::now() + identity::IDENTITY_BOUND;
        while worker.as_ref().is_some_and(|worker| !worker.is_finished())
            && tokio::time::Instant::now() < end
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if worker.is_some_and(|worker| !worker.is_finished()) {
            run.line(format_args!(
                "  Edge identity not asked again: the last worker didn't report its exit"
            ))?;
            break;
        }
        if owned_generation(child) != Some(generation) {
            evidence = Err(IdentityError::ProcessChanged);
            break;
        }
    }
    if evidence.as_ref().is_ok_and(|live| {
        live.generation != generation || owned_generation(child) != Some(generation)
    }) {
        evidence = Err(IdentityError::ProcessChanged);
    }
    record_identity_result(run, "Edge", pid, evidence)
}

pub(super) async fn owned_windows(
    child: &mut Process,
    count: usize,
) -> Result<Vec<cerebellum_windows::WindowIdentityFacts>> {
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        let windows = child.windows()?;
        if windows.len() >= count || Instant::now() >= end {
            return Ok(windows);
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

async fn app_state(
    run: &mut Run,
    probe: &Probe,
    app: &'static str,
    program: &Path,
    args: &[String],
) -> Result<()> {
    let result = Process::spawn(Command::new(program).args(args));
    let mut child = match result {
        Ok(child) => child,
        Err(error) => {
            app_setup_miss(
                run,
                app,
                format_args!("could not start owned instance: {error}"),
            )?;
            return Ok(());
        }
    };
    let windows = owned_windows(&mut child, 1).await?;
    run.line(format_args!(
        "  {app} spawned pid={} visible_owned_windows={} child_status={:?}",
        child.pid(),
        windows.len(),
        child.wait_for(Duration::ZERO)
    ))?;
    let grant = if app == "Edge" {
        edge_identity(run, &mut child).await?
    } else {
        record_identity(run, app, child.pid())?
    };
    let [window] = windows.as_slice() else {
        app_setup_miss(run, app, format_args!("no unique HWND from the process this probe spawned; owned_count={}; a shell/package handoff is not ownership", windows.len()))?;
        return Ok(());
    };
    let Some(grant) = grant else {
        app_setup_miss(
            run,
            app,
            format_args!("one owned HWND but no identity grant for the spawned process"),
        )?;
        return Ok(());
    };
    observe_owned_app_state(run, probe, app, &grant, window.number).await?;
    if child
        .windows()?
        .iter()
        .any(|current| current.number == window.number)
    {
        child.close(window.number)?;
        let _ = child.wait_for(Duration::from_secs(2))?;
    }
    Ok(())
}

fn app_setup_miss(run: &mut Run, app: &str, reason: std::fmt::Arguments<'_>) -> io::Result<()> {
    let row = if app == "Edge" {
        run.skip_checkpoint(Checkpoint::EdgeTextarea, reason)?;
        "S.setup"
    } else {
        "S"
    };
    run.row(
        row,
        app,
        false,
        format_args!("fixture readiness miss: {reason}"),
    )
}

type EdgeFocus = (bool, Option<u32>);

async fn observe_owned_app_state(
    run: &mut Run,
    probe: &Probe,
    app: &str,
    grant: &ProcessGrant,
    hwnd: u32,
) -> Result<()> {
    let before = if app == "Edge" {
        let (bound, checkpoint) = if run.operator_handoff {
            let checkpoint = run.begin_checkpoint(
                Checkpoint::EdgeTextarea,
                format!(
                    "Select the textarea in the owned Edge window (HWND {hwnd}, PID {}), then leave input alone",
                    grant.pid,
                ),
                EDGE_OPERATOR_FOCUS_BOUND,
            )?;
            (EDGE_OPERATOR_FOCUS_BOUND, Some(checkpoint))
        } else {
            (EDGE_FOCUS_BOUND, None)
        };
        let focus = wait_for_edge_focus(grant, hwnd, bound).await;
        if let Some(checkpoint) = checkpoint {
            run.checkpoints.record(checkpoint, focus.is_ok());
        }
        match focus {
            Ok(witness) => {
                run.line(format_args!("  S Edge witness phase=before exact_hwnd={hwnd} pid={} marker_matches={} native_hwnd={:?}", grant.pid, witness.0, witness.1))?;
                Some(witness)
            }
            Err((first, last)) => {
                run.row("S.setup", app, false, format_args!("fixture readiness miss: Edge witness phase=before exact_hwnd={hwnd} pid={} first_failed_check={first} last_failed_check={last}; read_state not attempted", grant.pid))?;
                return Ok(());
            }
        }
    } else {
        None
    };
    let foreground = foreground_window_number();
    let reply = probe
        .call(
            run,
            app,
            "computer.read_state",
            json!({"target":grant.bundle_identity}),
            false,
        )
        .await?;
    let unchanged = foreground == foreground_window_number();
    let witness = if let Some(before) = before {
        match edge_focus(grant, hwnd, Instant::now() + EDGE_FOCUS_BOUND) {
            Ok(after) => {
                run.line(format_args!("  S Edge witness phase=after exact_hwnd={hwnd} pid={} marker_matches={} native_hwnd={:?}", grant.pid, after.0, after.1))?;
                Some((Some(before), Some(after)))
            }
            Err(failure) => {
                run.row("S.setup", app, false, format_args!("fixture readiness miss: Edge witness phase=after exact_hwnd={hwnd} pid={} first_failed_check={failure} foreground_unchanged={unchanged}; read_state reply not judged", grant.pid))?;
                return Ok(());
            }
        }
    } else {
        None
    };
    let (passed, detail) = app_state_readback(&reply, unchanged, witness.map(|pair| move || pair));
    run.row(
        "S",
        app,
        passed,
        format_args!(
            "exact_owned_hwnd={hwnd} pid={} foreground_unchanged={unchanged} {detail}",
            grant.pid
        ),
    )?;
    Ok(())
}

async fn wait_for_edge_focus(
    grant: &ProcessGrant,
    hwnd: u32,
    bound: Duration,
) -> std::result::Result<EdgeFocus, (&'static str, &'static str)> {
    // Observe the scratch textarea without activating the window.
    let deadline = Instant::now() + bound;
    let mut first_failure = None;
    loop {
        let slice = (Instant::now() + EDGE_FOCUS_BOUND).min(deadline);
        let last = match edge_focus(grant, hwnd, slice) {
            Ok(witness) => return Ok(witness),
            Err(failure) => failure,
        };
        let first = *first_failure.get_or_insert(last);
        tokio::time::sleep_until(
            (Instant::now() + Duration::from_millis(40))
                .min(deadline)
                .into(),
        )
        .await;
        if Instant::now() >= deadline {
            return Err((first, last));
        }
    }
}

fn edge_focus(
    grant: &ProcessGrant,
    hwnd: u32,
    deadline: Instant,
) -> std::result::Result<EdgeFocus, &'static str> {
    let foreground = move || {
        (foreground_window_number() == Some(hwnd))
            .then_some(())
            .ok_or("foreground_hwnd")
    };
    foreground()?;
    let pid = grant.pid;
    if !window_owner(hwnd).is_ok_and(|(owner, _)| owner == pid) {
        return Err("hwnd_owner");
    }
    let generation = grant
        .process_generation_evidence
        .parse()
        .map_err(|_| "process_generation")?;
    cerebellum_windows::with_scoped_uia(pid, generation, deadline, move |uia| {
        let observe = || {
            foreground()?;
            let focus = uia
                .focused()
                .map_err(|_| "focused_element_read")?
                .ok_or("focused_element_present")?;
            if uia.pid(&focus).map_err(|_| "focus_pid_read")? != pid {
                return Err("focus_pid_matches");
            }
            if uia.name(&focus).map_err(|_| "focus_marker_read")? != EDGE_FOCUS_MARKER {
                return Err("focus_marker_matches");
            }
            let native = uia
                .native_window(&focus)
                .map_err(|_| "focus_native_hwnd_read")?;
            if native.is_some() {
                return Err("focus_has_no_native_hwnd");
            }
            // A virtual focus can be in another window of the same process.
            let root = uia.at_window(hwnd).map_err(|_| "owned_hwnd_uia_root")?;
            let mut ancestor = uia.parent(&focus).map_err(|_| "focus_parent_read")?;
            loop {
                let element = ancestor.ok_or("focus_descends_from_owned_hwnd")?;
                if uia
                    .same(&element, &root)
                    .map_err(|_| "focus_ancestor_compare")?
                {
                    break;
                }
                ancestor = uia.parent(&element).map_err(|_| "focus_parent_read")?;
            }
            let current = uia
                .focused()
                .map_err(|_| "focus_recheck_read")?
                .ok_or("focus_recheck_present")?;
            if !uia
                .same(&focus, &current)
                .map_err(|_| "focus_recheck_compare")?
            {
                return Err("focus_still_on_marker");
            }
            foreground()?;
            Ok((true, native))
        };
        Ok::<_, cerebellum_windows::AccessibilityReadFailure>(observe())
    })
    .map_err(|_| "scoped_uia")?
}

async fn edge(run: &mut Run, probe: &Probe) -> Result<()> {
    let Some(program_files) = env::var_os("ProgramFiles(x86)") else {
        app_setup_miss(run, "Edge", format_args!("no machine-wide Edge path"))?;
        return Ok(());
    };
    let program = PathBuf::from(program_files).join("Microsoft/Edge/Application/msedge.exe");
    let page = run.scratch.join("edge-fixture.html");
    let instruction = if run.operator_handoff {
        "<p>Edge checkpoint: select the textarea below, then leave input alone.</p>"
    } else {
        ""
    };
    fs::write(
        &page,
        format!(
            r#"<!doctype html><title>CK Desk Edge Fixture</title>{instruction}<textarea aria-label="{EDGE_FOCUS_MARKER}" autofocus>CK Desk scratch text</textarea>"#
        ),
    )?;
    let args = [
        format!(
            "--user-data-dir={}",
            run.scratch.join("edge-profile").display()
        ),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--disable-background-networking".into(),
        "--disable-background-mode".into(),
        "--force-renderer-accessibility".into(),
        page.to_string_lossy().into_owned(),
    ];
    app_state(run, probe, "Edge", &program, &args).await
}

fn registered_package_target(prefix: &str) -> Option<String> {
    let packages = cerebellum_windows::registered_packages().ok()?;
    let mut families = packages
        .into_iter()
        .filter_map(std::result::Result::ok)
        .filter(|entry| entry.family.starts_with(prefix));
    let package = families.next()?;
    if families.next().is_some() {
        return None;
    }
    let applications = cerebellum_windows::package_applications(&package.directory).ok()?;
    let [application] = applications.as_slice() else {
        return None;
    };
    let application = application.as_ref().ok()?;
    Some(
        identity::Principal::Packaged {
            family: package.family,
            application: application.id.clone(),
        }
        .to_string(),
    )
}

async fn fixture_rows(run: &mut Run, probe: &Probe) -> Result<()> {
    let mut child = Process::spawn(Command::new(env::current_exe()?).arg("--fixture"))?;
    let windows = owned_windows(&mut child, 2).await?;
    let a = windows
        .iter()
        .find(|window| window.title == fixture::FIRST)
        .ok_or("fixture window A absent")?
        .number;
    let b = windows
        .iter()
        .find(|window| window.title == fixture::SECOND)
        .ok_or("fixture window B absent")?
        .number;
    let Some(grant) = record_identity(run, FIXTURE, child.pid())? else {
        return Err("identity reader did not produce an exact fixture grant".into());
    };
    let target = &grant.bundle_identity;
    let read = {
        // The probe owns both windows. Accept only the process-only card for
        // this fixture while making the first read; later calls reuse it.
        let _permit = probe.route.allow_running_app(&grant)?;
        probe
            .call(
                run,
                "S.two",
                "computer.read_state",
                json!({"target":target,"role_filter":"Window"}),
                false,
            )
            .await?
    };
    let (az, bz) = fixture_root_element_ids(&read, fixture::FIRST, fixture::SECOND)?;
    let (observed_a, observed_b) = (
        probe.calls.windows_element_window(az),
        probe.calls.windows_element_window(bz),
    );
    let zoom = probe
        .call(
            run,
            "S.two",
            "computer.read_state",
            json!({"target":target,"zoom":az}),
            false,
        )
        .await?;
    run.row(
        "S.two",
        FIXTURE,
        observed_a == Some(a)
            && observed_b == Some(b)
            && fixture_zoom_matches(&zoom, az, fixture::FIRST),
        format_args!("expected_a={a} actual_a={observed_a:?} expected_b={b} actual_b={observed_b:?} zoom={az} outcome={}", zoom["outcome"]),
    )?;
    actions(run, probe, target, az, a).await?;
    let row = "E.blocking_foreground";
    let handoff_permitted = if run.front_by_keys {
        front_by_keys::fixture_in_front(run, row, &mut child, a, b).await?
    } else {
        !run.operator_handoff || handoff::operator(run, &mut child, a, b).await?
    };
    let front = Foreground::observe();
    if handoff_permitted && front.matches(a, child.pid()) {
        blocking_foreground_press(run, probe, &child, target, az, a).await?;
    } else {
        run.row(
            row,
            FIXTURE,
            false,
            format_args!("foreground setup required owned hwnd={a} pid={}; {}; no read or dispatch attempted; use --operator-handoff or {}", child.pid(), front.describe(), front_by_keys::FLAG),
        )?;
    }
    // One missed key press doesn't end the later rows: each asks again.
    let handoff_permitted = handoff_permitted || run.front_by_keys;

    let cover_binary = run.scratch.join("windows-desk-cover.exe");
    fs::copy(env::current_exe()?, &cover_binary)?;
    let mut cover = Process::spawn(Command::new(cover_binary).arg("--fixture-cover"))?;
    let covered = owned_windows(&mut cover, 1).await?;
    let covering = covered
        .first()
        .ok_or("cover fixture produced no owned HWND")?
        .number;
    let _ = record_identity(run, "Win32 cover fixture", cover.pid())?;
    if handoff_permitted {
        establish_cover_foreground(&mut child, a, &mut cover, covering).await?;
    }
    run.line(format_args!(concat!(
        "E.blocking SKIP commit={} app={} stock Win32 UIA Invoke returns before the held WM_COMMAND handler finishes, so this row cannot exercise the 4 s scoped dispatch deadline; unit tests: ",
        "accessibility::platform::scoped::tests::scoped_uia_deadline_returns_while_the_worker_is_still_blocked; ",
        "computer_capability::element_actions::tests::a_menu_dispatch_timeout_names_show_menu_and_is_not_safe_to_retry"
    ), COMMIT, FIXTURE))?;
    stale_actions(run, probe, &mut child, target, bz, a, b).await?;
    stall_recovery(run, probe, &mut child, target, a).await?;
    if run.front_by_keys {
        front_by_keys::cover_in_front(run, "C.covered", &mut child, a, &mut cover, covering)
            .await?;
    }
    let cover_owner = (covering, cover.pid());
    capture(
        run,
        probe,
        &mut child,
        target,
        a,
        cover_owner,
        handoff_permitted,
    )
    .await?;
    if handoff_permitted {
        fronting(run, probe, &grant, &mut child, a, &mut cover, covering).await?;
    } else {
        run.row(
            "F",
            FIXTURE,
            false,
            format_args!(
                "foreground handoff not confirmed; no native bracket attempted; {}",
                Foreground::observe().describe()
            ),
        )?;
    }
    child.minimize(a)?;
    let minimized = probe
        .call(
            run,
            "C.minimized",
            "computer.read_state",
            json!({"target":target,"include_image":true}),
            false,
        )
        .await?;
    let excluded =
        minimized["image"].is_null() && minimized["image_unavailable"]["reason"].is_string();
    run.row(
        "C.minimized",
        FIXTURE,
        excluded,
        format_args!("hwnd={a} reason={}", minimized["image_unavailable"]),
    )?;
    Ok(())
}

async fn actions(run: &mut Run, probe: &Probe, target: &str, az: &str, a: u32) -> Result<()> {
    let read = probe
        .call(
            run,
            "E setup",
            "computer.read_state",
            json!({"target":target,"zoom":az}),
            false,
        )
        .await?;
    for (row, label, action, expected, marker) in [
        (
            "E.invoke",
            "CK DESK INVOKE",
            "computer.press_element",
            "completed",
            Some("CK DESK INVOKED"),
        ),
        (
            "E.set_value",
            "CK DESK ORDINARY",
            "computer.write_text",
            "completed",
            Some("CK DESK REPLACEMENT"),
        ),
        (
            "E.password",
            "secure text field",
            "computer.write_text",
            "secure_field_refused",
            None,
        ),
    ] {
        let id = if row == "E.password" {
            password_element_id(&read)
        } else {
            element_id(&read, label)
        }
        .filter(|id| probe.calls.windows_element_window(id) == Some(a));
        let Some(id) = id else {
            run.row(
                row,
                FIXTURE,
                false,
                format_args!("control not uniquely identified by {label:?}; hwnd={a}"),
            )?;
            continue;
        };
        let args = if action == "computer.write_text" {
            json!({"element_id":id,"text":"CK DESK REPLACEMENT","write_mode":"replace_value"})
        } else {
            json!({"element_id":id})
        };
        let began = Instant::now();
        let reply = probe.call(run, row, action, args, false).await?;
        let elapsed_ms = began.elapsed().as_millis();
        let effect = if let Some(marker) = marker {
            let after = probe
                .call(
                    run,
                    row,
                    "computer.read_state",
                    json!({"target":target,"zoom":az}),
                    false,
                )
                .await?;
            Some(fixture_zoom_matches(&after, az, fixture::FIRST) && text(&after).contains(marker))
        } else {
            None
        };
        run.row(row, FIXTURE, reply["outcome"] == expected && (expected != "completed" || effect == Some(true)), format_args!("hwnd={a} element_id={id} outcome={} expected={expected} effect_on_exact_target={effect:?} elapsed_ms={elapsed_ms}", reply["outcome"]))?;
    }
    run.line(format_args!("E.provider_failed SKIP commit={COMMIT} app={FIXTURE} not reachable on stock Win32 controls; HRESULT mapping unit test: accessibility::tests::hresult_categories_keep_distinct_recovery_paths"))?;
    Ok(())
}

async fn blocking_foreground_press(
    run: &mut Run,
    probe: &Probe,
    child: &Process,
    target: &str,
    az: &str,
    a: u32,
) -> Result<()> {
    let row = "E.blocking_foreground";
    let read = probe
        .call(
            run,
            row,
            "computer.read_state",
            json!({"target":target,"zoom":az}),
            false,
        )
        .await?;
    let id = element_id(&read, "CK DESK BLOCK")
        .filter(|id| probe.calls.windows_element_window(id) == Some(a));
    let foreground_owner = || {
        let hwnd = foreground_window_number()?;
        Some((hwnd, window_owner(hwnd).ok()?))
    };
    let front_before = foreground_owner();
    let exact_fixture = || window_owner(a).is_ok_and(|(pid, _)| pid == child.pid());
    let verified = exact_fixture()
        && front_before.is_some_and(|(hwnd, (pid, _))| hwnd == a && pid == child.pid());
    let counts = child
        .count(a, fixture::BLOCK_POSTS)
        .zip(child.count(a, fixture::BLOCK_COMPLETED));
    let (Some(id), Some((posts_before, completed_before))) = (id.filter(|_| verified), counts)
    else {
        return run.row(
            row,
            FIXTURE,
            false,
            format_args!("hwnd={a} requires_foreground=true observed={front_before:?} element_id={id:?} fixture_counts={counts:?}; no action attempted"),
        ).map_err(Into::into);
    };
    let began = Instant::now();
    let reply = probe
        .call(
            run,
            row,
            "computer.press_element",
            json!({"element_id":id}),
            false,
        )
        .await?;
    let elapsed_ms = began.elapsed().as_millis();
    let front_after = foreground_owner();
    let same_placement = exact_fixture() && front_after == front_before;
    let posts = child
        .count(a, fixture::BLOCK_POSTS)
        .and_then(|after| after.checked_sub(posts_before));
    let effect = posts.is_some_and(|posts| posts != 0);
    let pass = same_placement && foreground_press_delivered(&reply, posts);
    run.row(row, FIXTURE, pass, format_args!("hwnd={a} element_id={id} foreground_before={front_before:?} foreground_after={front_after:?} outcome={} block_posts={posts:?} effect_on_exact_target={effect} counts_before=({posts_before},{completed_before}) elapsed_ms={elapsed_ms}", reply["outcome"]))?;
    Ok(())
}

async fn wait_for_fixture(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + timeout;
    loop {
        if ready() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn stall_recovery(
    run: &mut Run,
    probe: &Probe,
    child: &mut Process,
    target: &str,
    a: u32,
) -> Result<()> {
    const ROW: &str = "S.stall_recovery";
    let next = child
        .count(a, fixture::STALL_COMPLETED)
        .and_then(|count| count.checked_add(1))
        .ok_or("owned fixture did not publish its stall counter")?;
    child.send(a, fixture::STALL)?;
    let recovered = wait_for_fixture(Duration::from_secs(7), || {
        child.count(a, fixture::STALL_COMPLETED) == Some(next)
    })
    .await;
    if !recovered {
        run.row(
            ROW,
            FIXTURE,
            false,
            format_args!("hwnd={a} did not acknowledge completion of its 5000 ms stall"),
        )?;
        return Ok(());
    }
    let read = probe
        .call(
            run,
            ROW,
            "computer.read_state",
            json!({"target":target}),
            false,
        )
        .await?;
    let complete = stall_recovered(&read) && text(&read).contains("CK DESK RESUMED");
    run.row(
        ROW,
        FIXTURE,
        complete,
        format_args!(
            "hwnd={a} stalled_ui_thread_ms=5000 outcome={} unreadable_subtrees={}",
            read["outcome"], read["unreadable_subtrees"]
        ),
    )?;
    Ok(())
}

async fn stale_actions(
    run: &mut Run,
    probe: &Probe,
    child: &mut Process,
    target: &str,
    bz: &str,
    a: u32,
    b: u32,
) -> Result<()> {
    let window_set = |child: &mut Process, includes_b: bool| -> Result<bool> {
        let windows = child.windows()?;
        let expected_count = if includes_b { 2 } else { 1 };
        Ok(windows.len() == expected_count
            && windows.iter().any(|window| window.number == a)
            && windows.iter().any(|window| window.number == b) == includes_b)
    };
    for (row, close_window, label) in [
        ("E.stale", false, "CK DESK INVOKE"),
        ("E.window_closed", true, "CK DESK BLOCK"),
    ] {
        let read = probe
            .call(
                run,
                row,
                "computer.read_state",
                json!({"target":target,"zoom":bz}),
                false,
            )
            .await?;
        let id = element_id(&read, label).filter(|id| {
            fixture_zoom_matches(&read, bz, fixture::SECOND)
                && probe.calls.windows_element_window(id) == Some(b)
        });
        let both_owned = window_set(child, true)?;
        let Some(id) = id.filter(|_| both_owned) else {
            run.row(
                row,
                FIXTURE,
                false,
                format_args!("hwnd={b} no exact live reference from window B; no action attempted"),
            )?;
            continue;
        };
        let removed = if close_window {
            child.close(b)?;
            b
        } else {
            let Some(control) = child.invoke_control(b) else {
                run.row(
                    row,
                    FIXTURE,
                    false,
                    format_args!("hwnd={b} owned invoke control not found; no action attempted"),
                )?;
                continue;
            };
            child.destroy_invoke(b, control)?;
            control
        };
        let gone =
            wait_for_fixture(Duration::from_secs(2), || window_owner(removed).is_err()).await;
        if !gone || !window_set(child, !close_window)? {
            run.row(row, FIXTURE, false, format_args!("hwnd={b} removed_hwnd={removed} gone={gone} close_window={close_window}; required window set not proven, no action attempted"))?;
            continue;
        }
        let reply = probe
            .call(
                run,
                row,
                "computer.press_element",
                json!({"element_id":id}),
                false,
            )
            .await?;
        let after_matches = window_set(child, !close_window)?;
        let expected = if close_window {
            reply["outcome"] == "state_changed_by_person" && reply["reason"] == "window_changed"
        } else {
            reply["outcome"] == "stale_element"
        };
        run.row(row, FIXTURE, after_matches && expected, format_args!("hwnd={b} removed_hwnd={removed} close_window={close_window} expected_window_set_after={after_matches} exact_reply={reply}"))?;
    }
    Ok(())
}

pub(super) fn image_evidence(probe: &Probe, reply: &Value) -> Option<(u32, String)> {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let hwnd = probe
        .calls
        .windows_image_window(reply["image"]["image_id"].as_str()?)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(reply["image"]["data_b64"].as_str()?)
        .ok()?;
    Some((hwnd, format!("{:x}", Sha256::digest(bytes))))
}

async fn capture(
    run: &mut Run,
    probe: &Probe,
    child: &mut Process,
    target: &str,
    a: u32,
    (cover, cover_pid): (u32, u32),
    handoff_permitted: bool,
) -> Result<()> {
    let front = Foreground::observe();
    let covered = if handoff_permitted && front.matches(cover, cover_pid) {
        let stack = desktop_z_order()?;
        let bounds = |hwnd| window_state_facts(hwnd).ok().map(|facts| facts.bounds);
        let same_bounds = bounds(a).is_some_and(|target| bounds(cover) == Some(target));
        let above = stack
            .iter()
            .position(|&n| n == cover)
            .zip(stack.iter().position(|&n| n == a))
            .is_some_and(|(cover, target)| cover < target);
        if !same_bounds || !above {
            run.row("C.covered", FIXTURE, false, format_args!("cover geometry not established: target={a} cover={cover} same_bounds={same_bounds} above={above}; covered read not attempted"))?;
        }
        same_bounds && above
    } else {
        run.row("C.covered", FIXTURE, false, format_args!("foreground setup required owned cover={cover} pid={cover_pid}; {}; covered read not attempted", front.describe()))?;
        false
    };
    let request = json!({"target":target,"include_image":true});
    let before = probe
        .call(
            run,
            if covered {
                "C.covered"
            } else {
                "C.fresh baseline"
            },
            "computer.read_state",
            request.clone(),
            false,
        )
        .await?;
    let before = image_evidence(probe, &before);
    if covered {
        let foreground_unchanged = Foreground::observe().matches(cover, cover_pid);
        run.row("C.covered", FIXTURE, foreground_unchanged && before.as_ref().is_some_and(|(window, _)| *window == a), format_args!("covered=true target={a} cover={cover} foreground_unchanged={foreground_unchanged} image={before:?}"))?;
    }
    let began = Instant::now();
    let _ = cerebellum_windows::take_desk_capture_closes();
    child.send(a, fixture::CHANGE)?;
    tokio::time::sleep(Duration::from_millis(30)).await;
    let changed = probe
        .call(run, "C.fresh", "computer.read_state", request, false)
        .await?;
    let after = image_evidence(probe, &changed);
    let end_to_end_ms = began.elapsed().as_millis();
    let image_phase = run.image_phase;
    let fresh = before
        .as_ref()
        .zip(after.as_ref())
        .is_some_and(|((left, prior), (right, hash))| *left == a && *right == a && prior != hash);
    let marker_seen = text(&changed).contains("CK DESK CHANGED CONTENT");
    run.row(
        "C.fresh",
        FIXTURE,
        crate::setup::fresh_image_within_budget(fresh, marker_seen, image_phase),
        format_args!(
            "end_to_end_ms={end_to_end_ms} image_phase={image_phase:?} exact_changed_image={fresh} image_after={after:?} owned_content_change={marker_seen}"
        ),
    )?;
    let close = cerebellum_windows::take_desk_capture_closes();
    run.row(
        "C.teardown.session_close",
        FIXTURE,
        close
            .as_ref()
            .is_some_and(|close| close.hwnd == a && close.close_hresult.is_none()),
        format_args!("exact_hwnd={a} session_close={close:?}"),
    )?;
    run.line(format_args!("C.teardown.indicator UNVERIFIED commit={COMMIT} app={FIXTURE} exact_hwnd={a}; requires independent observation during capture and after close"))?;
    Ok(())
}

pub(super) async fn establish_cover_foreground(
    child: &mut Process,
    target: u32,
    cover: &mut Process,
    covering: u32,
) -> Result<bool> {
    let cover_is_foreground = || {
        window_owner(covering).is_ok_and(|(pid, _)| pid == cover.pid())
            && foreground_window_number() == Some(covering)
    };
    if cover_is_foreground() {
        return Ok(true);
    }
    if foreground_window_number() != Some(target) {
        return Ok(false);
    }
    child.request_cover_activation(target, cover, covering)?;
    let cover_pid = cover.pid();
    let end = Instant::now() + Duration::from_secs(1);
    loop {
        match foreground_window_number() {
            Some(hwnd) if hwnd == covering => {
                return Ok(window_owner(covering).is_ok_and(|(pid, _)| pid == cover_pid));
            }
            Some(hwnd) if hwnd == target && Instant::now() < end => {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            _ => return Ok(false),
        }
    }
}

pub(super) async fn wait_for_bracket_setup(cover: u32, cover_pid: u32) -> Option<u64> {
    let deadline = Instant::now() + BRACKET_SETUP_BOUND;
    loop {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let in_front = window_owner(cover).is_ok_and(|(pid, _)| pid == cover_pid)
            && foreground_window_number() == Some(cover);
        let idle_ms = last_input_tick().map(|last| u64::from(input_tick().wrapping_sub(last)));
        let delay = crate::setup::bracket_idle_delay(in_front, idle_ms)?;
        if delay.is_zero() {
            return idle_ms;
        }
        tokio::time::sleep(delay.min(remaining).min(Duration::from_millis(50))).await;
    }
}

async fn fronting(
    run: &mut Run,
    probe: &Probe,
    grant: &ProcessGrant,
    child: &mut Process,
    target: u32,
    cover: &mut Process,
    previous: u32,
) -> Result<()> {
    for (row, duration) in [
        ("F.route_close", 0),
        ("F.person", 120),
        ("F.coverage", 0),
        // The late restore can stop another bracket from starting while it still
        // owns foreground changes. Run the row that triggers it last.
        ("F.expiry", 650),
    ] {
        if !front_by_keys::cover_in_front(run, row, child, target, cover, previous).await? {
            run.row(
                row,
                FIXTURE,
                false,
                format_args!("foreground setup required owned cover={previous} pid={}; {}; native bracket not attempted", cover.pid(), Foreground::observe().describe()),
            )?;
            continue;
        }
        // Wait out recent input from the handoff while the cover is foreground.
        // The bracket still checks idle and input coverage for itself.
        let Some(idle_ms) =
            front_by_keys::bracket_setup(run, row, child, target, cover, previous).await?
        else {
            run.row(
                row,
                FIXTURE,
                false,
                format_args!("bracket setup required console idle and owned cover={previous} pid={} within {BRACKET_SETUP_BOUND:?}; {}; native bracket not attempted", cover.pid(), Foreground::observe().describe()),
            )?;
            continue;
        };
        let mut input = if row == "F.person" {
            Some(Process::spawn(
                Command::new(env::current_exe()?)
                    .arg("--independent-input")
                    .arg(target.to_string())
                    .arg(grant.pid.to_string()),
            )?)
        } else {
            None
        };
        let front = Foreground::observe();
        if !front.matches(previous, cover.pid()) {
            run.row(
                row,
                FIXTURE,
                false,
                format_args!(
                    "owned cover {previous} lost foreground before the native bracket; {}",
                    front.describe()
                ),
            )?;
            continue;
        }
        let during = Arc::new(OnceLock::new());
        let callback_sample = Arc::clone(&during);
        let bound_ms = 500;
        let (late_send, mut late_receive) = tokio::sync::mpsc::channel(1);
        let work = probe.calls.windows_native_front(
            grant.clone(),
            bound_ms,
            row == "F.coverage",
            (row == "F.expiry").then_some(late_send),
            move || {
                let _ = callback_sample.set(foreground_window_number());
                std::thread::sleep(Duration::from_millis(duration));
            },
        );
        let report = run.trace.scope(row, Box::pin(work)).await;
        let late_wait = Duration::from_millis(cerebellum::budgets::LATE_ACTIVATION_WATCH_MS);
        let late_deadline = tokio::time::Instant::now() + late_wait;
        let observed = during.get().copied();
        let after = foreground_window_number();
        let reported_late_cleanup =
            row == "F.expiry" && crate::setup::expiry_reported_for_late_cleanup(&report, bound_ms);
        let late_restore = if reported_late_cleanup {
            // Wait from the reply for the watcher's own result. The watch
            // itself budgets its retries from the original front request.
            tokio::time::timeout_at(late_deadline, late_receive.recv())
                .await
                .ok()
                .flatten()
        } else {
            None
        };
        let independent = match input.as_mut() {
            Some(child) => child
                .wait_for(Duration::from_secs(4))?
                .map(|status| status.success()),
            None => None,
        };
        let pass = observed == Some(Some(target))
            && match row {
                "F.person" => {
                    independent == Some(true)
                        && crate::setup::person_stopped_the_bracket(
                            &report,
                            (previous, target),
                            after,
                        )
                }
                "F.coverage" => {
                    report["input_coverage_unavailable"] == true
                        && report["restore"]
                            .as_str()
                            .is_some_and(|restore| restore.starts_with("SkippedPerson"))
                }
                "F.expiry" => {
                    reported_late_cleanup
                        && late_restore
                            .as_ref()
                            .is_some_and(crate::setup::late_restore_settled)
                }
                _ => report["restore"] == "Restored" && after == Some(previous),
            };
        let decision = match (pass, row) {
            (true, "F.person") => "stopped_for_the_person",
            (true, "F.coverage") => "skipped_coverage",
            (true, "F.expiry") => "handed_off_then_settled",
            (true, _) => "restored",
            _ => "not proven",
        };
        let during_detail = crate::setup::bracket_foreground_detail(observed);
        if row == "F.expiry" {
            run.line(format_args!(
                "  {row} expiry_reported_late_cleanup={reported_late_cleanup} late_watch_result_within_{}ms_of_reply={late_restore:?}",
                late_wait.as_millis()
            ))?;
        }
        run.row(row, FIXTURE, pass, format_args!("native view bracket (not advertised app-use fronting) decision={decision} before={previous} expected={target} during={during_detail} after={after:?} initial_console_idle_ms={idle_ms} bound_ms={bound_ms} person_simulated_by_independent_SendInput={independent:?} simulated_loss={} route_reply={report}", row == "F.coverage"))?;
        run.trace_lines()?;
        if row == "F.person" {
            way_back(run, target, previous).await?;
        }
    }
    Ok(())
}

/// Whether Windows lets this process give the front back after someone else's
/// key. It grants the right to the program that got the last input, and that is
/// no longer this one. Tried as it is first, then after a harmless key of our
/// own, both between this check's own windows. It decides no row.
async fn way_back(run: &mut Run, target: u32, previous: u32) -> Result<()> {
    let mut tries = Vec::new();
    for with_own_key in [false, true] {
        if foreground_window_number() != Some(target) {
            break;
        }
        if with_own_key {
            // The release of a key that no keyboard has.
            post_input(
                0,
                &[RawInputPost::VirtualKey {
                    key: 0xE8,
                    up: true,
                    extended: false,
                }],
            );
        }
        let accepted = set_foreground_window(previous);
        tokio::time::sleep(Duration::from_millis(200)).await;
        tries.push(format!(
            "own_key_first={with_own_key} accepted={accepted} back={}",
            foreground_window_number() == Some(previous)
        ));
    }
    run.line(format_args!(
        "  F.person way back after someone else's key: {tries:?}"
    ))?;
    Ok(())
}
