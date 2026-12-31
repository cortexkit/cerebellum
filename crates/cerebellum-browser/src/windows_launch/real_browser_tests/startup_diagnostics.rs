//! Native startup observations from the public-path Chrome fixture.

use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    sync::Mutex,
};

use cerebellum_windows::{
    identity::checked_path_forms,
    spawn::{read_command_line_arguments, DevToolsProcess},
};

use super::current_trace;

#[derive(Default)]
pub(super) struct StartupDiagnostics {
    pub(super) root: Option<PathBuf>,
    facts: Mutex<Facts>,
}

#[derive(Default)]
struct Facts {
    log: Option<PathBuf>,
    invocation: Option<String>,
    working_directory: Option<PathBuf>,
    root: Option<String>,
    exit: Option<String>,
}

impl StartupDiagnostics {
    pub(super) fn working_directory(&self) -> Option<PathBuf> {
        self.facts.lock().unwrap().working_directory.clone()
    }

    pub(super) fn in_test_home(home: &Path) -> Self {
        Self {
            root: Some(home.to_owned()),
            ..Self::default()
        }
    }

    pub(super) fn report(&self, reply: &serde_json::Value) -> String {
        let facts = self.facts.lock().unwrap();
        let log = facts.log.as_ref().map(|path| match fs::read(path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(32 * 1024)..])
                .into_owned(),
            Err(error) => format!("could not read {path:?}: {error}"),
        });
        format!(
            "Windows Chrome startup diagnostics\nreply: {reply}\nlaunch: {}\nroot before handshake: {}\nroot at startup failure: {}\nChrome startup log (last 32 KiB):\n{}",
            facts.invocation.as_deref().unwrap_or("not prepared"),
            facts.root.as_deref().unwrap_or("not observed"),
            facts.exit.as_deref().unwrap_or("not observed"),
            log.as_deref().unwrap_or("startup logging not enabled"),
        )
    }
}

pub(crate) fn append_startup_logging(args: &mut Vec<OsString>, attempt: &str) {
    let Some(trace) = current_trace() else { return };
    let Some(home) = &trace.startup.root else {
        return;
    };
    let path = home.join(format!("chrome-startup-{attempt}.log"));
    let forms = checked_path_forms(path.as_os_str()).expect("fixture log path is a Win32 path");
    args.extend([
        "--enable-logging".into(),
        "--v=0".into(),
        format!("--log-file={}", forms.spawn()).into(),
    ]);
    trace.startup.facts.lock().unwrap().log = Some(path);
}

pub(crate) fn observe_invocation(
    canonical: &Path,
    working: &Path,
    line: &[u16],
    environment: &[(OsString, OsString)],
) {
    if let Some(trace) = current_trace() {
        let mut facts = trace.startup.facts.lock().unwrap();
        facts.working_directory = Some(working.to_owned());
        facts.invocation = Some(format!(
            "canonical profile={canonical:?}\nWin32 working directory={working:?}\nargv={:?}\nallowlisted environment={environment:?}",
            read_command_line_arguments(line),
        ));
    }
}

pub(super) fn observe_root(process: &DevToolsProcess) {
    if let Some(trace) = current_trace() {
        trace.startup.facts.lock().unwrap().root = Some(format!(
            "pid={} token (integrity RID, Administrators enabled)={:?}, job active={:?}",
            process.pid(),
            process.token_integrity_and_administrators(),
            process.active_processes(),
        ));
    }
}

pub(crate) fn observe_startup_exit(process: &DevToolsProcess) {
    if let Some(trace) = current_trace() {
        // Sample before drain can force termination and replace the exit code.
        let result = match process.wait(250) {
            Ok(Some(code)) => format!("{code} (0x{code:08x})"),
            Ok(None) => "still running after 250 ms".into(),
            Err(error) => error.to_string(),
        };
        trace.startup.facts.lock().unwrap().exit = Some(format!(
            "pid={} exit={result}, job active={:?}",
            process.pid(),
            process.active_processes(),
        ));
    }
}
