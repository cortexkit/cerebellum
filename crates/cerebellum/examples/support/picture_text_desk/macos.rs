//! macOS side of the picture-text desk test: the scratch folder, the
//! disposable app bundle, its launch through LaunchServices, the driver's own
//! window and process queries, and cleanup that signals only a process the
//! driver proves it launched.

use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::checks::{unix_scratch, Refusal, SourceWindow};
use super::protocol::{self, Counter, Mode, Ready};

pub const BUNDLE_ID: &str = "dev.cortexkit.cerebellum.picture-text-test";
const BUNDLE_NAME: &str = "PictureTextTest.app";
const EXECUTABLE: &str = "picture_text_window";
const SCRATCH_PARENT: &str = "/tmp/cereb-desk";
const LAUNCH_WAIT: Duration = Duration::from_secs(15);
const EXIT_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);

/// The scratch data folder from `XDG_DATA_HOME`, refused unless it is an
/// owner-only folder directly under `/tmp/cereb-desk`.
pub fn scratch() -> Result<PathBuf, Refusal> {
    let uid = rustix::process::getuid().as_raw();
    unix_scratch(
        std::env::var_os("XDG_DATA_HOME"),
        Path::new(SCRATCH_PARENT),
        uid,
    )
}

/// The private log beside the scratch folder, created new and owner-only.
pub fn open_log() -> std::io::Result<(PathBuf, std::fs::File)> {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let path = Path::new(SCRATCH_PARENT).join(format!(
        "run-picture-text-{seconds}-{}.log",
        std::process::id()
    ));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    Ok((path, file))
}

/// One launch of the window program: its state folder, what it reported and
/// the process start time the driver read for it.
pub struct Launch {
    pub state_dir: PathBuf,
    pub ready: Ready,
    pub start: u64,
}

pub struct Desk {
    data: PathBuf,
    bundle: PathBuf,
    next: Mutex<u32>,
    /// Launches not yet closed, for cleanup after an interrupt.
    live: Mutex<Vec<(u32, u64, PathBuf)>>,
}

fn running_pids() -> Result<Vec<u32>, String> {
    Ok(cerebellum_macos::workspace_running_applications()?
        .into_iter()
        .filter(|app| app.bundle_identifier == BUNDLE_ID)
        .map(|app| app.pid)
        .collect())
}

fn start_time(pid: u32) -> Option<u64> {
    match cerebellum_macos::process_start_time(pid) {
        cerebellum_macos::ProcessStartTime::Started(start) => Some(start),
        _ => None,
    }
}

