//! What a capture browser was doing when it failed a step after the sign-in
//! page was open, and what to say about it.
//!
//! A step can fail because the browser ended, because someone closed its
//! window, because it hung, or only because that one step went wrong. Each
//! asks for something else from the caller, and every new capture asks the
//! person again, so the refusal names which it was.

use serde_json::{json, Value};

use super::navigate::{NetError, ANSWER_CHECK_MS, ONCE_MORE};
use super::{
    CaptureBrowser, CapturePresentError, CookieHeader, CookieHeaderError,
    WINDOWS_FOREGROUND_REFUSAL,
};
use crate::browser_launch::BrowserProcessLiveness;
use crate::browser_session::NavigationDriveError;

/// Why a capture browser operation failed. Carries no address and no page or
/// cookie text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureDriveError {
    /// The browser ended, or its connection closed.
    BrowserEnded,
    /// The browser didn't answer in time.
    NoAnswer,
    /// Chrome gave up on a page. `None` when it named no network error.
    PageFailed(Option<NetError>),
    /// The browser refused a step, or answered it in a way we can't read.
    StepFailed,
}

impl From<NavigationDriveError> for CaptureDriveError {
    fn from(error: NavigationDriveError) -> Self {
        use NavigationDriveError as Drive;
        match error {
            Drive::NavigationFailed { error_text } => {
                Self::PageFailed(NetError::parse(&error_text))
            }
            Drive::CommandDeadline { .. } | Drive::NavigateNotReady { .. } => Self::NoAnswer,
            Drive::ConnectorFailure | Drive::Unavailable => Self::BrowserEnded,
            Drive::StateUnavailable
            | Drive::CdpFailure
            | Drive::CdpStepFailure { .. }
            | Drive::NodeUnavailable { .. }
            | Drive::FrameChanged { .. }
            | Drive::CommandFailed { .. } => Self::StepFailed,
        }
    }
}

/// The state of a browser that failed a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trouble {
    /// The process is gone. Closing its last window can end Chrome too, so
    /// this doesn't say which of the two happened.
    BrowserEnded,
    /// The browser runs, but the window with the sign-in page is gone.
    WindowClosed,
    /// The browser runs but answers nothing any more.
    BrowserHung,
    /// The browser still answers, but this step took too long.
    StepTimedOut,
    /// The browser still answers, but refused this step.
    StepRefused,
    /// This module's own work failed, and the browser was lost with it.
    ToolFailed,
}

impl Trouble {
    /// Find out what is wrong with a browser that just failed with `error`.
    fn of(browser: &mut dyn CaptureBrowser, error: &CaptureDriveError, deadline_ms: u64) -> Self {
        if *error == CaptureDriveError::BrowserEnded
            || browser.liveness() == BrowserProcessLiveness::Gone
        {
            return Self::BrowserEnded;
        }
        // Chrome answers this question for every open page, whatever the page
        // does. A refusal therefore means the page isn't there any more.
        match browser.main_frame_url(deadline_ms.min(ANSWER_CHECK_MS)) {
            Ok(_) if *error == CaptureDriveError::NoAnswer => Self::StepTimedOut,
            Ok(_) => Self::StepRefused,
            Err(CaptureDriveError::BrowserEnded) => Self::BrowserEnded,
            Err(CaptureDriveError::NoAnswer) => Self::BrowserHung,
            Err(CaptureDriveError::PageFailed(_) | CaptureDriveError::StepFailed) => {
                Self::WindowClosed
            }
        }
    }

    fn browser_still_answers(self) -> bool {
        matches!(self, Self::StepTimedOut | Self::StepRefused)
    }

    /// The kind of failure as the journal's outcome text names it.
    pub(super) fn kind(self) -> &'static str {
        match self {
            Self::BrowserEnded => "browser_ended",
            Self::WindowClosed => "window_closed",
            Self::BrowserHung => "browser_not_responding",
            Self::StepTimedOut => "browser_step_timed_out",
            Self::StepRefused => "browser_step_failed",
            Self::ToolFailed => "tool_failed",
        }
    }
}

