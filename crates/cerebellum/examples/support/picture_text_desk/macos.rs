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

const EXECUTABLE: &str = "picture_text_window";
const SCRATCH_PARENT: &str = "/tmp/cereb-desk";
const LAUNCH_WAIT: Duration = Duration::from_secs(15);
const EXIT_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
/// How long the driver waits for a test app it asked LaunchServices to
/// bring forward to be reported frontmost, and how often it looks.
const FRONT_WAIT: Duration = Duration::from_secs(3);
const FRONT_POLL: Duration = Duration::from_millis(5);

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

fn log_path(value: Option<std::ffi::OsString>) -> std::io::Result<PathBuf> {
    let path = value.map(PathBuf::from).unwrap_or_default();
    if path.parent() != Some(Path::new(SCRATCH_PARENT))
        || !path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|name| name.starts_with("run-") && name.ends_with(".log"))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "CK_DESK_PROBE_LOG must name a new /tmp/cereb-desk/run-*.log file",
        ));
    }
    Ok(path)
}

/// Use the path named at launch so the operator can find diagnostics without a terminal.
pub fn open_log() -> std::io::Result<(PathBuf, std::fs::File)> {
    let path = log_path(std::env::var_os("CK_DESK_PROBE_LOG"))?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    Ok((path, file))
}

/// One launch of the window program: its state folder, what it reported and
/// the process start time the driver read for it.
#[derive(Clone)]
pub struct Launch {
    pub state_dir: PathBuf,
    pub ready: Ready,
    pub start: u64,
    bundle_id: &'static str,
    bundle_folder: &'static str,
}

pub struct Desk {
    data: PathBuf,
    next: Mutex<u32>,
    /// Launches not yet closed, for cleanup after an interrupt.
    live: Mutex<Vec<Launch>>,
}

struct AppBundle {
    folder: &'static str,
    id: &'static str,
    name: &'static str,
    executable: &'static str,
}

const PRIMARY: AppBundle = AppBundle {
    folder: "PictureTextTest.app",
    id: "dev.cortexkit.cerebellum.picture-text-test",
    name: "Picture text test",
    executable: EXECUTABLE,
};
const SECONDARY: AppBundle = AppBundle {
    folder: "PictureTextTestB.app",
    id: "dev.cortexkit.cerebellum.picture-text-test-b",
    name: "Picture text test B",
    executable: "picture_text_window_b",
};

