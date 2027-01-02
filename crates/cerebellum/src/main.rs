//! ck-cerebellum binary entry point.
//!
//! The library (`lib.rs`) owns all module logic; this file is the thin OS entry
//! point that delegates to [`cerebellum::run_entry`] on the tokio runtime.

use cerebellum_core::must_finish::{self, MustFinishCounter};
use std::time::Duration;

// After the daemon connection ends, give blocking work time to clean up without
// letting a stalled task keep the module's process-lifetime lock indefinitely.
const RUNTIME_SHUTDOWN_LIMIT: Duration = Duration::from_secs(15);

// A released macOS module that can't send Apple Events refuses every draft,
// email and Photoshop export, so refuse to build one. Tests, desk checks and CI
// builds that carry the test features use the dev profile, which keeps debug
// assertions on. The release profile turns them off, and nothing here builds
// this binary with both the release profile and the test features.
#[cfg(all(target_os = "macos", not(debug_assertions)))]
const _: () = assert!(
    cerebellum_macos::apple_mail::MODULE_CAN_SEND,
    "an optimised macOS build of ck-cerebellum must be able to send Apple Mail events; build it without cerebellum-macos/test-support"
);

/// What this binary was built from, bound at compile time by `build.rs`.
///
/// Answered before anything else so it works on a binary that cannot start:
/// staging asks the bytes it is about to publish what they are, and a binary
/// that must first connect to a daemon could not answer during staging.
fn print_version() {
    let version = format!(
        "ck-cerebellum {} ({}) tree={}",
        env!("CARGO_PKG_VERSION"),
        env!("CEREBELLUM_BUILD_REV"),
        env!("CEREBELLUM_BUILD_TREE")
    );
    cortexkit_cli_output::outln!("{version}");
}

/// Print the top-level usage to stdout and exit 0.
///
/// Runs before anything else (no daemon connection), so it works on a binary
/// that cannot start: the person reading the usage may have no connection file.
fn print_usage() {
    let usage = concat!(
        "ck-cerebellum: browser and desktop control for Fonsos and their workers. The CortexKit daemon starts it, not people.\n",
        "Usage: ck-cerebellum --subc <connection-file> [options]\n",
        "  --subc <connection-file>  Use the daemon connection file (required to run).\n",
        "  --version                 Print the version and exit.\n",
        "  --manifest                Print the module manifest as JSON and exit.\n",
        "  --causes                  Print the list of what can go wrong, for translators, as JSON and exit.\n",
        "  doctor ...                Check the browser setup without starting the module; see 'ck-cerebellum doctor --help'.\n",
        "  --agent-cursor            Run the helper that draws the Fonso's cursor (started by the module itself).\n",
        "  --help, -h                Print this usage and exit."
    );
    cortexkit_cli_output::outln!("{usage}");
}

/// Refuse an unknown command-line option by name and point at `--help`.
///
/// Usage errors go to stderr and exit non-zero; stdout stays reserved for the
/// one-shot answers above.
fn refuse_unknown(option: &std::ffi::OsStr) -> std::process::ExitCode {
    let option = option.to_string_lossy();
    cortexkit_cli_output::errln!("unknown option \"{option}\"");
    cortexkit_cli_output::errln!("See 'ck-cerebellum --help' for usage.");
    std::process::ExitCode::from(2)
}