impl Desk {
    /// Assemble the disposable app in the scratch folder from the window
    /// program built beside this driver. Refuses when any instance of the
    /// test app is already running, since it could not be the driver's.
    pub fn new(data: &Path) -> Result<Self, String> {
        if !running_pids()?.is_empty() {
            return Err("an instance of the picture-text test app is already running".into());
        }
        let program = std::env::current_exe()
            .map_err(|error| error.to_string())?
            .with_file_name(EXECUTABLE);
        if !std::fs::symlink_metadata(&program).is_ok_and(|metadata| metadata.is_file()) {
            return Err(format!("{EXECUTABLE} must be built beside the driver"));
        }
        let bundle = data.join(BUNDLE_NAME);
        let macos = bundle.join("Contents/MacOS");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&macos)
            .map_err(|error| error.to_string())?;
        let copy = macos.join(EXECUTABLE);
        std::fs::copy(&program, &copy).map_err(|error| error.to_string())?;
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| error.to_string())?;
        let plist = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
             <key>CFBundleExecutable</key><string>{EXECUTABLE}</string>\
             <key>CFBundleIdentifier</key><string>{BUNDLE_ID}</string>\
             <key>CFBundleName</key><string>Picture text test</string>\
             <key>CFBundlePackageType</key><string>APPL</string>\
             <key>NSHighResolutionCapable</key><true/></dict></plist>\n"
        );
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(bundle.join("Contents/Info.plist"))
            .and_then(|mut file| std::io::Write::write_all(&mut file, plist.as_bytes()))
            .map_err(|error| error.to_string())?;
        Ok(Self {
            data: data.to_owned(),
            bundle,
            next: Mutex::new(0),
            live: Mutex::new(Vec::new()),
        })
    }

    /// Launch the app in the background with `modes`, the last frontmost.
    pub fn launch(&self, modes: &[Mode]) -> Result<Launch, String> {
        let before = running_pids()?;
        if !before.is_empty() {
            return Err("a test app instance is still running".into());
        }
        let state_dir = {
            let mut next = self.next.lock().unwrap();
            *next += 1;
            self.data.join(format!("run-{}", *next))
        };
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&state_dir)
            .map_err(|error| error.to_string())?;
        let spec = modes
            .iter()
            .map(|mode| mode.word())
            .collect::<Vec<_>>()
            .join(",");
        // -g keeps the person's front app in front; -n starts a new instance.
        let status = Command::new("/usr/bin/open")
            .args(["-g", "-n", "-F"])
            .arg(&self.bundle)
            .arg("--args")
            .arg("--state-dir")
            .arg(&state_dir)
            .args(["--windows", &spec])
            .status()
            .map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(format!("open exited with {status}"));
        }
        let deadline = Instant::now() + LAUNCH_WAIT;
        let ready = loop {
            if let Some(ready) = std::fs::read_to_string(state_dir.join(protocol::READY_FILE))
                .ok()
                .and_then(|text| Ready::parse(&text))
            {
                break ready;
            }
            if Instant::now() >= deadline {
                return Err("the window program did not report ready".into());
            }
            std::thread::sleep(POLL);
        };
        let start = start_time(ready.pid).ok_or("cannot read the app's start time")?;
        if running_pids()? != [ready.pid] {
            return Err(format!(
                "pid {} is not the only running test app instance",
                ready.pid
            ));
        }
        if ready.windows.len() != modes.len() {
            return Err("the window program opened the wrong windows".into());
        }
        self.live
            .lock()
            .unwrap()
            .push((ready.pid, start, state_dir.clone()));
        Ok(Launch {
            state_dir,
            ready,
            start,
        })
    }

    /// The read target naming the launched app.
    pub fn target(&self, _: &Launch) -> Result<String, String> {
        Ok(BUNDLE_ID.to_owned())
    }

    /// The driver's own query of one window: the window server must list
    /// its number under the launched pid, and the pid must still have the
    /// recorded start time.
    pub fn window(&self, launch: &Launch, mode: Mode) -> Result<SourceWindow, String> {
        let number = launch.ready.window(mode).ok_or("window not opened")?;
        let listed = cerebellum_macos::enumerate_windows(Duration::from_secs(2))?
            .into_iter()
            .any(|window| {
                u64::from(window.window_id) == number && window.owner_pid == launch.ready.pid
            });
        if !listed {
            return Err(format!(
                "window {number} is not listed for pid {}",
                launch.ready.pid
            ));
        }
        let start = start_time(launch.ready.pid).ok_or("cannot read the app's start time")?;
        Ok(SourceWindow {
            pid: launch.ready.pid,
            start: start.to_string(),
            window: number,
        })
    }

    pub fn counter(&self, launch: &Launch) -> Option<Counter> {
        std::fs::read_to_string(launch.state_dir.join(protocol::COUNTER_FILE))
            .ok()
            .and_then(|text| Counter::parse(&text))
    }

    /// Ask the app to quit, then kill it only if it is still the process the
    /// driver launched (same pid, start time and bundle identifier).
    pub fn close(&self, launch: Launch) -> Result<String, String> {
        self.live
            .lock()
            .unwrap()
            .retain(|(pid, _, _)| *pid != launch.ready.pid);
        close_process(launch.ready.pid, launch.start, &launch.state_dir)
    }

    /// Close every launch still open; used after an interrupt.
    pub fn close_all(&self) -> Vec<String> {
        let live = std::mem::take(&mut *self.live.lock().unwrap());
        live.into_iter()
            .map(|(pid, start, dir)| close_process(pid, start, &dir).unwrap_or_else(|error| error))
            .collect()
    }

    /// Delete everything the driver created in the scratch folder.
    pub fn remove_data(&self) -> Result<(), String> {
        let next = *self.next.lock().unwrap();
        let mut paths = vec![self.bundle.clone()];
        paths.extend((1..=next).map(|run| self.data.join(format!("run-{run}"))));
        for path in paths {
            match std::fs::remove_dir_all(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
        }
        Ok(())
    }
}

fn gone(pid: u32, start: u64) -> bool {
    matches!(
        cerebellum_macos::process_start_time(pid),
        cerebellum_macos::ProcessStartTime::NoSuchProcess
    ) || start_time(pid).is_some_and(|now| now != start)
}

fn wait_gone(pid: u32, start: u64) -> bool {
    let deadline = Instant::now() + EXIT_WAIT;
    while Instant::now() < deadline {
        if gone(pid, start) {
            return true;
        }
        std::thread::sleep(POLL);
    }
    gone(pid, start)
}

fn close_process(pid: u32, start: u64, state_dir: &Path) -> Result<String, String> {
    let _ = protocol::write_whole(state_dir, protocol::QUIT_FILE, "");
    if wait_gone(pid, start) {
        return Ok(format!("pid {pid} quit"));
    }
    let ours = start_time(pid) == Some(start) && running_pids().is_ok_and(|pids| pids == [pid]);
    if !ours {
        return Err(format!(
            "LEFT RUNNING: pid {pid} is no longer provably the driver's"
        ));
    }
    let killed = Command::new("/bin/kill")
        .args(["-KILL", &pid.to_string()])
        .status()
        .is_ok_and(|status| status.success());
    if killed && wait_gone(pid, start) {
        Ok(format!("pid {pid} killed after it did not quit"))
    } else {
        Err(format!("LEFT RUNNING: pid {pid} survived its kill"))
    }
}
