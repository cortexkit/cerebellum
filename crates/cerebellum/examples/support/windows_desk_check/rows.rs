use super::{
    fixture::{self, Process},
    *,
};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_windows::{desktop_window_numbers, desktop_z_order, window_state_facts};
use std::{
    process::Command,
    sync::atomic::{AtomicU32, Ordering},
};

const CLASSIC: &str = "Character Map";
const FIXTURE: &str = "Win32 fixture";
const EDGE_FOCUS_MARKER: &str = "CK DESK EDGE VIRTUAL";
const EDGE_FOCUS_BOUND: Duration = Duration::from_secs(2);

pub(super) async fn check(run: &mut Run) -> Result<()> {
    let probe = run.trace.observe("configure", Probe::new)?;
    run.trace_lines()?;
    launch(run, &probe).await?;
    if cfg!(test) {
        // The stack-budget test ends here: the rows below start real
        // applications on the desktop.
        return Ok(());
    }
    for (app, program, args) in [
        (
            "Character Map",
            system_program("System32/charmap.exe")?,
            Vec::new(),
        ),
        (
            "Explorer",
            system_program("explorer.exe")?,
            vec![format!("/separate,{}", run.scratch.display())],
        ),
        (
            "Settings (UWP)",
            system_program("ImmersiveControlPanel/SystemSettings.exe")?,
            Vec::new(),
        ),
    ] {
        app_state(run, &probe, app, &program, &args).await?;
    }
    edge(run, &probe).await?;
    match fixture_rows(run, &probe).await {
        Ok(()) => {}
        Err(error) => run.row(
            "S/E/C/F",
            FIXTURE,
            false,
            format_args!("fixture check could not continue: {error}"),
        )?,
    }
    withheld(run, &probe).await
}

fn system_program(relative: &str) -> Result<PathBuf> {
    Ok(cerebellum_windows::system_windows_directory()?.join(relative))
}

#[derive(Default)]
struct Launched(Option<launch_trace::Child>);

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

