//! Measures how long headful Chrome on Windows takes to answer its first DevTools
//! request, from just before process creation through the complete reply.
//!
//! After rebooting, run the following command three times. Use a new profile
//! folder for the first run, then keep and reuse it for the next two runs.
//!
//! ```powershell
//! cargo run --locked -p cerebellum --example windows_chrome_cold_start -- 'C:\Program Files\Google\Chrome\Application\chrome.exe' 'C:\path\to\timing-profile'
//! ```
//!
//! Use a dedicated profile, not your usual Chrome profile or one already in use.
//! Pass an empty first argument to use the default system-wide Chrome path. This
//! is a process benchmark, not a desk probe: it opens its own Chrome and does not
//! drive the desktop UI or use live cerebellum data.

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    println!("The Chrome cold-start timer requires Windows.");
    std::process::ExitCode::from(2)
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    windows::main()
}

#[cfg(windows)]
mod windows {
    use std::env;
    use std::error::Error;
    use std::ffi::OsString;
    use std::io;
    use std::num::{NonZeroU64, NonZeroUsize};
    use std::path::{self, Path};
    use std::process::ExitCode;
    use std::time::{Duration, Instant};

    use cerebellum::browser_launch_readiness::{
        CdpPipeIo, PipeHandshake, PipeHandshakeState, PipeRead, ProfileStartupCause,
    };
    use cerebellum::cdp::WindowsCdpPipe;
    use cerebellum_windows::{
        DevToolsProcess, LaunchEnvironment, PreparedDevToolsPipe, PreparedSpawn,
    };

    const DEFAULT_CHROME: &str = r"C:\Program Files\Google\Chrome\Application\chrome.exe";
    const STARTUP_MS: NonZeroU64 = NonZeroU64::new(120_000).unwrap();
    const CLOSE_LIMIT: Duration = Duration::from_secs(30);

    pub fn main() -> ExitCode {
        match run() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                println!("Chrome cold start failed: {error}");
                ExitCode::from(2)
            }
        }
    }

    fn run() -> Result<(), Box<dyn Error>> {
        let mut args = env::args_os().skip(1);
        let chrome = args
            .next()
            .filter(|arg| !arg.is_empty())
            .unwrap_or_else(|| DEFAULT_CHROME.into());
        let Some(profile) = args.next().filter(|arg| !arg.is_empty()) else {
            return Err("expected a dedicated profile folder as the second argument".into());
        };
        if args.next().is_some() {
            return Err("expected only the Chrome path and the profile folder".into());
        }

        let chrome = path::absolute(chrome)?;
        let profile = path::absolute(profile)?;
        let fresh = match std::fs::create_dir(&profile) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && profile.is_dir() => false,
            Err(error) => return Err(format!("create profile folder: {error}").into()),
        };
        let environment = launch_environment(&profile)?;
        let pipes = PreparedDevToolsPipe::new()?;
        let mut profile_arg = OsString::from("--user-data-dir=");
        profile_arg.push(&profile);
        let arguments = [
            "--remote-debugging-pipe".into(),
            pipes.handle_argument(),
            profile_arg,
            "--no-first-run".into(),
            "--no-default-browser-check".into(),
            "about:blank".into(),
        ];
        let launch = PreparedSpawn::new(&chrome, &arguments, &profile, environment)?;

        let started = Instant::now();
        let (mut child, command, response) = launch.spawn(pipes, NonZeroUsize::MIN)?;
        let created = started.elapsed();
        child.resume()?;
        let mut pipe = WindowsCdpPipe::new(command, response);
        let (product, replied) = get_version(&mut pipe, started)?;
        close_chrome(&child, &mut pipe)?;
        println!(
            "chrome_version={product:?} process_created_ms={} first_reply_ms={} profile_fresh={fresh}",
            created.as_millis(),
            replied.as_millis(),
        );
        Ok(())
    }

    fn launch_environment(profile: &Path) -> io::Result<LaunchEnvironment> {
        let mut entries: Vec<_> = [
            "SystemRoot",
            "windir",
            "SystemDrive",
            "USERPROFILE",
            "ProgramData",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
        ]
        .into_iter()
        .filter_map(|name| env::var_os(name).map(|value| (OsString::from(name), value)))
        .collect();
        // Keep Chrome's temporary and application-data paths inside the timing profile.
        for (name, folder) in [
            ("TEMP", "Temp"),
            ("TMP", "Temp"),
            ("LOCALAPPDATA", "LocalAppData"),
            ("APPDATA", "AppData"),
        ] {
            let folder = profile.join(folder);
            std::fs::create_dir_all(&folder)?;
            entries.push((name.into(), folder.into_os_string()));
        }
        LaunchEnvironment::from_source(entries)
    }

    fn get_version(pipe: &mut WindowsCdpPipe, started: Instant) -> io::Result<(String, Duration)> {
        let mut handshake = PipeHandshake::new(started, STARTUP_MS)
            .map_err(|error| io::Error::other(format!("prepare Browser.getVersion: {error:?}")))?;
        let deadline = handshake.deadline();
        pipe.write_frame_until(handshake.request_bytes(), deadline)
            .map_err(|error| match error.kind() {
                io::ErrorKind::TimedOut => startup_timeout(),
                _ => io::Error::other(format!("send Browser.getVersion: {error}")),
            })?;
        let mut buffer = [0; 4096];
        loop {
            let read = pipe.read(&mut buffer)?;
            let observed = Instant::now();
            let bytes = match read {
                PipeRead::Bytes(count) => &buffer[..count],
                PipeRead::WouldBlock | PipeRead::Closed => &[],
            };
            match handshake.observe(observed, None, read == PipeRead::Closed, bytes) {
                PipeHandshakeState::Ready(version) => {
                    return Ok((version.product, observed - started))
                }
                PipeHandshakeState::Failed(failure) => {
                    return Err(match failure.cause {
                        ProfileStartupCause::DeadlineExpired => startup_timeout(),
                        _ => io::Error::other("Chrome closed its DevTools pipe before replying"),
                    });
                }
                PipeHandshakeState::Pending if read == PipeRead::WouldBlock => {
                    std::thread::sleep(
                        Duration::from_millis(1).min(deadline.saturating_duration_since(observed)),
                    );
                }
                PipeHandshakeState::Pending => {}
            }
        }
    }

    fn startup_timeout() -> io::Error {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "no complete Browser.getVersion reply after 120 s",
        )
    }

    fn close_chrome(child: &DevToolsProcess, pipe: &mut WindowsCdpPipe) -> io::Result<()> {
        let deadline = Instant::now() + CLOSE_LIMIT;
        let _ = pipe.write_frame_until(b"{\"id\":2,\"method\":\"Browser.close\"}\0", deadline);
        let remaining = deadline.saturating_duration_since(Instant::now());
        let wait_ms = u32::try_from(remaining.as_nanos().div_ceil(1_000_000)).unwrap_or(30_000);
        if child.wait(wait_ms)?.is_none() {
            // Termination is scoped to the job created for this Chrome launch.
            child.terminate(2)?;
        }
        Ok(())
    }
}
