use super::{fixture::attended::Window, handoff::Foreground, Duration, Instant, Result, Run};
use crate::input_cues::{Cue, MANUAL};
use cerebellum_computer::platform::windows::attended_person_input::{AttendedWatch, Transitions};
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
    run.line(format_args!("raw_input manual keyboard={} mouse={} private_matches={} read_errors={} mean_us={:.3} max_us={:.3} mean_within_10us={within_budget}",
        read.keys, read.mouse, read.tagged, read.errors, read.mean_us, read.max_us))?;
    run.failures += usize::from(!within_budget || read.tagged != 0);

    let (swallowed, raw_seen, errors) =
        watch.measure_swallowed_key(hwnd, pid, || window.show(Cue::Space))?;
    run.line(format_args!("raw_input swallowed_key hook_swallowed={swallowed} raw_key_down_seen={raw_seen} read_errors={errors}"))?;
    run.failures += usize::from(!swallowed || errors != 0);

    let first = echo(&watch, window, None)?.ok_or("owned fixture heartbeat was not observed")?;
    let before = watch.transitions();
    window.show(Cue::Lock)?;
    let lock_notified = wait(|| {
        let after = watch.transitions();
        Ok(after.locks > before.locks && after.unlocks > before.unlocks)
    })?;
    let after_lock = watch.transitions();
    let recovered = echo(&watch, window, Some(Cue::LockReturn))?;
    let restarted = recovered.is_some_and(|at| at > first);
    transition_row(run, "lock_unlock", before, after_lock, restarted)?;
    run.failures += usize::from(!lock_notified || !restarted);

    let before = watch.transitions();
    window.show(Cue::Uac)?;
    let saw_secure_desktop =
        wait(|| Ok(!cerebellum_windows::input_desktop_name().is_ok_and(|name| name == "Default")))?;
    run.line(format_args!(
        "raw_input uac secure_desktop_seen={saw_secure_desktop}"
    ))?;
    let desktop_notified =
        wait(|| Ok(watch.transitions().desktop_switches > before.desktop_switches))?;
    let after_uac = echo(&watch, window, Some(Cue::UacReturn))?;
    let restarted = after_uac
        .zip(recovered)
        .is_some_and(|(after, before)| after > before);
    transition_row(run, "uac", before, watch.transitions(), restarted)?;
    run.failures += usize::from(!saw_secure_desktop || !desktop_notified || !restarted);
    Ok(())
}

fn wait(mut ready: impl FnMut() -> Result<bool>) -> Result<bool> {
    let end = Instant::now() + HANDOFF;
    while Instant::now() < end {
        if ready()? {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(false)
}

fn echo(
    watch: &AttendedWatch,
    window: &mut Window,
    mut return_cue: Option<Cue>,
) -> Result<Option<Instant>> {
    let (hwnd, pid) = (window.number, window.pid());
    let needs_click = return_cue.is_some();
    if !wait(|| {
        if !cerebellum_windows::input_desktop_name().is_ok_and(|name| name == "Default") {
            return Ok(false);
        }
        // Arm the return click only after the desktop is back. A click before
        // the lock or secure prompt cannot confirm that coverage recovered.
        if let Some(cue) = return_cue.take() {
            window.show(cue)?;
        }
        Ok(Foreground::observe().matches(hwnd, pid) && (!needs_click || window.clicked()?))
    })? {
        if !needs_click || return_cue.is_some() {
            return Err("owned fixture did not return to the Default foreground".into());
        }
        return Ok(None);
    }
    Ok(watch.echo_in_fixture(hwnd, pid))
}

fn transition_row(
    run: &mut Run,
    label: &str,
    before: Transitions,
    after: Transitions,
    restarted: bool,
) -> Result<()> {
    run.line(format_args!("raw_input {label} desktop_switches={} wts_locks={} wts_unlocks={} coverage_restarted={restarted}",
        after.desktop_switches - before.desktop_switches, after.locks - before.locks, after.unlocks - before.unlocks))?;
    Ok(())
}
