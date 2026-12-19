//! The `--packaged-apps` phase: packaged-app checks that need a
//! medium-integrity process on a desktop with UAC turned on. GitHub's hosted
//! Windows runners run as an administrator with UAC off, so no process there
//! has such a token, and these checks run here instead.
//!
//! The phase needs no person. Close Settings and Calculator before the run.
//! It first checks that open_app refuses a closed packaged app with the
//! packaged-app remedy. Then it opens Settings and Calculator itself, runs
//! the package check on each, reads the app and presses one control that is
//! safe to press, and closes the app it opened. Calculator lives in
//! WindowsApps, which a standard user's programs may not be allowed to read,
//! so either a verified package or the package_files_unreadable refusal
//! passes; with the refusal, the agent must get the same reason. An app
//! that was already running before the probe started is not read, pressed
//! or closed.
//!
//! Each check writes one result line of outcomes, counts and refusal codes.
//! No window text, element names or titles go to the log. The package
//! check's step trace is written only for a failed or refused check, without
//! the details that can carry titles or program names.

use super::*;
use crate::readback::{element_count, first_element_named, text};
use cerebellum_computer::platform::windows::identity::{packaged::PackageRefusal, IdentityError};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_windows::process::{current_process_creation_time, retain_process_for_termination};
use cerebellum_windows::{ProcessStartTime, RetainedProcessHandle};

/// The remedy open_app gives for a packaged app, which it can't open.
const PACKAGED_REMEDY: &str = "Browser and Computer Use can't open packaged Windows apps such as Calculator. Ask the person to open it, then try again.";

/// How long open_app may report a partial installed list. The list is
/// complete only once every Start-menu program has been verified in the
/// background, which takes a while with many programs installed.
const INSTALLED_LIST_BOUND: Duration = Duration::from_secs(90);
/// How long a newly opened app may take to pass or settle the package check.
const PACKAGE_CHECK_BOUND: Duration = Duration::from_secs(45);
/// How long a verified app may take to show an attributed window.
const WINDOW_BOUND: Duration = Duration::from_secs(20);
/// How long a verified app may take to show the control to press.
const CONTROL_BOUND: Duration = Duration::from_secs(10);

/// Trace details that can carry Start-menu titles or program names.
const WITHHELD: &[&str] = &["title=", "target_filename=", "image_basename="];
/// The most distinct trace lines one check writes.
const MAX_TRACE_LINES: usize = 400;

struct Packaged {
    name: &'static str,
    family: &'static str,
    aumid: &'static str,
    /// Controls that are safe to press, by accessible name; the first one
    /// the read shows is pressed.
    press: &'static [&'static str],
}

const CALCULATOR: Packaged = Packaged {
    name: "Calculator",
    family: "Microsoft.WindowsCalculator_8wekyb3d8bbwe",
    aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
    press: &["One"],
};

const SETTINGS: Packaged = Packaged {
    name: "Settings",
    family: "windows.immersivecontrolpanel_cw5n1h2txyewy",
    aumid: "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
    press: &["System", "Home"],
};

pub(super) async fn check(run: &mut Run) -> Result<()> {
    let probe = run.trace.observe("configure", Probe::new)?;
    run.trace_lines()?;
    let registered = cerebellum_windows::registered_packages()?
        .into_iter()
        .flatten()
        .map(|package| package.family)
        .collect::<Vec<_>>();
    let is_registered = |app: &Packaged| {
        registered
            .iter()
            .any(|family| family.eq_ignore_ascii_case(app.family))
    };
    // Before either app is opened, so open_app finds it closed.
    let closed = if is_registered(&CALCULATOR) {
        &CALCULATOR
    } else {
        &SETTINGS
    };
    open_app_refusal(run, &probe, closed).await?;
    for (app, unreadable_allowed) in [(&SETTINGS, false), (&CALCULATOR, true)] {
        if is_registered(app) {
            opened_here(run, &probe, app, unreadable_allowed).await?;
        } else {
            run.row(
                "P",
                app.name,
                false,
                format_args!("setup miss: the package is not registered to the console user"),
            )?;
        }
    }
    Ok(())
}

/// The package check's step trace across one check's attempts, each
/// distinct step and detail once with how often it was seen.
#[derive(Default)]
struct TraceLines {
    lines: Vec<(String, usize)>,
    more: usize,
    withheld: usize,
    dropped: usize,
}

impl TraceLines {
    fn absorb(&mut self, run: &Run) {
        let (dropped, events) = run.trace.drain();
        self.dropped += dropped;
        for event in &events {
            if WITHHELD.iter().any(|word| event.detail().contains(word)) {
                self.withheld += 1;
                continue;
            }
            let line = format!("{}: {}", event.step(), event.detail());
            let seen = self.lines.iter().position(|(seen, _)| *seen == line);
            if let Some(index) = seen {
                self.lines[index].1 += 1;
            } else if self.lines.len() < MAX_TRACE_LINES {
                self.lines.push((line, 1));
            } else {
                self.more += 1;
            }
        }
    }

