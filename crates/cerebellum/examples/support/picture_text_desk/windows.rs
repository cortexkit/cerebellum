//! Windows side of the picture-text desk test: the staged scratch folder, the
//! window program as a child process, the driver's own window and process
//! queries, and cleanup through the child's own process handle, so a reused
//! process id is never signalled.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::checks::{Refusal, SourceWindow};
use super::protocol::{self, Counter, Mode, Ready};

const EXECUTABLE: &str = "picture_text_window.exe";
const SECOND_EXECUTABLE: &str = "picture_text_window_b.exe";
const CLASS: &str = "CKPictureTextDeskWindow";
const LAUNCH_WAIT: Duration = Duration::from_secs(15);
const EXIT_WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);

/// The scratch data folder from `XDG_DATA_HOME`: a protected folder
/// directly under `%ProgramData%\cereb-desk` that also holds this driver,
/// on the active console desktop at medium integrity, as the Windows desk
/// check requires.
pub fn scratch() -> Result<PathBuf, Refusal> {
    let refuse = |why: &str| Refusal(why.to_owned());
    if !matches!(
        cerebellum_windows::current_session_provenance(),
        cerebellum_windows::SessionProvenance::Console { session_id: 1.. }
    ) || cerebellum_windows::input_desktop_name().ok().as_deref() != Some("Default")
        || !cerebellum_windows::current_process_token_facts()
            .is_some_and(|token| !token.elevated && token.integrity_rid == 0x2000)
    {
        return Err(refuse(
            "a medium-integrity process on the active Default console desktop is required",
        ));
    }
    let scratch = PathBuf::from(
        std::env::var_os("XDG_DATA_HOME").ok_or_else(|| refuse("XDG_DATA_HOME is required"))?,
    );
    let parent = PathBuf::from(
        std::env::var_os("ProgramData").ok_or_else(|| refuse("ProgramData is required"))?,
    )
    .join("cereb-desk");
    let exe = std::env::current_exe().map_err(|_| refuse("cannot read the driver's path"))?;
    if scratch.parent() != Some(parent.as_path()) || exe.parent() != Some(scratch.as_path()) {
        return Err(refuse(
            "run the staged driver from its private ProgramData\\cereb-desk folder",
        ));
    }
    for folder in [&parent, &scratch] {
        let metadata =
            std::fs::symlink_metadata(folder).map_err(|_| refuse("scratch folder is missing"))?;
        if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
            return Err(refuse("scratch folders must not be reparse points"));
        }
    }
    super::private_directory::require_private_directory(&scratch)
        .map_err(|error| Refusal(error.to_string()))?;
    Ok(scratch)
}