/// Unlike help or a version line, the JSON must reach its reader in full.
fn write_json(text: &str) -> std::process::ExitCode {
    if let Err(error) = cortexkit_cli_output::write_all(text.as_bytes()) {
        cortexkit_cli_output::errln!("ck-cerebellum: could not write JSON: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

fn main() -> Result<std::process::ExitCode, cerebellum::ModuleError> {
    // First, so that a DLL planted beside this program is never loaded.
    #[cfg(windows)]
    cerebellum_windows::search_dlls_in_system32_only()
        .map_err(|error| cerebellum::ModuleError::Message(format!("limit DLL search: {error}")))?;
    #[cfg(windows)]
    subc_os::windows_acl::restrict_current_process().map_err(|error| {
        cerebellum::ModuleError::Message(format!("restrict current process: {error}"))
    })?;
    #[cfg(windows)]
    cerebellum_windows::leave_image_query_to_the_person().map_err(|error| {
        cerebellum::ModuleError::Message(format!("leave the image query to the person: {error}"))
    })?;
    #[cfg(windows)]
    subc_os::protect_current_thread().map_err(|error| {
        cerebellum::ModuleError::Message(format!("protect current thread: {error}"))
    })?;
    {
        // One-shot top-level `--help`/`-h` runs before the subcommand
        // dispatch. A `doctor` invocation is left alone, so the doctor runner
        // owns `doctor --help`. `--subc` consumes the next argument as its
        // connection file, whatever it looks like. Any other unknown flag is
        // refused by name instead of falling through to the misleading
        // "--subc is required" error.
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        #[cfg(target_os = "macos")]
        if let Some(exit) = cerebellum::preflight_entry(&args)
            .or_else(|| cerebellum::screen_request_entry(&args))
            .or_else(|| cerebellum::keyboard_layout_entry(&args))
        {
            return Ok(exit);
        }
        let routed_to_doctor = args.first().is_some_and(|arg| arg == "doctor");
        if !routed_to_doctor {
            if args.iter().any(|arg| arg == "--help" || arg == "-h") {
                print_usage();
                return Ok(std::process::ExitCode::SUCCESS);
            }
            let mut skip_value = false;
            for arg in &args {
                if skip_value {
                    skip_value = false;
                    continue;
                }
                if arg == "--subc" {
                    skip_value = true;
                    continue;
                }
                if arg.to_str().is_some_and(|text| text.starts_with("--subc=")) {
                    continue;
                }
                if arg == "--version"
                    || arg == "--manifest"
                    || arg == "--causes"
                    || arg == "--agent-cursor"
                {
                    continue;
                }
                if arg.to_str().is_some_and(|text| text.starts_with('-')) {
                    return Ok(refuse_unknown(arg));
                }
            }
        }
    }
    #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().is_some_and(|arg| arg == "doctor") {
            return Ok(cerebellum::doctor::run(&args.collect::<Vec<_>>()));
        }
    }
    if std::env::args().skip(1).any(|arg| arg == "--version") {
        print_version();
        return Ok(std::process::ExitCode::SUCCESS);
    }
    if std::env::args().skip(1).any(|arg| arg == "--manifest") {
        let manifest = cerebellum::manifest_for_inspection();
        return Ok(write_json(&format!("{manifest}\n")));
    }
    if std::env::args().skip(1).any(|arg| arg == "--causes") {
        // printed_causes() already includes the final newline in causes-cerebellum.json.
        return Ok(write_json(&cerebellum::printed_causes()));
    }
    if std::env::args().skip(1).any(|arg| arg == "--agent-cursor") {
        agent_cursor();
        return Ok(std::process::ExitCode::SUCCESS);
    }
    // Pin the decision in the same subc-os instance the SDK will use to take
    // the channel inside the runtime. Deployment relies on the supervisor
    // supplying the pipe name and PID at launch: Windows checks the pipe server
    // against that PID, not whether an arbitrary launcher is the supervisor.
    #[cfg(windows)]
    let _ = subc_os::supervised();
    #[cfg(windows)]
    cerebellum_windows::set_process_per_monitor_v2();
    #[cfg(windows)]
    cerebellum_windows::keep_component_system_open().map_err(|error| {
        cerebellum::ModuleError::Message(format!("keep the component system open: {error}"))
    })?;
    let mut runtime = tokio::runtime::Builder::new_multi_thread();
    #[cfg(windows)]
    runtime.on_thread_start(|| {
        subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
    });
    // The program mostly waits, and long work runs on blocking threads. One
    // worker for each core would only cost memory on a large computer.
    let workers = std::thread::available_parallelism().map_or(2, |cores| cores.get().clamp(2, 4));
    let runtime = runtime
        .worker_threads(workers)
        .enable_all()
        .build()
        .expect("the module runtime can be constructed");
    let result = runtime.block_on(cerebellum::run_entry());
    finish_shutdown(runtime, RUNTIME_SHUTDOWN_LIMIT, &must_finish::PROCESS);
    result.map(|()| std::process::ExitCode::SUCCESS)
}

fn finish_shutdown(runtime: tokio::runtime::Runtime, limit: Duration, work: &MustFinishCounter) {
    runtime.shutdown_timeout(limit);
    work.close_and_wait();
}

#[cfg(test)]
#[path = "main/shutdown_tests.rs"]
mod shutdown_tests;

#[cfg(not(target_os = "macos"))]
fn agent_cursor() {}

#[cfg(target_os = "macos")]
fn agent_cursor() {
    use cerebellum_computer::cursor::{
        accents, pill_colour, CursorKind, CursorLine, PreviewFallback, PreviewGate, MAX_CURSOR_LINE,
    };
    use std::io::{BufRead, Read};
    // The module renders avatars at one size and the helper draws exactly that
    // size; a mismatch would silently drop every avatar.
    const _: () = assert!(
        cerebellum_computer::cursor::AVATAR_SIZE as usize == cerebellum_macos::AVATAR_PIXELS
    );
    let read = |sender: cerebellum_macos::OverlaySender| {
        use cerebellum_computer::pointer_query::{
            answer_prepare_request, answer_request, PrepareRequest, Request, QUERY_TIMEOUT,
        };
        // The barred cursor launch maps only its private reply pipe to fd 4.
        let Ok(mut replies) = std::fs::OpenOptions::new().write(true).open("/dev/fd/4") else {
            return;
        };
        let input = std::io::stdin();
        let mut input = input.lock();
        // Decides which preview lines are drawn: none from an older
        // generation, no frame or motion for a preview that is hidden or has
        // idled out, and no frame ever restarting a preview's idle clock.
        let mut gate = PreviewGate::default();
        // The module's chosen motion, passed through as it is.
        let timing =
            |motion: cerebellum_computer::cursor::PictureMotion| cerebellum_macos::PictureTiming {
                entry: motion.style == cerebellum_computer::cursor::MotionStyle::Entry,
                duration_ms: motion.duration_ms,
                reduce_motion: motion.reduce_motion,
            };
        loop {
            let mut line = Vec::new();
            if !matches!(
                input
                    .by_ref()
                    .take((MAX_CURSOR_LINE + 1) as u64)
                    .read_until(b'\n', &mut line),
                Ok(1..)
            ) || line.len() > MAX_CURSOR_LINE
            {
                break;
            }
            if let Ok(prepare) = serde_json::from_slice::<PrepareRequest>(&line) {
                if !answer_prepare_request(
                    prepare,
                    || {
                        let (reply, ready) = std::sync::mpsc::sync_channel(1);
                        sender
                            .try_send(cerebellum_macos::OverlayMessage::Ready { reply })
                            .ok()?;
                        Some(ready)
                    },
                    &mut replies,
                ) {
                    break;
                }
                continue;
            }
            if let Ok(query) = serde_json::from_slice::<Request>(&line) {
                if !answer_request(
                    query,
                    |point| {
                        let (reply, answer) = std::sync::mpsc::sync_channel(1);
                        sender
                            .try_send(cerebellum_macos::OverlayMessage::PointerWindow {
                                point,
                                reply,
                            })
                            .ok()?;
                        answer.recv_timeout(QUERY_TIMEOUT).ok()
                    },
                    &mut replies,
                ) {
                    break;
                }
                continue;
            }
            let Ok(line) = serde_json::from_slice::<CursorLine>(&line) else {
                continue;
            };
            if !line.valid() || !gate.admit(&line, std::time::Instant::now()) {
                continue;
            }
            let message = match line {
                // A hide is waited for rather than dropped on a full queue: a
                // lost picture is cosmetic, but a lost hide leaves a finished
                // agent's badge on screen until it idles out. Only this reader
                // thread waits; the main thread keeps draining the queue.
                CursorLine::Hide(hide) => {
                    if sender
                        .send(cerebellum_macos::OverlayMessage::Hide { agent: hide.agent })
                        .is_err()
                    {
                        break;
                    }
                    continue;
                }
                // Dropped on a full queue, as a picture is. That loses nothing
                // lasting: each report carries the element's total offset since
                // the badge's latest event, not a step, so the next report
                // puts the badge in the right place anyway.
                CursorLine::Follow(follow) => cerebellum_macos::OverlayMessage::Follow {
                    agent: follow.agent,
                    serial: follow.serial,
                    offset: follow.offset,
                    window: follow.window,
                },
                CursorLine::Picture(event) => {
                    // The agent's colours come from its avatar; until that
                    // colour is known they are the neutral ones. The pill
                    // under the white label text is darkened as far as the
                    // text needs to stay readable.
                    let colours = accents(event.avatar_tint);
                    let pair = |accent: [f64; 3]| cerebellum_macos::OverlayColours {
                        accent,
                        pill: pill_colour(accent),
                    };
                    cerebellum_macos::OverlayMessage::Show(Box::new(
                        cerebellum_macos::OverlayEvent {
                            accent: cerebellum_macos::OverlayAccent {
                                light: pair(colours.light),
                                dark: pair(colours.dark),
                            },
                            accent_known: event.avatar_tint.is_some(),
                            agent: event.agent,
                            initial: event.initial,
                            to: event.to,
                            target: event.target,
                            window: event.window,
                            resting: event.resting,
                            label: event.label,
                            gesture: match event.kind {
                                CursorKind::Press => cerebellum_macos::OverlayGesture::Press,
                                CursorKind::Write | CursorKind::Type | CursorKind::Keys => {
                                    cerebellum_macos::OverlayGesture::Type
                                }
                                CursorKind::Reading => cerebellum_macos::OverlayGesture::Read,
                            },
                            serial: event.serial,
                            avatar_rgba: event.avatar_rgba,
                            avatar_update: event.avatar_update,
                            motion: timing(event.motion),
                        },
                    ))
                }
                // Waited for rather than dropped, as a hide is: a lost preview
                // line leaves the agent with no preview, and so no badge, until
                // it moves to another window.
                CursorLine::Preview(preview) => {
                    let message = cerebellum_macos::OverlayMessage::Preview(Box::new(
                        cerebellum_macos::OverlayPreview {
                            agent: preview.preview_agent,
                            generation: preview.preview_generation,
                            slot: preview.preview_slot,
                            window: preview.preview_window,
                            app: preview.preview_app,
                            aspect: preview.preview_aspect,
                            label: preview.preview_label,
                            fallback: preview.preview_fallback.map(|fallback| match fallback {
                                PreviewFallback::Minimized => {
                                    cerebellum_macos::PreviewFallback::Minimized
                                }
                                PreviewFallback::CaptureRefused => {
                                    cerebellum_macos::PreviewFallback::CaptureRefused
                                }
                            }),
                            icon_path: preview.preview_icon_path,
                        },
                    ));
                    if sender.send(message).is_err() {
                        break;
                    }
                    continue;
                }
                // Dropped on a full queue, as a picture is: the next frame
                // shows the window anyway.
                CursorLine::Frame(frame) => {
                    let Some(jpeg) = frame.jpeg() else {
                        continue;
                    };
                    cerebellum_macos::OverlayMessage::Frame(Box::new(
                        cerebellum_macos::OverlayFrame {
                            agent: frame.frame_agent,
                            generation: frame.frame_generation,
                            window: frame.frame_window,
                            size: [frame.frame_w, frame.frame_h],
                            jpeg,
                        },
                    ))
                }
                CursorLine::PreviewMotion(motion) => {
                    cerebellum_macos::OverlayMessage::PreviewMotion(Box::new(
                        cerebellum_macos::OverlayPreviewMotion {
                            agent: motion.pmotion_agent,
                            generation: motion.pmotion_generation,
                            window: motion.pmotion_window,
                            press: motion.pmotion_kind == CursorKind::Press,
                            to: motion.pmotion_to,
                            motion: timing(motion.pmotion_motion),
                        },
                    ))
                }
            };
            let _ = sender.try_send(message);
        }
    };
    cerebellum_macos::run_agent_cursor(
        read,
        cerebellum_macos::CursorMotion {
            duration_ms: cerebellum_computer::cursor::duration_ms,
            position: cerebellum_computer::cursor::position,
            settle_scale: cerebellum_computer::cursor::settle_scale,
            fade_alpha: cerebellum_computer::cursor::fade_alpha,
        },
    );
}
