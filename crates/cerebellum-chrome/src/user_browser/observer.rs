use super::{json, refusal, Deserialize, Value};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Problem {
    BaselineChanged,
    DocumentChanged,
    FrameListUnavailable,
    HistoryGap,
    HostAccessUnavailable,
    NoReceiver,
    ObserverReplaced,
    PortClosed,
    SampleFailed,
    SampleTimeout,
    #[serde(other)]
    Unknown,
}

impl Problem {
    /// The end of "It couldn't be confirmed that the person left the page
    /// alone since your last read: …".
    pub(super) fn explanation(self) -> &'static str {
        match self {
            Self::BaselineChanged | Self::ObserverReplaced => {
                "the page started a new record of the person's input"
            }
            Self::DocumentChanged => "part of the page loaded again meanwhile",
            Self::FrameListUnavailable => "Chrome didn't list the parts of the page",
            Self::HistoryGap => "some input on the page couldn't be accounted for",
            Self::HostAccessUnavailable => {
                "the Alfonso extension has no access to part of the page"
            }
            Self::NoReceiver => "the Alfonso extension isn't running in part of the page",
            Self::PortClosed => "part of the page closed before it answered",
            Self::SampleFailed => "part of the page couldn't be checked",
            Self::SampleTimeout => "part of the page didn't answer in time",
            Self::Unknown => "the Alfonso extension gave no known cause",
        }
    }
}

pub(super) fn unavailable(problem: Option<Problem>) -> Value {
    let mut reply = refusal("observer_unavailable");
    let why = problem.unwrap_or(Problem::Unknown).explanation();
    reply["remedy"] = json!(format!("It couldn't be confirmed that the person left the page alone since your last read: {why}. Take a new snapshot before you act. If this keeps happening, ask the person to reload the page and to check in chrome://extensions that the Alfonso extension may use this site."));
    reply
}

pub(super) fn require(
    available: bool,
    observed: u64,
    expected: Option<u64>,
    problem: Option<Problem>,
) -> Result<(), Value> {
    if !available {
        return Err(unavailable(problem));
    }
    if expected.is_some_and(|expected| expected != observed) {
        return Err(unavailable(Some(Problem::BaselineChanged)));
    }
    Ok(())
}