async fn launch(run: &mut Run, probe: &Probe) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(30);
    let target = loop {
        let listed = probe
            .call(
                run,
                "L discovery",
                "computer.list_apps",
                json!({"text_filter":CLASSIC}),
                false,
            )
            .await?;
        let found = listed["apps"].as_array().and_then(|apps| {
            apps.iter().find(|app| {
                app["running"] == false
                    && app["bundle_identity"]
                        .as_str()
                        .and_then(|id| id.parse::<identity::Principal>().ok())
                        .is_some_and(|id| {
                            matches!(id, identity::Principal::Signed { .. })
                                && id
                                    .executable()
                                    .is_some_and(|name| name.eq_ignore_ascii_case("charmap.exe"))
                        })
            })
        });
        if let Some(app) = found {
            break app["bundle_identity"].as_str().map(str::to_owned);
        }
        if Instant::now() >= until || listed["outcome"] != "completed" {
            break None;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    };
    if let Some(target) = target {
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
                        reply["outcome"] == "interrupted" || reply["code"] == "interrupted"
                    } else {
                        reply["outcome"] == "launch_failed"
                            && reply["detail"]["reason"] == "identity_indeterminate"
                    };
                run.row(row, CLASSIC, pass, format_args!("suspended_pid={pid} generation={creation:?} gone_before_probe_cleanup={gone} forced_negative_image_evidence={force_refusal} stop_at_suspension={stop} reply={reply}"))?;
            } else {
                run.row("L.a", CLASSIC, child.in_job == Some(false), format_args!("observed before ResumeThread: pid={pid} generation={creation:?} IsProcessInJob={:?}", child.in_job))?;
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
    } else {
        for row in ["L.a", "L.b", "L.c", "L.d"] {
            run.row(
                row,
                CLASSIC,
                false,
                format_args!(
                    "no stopped, signed Win32 Character Map entry from installed inventory"
                ),
            )?;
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
    let classified = evidence.as_ref().is_ok_and(|live| {
        live.session_writable
            || matches!(
                live.principal,
                identity::Principal::Signed { .. } | identity::Principal::Packaged { .. }
            )
    }) || matches!(evidence, Err(identity::IdentityError::SessionWritable));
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

async fn owned_windows(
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
            run.row(
                "S",
                app,
                false,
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
    let grant = record_identity(run, app, child.pid())?;
    let [window] = windows.as_slice() else {
        run.row("S", app, false, format_args!("no unique HWND from the process this probe spawned; owned_count={}; a shell/package handoff is not ownership", windows.len()))?;
        return Ok(());
    };
    let Some(grant) = grant else {
        run.row(
            "S",
            app,
            false,
            format_args!("one owned HWND but no identity grant for the spawned process"),
        )?;
        return Ok(());
    };
    let before_focus = if app == "Edge" {
        wait_for_edge_focus(&grant, window.number).await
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
    let (passed, detail) = app_state_readback(
        &reply,
        unchanged,
        (app == "Edge").then_some(|| {
            let after_focus = edge_focus(&grant, window.number, Instant::now() + EDGE_FOCUS_BOUND);
            (before_focus, after_focus)
        }),
    );
    run.row(
        "S",
        app,
        passed,
        format_args!(
            "exact_owned_hwnd={} pid={} {detail}",
            window.number, grant.pid
        ),
    )?;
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

type FocusWitness = Option<(bool, Option<u32>)>;

fn app_state_readback(
    reply: &Value,
    unchanged: bool,
    edge_focus: Option<impl FnOnce() -> (FocusWitness, FocusWitness)>,
) -> (bool, String) {
    let outcome = reply["outcome"].as_str().unwrap_or("unreported");
    if outcome != "completed" {
        let reason = reply["detail"]["reason"].as_str().unwrap_or("unreported");
        return (
            false,
            format!("read_state refused: outcome={outcome} reason={reason}"),
        );
    }
    let has_window = text(reply).contains("AXWindow");
    let focus = edge_focus.map(|read_focus| read_focus());
    let virtual_focus = focus.map(|(before, after)| {
        before == Some((true, None))
            && after == before
            && element_id(reply, EDGE_FOCUS_MARKER)
                .is_some_and(|id| reply["focused_element_id"] == id)
    });
    (
        has_window && virtual_focus.unwrap_or(true) && unchanged,
        format!("ax_window_in_state_text={has_window} foreground_unchanged={unchanged} virtual_focus_marker_selected={virtual_focus:?} independent_uia_focus_(marker,native_hwnd)_before_after={focus:?} focused_id={}", reply["focused_element_id"]),
    )
}

async fn wait_for_edge_focus(grant: &ProcessGrant, hwnd: u32) -> FocusWitness {
    // Wait for the owned Edge window to have focus on the scratch page's
    // autofocus textarea. Observe readiness without activating the window.
    let deadline = Instant::now() + EDGE_FOCUS_BOUND;
    loop {
        let witness = edge_focus(grant, hwnd, deadline);
        if witness == Some((true, None)) || Instant::now() >= deadline {
            return witness;
        }
        tokio::time::sleep_until(
            (Instant::now() + Duration::from_millis(40))
                .min(deadline)
                .into(),
        )
        .await;
    }
}

fn edge_focus(grant: &ProcessGrant, hwnd: u32, deadline: Instant) -> FocusWitness {
    if Instant::now() >= deadline || foreground_window_number() != Some(hwnd) {
        return None;
    }
    let generation = grant.process_generation_evidence.parse().ok()?;
    let pid = grant.pid;
    cerebellum_windows::with_scoped_uia(pid, generation, deadline, move |uia| {
        if foreground_window_number() != Some(hwnd) {
            return Ok::<_, cerebellum_windows::AccessibilityReadFailure>(None);
        }
        let Some(focus) = uia.focused()? else {
            return Ok(None);
        };
        if uia.pid(&focus)? != pid || foreground_window_number() != Some(hwnd) {
            return Ok(None);
        }
        Ok(Some((
            uia.name(&focus)? == EDGE_FOCUS_MARKER,
            uia.native_window(&focus)?,
        )))
    })
    .ok()
    .flatten()
}

async fn edge(run: &mut Run, probe: &Probe) -> Result<()> {
    let Some(program_files) = env::var_os("ProgramFiles(x86)") else {
        run.row(
            "S",
            "Edge",
            false,
            format_args!("no machine-wide Edge path"),
        )?;
        return Ok(());
    };
    let program = PathBuf::from(program_files).join("Microsoft/Edge/Application/msedge.exe");
    let page = run.scratch.join("edge-fixture.html");
    fs::write(
        &page,
        format!(
            r#"<!doctype html><title>CK Desk Edge Fixture</title><textarea aria-label="{EDGE_FOCUS_MARKER}" autofocus>CK Desk scratch text</textarea>"#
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

fn text(reply: &Value) -> &str {
    reply["state_text"].as_str().unwrap_or_default()
}

fn element_id<'a>(reply: &'a Value, needle: &str) -> Option<&'a str> {
    let mut ids = text(reply)
        .lines()
        .filter(|line| line.contains(needle))
        .filter_map(|line| line.split_whitespace().next());
    let first = ids.next()?;
    ids.next().is_none().then_some(first)
}

fn fixture_root_element_ids(reply: &Value) -> Result<(&str, &str)> {
    let outcome = reply["outcome"].as_str().unwrap_or("unreported");
    if outcome != "completed" {
        let reason = reply["detail"]["reason"].as_str().unwrap_or("unreported");
        return Err(format!(
            "fixture S.two read_state did not complete: outcome={outcome} reason={reason}"
        )
        .into());
    }
    let a =
        element_id(reply, fixture::FIRST).ok_or("fixture window A was not identified in state")?;
    let b =
        element_id(reply, fixture::SECOND).ok_or("fixture window B was not identified in state")?;
    Ok((a, b))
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
    let read = probe
        .call(
            run,
            "S.two",
            "computer.read_state",
            json!({"target":target}),
            false,
        )
        .await?;
    let (az, bz) = fixture_root_element_ids(&read)?;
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
        zoom["outcome"] == "completed"
            && observed_a == Some(a)
            && observed_b == Some(b)
            && text(&zoom).contains(fixture::FIRST)
            && !text(&zoom).contains(fixture::SECOND),
        format_args!("expected_a={a} actual_a={observed_a:?} expected_b={b} actual_b={observed_b:?} zoom={az}"),
    )?;
    let second = probe
        .call(
            run,
            "E.stale setup",
            "computer.read_state",
            json!({"target":target,"zoom":bz}),
            false,
        )
        .await?;
    actions(run, probe, &mut child, target, az, a, b, &second).await?;

    child.send(a, fixture::STALL)?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let partial = probe
        .call(
            run,
            "S.partial",
            "computer.read_state",
            json!({"target":target}),
            false,
        )
        .await?;
    run.row(
        "S.partial",
        FIXTURE,
        partial["outcome"] == "completed"
            && partial["unreadable_subtrees"].as_u64().unwrap_or(0) > 0,
        format_args!(
            "stalled_ui_thread_ms=5000 unreadable_subtrees={}",
            partial["unreadable_subtrees"]
        ),
    )?;
    tokio::time::sleep(Duration::from_secs(5)).await;

    let cover_binary = run.scratch.join("windows-desk-cover.exe");
    fs::copy(env::current_exe()?, &cover_binary)?;
    let mut cover = Process::spawn(Command::new(cover_binary).arg("--fixture-cover"))?;
    let covered = owned_windows(&mut cover, 1).await?;
    let covering = covered
        .first()
        .ok_or("cover fixture produced no owned HWND")?
        .number;
    let _ = record_identity(run, "Win32 cover fixture", cover.pid())?;
    if cover
        .windows()?
        .iter()
        .any(|window| window.number == covering)
    {
        cerebellum_windows::set_foreground_window(covering);
    }
    capture(run, probe, &mut child, target, a, covering).await?;
    fronting(run, probe, &grant, a, (covering, cover.pid())).await?;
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

#[allow(clippy::too_many_arguments)]
async fn actions(
    run: &mut Run,
    probe: &Probe,
    child: &mut Process,
    target: &str,
    az: &str,
    a: u32,
    b: u32,
    second: &Value,
) -> Result<()> {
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
            "AXSecureTextField",
            "computer.write_text",
            "secure_field_refused",
            None,
        ),
        (
            "E.blocking",
            "CK DESK BLOCK",
            "computer.press_element",
            "dispatch_outcome_unknown",
            None,
        ),
    ] {
        let Some(id) = element_id(&read, label) else {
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
            text(&after).contains(marker) && !text(&after).contains(fixture::SECOND)
        } else {
            true
        };
        let bounded = row != "E.blocking" || elapsed_ms < 5000;
        run.row(row, FIXTURE, reply["outcome"] == expected && effect && bounded, format_args!("hwnd={a} element_id={id} outcome={} expected={expected} effect_on_exact_target={effect} elapsed_ms={elapsed_ms}", reply["outcome"]))?;
    }
    run.row(
        "E.provider_failed",
        FIXTURE,
        false,
        format_args!("stock Win32 proxy does not supply a controlled provider HRESULT failure"),
    )?;
    child.close(b)?;
    let end = Instant::now() + Duration::from_secs(2);
    while window_owner(b).is_ok_and(|(pid, _)| pid == child.pid()) && Instant::now() < end {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let gone = !window_owner(b).is_ok_and(|(pid, _)| pid == child.pid());
    if let Some(id) = element_id(second, "CK DESK INVOKE") {
        let stale = probe
            .call(
                run,
                "E.stale",
                "computer.press_element",
                json!({"element_id":id}),
                false,
            )
            .await?;
        run.row(
            "E.stale",
            FIXTURE,
            gone && stale["outcome"] == "stale_element",
            format_args!("closed_hwnd={b} gone={gone} exact_reply={stale}"),
        )?;
    } else {
        run.row(
            "E.stale",
            FIXTURE,
            false,
            format_args!("closed_hwnd={b} no retained element from window B"),
        )?;
    }
    Ok(())
}

fn image_evidence(probe: &Probe, reply: &Value) -> Option<(u32, String)> {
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
    cover: u32,
) -> Result<()> {
    let front = foreground_window_number();
    let stack = desktop_z_order()?;
    let bounds = |hwnd| window_state_facts(hwnd).ok().map(|facts| facts.bounds);
    let covered = bounds(a).is_some_and(|target| bounds(cover) == Some(target))
        && stack
            .iter()
            .position(|&n| n == cover)
            .zip(stack.iter().position(|&n| n == a))
            .is_some_and(|(cover, target)| cover < target);
    let request = json!({"target":target,"include_image":true});
    let before = probe
        .call(
            run,
            "C.covered",
            "computer.read_state",
            request.clone(),
            false,
        )
        .await?;
    let before = image_evidence(probe, &before);
    run.row("C.covered", FIXTURE, covered && before.as_ref().is_some_and(|(window, _)| *window == a) && front == foreground_window_number(), format_args!("covered={covered} target={a} cover={cover} foreground_before={front:?} image={before:?}"))?;
    let began = Instant::now();
    let _ = cerebellum_windows::take_desk_capture_closes();
    child.send(a, fixture::CHANGE)?;
    tokio::time::sleep(Duration::from_millis(30)).await;
    let changed = probe
        .call(run, "C.fresh", "computer.read_state", request, false)
        .await?;
    let after = image_evidence(probe, &changed);
    let elapsed_ms = began.elapsed().as_millis();
    let fresh = before
        .as_ref()
        .zip(after.as_ref())
        .is_some_and(|((left, prior), (right, hash))| *left == a && *right == a && prior != hash);
    run.row(
        "C.fresh",
        FIXTURE,
        fresh
            && elapsed_ms <= u128::from(cerebellum::budgets::CAPTURE_IMAGE_MS)
            && text(&changed).contains("CK DESK CHANGED CONTENT"),
        format_args!(
            "elapsed_ms={elapsed_ms} image_after={after:?} owned_content_change={}",
            text(&changed).contains("CK DESK CHANGED CONTENT")
        ),
    )?;
    let close = cerebellum_windows::take_desk_capture_closes();
    run.row("C.teardown", FIXTURE, close.as_ref().is_some_and(|close| close.hwnd == a && close.close_hresult.is_none() && close.border_required_before_close == Some(false)), format_args!("exact_hwnd={a} session_close={close:?}; a present/unknown border setting still needs an independent after-close observation"))?;
    Ok(())
}

async fn fronting(
    run: &mut Run,
    probe: &Probe,
    grant: &ProcessGrant,
    target: u32,
    (previous, previous_pid): (u32, u32),
) -> Result<()> {
    for (row, duration) in [
        ("F.route_close", 0),
        ("F.expiry", 650),
        ("F.person", 120),
        ("F.coverage", 0),
    ] {
        if !window_owner(previous).is_ok_and(|(pid, _)| pid == previous_pid) {
            run.row(
                row,
                FIXTURE,
                false,
                format_args!("previous={previous} is no longer owned by the cover fixture"),
            )?;
            continue;
        }
        if foreground_window_number() == Some(target) {
            // Both HWNDs are ours; reestablish the control between arms that
            // intentionally leave the fixture in front.
            cerebellum_windows::set_foreground_window(previous);
        }
        if foreground_window_number() != Some(previous) {
            run.row(
                row,
                FIXTURE,
                false,
                format_args!("previous={previous} not foreground; would affect an unowned window"),
            )?;
            continue;
        }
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
        let front = Arc::new(AtomicU32::new(0));
        let during = Arc::clone(&front);
        let bound_ms = 500;
        let report = probe
            .calls
            .windows_native_front(grant.clone(), bound_ms, row == "F.coverage", move || {
                during.store(foreground_window_number().unwrap_or(0), Ordering::Release);
                std::thread::sleep(Duration::from_millis(duration));
            })
            .await;
        let observed = front.load(Ordering::Acquire);
        let after = foreground_window_number();
        let independent = match input.as_mut() {
            Some(child) => child
                .wait_for(Duration::from_secs(4))?
                .map(|status| status.success()),
            None => None,
        };
        let pass = observed == target
            && match row {
                "F.person" => {
                    independent == Some(true)
                        && report["input_coverage_unavailable"] == false
                        && report["person_input_during_fronting"] == true
                        && report["restore"]
                            .as_str()
                            .is_some_and(|restore| restore.starts_with("SkippedPerson"))
                }
                "F.coverage" => {
                    report["input_coverage_unavailable"] == true
                        && report["restore"]
                            .as_str()
                            .is_some_and(|restore| restore.starts_with("SkippedPerson"))
                }
                "F.expiry" => {
                    report["stop"] == "Some(BoundExceeded)"
                        && after == Some(previous)
                        && report["interval_ms"]
                            .as_u64()
                            .is_some_and(|ms| ms <= bound_ms)
                }
                _ => report["restore"] == "Restored" && after == Some(previous),
            };
        let decision = match (pass, row) {
            (true, "F.person") => "skipped_person",
            (true, "F.coverage") => "skipped_coverage",
            (true, _) => "restored",
            _ => "not proven",
        };
        run.row(row, FIXTURE, pass, format_args!("native view bracket (not advertised app-use fronting) decision={decision} before={previous} expected={target} during={observed} after={after:?} bound_ms={bound_ms} person_simulated_by_independent_SendInput={independent:?} simulated_loss={} route_reply={report}", row == "F.coverage"))?;
    }
    Ok(())
}

async fn withheld(run: &mut Run, probe: &Probe) -> Result<()> {
    for (row, name) in [
        ("I", "computer.type"),
        ("I", "computer.keys"),
        ("T", "computer.takeover_move"),
        ("T", "computer.takeover_click"),
        ("T", "computer.takeover_drag"),
        ("T", "computer.takeover_scroll"),
    ] {
        let reply = probe.call(run, row, name, json!({}), false).await?;
        run.row(
            row,
            "Windows native advertisement",
            reply["code"] == cerebellum::CapabilityWithheld::NotAdmitted.reason_code(),
            format_args!("capability={name} exact_probe_reply={reply}"),
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_desk_owned_read_reports_refusal_without_checking_focus() {
        let refusal = json!({
            "outcome": "consent_unavailable",
            "detail": {"reason": "app_identity_unreadable"},
        });
        let (passed, detail) = app_state_readback(
            &refusal,
            true,
            Some(|| panic!("a refused read must not check UIA focus")),
        );
        assert!(!passed);
        assert_eq!(
            detail,
            "read_state refused: outcome=consent_unavailable reason=app_identity_unreadable"
        );
    }

    #[test]
    fn windows_desk_owned_read_requires_the_virtual_focus_witness_and_reply_to_agree() {
        let completed = json!({
            "outcome": "completed",
            "state_text": format!("el_window AXWindow\n  el_marker AXTextArea {EDGE_FOCUS_MARKER}"),
            "focused_element_id": "el_marker",
        });
        let virtual_marker = Some((true, None));
        let matching_focus = || (virtual_marker, virtual_marker);
        assert!(app_state_readback(&completed, true, Some(matching_focus)).0);
        assert!(!app_state_readback(&completed, false, Some(matching_focus)).0);
        assert!(!app_state_readback(&completed, true, Some(|| (None, virtual_marker))).0);
        assert!(!app_state_readback(&completed, true, Some(|| (virtual_marker, None))).0);
        assert!(
            !app_state_readback(
                &completed,
                true,
                Some(|| (Some((true, Some(99))), virtual_marker))
            )
            .0
        );

        let mut wrong_id = completed.clone();
        wrong_id["focused_element_id"] = json!("el_window");
        assert!(!app_state_readback(&wrong_id, true, Some(matching_focus)).0);

        let mut no_window = completed;
        no_window["state_text"] = json!(format!("el_marker AXTextArea {EDGE_FOCUS_MARKER}"));
        assert!(!app_state_readback(&no_window, true, Some(matching_focus)).0);
    }

    #[test]
    fn windows_desk_fixture_reports_state_refusal_before_parsing_windows() {
        let refusal = json!({
            "outcome": "consent_unavailable",
            "detail": {"reason": "app_identity_unreadable"},
        });
        assert_eq!(
            fixture_root_element_ids(&refusal).unwrap_err().to_string(),
            "fixture S.two read_state did not complete: outcome=consent_unavailable reason=app_identity_unreadable"
        );

        let completed = json!({"outcome": "completed", "state_text": ""});
        assert_eq!(
            fixture_root_element_ids(&completed)
                .unwrap_err()
                .to_string(),
            "fixture window A was not identified in state"
        );
    }
}
