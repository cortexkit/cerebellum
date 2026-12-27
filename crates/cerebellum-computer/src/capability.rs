//! Desktop action names and the kind of permission each needs.

use crate::platform::ActionKind;

/// A computer capability in the current vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Ord, PartialOrd, Hash)]
pub enum ComputerCapability {
    ReadState,
    PressElement,
    PressPoint,
    WriteText,
    Type,
    Keys,
    TakeoverMove,
    TakeoverClick,
    TakeoverDrag,
    TakeoverScroll,
    Wait,
    ListApps,
    OpenApp,
}

impl ComputerCapability {
    /// The capabilities in the current desktop vocabulary.
    pub const ALL: [Self; 13] = [
        Self::ReadState,
        Self::PressElement,
        Self::PressPoint,
        Self::WriteText,
        Self::Type,
        Self::Keys,
        Self::TakeoverMove,
        Self::TakeoverClick,
        Self::TakeoverDrag,
        Self::TakeoverScroll,
        Self::Wait,
        Self::ListApps,
        Self::OpenApp,
    ];

    pub const fn capability_id(self) -> &'static str {
        match self {
            Self::ReadState => "computer.read_state",
            Self::PressElement => "computer.press_element",
            Self::PressPoint => "computer.press_point",
            Self::WriteText => "computer.write_text",
            Self::Type => "computer.type",
            Self::Keys => "computer.keys",
            Self::TakeoverMove => "computer.takeover_move",
            Self::TakeoverClick => "computer.takeover_click",
            Self::TakeoverDrag => "computer.takeover_drag",
            Self::TakeoverScroll => "computer.takeover_scroll",
            Self::Wait => "computer.wait",
            Self::ListApps => "computer.list_apps",
            Self::OpenApp => "computer.open_app",
        }
    }

    /// The consent lease kind for this action.
    pub const fn action_kind(self) -> ActionKind {
        match self {
            Self::TakeoverDrag => ActionKind::MutateDurable,
            Self::Wait | Self::ReadState | Self::ListApps => ActionKind::Observe,
            Self::OpenApp
            | Self::Type
            | Self::Keys
            | Self::PressElement
            | Self::PressPoint
            | Self::WriteText
            | Self::TakeoverMove
            | Self::TakeoverClick
            | Self::TakeoverScroll => ActionKind::Compose,
        }
    }

    /// The capability with this ID, if it is in the current vocabulary.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|capability| capability.capability_id() == value)
    }
}