    fn write(self, run: &mut Run, heading: &str) -> io::Result<()> {
        run.line(format_args!(
            "  package trace: {heading} ({} distinct, {} more not shown, {} withheld, {} dropped by the buffer)",
            self.lines.len(),
            self.more,
            self.withheld,
            self.dropped
        ))?;
        for (line, count) in &self.lines {
            run.line(format_args!("    {count}x {line}"))?;
        }
        Ok(())
    }
}

/// Serve one call and return its reply with the number of cards it raised.
async fn served(run: &mut Run, probe: &Probe, name: &'static str, args: Value) -> (Value, usize) {
    let reply = Box::pin(probe.reply(run, name, args, false)).await;
    let cards = std::mem::take(&mut *probe.route.cards().lock().unwrap()).len();
    (reply, cards)
}

fn reason(reply: &Value) -> &str {
    reply["reason"]
        .as_str()
        .or_else(|| reply["detail"]["reason"].as_str())
        .unwrap_or("none")
}

/// The refusal code of a failed package check, without the claimed name.
fn code(error: &IdentityError) -> String {
    match error {
        IdentityError::Package { refusal, .. } => refusal.reason().to_owned(),
        other => format!("{other:?}"),
    }
}

/// open_app on a closed packaged app gets the packaged-app refusal, once the
/// installed list is complete, and asks no question.
async fn open_app_refusal(run: &mut Run, probe: &Probe, app: &Packaged) -> Result<()> {
    let until = Instant::now() + INSTALLED_LIST_BOUND;
    let mut trace = TraceLines::default();
    let mut attempts = 0;
    let mut cards = 0;
    let reply = loop {
        attempts += 1;
        let (reply, raised) =
            served(run, probe, "computer.open_app", json!({"target":app.name})).await;
        trace.absorb(run);
        cards += raised;
        if reply["installed_list"] == "complete" || Instant::now() >= until {
            break reply;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let remedy_matches = reply["remedy"] == PACKAGED_REMEDY;
    let pass = reply["installed_list"] == "complete"
        && reply["outcome"] == "no_installed_app_named"
        && remedy_matches
        && cards == 0;
    run.row(
        "P.open_app",
        app.name,
        pass,
        format_args!(
            "outcome={} installed_list={} remedy_matches={remedy_matches} cards={cards} attempts={attempts}",
            reply["outcome"], reply["installed_list"]
        ),
    )?;
    if !pass {
        trace.write(run, "open_app")?;
    }
    Ok(())
}

/// What the package check settled on for the app this phase opened.
enum Checked {
    Verified {
        grant: ProcessGrant,
        kind: i32,
    },
    /// Windows denied a read of the package's files.
    FilesUnreadable,
    Failed(String),
}

/// Open the app, check that this probe started its process, run the package
/// check, then read and press it or check the agent's refusal, and close it.
async fn opened_here(
    run: &mut Run,
    probe: &Probe,
    app: &Packaged,
    unreadable_allowed: bool,
) -> Result<()> {
    let ProcessStartTime::Started(probe_started) = current_process_creation_time() else {
        return Err("could not read the probe's own start time".into());
    };
    let pid = match cerebellum_windows::activate_application(app.aumid) {
        Ok(pid) => pid,
        Err(error) => {
            run.row(
                "P",
                app.name,
                false,
                format_args!("setup miss: activation failed: {:?}", error.kind()),
            )?;
            return Ok(());
        }
    };
    // Windows hands an already running app's process back instead of
    // starting one, so only a process created after the probe started is
    // one this probe opened.
    let process = retain_process_for_termination(pid).ok();
    let started = process.as_ref().map(RetainedProcessHandle::creation_time);
    let Some(process) = process.filter(
        |_| matches!(started, Some(ProcessStartTime::Started(start)) if start > probe_started),
    ) else {
        run.row(
            "P",
            app.name,
            false,
            format_args!("setup miss: the app was running before the probe started or its start time is unreadable ({started:?}); close it and run again"),
        )?;
        return Ok(());
    };

    let mut trace = TraceLines::default();
    let (checked, attempts) = package_check(run, app, pid, unreadable_allowed, &mut trace);
    let (pass, detail, show_trace) = match checked {
        Checked::Verified { grant, kind } => {
            let (pass, detail) = read_and_press(run, probe, app, grant, &mut trace).await;
            (
                pass,
                format!("package=verified signature_kind={kind} {detail}"),
                !pass,
            )
        }
        Checked::FilesUnreadable => {
            // The agent gets the same refusal, with its reason, and nothing
            // is read.
            let (read, cards) = served(
                run,
                probe,
                "computer.read_state",
                json!({"target":format!("win-package:{}", app.aumid)}),
            )
            .await;
            trace.absorb(run);
            let pass = read["outcome"] == "consent_unavailable"
                && reason(&read) == PackageRefusal::FilesUnreadable.reason();
            (
                pass,
                format!(
                    "package=refused reason={} agent_read={} agent_reason={} cards={cards}",
                    PackageRefusal::FilesUnreadable.reason(),
                    read["outcome"],
                    reason(&read)
                ),
                true,
            )
        }
        Checked::Failed(error) => (false, format!("package=unsettled last_error={error}"), true),
    };
    let closed =
        process.terminate().is_ok() && process.wait_for_exit_signal(2000).ok() == Some(true);
    run.row(
        "P",
        app.name,
        pass,
        format_args!("{detail} package_check_attempts={attempts} closed_opened_app={closed}"),
    )?;
    if show_trace {
        trace.write(run, app.name)?;
    }
    Ok(())
}

/// Retry the package check until it verifies the app or, when allowed,
/// settles on this app's files-unreadable refusal.
fn package_check(
    run: &mut Run,
    app: &Packaged,
    pid: u32,
    unreadable_allowed: bool,
    trace: &mut TraceLines,
) -> (Checked, usize) {
    let until = Instant::now() + PACKAGE_CHECK_BOUND;
    let claimed = format!("win-package:{}", app.aumid);
    let prefix = format!("win-package:{}!", app.family);
    let mut attempts = 0;
    loop {
        attempts += 1;
        let result = run.trace.observe("package_check", || {
            identity::live_identity(pid, Instant::now() + identity::IDENTITY_BOUND)
        });
        trace.absorb(run);
        let error = match result {
            Ok(live) => {
                let checked = match &live.package {
                    Some(package)
                        if live.principal.to_string().starts_with(&prefix)
                            && matches!(package.signature_kind, 3 | 4)
                            && !package.publisher.is_empty() =>
                    {
                        Checked::Verified {
                            grant: live.grant(pid),
                            kind: package.signature_kind,
                        }
                    }
                    Some(package) => Checked::Failed(format!(
                        "verified_as_another_package_or_signer signature_kind={}",
                        package.signature_kind
                    )),
                    None => Checked::Failed("read_as_a_classic_program".into()),
                };
                return (checked, attempts);
            }
            Err(IdentityError::Package {
                refusal: PackageRefusal::FilesUnreadable,
                claimed: Some(principal),
            }) if unreadable_allowed && principal.to_string() == claimed => {
                return (Checked::FilesUnreadable, attempts);
            }
            Err(error) => code(&error),
        };
        if Instant::now() >= until {
            return (Checked::Failed(error), attempts);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// The verified app shows an attributed window, a read finds one of its
/// safe controls, and pressing it completes.
async fn read_and_press(
    run: &mut Run,
    probe: &Probe,
    app: &Packaged,
    grant: ProcessGrant,
    trace: &mut TraceLines,
) -> (bool, String) {
    let windows = attributed_windows(grant.pid).await;
    let target = grant.bundle_identity;
    let until = Instant::now() + CONTROL_BOUND;
    let mut cards = 0;
    // Settings and Calculator draw their controls a moment after the window.
    let (read, control) = loop {
        let (read, raised) =
            served(run, probe, "computer.read_state", json!({"target":target})).await;
        trace.absorb(run);
        cards += raised;
        let control = app
            .press
            .iter()
            .find_map(|name| first_element_named(&read, name))
            .map(str::to_owned);
        if read["outcome"] != "completed" || control.is_some() || Instant::now() >= until {
            break (read, control);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let pressed = match &control {
        Some(id) => {
            let (reply, raised) = served(
                run,
                probe,
                "computer.press_element",
                json!({"element_id":id}),
            )
            .await;
            trace.absorb(run);
            cards += raised;
            reply["outcome"].clone()
        }
        None => Value::Null,
    };
    let pass = windows.is_some_and(|count| count > 0)
        && read["outcome"] == "completed"
        && pressed == "completed";
    (
        pass,
        format!(
            "attributed_windows={windows:?} read={} read_reason={} state_text_bytes={} elements={} control_found={} press={pressed} cards={cards}",
            read["outcome"],
            reason(&read),
            text(&read).len(),
            element_count(&read),
            control.is_some()
        ),
    )
}

/// How many windows the identity inventory attributes to the verified
/// process: for these apps, the ApplicationFrameHost frame around their
/// CoreWindow. None when no inventory attributed any within the bound.
async fn attributed_windows(pid: u32) -> Option<usize> {
    let until = Instant::now() + WINDOW_BOUND;
    loop {
        let inventory = identity::identity_inventory(Instant::now() + identity::IDENTITY_BOUND);
        if let Some(app) = inventory
            .ok()
            .and_then(|inventory| inventory.apps.into_iter().find(|app| app.pid == pid))
        {
            return Some(app.window_count);
        }
        if Instant::now() >= until {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
