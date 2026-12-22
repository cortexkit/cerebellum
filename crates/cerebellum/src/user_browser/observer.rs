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
    pub(super) fn explanation(self) -> &'static str {
        match self {
            Self::BaselineChanged => "The observer no longer matches the saved read.",
            Self::DocumentChanged => "The tab's frame documents changed during observation.",
            Self::FrameListUnavailable => "Chrome did not supply a usable frame list.",
            Self::HistoryGap => "The observer could not account for all recorded input.",
            Self::HostAccessUnavailable => "The Alfonso extension could not access a live frame.",
            Self::NoReceiver => "Chrome found no interaction observer in a live frame.",
            Self::ObserverReplaced => {
                "The observer instance changed instead of continuing the saved observation."
            }
            Self::PortClosed => "The observer's message port closed before it answered.",
            Self::SampleFailed => "Chrome could not sample a live frame's interaction observer.",
            Self::SampleTimeout => {
                "A live frame's interaction observer did not answer before the deadline."
            }
            Self::Unknown => {
                "The Alfonso extension did not confirm continuous interaction observation."
            }
        }
    }
}

pub(super) fn unavailable(problem: Option<Problem>) -> Value {
    let mut reply = refusal("observer_unavailable");
    let why = problem.unwrap_or(Problem::Unknown).explanation();
    reply["remedy"] = json!(format!("{why} Take a fresh read before sending input. If the observer still cannot answer, check the Alfonso extension's site access or reload the page."));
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
