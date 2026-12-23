//! Why the sign-in page of a capture wasn't opened, and what to say about it.
//!
//! Every new capture costs the person an approval card, so the refusal has to
//! let the caller tell a wrong address from a slow network and from a browser
//! that failed. The address itself never appears: a sign-in URL can carry a
//! token in its path or query, so only its host is named.

use serde_json::{json, Value};

use super::CaptureBrowser;
use crate::browser_launch::BrowserProcessLiveness;
use crate::browser_session::NavigationDriveError;

/// The refusal's `stage` for a sign-in page that wasn't opened.
pub(super) const STAGE: &str = "navigate";

/// How long a browser whose page load ran out of time gets to answer one small
/// question. A healthy browser answers it at once, whatever the page does.
pub(super) const ANSWER_CHECK_MS: u64 = 5_000;

/// One of Chrome's own network error names, such as
/// `net::ERR_NAME_NOT_RESOLVED`. Holding only that shape keeps any other text
/// Chrome might send, an address included, out of replies and the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetError(String);

impl NetError {
    const PREFIX: &'static str = "net::";

    pub(super) fn parse(text: &str) -> Option<Self> {
        let name = text.strip_prefix(Self::PREFIX)?;
        let known_shape = name.starts_with("ERR_")
            && name.len() <= 64
            && name
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_');
        known_shape.then(|| Self(name.to_owned()))
    }

    /// The name without the `net::` prefix.
    fn name(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for NetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}{}", Self::PREFIX, self.0)
    }
}

/// Why a capture browser didn't open the sign-in page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureNavigateError {
    /// Chrome gave up on the page. `None` when it named no network error.
    PageFailed(Option<NetError>),
    /// Chrome was told to open the page, and nothing came of it in time.
    NoAnswer,
    /// The time ran out before Chrome could be told to open the page.
    BrowserNotReady,
    /// The browser ended, or its connection closed.
    BrowserEnded,
    /// The browser is running but answers nothing any more.
    BrowserHung,
    /// The browser refused a step, or answered it in a way we can't read.
    StepFailed,
}

impl From<NavigationDriveError> for CaptureNavigateError {
    fn from(error: NavigationDriveError) -> Self {
        use NavigationDriveError as Drive;
        match error {
            Drive::NavigationFailed { error_text } => {
                Self::PageFailed(NetError::parse(&error_text))
            }
            Drive::NavigateNotReady {
                navigation_sent: true,
                ..
            } => Self::NoAnswer,
            Drive::NavigateNotReady {
                navigation_sent: false,
                ..
            }
            | Drive::CommandDeadline { .. } => Self::BrowserNotReady,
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

/// Open the sign-in page. When that fails, ask the browser whether it is
/// itself the cause: a browser that ended or hung during the load otherwise
/// looks like a page that failed or was slow.
pub(super) fn open_sign_in_page(
    browser: &mut dyn CaptureBrowser,
    login_url: &str,
    deadline_ms: u64,
) -> Result<(), CaptureNavigateError> {
    browser
        .navigate(login_url, deadline_ms)
        .map_err(|error| match error {
            _ if browser.liveness() == BrowserProcessLiveness::Gone => {
                CaptureNavigateError::BrowserEnded
            }
            CaptureNavigateError::NoAnswer
                if browser
                    .main_frame_url(deadline_ms.min(ANSWER_CHECK_MS))
                    .is_err() =>
            {
                CaptureNavigateError::BrowserHung
            }
            error => error,
        })
}

const CHECK_ADDRESS: &str = "Check login_url before you capture again, because each try asks the person. If it's right, the site may be down: tell the person.";
const TRY_LATER: &str = "Try again later, because each try asks the person and the site or the network may be slow now. If it fails again, check login_url and tell the person.";
const OFFLINE: &str = "This computer has no network connection. Tell the person, and capture again only once it's back.";
/// The remedy for a failure another try may not meet, and nothing else is
/// known to help.
pub(super) const ONCE_MORE: &str =
    "Capture once more. If that fails too, stop and tell the person.";

impl CaptureNavigateError {
    /// The refusal's `stage`, `message` and `remedy`. `host` is the sign-in
    /// page's host alone, never its address.
    pub(super) fn refusal(&self, host: &str) -> Value {
        let message = match self {
            Self::PageFailed(Some(error)) => {
                format!("The sign-in page on {host} didn't load: {error}.")
            }
            Self::PageFailed(None) => format!("The sign-in page on {host} didn't load."),
            Self::NoAnswer => {
                format!("The sign-in page on {host} didn't load: it didn't answer in time.")
            }
            Self::BrowserNotReady => format!(
                "The browser didn't get ready in time, so the sign-in page on {host} wasn't opened."
            ),
            Self::BrowserEnded => {
                format!("The browser ended while it was opening the sign-in page on {host}.")
            }
            Self::BrowserHung => format!(
                "The browser stopped responding while it was opening the sign-in page on {host}."
            ),
            Self::StepFailed => format!(
                "The browser didn't carry out a step of opening the sign-in page on {host}."
            ),
        };
        json!({"stage": STAGE, "message": message, "remedy": self.remedy()})
    }

    fn remedy(&self) -> &'static str {
        match self {
            Self::PageFailed(Some(error)) => match error.name() {
                "ERR_INTERNET_DISCONNECTED" => OFFLINE,
                "ERR_TIMED_OUT"
                | "ERR_CONNECTION_TIMED_OUT"
                | "ERR_DNS_TIMED_OUT"
                | "ERR_CONNECTION_RESET"
                | "ERR_CONNECTION_CLOSED"
                | "ERR_CONNECTION_ABORTED"
                | "ERR_EMPTY_RESPONSE"
                | "ERR_NETWORK_CHANGED"
                | "ERR_NETWORK_IO_SUSPENDED" => TRY_LATER,
                _ => CHECK_ADDRESS,
            },
            Self::PageFailed(None) => CHECK_ADDRESS,
            Self::NoAnswer => TRY_LATER,
            Self::BrowserNotReady | Self::BrowserEnded | Self::BrowserHung | Self::StepFailed => {
                ONCE_MORE
            }
        }
    }

    /// The kind of failure as the journal's outcome text names it.
    pub(super) fn kind(&self) -> &str {
        match self {
            Self::PageFailed(Some(error)) => error.name(),
            Self::PageFailed(None) => "page_failed",
            Self::NoAnswer => "no_answer",
            Self::BrowserNotReady => "browser_not_ready",
            Self::BrowserEnded => "browser_ended",
            Self::BrowserHung => "browser_not_responding",
            Self::StepFailed => "browser_step_failed",
        }
    }
}
