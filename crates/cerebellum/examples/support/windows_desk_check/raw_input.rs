use super::{fixture, handoff::Foreground, Duration, Instant, Result, Run};
use cerebellum_computer::platform::windows::attended_person_input::{AttendedWatch, Transitions};
use std::{env, process::Command, thread};

const MANUAL: Duration = Duration::from_secs(12);
const HANDOFF: Duration = Duration::from_secs(90);

pub(super) fn run(run: &mut Run) -> Result<()> {
    let mut child = fixture::Process::spawn(Command::new(env::current_exe()?).arg("--fixture"))?;
    let deadline = Instant::now() + HANDOFF;
    let hwnd = loop {
        if let Some(window) = child
            .windows()?
            .into_iter()
            .find(|window| window.title == fixture::FIRST)
        {
            break window.number;
        }
        if Instant::now() >= deadline {
            return Err("owned input fixture did not open".into());
        }
        thread::sleep(Duration::from_millis(25));
    };
    let pid = child.pid();
    let watch = AttendedWatch::start()
        .ok_or("Raw Input, desktop switch or WTS registration unavailable")?;
    run.line(format_args!("raw_input setup=ready; enable Parallels pointer sync, then focus the owned CK Desk Fixture A window"))?;
    if !wait(|| Foreground::observe().matches(hwnd, pid)) {
        return Err("owned input fixture did not become foreground".into());
    }
    run.line(format_args!("raw_input manual: type scratch text and move the mouse for {} seconds; do not run any input generator", MANUAL.as_secs()))?;
    let read = watch.measure_manual_input(MANUAL);
    let measured = read.keys > 0 && read.mouse > 0 && read.errors == 0;
    let within_budget = measured && read.mean_us <= 10.0;
    run.line(format_args!("raw_input manual keyboard={} mouse={} private_matches={} read_errors={} mean_us={:.3} max_us={:.3} mean_within_10us={within_budget}",
        read.keys, read.mouse, read.tagged, read.errors, read.mean_us, read.max_us))?;
    run.failures += usize::from(!within_budget || read.tagged != 0);

    let (swallowed, raw_seen, errors) = watch.measure_swallowed_key(hwnd, pid, || {
        run.line(format_args!("raw_input swallowed key: tap Space once in the owned fixture, then leave all keys alone"))
    })?;
    run.line(format_args!("raw_input swallowed_key hook_swallowed={swallowed} raw_key_down_seen={raw_seen} read_errors={errors}"))?;
    run.failures += usize::from(!swallowed || errors != 0);

    let first = echo(&watch, hwnd, pid)?;
    let before = watch.transitions();
    run.line(format_args!(
        "raw_input lock: lock and unlock the console, then focus the owned fixture again"
    ))?;
    let lock_notified = wait(|| {
        let after = watch.transitions();
        after.locks > before.locks && after.unlocks > before.unlocks
    });
    let after_lock = watch.transitions();
    let recovered = echo(&watch, hwnd, pid);
    let restarted = recovered.as_ref().is_ok_and(|at| *at > first);
    transition_row(run, "lock_unlock", before, after_lock, restarted)?;
    run.failures += usize::from(!lock_notified || !restarted);

    let before = watch.transitions();
    run.line(format_args!("raw_input UAC: manually open a secure-desktop UAC prompt, cancel it without approving elevation, then focus the owned fixture again"))?;
    let saw_secure_desktop =
        wait(|| !cerebellum_windows::input_desktop_name().is_ok_and(|name| name == "Default"));
    run.line(format_args!(
        "raw_input uac secure_desktop_seen={saw_secure_desktop}"
    ))?;
    let desktop_notified = wait(|| watch.transitions().desktop_switches > before.desktop_switches);
    let after_uac = echo(&watch, hwnd, pid);
    let restarted = after_uac
        .as_ref()
        .ok()
        .zip(recovered.as_ref().ok())
        .is_some_and(|(after, before)| after > before);
    transition_row(run, "uac", before, watch.transitions(), restarted)?;
    run.failures += usize::from(!saw_secure_desktop || !desktop_notified || !restarted);
    Ok(())
}

fn wait(mut ready: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + HANDOFF;
    while Instant::now() < end {
        if ready() {
            return true;
        }
        thread::sleep(Duration::from_millis(25));
    }
    false
}

fn echo(watch: &AttendedWatch, hwnd: u32, pid: u32) -> Result<Instant> {
    if !wait(|| {
        cerebellum_windows::input_desktop_name().is_ok_and(|name| name == "Default")
            && Foreground::observe().matches(hwnd, pid)
    }) {
        return Err("owned fixture did not return to the Default foreground".into());
    }
    watch
        .echo_in_fixture(hwnd, pid)
        .ok_or_else(|| "owned fixture heartbeat was not observed".into())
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