fn running_pids(bundle_id: &str) -> Result<Vec<u32>, String> {
    Ok(cerebellum_macos::workspace_running_applications()?
        .into_iter()
        .filter(|app| app.bundle_identifier == bundle_id)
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
    /// Stage separate app bundles so each target has only one window. Refuse
    /// when either identity is already running, since it is not our launch.
    pub fn new(data: &Path) -> Result<Self, String> {
        for bundle in [&PRIMARY, &SECONDARY] {
            if !running_pids(bundle.id)?.is_empty() {
                return Err(format!("an instance of {} is already running", bundle.name));
            }
        }
        let program = std::env::current_exe()
            .map_err(|error| error.to_string())?
            .with_file_name(EXECUTABLE);
        if !std::fs::symlink_metadata(&program).is_ok_and(|metadata| metadata.is_file()) {
            return Err(format!(
                "{EXECUTABLE} must be staged beside the driver executable"
            ));
        }
        for bundle in [&PRIMARY, &SECONDARY] {
            stage_bundle(data, &program, bundle).map_err(|error| error.to_string())?;
        }
        Ok(Self {
            data: data.to_owned(),
            next: Mutex::new(0),
            live: Mutex::new(Vec::new()),
        })
    }

    /// Launch one window in the background, using the matching app identity.
    pub fn launch(&self, mode: Mode) -> Result<Launch, String> {
        let bundle = match mode {
            Mode::B => &SECONDARY,
            Mode::A | Mode::Blank => &PRIMARY,
        };
        if !running_pids(bundle.id)?.is_empty() {
            return Err(format!("an instance of {} is still running", bundle.name));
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
        let status = Command::new("/usr/bin/open")
            .args(launch_arguments(
                &self.data.join(bundle.folder),
                &state_dir,
                mode,
            ))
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
        if running_pids(bundle.id)? != [ready.pid] {
            return Err(format!(
                "pid {} is not the only running test app instance",
                ready.pid
            ));
        }
        if ready.windows.len() != 1 || ready.window(mode).is_none() {
            return Err("the window program opened the wrong windows".into());
        }
        let launch = Launch {
            state_dir,
            ready,
            start,
            bundle_id: bundle.id,
            bundle_folder: bundle.folder,
        };
        self.live.lock().unwrap().push(launch.clone());
        Ok(launch)
    }

    /// Bring a launched test app to the front before its picture is read, and
    /// return how long that took.
    ///
    /// The app is launched in the background, and macOS 27 does not let an
    /// app launched that way activate itself. Without this step the read has
    /// to front the app inside its own per-call picture limit (200 ms), which
    /// a background-launched app overran on every read. Asking
    /// LaunchServices to open the running bundle again activates it as a
    /// person opening it from Finder would; the read then finds the app
    /// already in front. The person's previous app is not put back
    /// afterwards: the test app keeps the front until the driver closes it.
    pub fn front(&self, launch: &Launch) -> Result<Duration, String> {
        let began = Instant::now();
        let status = Command::new("/usr/bin/open")
            .args(front_arguments(&self.data.join(launch.bundle_folder)))
            .status()
            .map_err(|error| error.to_string())?;
        if !status.success() {
            return Err(format!("open exited with {status}"));
        }
        let fronted = wait_frontmost(
            launch.ready.pid,
            began + FRONT_WAIT,
            cerebellum_macos::frontmost_process_id,
            || std::thread::sleep(FRONT_POLL),
        );
        let elapsed = began.elapsed();
        // A reopen that started a second instance would leave the read
        // aimed at an app the driver did not launch with its arguments.
        if running_pids(launch.bundle_id)? != [launch.ready.pid] {
            return Err(format!(
                "reopening {} started another instance",
                launch.bundle_folder
            ));
        }
        fronted.map(|()| elapsed)
    }

    /// The read target naming the launched app.
    pub fn target(&self, launch: &Launch) -> Result<String, String> {
        Ok(launch.bundle_id.to_owned())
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
        if start != launch.start {
            return Err("the app's process identity changed".into());
        }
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
            .retain(|other| other.ready.pid != launch.ready.pid);
        close_process(&launch)
    }

    /// Close every launch still open; used after an interrupt.
    pub fn close_all(&self) -> Vec<String> {
        let live = std::mem::take(&mut *self.live.lock().unwrap());
        live.into_iter()
            .map(|launch| close_process(&launch).unwrap_or_else(|error| error))
            .collect()
    }

    /// Delete everything the driver created in the scratch folder.
    pub fn remove_data(&self) -> Result<(), String> {
        let next = *self.next.lock().unwrap();
        let bundles = [PRIMARY.folder, SECONDARY.folder].map(|folder| self.data.join(folder));
        let paths = bundles
            .into_iter()
            .chain((1..=next).map(|run| self.data.join(format!("run-{run}"))));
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

/// `open` arguments for a new test app instance with its own state folder.
/// `-g` keeps the person's front app in front and `-n` starts a new instance.
fn launch_arguments(bundle: &Path, state_dir: &Path, mode: Mode) -> Vec<std::ffi::OsString> {
    let mut arguments: Vec<std::ffi::OsString> = vec!["-g".into(), "-n".into(), "-F".into()];
    arguments.push(bundle.into());
    arguments.extend(["--args".into(), "--state-dir".into()]);
    arguments.push(state_dir.into());
    arguments.extend(["--windows".into(), mode.word().into()]);
    arguments
}

/// `open` arguments that activate the running instance of `bundle`: no `-g`,
/// so it comes to the front, and no `-n` or `--args`, so no new instance.
fn front_arguments(bundle: &Path) -> Vec<std::ffi::OsString> {
    vec![bundle.into()]
}

/// Poll the frontmost process until it is `pid` or `deadline` passes.
fn wait_frontmost(
    pid: u32,
    deadline: Instant,
    mut frontmost: impl FnMut() -> Option<i32>,
    mut pause: impl FnMut(),
) -> Result<(), String> {
    let wanted = i32::try_from(pid).map_err(|_| format!("pid {pid} is out of range"))?;
    loop {
        let seen = frontmost();
        if seen == Some(wanted) {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "pid {pid} was not frontmost within {FRONT_WAIT:?}; frontmost is {seen:?}"
            ));
        }
        pause();
    }
}

fn stage_bundle(data: &Path, program: &Path, bundle: &AppBundle) -> std::io::Result<()> {
    let path = data.join(bundle.folder);
    std::fs::DirBuilder::new().mode(0o700).create(&path)?;
    let macos = path.join("Contents/MacOS");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&macos)?;
    let copy = macos.join(bundle.executable);
    std::fs::copy(program, &copy)?;
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o700))?;
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\
         <key>CFBundleExecutable</key><string>{}</string>\
         <key>CFBundleIdentifier</key><string>{}</string>\
         <key>CFBundleName</key><string>{}</string>\
         <key>CFBundlePackageType</key><string>APPL</string>\
         <key>NSHighResolutionCapable</key><true/></dict></plist>\n",
        bundle.executable, bundle.id, bundle.name,
    );
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path.join("Contents/Info.plist"))?;
    std::io::Write::write_all(&mut file, plist.as_bytes())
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

