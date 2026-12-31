use super::{
    accounts::Binding,
    scan::{Reference, Revision, Row},
    Decide, Failure,
};

pub(crate) struct Open {
    pub binding: Binding,
    pub revision: Revision,
    pub reference: Reference,
    pub(in crate::mail_address) decide: Box<Decide>,
}

impl Open {
    pub(in crate::mail_address) fn has_matching_scope(&self) -> bool {
        self.binding == self.reference.binding && self.revision == self.reference.revision
    }
}

pub(crate) enum OpenResult {
    Opened(Box<Opened>),
    Refused,
    Incomplete(Failure),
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
