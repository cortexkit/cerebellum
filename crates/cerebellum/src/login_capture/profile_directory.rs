//! Why the throwaway profile's directory couldn't be made, and what to say
//! about it. The path names the user's account, so it never appears.

use std::io;

use serde_json::{json, Value};

use super::navigate::ONCE_MORE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProfileDirectoryProblem {
    DiskFull,
    /// The person's account may not write there, or the folder that is there
    /// has other permissions than the private ones a capture needs.
    Permissions,
    Unusable,
}

impl From<&io::Error> for ProfileDirectoryProblem {
    fn from(error: &io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Self::DiskFull,
            io::ErrorKind::PermissionDenied => Self::Permissions,
            _ => Self::Unusable,
        }
    }
}

impl ProfileDirectoryProblem {
    pub(super) fn refusal(self) -> Value {
        let (message, remedy) = match self {
            Self::DiskFull => (
                "The temporary folder for this sign-in couldn't be made, because the disk is full.",
                "Tell the person to free some disk space. Capture again only after that.",
            ),
            Self::Permissions => (
                "The temporary folder for this sign-in couldn't be used, because its permissions don't allow it.",
                "Tell the person to check the permissions of their account's temporary folder. Capture again only after that.",
            ),
            Self::Unusable => (
                "The temporary folder for this sign-in couldn't be used.",
                ONCE_MORE,
            ),
        };
        json!({"stage": "profile_directory", "message": message, "remedy": remedy})
    }

    /// The kind of failure as the journal's outcome text names it.
    pub(super) fn kind(self) -> &'static str {
        match self {
            Self::DiskFull => "disk_full",
            Self::Permissions => "permissions",
            Self::Unusable => "unusable",
        }
    }
}