fn close_process(launch: &Launch) -> Result<String, String> {
    let (pid, start) = (launch.ready.pid, launch.start);
    let _ = protocol::write_whole(&launch.state_dir, protocol::QUIT_FILE, "");
    if wait_gone(pid, start) {
        return Ok(format!("pid {pid} quit"));
    }
    let ours = start_time(pid) == Some(start)
        && running_pids(launch.bundle_id).is_ok_and(|pids| pids == [pid]);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_launch_keeps_the_app_behind_and_only_it_starts_an_instance() {
        let bundle = Path::new("/tmp/cereb-desk/data/PictureTextTest.app");
        let launch = launch_arguments(bundle, Path::new("/tmp/cereb-desk/data/run-1"), Mode::A);
        assert_eq!(
            launch,
            [
                "-g",
                "-n",
                "-F",
                "/tmp/cereb-desk/data/PictureTextTest.app",
                "--args",
                "--state-dir",
                "/tmp/cereb-desk/data/run-1",
                "--windows",
                "a",
            ]
            .map(std::ffi::OsString::from)
        );
        // Fronting must activate the running instance: no -g (background),
        // no -n (new instance) and no arguments for a fresh window program.
        assert_eq!(
            front_arguments(bundle),
            [std::ffi::OsString::from(
                "/tmp/cereb-desk/data/PictureTextTest.app"
            )]
        );
    }

    #[test]
    fn the_front_wait_ends_when_the_app_is_frontmost() {
        let mut readings = [Some(9), None, Some(42)].into_iter();
        let mut pauses = 0;
        let waited = wait_frontmost(
            42,
            Instant::now() + Duration::from_secs(60),
            || readings.next().flatten(),
            || pauses += 1,
        );
        assert_eq!(waited, Ok(()));
        assert_eq!(pauses, 2);
    }

    #[test]
    fn the_front_wait_reports_who_kept_the_front() {
        let waited = wait_frontmost(42, Instant::now(), || Some(9), || {});
        let error = waited.unwrap_err();
        assert!(error.contains("frontmost is Some(9)"), "{error}");
    }

    #[test]
    fn log_path_must_be_named_in_the_desk_root() {
        let allowed = "/tmp/cereb-desk/run-picture-text.log";
        assert_eq!(log_path(Some(allowed.into())).unwrap(), Path::new(allowed));
        assert!(log_path(None).is_err());
        for invalid in [
            "run-picture-text.log",
            "/tmp/run-picture-text.log",
            "/tmp/cereb-desk/picture-text.log",
            "/tmp/cereb-desk/run-picture-text.txt",
            "/tmp/cereb-desk/data/run-picture-text.log",
            "/tmp/cereb-desk/../run-picture-text.log",
        ] {
            assert!(
                log_path(Some(invalid.into())).is_err(),
                "accepted {invalid}"
            );
        }
    }
}
