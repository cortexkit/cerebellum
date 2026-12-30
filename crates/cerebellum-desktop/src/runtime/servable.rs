//! Capabilities admitted by the computer tool's wire handler.

use cerebellum_computer::capability::ComputerCapability;

/// A capability this module can serve, which cannot be constructed any other way.
///
/// A newtype rather than a plain capability because the alternative is a comment
/// claiming that only servable capabilities reach the handler, which nothing
/// enforces: `serve` is public, and a caller holding any capability could pass
/// one that has no implementation. Making the value unconstructible except
/// through the check means the handler's exhaustive match has no arm that exists
/// only to answer a case the type already excludes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Servable(Served);

/// The capabilities with a wire handler. Kept apart from
/// [`ComputerCapability`], so the handler's match covers exactly what it serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Served {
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

impl Servable {
    pub(crate) fn served(self) -> Served {
        self.0
    }

    pub fn capability(self) -> ComputerCapability {
        match self.0 {
            Served::ReadState => ComputerCapability::ReadState,
            Served::PressElement => ComputerCapability::PressElement,
            Served::PressPoint => ComputerCapability::PressPoint,
            Served::WriteText => ComputerCapability::WriteText,
            Served::Type => ComputerCapability::Type,
            Served::Keys => ComputerCapability::Keys,
            Served::TakeoverMove => ComputerCapability::TakeoverMove,
            Served::TakeoverClick => ComputerCapability::TakeoverClick,
            Served::TakeoverDrag => ComputerCapability::TakeoverDrag,
            Served::TakeoverScroll => ComputerCapability::TakeoverScroll,
            Served::Wait => ComputerCapability::Wait,
            Served::OpenApp => ComputerCapability::OpenApp,
            Served::ListApps => ComputerCapability::ListApps,
        }
    }
}

/// The computer-plane capabilities this module can actually serve.
///
/// Returns the capability rather than a boolean so a caller cannot ask about one
/// name and act on another. A capability absent here is one the manifest must
/// not advertise: advertising what cannot be served tells a caller it has a
/// facility that does not exist, and it discovers otherwise only by using it.
///
/// Every capability is listed by name rather than covered by a wildcard, so
/// adding one does not silently make it servable here: the match stops
/// compiling until the new capability is admitted or refused by name. A
/// name outside the current vocabulary never reaches this match.
pub fn servable(name: &str) -> Option<Servable> {
    let served = match ComputerCapability::parse(name)? {
        ComputerCapability::Type => Served::Type,
        ComputerCapability::Keys => Served::Keys,
        ComputerCapability::Wait => Served::Wait,
        ComputerCapability::ReadState => Served::ReadState,
        ComputerCapability::PressElement => Served::PressElement,
        ComputerCapability::PressPoint => Served::PressPoint,
        ComputerCapability::WriteText => Served::WriteText,
        ComputerCapability::TakeoverMove => Served::TakeoverMove,
        ComputerCapability::TakeoverClick => Served::TakeoverClick,
        ComputerCapability::TakeoverDrag => Served::TakeoverDrag,
        ComputerCapability::TakeoverScroll => Served::TakeoverScroll,
        ComputerCapability::OpenApp => Served::OpenApp,
        ComputerCapability::ListApps => Served::ListApps,
    };
    Some(Servable(served))
}
