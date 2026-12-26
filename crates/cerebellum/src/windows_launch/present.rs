//! Verify that the session's Chrome is actually in the Windows foreground.

use std::time::{Duration, Instant};

use cerebellum_windows::{
    desktop_window_numbers, foreground_window_number, spawn::DevToolsProcess,
    window_identity_facts, window_owner, window_state_facts,
};

use crate::browser_session::NavigationDriveError;

use super::LiveProcess;

const WINDOWS_FOREGROUND_REFUSAL: &str =
    "Windows kept the browser window behind other windows; its taskbar button is flashing";
const FOREGROUND_SETTLE: Duration = Duration::from_millis(250);
const FOREGROUND_POLL: Duration = Duration::from_millis(10);

pub(crate) enum WindowPresentationError {
    Navigation(NavigationDriveError),
    ForegroundDenied,
}

impl From<NavigationDriveError> for WindowPresentationError {
    fn from(error: NavigationDriveError) -> Self {
        Self::Navigation(error)
    }
}

impl From<WindowPresentationError> for NavigationDriveError {
    fn from(error: WindowPresentationError) -> Self {
        match error {
            WindowPresentationError::Navigation(error) => error,
            WindowPresentationError::ForegroundDenied => Self::CommandFailed {
                error_text: WINDOWS_FOREGROUND_REFUSAL.into(),
            },
        }
    }
}

impl LiveProcess {
    pub(crate) fn present_window(
        &mut self,
        context_key: &str,
        deadline_ms: u64,
    ) -> Result<(), WindowPresentationError> {
        let deadline = Instant::now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(NavigationDriveError::CdpFailure)?;
        self.driver.present_windowed(context_key, deadline)?;
        let window = session_window(&self.process).ok_or(NavigationDriveError::StateUnavailable)?;
        if Instant::now() >= deadline || !window.still_owned_by(&self.process) {
            return Err(NavigationDriveError::StateUnavailable.into());
        }

        // This is the same one-shot request used by desktop control. A success
        // return is not proof: Windows may process activation asynchronously.
        let _ = cerebellum_windows::set_foreground_window(window.number);
        let settle = deadline.min(Instant::now() + FOREGROUND_SETTLE);
        loop {
            if window.is_foreground_of(&self.process) {
                return Ok(());
            }
            let remaining = settle.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(remaining.min(FOREGROUND_POLL));
        }

        if !window.still_owned_by(&self.process) {
            return Err(NavigationDriveError::StateUnavailable.into());
        }
        cerebellum_windows::flash_taskbar_button(window.number);
        #[cfg(test)]
        self.trace.mark("browser taskbar flash requested");
        Err(WindowPresentationError::ForegroundDenied)
    }
}

struct SessionWindow {
    number: u32,
    thread: u32,
}

impl SessionWindow {
    fn still_owned_by(&self, root: &DevToolsProcess) -> bool {
        window_owner(self.number).ok() == Some((root.pid(), self.thread))
            // The retained process handle proves the launch generation is
            // still alive after the PID reading; a recycled PID cannot pass.
            && matches!(root.process().exit_signaled(), Ok(false))
    }

    fn is_foreground_of(&self, root: &DevToolsProcess) -> bool {
        foreground_window_number() == Some(self.number)
            && self.still_owned_by(root)
            && foreground_window_number() == Some(self.number)
    }
}

fn session_window(root: &DevToolsProcess) -> Option<SessionWindow> {
    // A CDP window ID isn't a Windows window handle. If the launch owns multiple
    // visible top-level Chrome windows, don't guess which contains the target.
    let mut candidate = None;
    for number in desktop_window_numbers().ok()? {
        let Ok((pid, thread)) = window_owner(number) else {
            continue;
        };
        if pid != root.pid() {
            continue;
        }
        let facts = window_identity_facts(number).ok()?;
        if (facts.pid, facts.tid) != (pid, thread) {
            return None;
        }
        if facts.visible_style
            && facts.class == "Chrome_WidgetWin_1"
            && !window_state_facts(number).ok()?.cloaked
            && candidate
                .replace(SessionWindow { number, thread })
                .is_some()
        {
            return None;
        }
    }
    candidate
}