/// Why the sign-in window wasn't handed to the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PresentFailure {
    Browser(Trouble),
    WindowsForegroundDenied,
}

impl PresentFailure {
    pub(super) fn of(
        browser: &mut dyn CaptureBrowser,
        error: &CapturePresentError,
        deadline_ms: u64,
    ) -> Self {
        match error {
            CapturePresentError::WindowsForegroundDenied => Self::WindowsForegroundDenied,
            CapturePresentError::Drive(error) => {
                Self::Browser(Trouble::of(browser, error, deadline_ms))
            }
        }
    }

    pub(super) fn refusal(self) -> Value {
        const ASK_FIRST: &str =
            "Ask the person whether they still want to sign in. Capture again only if they do.";
        let (message, remedy) = match self {
            Self::WindowsForegroundDenied => (WINDOWS_FOREGROUND_REFUSAL, "retry the capture"),
            Self::Browser(Trouble::BrowserEnded) => (
                "The browser window was closed, or the browser ended, before the person could sign in.",
                ASK_FIRST,
            ),
            Self::Browser(Trouble::WindowClosed) => (
                "The browser window was closed before the person could sign in.",
                ASK_FIRST,
            ),
            Self::Browser(Trouble::BrowserHung) => (
                "The browser stopped responding while it was showing the sign-in window.",
                ONCE_MORE,
            ),
            Self::Browser(Trouble::StepTimedOut) => (
                "The browser didn't show the sign-in window in time.",
                ONCE_MORE,
            ),
            Self::Browser(Trouble::StepRefused) => (
                "The browser didn't carry out a step of showing the sign-in window.",
                ONCE_MORE,
            ),
            Self::Browser(Trouble::ToolFailed) => (
                "This tool failed while it was showing the sign-in window.",
                ONCE_MORE,
            ),
        };
        json!({"stage": "present", "message": message, "remedy": remedy})
    }

    /// The kind of failure as the journal's outcome text names it. `None` for
    /// a window Windows kept in the background: the browser did its part, so
    /// that record names only the refusal.
    pub(super) fn kind(self) -> Option<&'static str> {
        match self {
            Self::Browser(trouble) => Some(trouble.kind()),
            Self::WindowsForegroundDenied => None,
        }
    }
}

/// Read the cookies the holder's request would send, a second time if the
/// first read fails and the browser still answers.
///
/// The person has signed in by now, so a failure here costs them another
/// sign-in. Reading changes nothing in the browser, and the driver discards a
/// late answer to the first read, so repeating it is safe. The second read is
/// short, because a healthy browser reads its cookies at once.
pub(super) fn read_cookies(
    browser: &mut dyn CaptureBrowser,
    url: &str,
    deadline_ms: u64,
) -> Result<Result<CookieHeader, CookieHeaderError>, Trouble> {
    let error = match browser.cookie_request_header(url, deadline_ms) {
        Ok(header) => return Ok(header),
        Err(error) => error,
    };
    let trouble = Trouble::of(browser, &error, deadline_ms);
    if !trouble.browser_still_answers() {
        return Err(trouble);
    }
    browser
        .cookie_request_header(url, deadline_ms.min(ANSWER_CHECK_MS))
        .map_err(|error| Trouble::of(browser, &error, deadline_ms))
}

/// The refusal when the cookies of a finished sign-in couldn't be read.
pub(super) fn cookie_read_refusal(trouble: Trouble) -> Value {
    let what = match trouble {
        Trouble::BrowserEnded => "the browser ended before its cookies were read",
        Trouble::WindowClosed => "the browser window was closed before its cookies were read",
        Trouble::BrowserHung => "the browser stopped responding before its cookies were read",
        Trouble::StepTimedOut => "the browser didn't give its cookies in time",
        Trouble::StepRefused => "the browser refused to give its cookies",
        Trouble::ToolFailed => "this tool failed while it was reading the cookies",
    };
    json!({
        "stage": "cookie_read",
        "message": format!("The person signed in, but {what}. Nothing was stored."),
        "remedy": "The person would have to sign in again. Ask them first, then capture once more. If that fails too, stop and tell them.",
    })
}
