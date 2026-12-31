use cerebellum_windows::spawn::DevToolsProcess;
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};

#[path = "real_browser_tests/startup_diagnostics.rs"]
mod startup_diagnostics;
pub(crate) use startup_diagnostics::{
    append_startup_logging, observe_invocation, observe_startup_exit,
};

#[derive(Default)]
pub struct LaunchTrace {
    pub(crate) events: Arc<Mutex<Vec<&'static str>>>,
    root_token: Mutex<Option<(u32, bool)>>,
    root_primary_tid: Mutex<Option<u32>>,
    live_process: Mutex<Weak<DevToolsProcess>>,
    startup: startup_diagnostics::StartupDiagnostics,
}

thread_local! {
    static TRACE: RefCell<Option<Arc<LaunchTrace>>> = const { RefCell::new(None) };
}

pub(crate) struct TraceGuard(Option<Arc<LaunchTrace>>);

impl Drop for TraceGuard {
    fn drop(&mut self) {
        TRACE.replace(self.0.take());
    }
}

pub(crate) fn setup_trace(trace: Option<Arc<LaunchTrace>>) -> TraceGuard {
    TraceGuard(TRACE.replace(trace))
}

pub(crate) fn current_trace() -> Option<Arc<LaunchTrace>> {
    TRACE.with(|trace| trace.borrow().clone())
}

pub(crate) fn mark(event: &'static str) {
    if let Some(trace) = current_trace() {
        trace.events.lock().unwrap().push(event);
    }
}

pub(crate) fn observe_root(process: &DevToolsProcess, primary_tid: Option<u32>) {
    if let Some(trace) = current_trace() {
        *trace.root_token.lock().unwrap() = process.token_integrity_and_administrators().ok();
        *trace.root_primary_tid.lock().unwrap() = primary_tid;
    }
    startup_diagnostics::observe_root(process);
}

pub(crate) fn observe_live_process(process: &Arc<DevToolsProcess>) {
    if let Some(trace) = current_trace() {
        *trace.live_process.lock().unwrap() = Arc::downgrade(process);
    }
}

#[cfg(any(test, browser_fixtures))]
pub fn report_failure(step: &str, detail: impl std::fmt::Debug) {
    eprintln!("Windows browser diagnostics: {step}: {detail:?}");
}

impl LaunchTrace {
    pub fn in_test_home(home: &Path) -> Self {
        Self {
            startup: startup_diagnostics::StartupDiagnostics::in_test_home(home),
            ..Self::default()
        }
    }
    pub fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }
    pub fn root_token(&self) -> Option<(u32, bool)> {
        *self.root_token.lock().unwrap()
    }
    pub fn root_primary_tid(&self) -> Option<u32> {
        *self.root_primary_tid.lock().unwrap()
    }
    pub fn live_process(&self) -> Option<Arc<DevToolsProcess>> {
        self.live_process.lock().unwrap().upgrade()
    }
    pub fn working_directory(&self) -> Option<PathBuf> {
        self.startup.working_directory()
    }
    pub fn report(&self, reply: &serde_json::Value) -> String {
        self.startup.report(reply)
    }
}
