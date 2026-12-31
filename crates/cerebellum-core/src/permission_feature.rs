//! Features reported by the permission setup service and by readers.

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Feature {
    ComputerUse,
    Calendar,
    Reminders,
    Contacts,
    Mail,
    Messages,
    Notes,
}
