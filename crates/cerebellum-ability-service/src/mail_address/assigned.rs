pub(super) mod accounts;
#[cfg(any(
    test,
    ability_fixtures,
    all(feature = "desk-probe", target_os = "macos")
))]
pub(super) mod attended;
pub(super) mod open;
pub(super) mod scan;

use super::{SourceError, State};
use accounts::SelectionError;

pub(super) type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MissingPermission {
    Denied,
    NotRequested,
}

/// Fixed failure reasons never include names, addresses, headers or other text from Mail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    NotRunning,
    NotPermitted(Option<MissingPermission>),
    PermissionUnknown,
    ProcessChanged,
    RestartNeeded,
    Deadline,
    Inventory,
    Selection(SelectionError),
    Listing,
    Fact,
    MessageGone,
    MessageChanged,
    #[cfg(test)]
    Undecidable,
    ScanLimit,
    Continuation,
}

impl From<SourceError> for Failure {
    fn from(error: SourceError) -> Self {
        match error {
            SourceError::NotRunning => Self::NotRunning,
            SourceError::Deadline => Self::Deadline,
            SourceError::Restarted => Self::ProcessChanged,
            SourceError::RestartNeeded => Self::RestartNeeded,
            SourceError::Internal => Self::Inventory,
        }
    }
}

impl Failure {
    pub(super) fn check_permission(state: State) -> Result<()> {
        match state {
            State::Ready => Ok(()),
            State::NotRunning => Err(Self::NotRunning),
            State::Refused => Err(Self::NotPermitted(Some(MissingPermission::Denied))),
            State::NotAskedYet => Err(Self::NotPermitted(Some(MissingPermission::NotRequested))),
            #[cfg(mail_source_reviewed)]
            State::Asking => Err(Self::NotPermitted(None)),
            State::Unknown => Err(Self::PermissionUnknown),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Decision {
    Match,
    NoMatch,
    #[cfg(test)]
    Undecidable,
}

pub(super) type Decide =
    dyn Fn(&cerebellum_ability::mail_address::incoming::Facts, i64) -> Decision + Send;

/// Exercises the checked session on the worker without exposing a partial page or open.
#[cfg(test)]
pub(crate) struct Check {
    pub binding: accounts::Binding,
    pub(super) decide: Box<Decide>,
}
