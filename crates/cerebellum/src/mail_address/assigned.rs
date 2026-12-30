pub(super) mod accounts;
pub(super) mod attended;
pub(super) mod open;
pub(super) mod scan;

use super::{SourceError, State};
use accounts::SelectionError;

pub(super) type Result<T> = std::result::Result<T, Failure>;

/// Fixed failure reasons never include names, addresses, headers or other text from Mail.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Failure {
    NotRunning,
    NotPermitted,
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
    Undecidable,
    ScanLimit,
    Continuation,
}

impl From<SourceError> for Failure {
    fn from(error: SourceError) -> Self {
        match error {
            SourceError::NotRunning => Self::NotRunning,
            SourceError::OsStatus(-1743 | -1744) => Self::NotPermitted,
            SourceError::Deadline | SourceError::OsStatus(-1712) => Self::Deadline,
            SourceError::Restarted => Self::ProcessChanged,
            SourceError::RestartNeeded => Self::RestartNeeded,
            SourceError::OsStatus(_) | SourceError::Internal => Self::Inventory,
        }
    }
}

impl Failure {
    pub(super) fn check_permission(state: State) -> Result<()> {
        match state {
            State::Ready => Ok(()),
            State::NotRunning => Err(Self::NotRunning),
            State::Refused | State::NotAskedYet => Err(Self::NotPermitted),
            State::Unknown => Err(Self::PermissionUnknown),
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Decision {
    Match,
    NoMatch,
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
