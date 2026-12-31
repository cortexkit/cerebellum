use super::scan::Row;
#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
use super::{
    accounts::Binding,
    scan::{Reference, Revision},
    Decide,
};

#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
pub(crate) struct Open {
    pub binding: Binding,
    pub revision: Revision,
    pub reference: Reference,
    pub(in crate::mail_address) decide: Box<Decide>,
}

#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
impl Open {
    pub(in crate::mail_address) fn has_matching_scope(&self) -> bool {
        self.binding == self.reference.binding && self.revision == self.reference.revision
    }
}

#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
pub(crate) enum OpenResult {
    Opened(Box<Opened>),
    Refused,
    Incomplete(#[cfg(test)] super::Failure),
}

pub(crate) struct Opened {
    pub row: Row,
    pub body: Body,
}

pub(crate) enum Body {
    Text(String),
    NoText,
    Undecodable,
}
