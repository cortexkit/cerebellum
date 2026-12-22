use super::{fixture::attended::Window, handoff::Foreground, Duration, Instant, Result, Run};
use crate::input_cues::{
    classify, poll, recover, return_step, Admission, Checkpoint, Confirmation, Cue, Desktop,
    Readings, Refusals, MANUAL,
};
use cerebellum_computer::platform::windows::attended_person_input::{
    preflight, AttendedWatch, Preflight,
};
use std::thread;

const HANDOFF: Duration = Duration::from_secs(90);
const RESULT_DISPLAY: Duration = Duration::from_secs(12);

pub(super) fn run(run: &mut Run) -> Result<()> {
    let mut window = Window::open(HANDOFF)?;
    let result = measure(run, &mut window);
    let cue = if result.is_ok() && run.failures == 0 {
        Cue::Done
    } else {
        Cue::Failed
    };
    let displayed = window.show(cue);
    if displayed.is_ok() || window.show(Cue::UiFailed).is_ok() {
        // Keep the result readable after the input watch has dropped. Closing
        // the frame or clicking the result dismisses it without a focus change.
        let end = Instant::now() + RESULT_DISPLAY;
        while Instant::now() < end && !window.closed() {
            if window.clicked().unwrap_or(false) {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
    displayed?;
    result
}

fn measure(run: &mut Run, window: &mut Window) -> Result<()> {
    let (hwnd, pid) = (window.number, window.pid());
    let watch = AttendedWatch::start()
        .ok_or("Raw Input, desktop switch or WTS registration unavailable")?;
    run.line(format_args!("raw_input setup=ready"))?;
    if !wait(|| Ok(Foreground::observe().matches(hwnd, pid) && window.clicked()?))? {
        return Err("the operator did not click the owned Input test window to start".into());
    }
    window.show(Cue::Manual)?;
    let read = watch.measure_manual_input(MANUAL);
    let measured = read.keys > 0 && read.mouse > 0 && read.errors == 0;
    let within_budget = measured && read.mean_us <= 10.0;
    run.line(format_args!("raw_input manual keyboard={} mouse={} private_matches={} read_errors={} mean_us={:.3} p50_us={:.3} p95_us={:.3} max_us={:.3} mean_within_10us={within_budget}",
        read.keys, read.mouse, read.tagged, read.errors, read.mean_us, read.p50_us, read.p95_us, read.max_us))?;
    run.failures += usize::from(!within_budget || read.tagged != 0);

    let (swallowed, raw_seen, errors) =
        watch.measure_swallowed_key(hwnd, pid, || window.show(Cue::Space))?;
    run.line(format_args!("raw_input swallowed_key hook_swallowed={swallowed} raw_key_down_seen={raw_seen} read_errors={errors}"))?;
    run.failures += usize::from(!swallowed || errors != 0);

    let first = echo(&watch, window, None)?.ok_or("owned fixture heartbeat was not observed")?;
    let recovered = checkpoint(run, &watch, window, Checkpoint::Lock, Some(first))?;
    checkpoint(run, &watch, window, Checkpoint::Admin, recovered)?;
    Ok(())
}

fn checkpoint(
    run: &mut Run,
    watch: &AttendedWatch,
    window: &mut Window,
    checkpoint: Checkpoint,
    previous_echo: Option<Instant>,
) -> Result<Option<Instant>> {
    let (cue, label) = match checkpoint {
        Checkpoint::Lock => (Cue::Lock, "lock_unlock"),
        Checkpoint::Admin => (Cue::Uac, "uac"),
    };
    let before = watch.transitions();
    window.show(cue)?;
    let mut refusals = Refusals::default();
    let mut readings = Readings::default();
    let confirmation = wait_for(|| {
        // A lock is outstanding once its WTS notification arrived and its
        // unlock notification has not.
        let now = watch.transitions();
        let locked = now.locks - before.locks > now.unlocks - before.unlocks;
        // Bracket admission with desktop reads. Unreadable or mismatched
        // readings cannot confirm which kind of desktop hosted the refusal.
        let before_desktop = readings.desktop(locked, cerebellum_windows::input_desktop_name());
        let preflight = preflight();
        let admission = match preflight {
            Preflight::UnsafeDesktop => Admission::UnsafeDesktop,
            Preflight::Elevated => Admission::Elevated,
            Preflight::Allowed | Preflight::Changed | Preflight::UnreadableForeground => {
                Admission::Unconfirmed
            }
        };
        let after_desktop = readings.desktop(locked, cerebellum_windows::input_desktop_name());
        readings.count(
            locked,
            before_desktop,
            preflight_name(preflight),
            after_desktop,
        );
        if preflight == Preflight::UnreadableForeground {
            readings.foreground_fault(foreground_fault);
        }
        refusals.observe(before_desktop, admission, after_desktop);
        let after = watch.transitions();
        Ok(refusals.confirm(
            checkpoint,
            after.desktop_switches > before.desktop_switches,
            after.locks > before.locks && after.unlocks > before.unlocks,
        ))
    })?;
    let recovered = recover(confirmation, |cue| echo(watch, window, Some(cue)));
    let restarted = recovered.as_ref().is_ok_and(|at| {
        at.zip(previous_echo)
            .is_some_and(|(after, before)| after > before)
    });
    let evidence = confirmation.map_or("unconfirmed", Confirmation::tag);
    let after = watch.transitions();
    run.line(format_args!(
        "raw_input {label} evidence={evidence} unsafe_desktop_refusal={} elevated_default_refusal={} desktop_switches={} wts_locks={} wts_unlocks={} coverage_restarted={restarted} {}",
        refusals.unsafe_desktop, refusals.elevated_default, after.desktop_switches - before.desktop_switches,
        after.locks - before.locks, after.unlocks - before.unlocks, readings.summary(),
    ))?;
    if confirmation.is_none() {
        return Err(
            format!("raw_input {label}: refusal evidence not confirmed before timeout").into(),
        );
    }
    run.failures += usize::from(!restarted);
    recovered
}

fn desktop() -> Desktop {
    classify(&cerebellum_windows::input_desktop_name())
}

fn preflight_name(preflight: Preflight) -> &'static str {
    match preflight {
        Preflight::UnsafeDesktop => "UnsafeDesktop",
        Preflight::UnreadableForeground => "UnreadableForeground",
        Preflight::Elevated => "Elevated",
        Preflight::Changed => "Changed",
        Preflight::Allowed => "Allowed",
    }
}

/// Repeat the first steps preflight takes to bind the foreground window and
/// name the one that failed. Opening the owner process uses the same access
/// as preflight, so a refusal from Windows shows here as its error kind.
fn foreground_fault() -> String {
    let Some(number) = cerebellum_windows::foreground_window_number() else {
        return "NoForeground".into();
    };
    let Ok(route) = cerebellum_windows::window_routing_facts(number) else {
        return "RouteUnreadable".into();
    };
    match cerebellum_windows::retain_image_process(route.pid) {
        Ok(_) => "Opened".into(),
        Err(error) => format!("{error:?}"),
    }
}

fn wait(mut ready: impl FnMut() -> Result<bool>) -> Result<bool> {
    Ok(wait_for(|| Ok(ready()?.then_some(())))?.is_some())
}

fn wait_for<T>(step: impl FnMut() -> Result<Option<T>>) -> Result<Option<T>> {
    let end = Instant::now() + HANDOFF;
    poll(
        || Instant::now() < end,
        step,
        || {
            thread::sleep(Duration::from_millis(25));
        },
    )
}

fn echo(
    watch: &AttendedWatch,
    window: &mut Window,
    mut return_cue: Option<Cue>,
) -> Result<Option<Instant>> {
    let (hwnd, pid) = (window.number, window.pid());
    let needs_click = return_cue.is_some();
    if !wait(|| {
        let current = desktop();
        let owned_foreground = || Foreground::observe().matches(hwnd, pid);
        if !needs_click {
            return Ok(current == Desktop::Default && owned_foreground());
        }
        return_step(
            &mut return_cue,
            current,
            window,
            |window, cue| Ok(window.show(cue)?),
            |window| Ok(owned_foreground() && window.clicked()? && owned_foreground()),
        )
    })? {
        if !needs_click || return_cue.is_some() {
            return Err("owned fixture did not return to the Default foreground".into());
        }
        return Ok(None);
    }
    Ok(watch.echo_in_fixture(hwnd, pid))
}
