//! Interface for keeping a local path out of backups.

use std::path::Path;

/// Why a backup-exclusion tool call did not produce an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolError {
    /// The tool ran past its deadline and was killed.
    TimedOut,
    /// The tool could not be started, exited unsuccessfully, or printed
    /// something this module does not recognise.
    Failed,
    /// This platform has no such tool.
    Unsupported,
}

impl ToolError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TimedOut => "timed_out",
            Self::Failed => "failed",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Keep a path out of the platform backup system.
pub trait BackupExclusion: Send + Sync {
    /// The tool named in a refusal.
    fn tool_name(&self) -> &'static str;
    /// Exclude this item from backups without requiring administrator privileges.
    fn add_exclusion(&self, path: &Path) -> Result<(), ToolError>;
    /// Whether the path currently reads as excluded.
    fn is_excluded(&self, path: &Path) -> Result<bool, ToolError>;
}
