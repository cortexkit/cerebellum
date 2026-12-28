//! The recorded ending of a consent question.

use serde::{Deserialize, Serialize};

/// The answer to a consent question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentEnding {
    Approved,
    Denied,
    Withdrawn,
    Expired,
}

impl ConsentEnding {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Withdrawn => "withdrawn",
            Self::Expired => "expired",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_ending_keeps_its_recorded_and_displayed_spelling() {
        for (ending, spelling) in [
            (ConsentEnding::Approved, "approved"),
            (ConsentEnding::Denied, "denied"),
            (ConsentEnding::Withdrawn, "withdrawn"),
            (ConsentEnding::Expired, "expired"),
        ] {
            let bytes = format!("\"{spelling}\"");
            assert_eq!(serde_json::to_string(&ending).unwrap(), bytes);
            assert_eq!(
                serde_json::from_str::<ConsentEnding>(&bytes).unwrap(),
                ending
            );
            assert_eq!(ending.as_str(), spelling);
        }
    }
}