/// The private log inside the scratch folder, created new.
pub fn open_log(scratch: &Path) -> std::io::Result<(PathBuf, std::fs::File)> {
    let path = scratch.join(format!("run-picture-text-{}.log", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)?;
    Ok((path, file))
}

pub struct Launch {
    pub state_dir: PathBuf,
    pub ready: Ready,
    pub start: u64,
}

pub struct Desk {
    data: PathBuf,
    next: Mutex<u32>,
    /// Children not yet closed, by process id, with their state folders.
    live: Mutex<Vec<(u32, Child, PathBuf)>>,
}

impl Desk {
    pub fn new(data: &Path) -> Result<Self, String> {
        if !std::fs::symlink_metadata(data.join(EXECUTABLE)).is_ok_and(|m| m.is_file()) {
            return Err(format!("{EXECUTABLE} must be staged beside the driver"));
        }
        Ok(Self {
            data: data.to_owned(),
            next: Mutex::new(0),
            live: Mutex::new(Vec::new()),
        })
    }

    pub fn launch(&self, mode: Mode) -> Result<Launch, String> {
        let state_dir = {
            let mut next = self.next.lock().unwrap();
            *next += 1;
            self.data.join(format!("run-{}", *next))
        };
        std::fs::create_dir(&state_dir).map_err(|error| error.to_string())?;
        // The Windows identity of this unsigned program includes its filename.
        // Different names let the two fixtures be read as separate apps.
        let name = match mode {
            Mode::B => SECOND_EXECUTABLE,
            Mode::A | Mode::Blank => EXECUTABLE,
        };
        let program = state_dir.join(name);
        std::fs::copy(self.data.join(EXECUTABLE), &program).map_err(|error| error.to_string())?;
        let mut child = cerebellum_windows::spawn::spawn_command(
            Command::new(program)
                .arg("--state-dir")
                .arg(&state_dir)
                .args(["--windows", mode.word()]),
        )
        .map_err(|error| error.to_string())?;
        let deadline = Instant::now() + LAUNCH_WAIT;
        let ready = loop {
            if let Some(ready) = std::fs::read_to_string(state_dir.join(protocol::READY_FILE))
                .ok()
                .and_then(|text| Ready::parse(&text))
            {
                break ready;
            }
            if Instant::now() >= deadline || child.try_wait().ok().flatten().is_some() {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the window program did not report ready".into());
            }
            std::thread::sleep(POLL);
        };
        let start = match cerebellum_windows::process_start_time(child.id()) {
            cerebellum_windows::ProcessStartTime::Started(start)
                if ready.pid == child.id()
                    && ready.windows.len() == 1
                    && ready.window(mode).is_some() =>
            {
                start
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the window program's report does not match its process".into());
            }
        };
        self.live
            .lock()
            .unwrap()
            .push((ready.pid, child, state_dir.clone()));
        Ok(Launch {
            state_dir,
            ready,
            start,
        })
    }

    /// The read target naming the launched program, from the identity
    /// reader, which the desk build binds as the Windows desk check does.
    pub fn target(&self, launch: &Launch) -> Result<String, String> {
        use cerebellum_computer::platform::windows::identity;
        identity::live_identity(launch.ready.pid, Instant::now() + identity::IDENTITY_BOUND)
            .map(|live| live.grant(launch.ready.pid).bundle_identity)
            .map_err(|error| format!("identity reader: {error:?}"))
    }

    /// The driver's own query of one window: its handle must belong to the
    /// child, carry the test class and title, and the child must still have
    /// the recorded start time.
    pub fn window(&self, launch: &Launch, mode: Mode) -> Result<SourceWindow, String> {
        let number = launch.ready.window(mode).ok_or("window not opened")?;
        let handle = u32::try_from(number).map_err(|_| "window handle out of range")?;
        let facts = cerebellum_windows::window_identity_facts(handle).map_err(|e| e.to_string())?;
        if facts.pid != launch.ready.pid || facts.class != CLASS || facts.title != mode.title() {
            return Err(format!(
                "window {number} is not the child's {:?} window",
                mode.word()
            ));
        }
        match cerebellum_windows::process_start_time(launch.ready.pid) {
            cerebellum_windows::ProcessStartTime::Started(start) if start == launch.start => {
                Ok(SourceWindow {
                    pid: launch.ready.pid,
                    start: start.to_string(),
                    window: number,
                })
            }
            other => Err(format!("child start time is now {other:?}")),
        }
    }

    pub fn counter(&self, launch: &Launch) -> Option<Counter> {
        std::fs::read_to_string(launch.state_dir.join(protocol::COUNTER_FILE))
            .ok()
            .and_then(|text| Counter::parse(&text))
    }

    /// Ask the child to quit, then end it through its own handle.
    pub fn close(&self, launch: Launch) -> Result<String, String> {
        let mut live = self.live.lock().unwrap();
        let index = live
            .iter()
            .position(|(pid, _, _)| *pid == launch.ready.pid)
            .ok_or("launch already closed")?;
        let (_, child, dir) = live.remove(index);
        drop(live);
        close_child(child, &dir)
    }

    /// Close every launch still open; used after an interrupt.
    pub fn close_all(&self) -> Vec<String> {
        let live = std::mem::take(&mut *self.live.lock().unwrap());
        live.into_iter()
            .map(|(_, child, dir)| close_child(child, &dir).unwrap_or_else(|error| error))
            .collect()
    }

    /// Delete the run folders the driver created; the staged executables
    /// and the log stay for the person to collect and remove.
    pub fn remove_data(&self) -> Result<(), String> {
        let next = *self.next.lock().unwrap();
        for run in 1..=next {
            let path = self.data.join(format!("run-{run}"));
            match std::fs::remove_dir_all(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
        }
        Ok(())
    }
}

fn close_child(mut child: Child, state_dir: &Path) -> Result<String, String> {
    let pid = child.id();
    let _ = protocol::write_whole(state_dir, protocol::QUIT_FILE, "");
    let deadline = Instant::now() + EXIT_WAIT;
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return Ok(format!("pid {pid} quit"));
        }
        std::thread::sleep(POLL);
    }
    // The child handle names exactly this process even if its id is reused.
    child
        .kill()
        .map_err(|error| format!("LEFT RUNNING: pid {pid}: {error}"))?;
    child.wait().map_err(|error| error.to_string())?;
    Ok(format!("pid {pid} killed after it did not quit"))
}
