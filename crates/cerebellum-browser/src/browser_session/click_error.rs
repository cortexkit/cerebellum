use super::{NavigationDriveError, ViewportRefusal};

pub use crate::browser::navigation::shown::ClickExpectation;

#[derive(Debug, Clone, PartialEq)]
pub enum ClickDriveError {
    NoPosition,
    Intercepted(serde_json::Value),
    ClassificationChanged,
    TargetChanged { remedy: String, focused: bool },
    OutsideViewportAfterScroll(ViewportRefusal),
    Navigation(NavigationDriveError),
}

impl ClickDriveError {
    pub(crate) fn words_changed(
        change: crate::browser::navigation::shown::Changed,
        focused: bool,
    ) -> Self {
        Self::TargetChanged {
            remedy: if focused {
                change.after_focus()
            } else {
                change.remedy()
            },
            focused,
        }
    }
}
