use cerebellum_ability::mail_address::incoming::Fact;

use super::{accounts::Binding, Decide, Failure, Result};
use crate::mail_address::{
    apple::assigned::Checked,
    page::{Direction, PageQuery, Position},
};

/// Only the owner of the decision interprets this value. It changes whenever
/// that decision changes, so a saved position cannot skip work under new rules.
#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Revision(pub String);

pub(crate) struct Scan {
    pub binding: Binding,
    pub revision: Revision,
    pub query: PageQuery,
    pub continuation: Option<Continuation>,
    pub(in crate::mail_address) decide: Box<Decide>,
}

#[derive(Clone, Eq, PartialEq)]
struct Scope {
    binding: Binding,
    revision: Revision,
    direction: Direction,
    oldest_second: Option<i64>,
    newest_second: Option<i64>,
    initial_after: Option<Position>,
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) struct Continuation {
    scope: Box<Scope>,
    after: Option<Position>,
}

impl Scan {
    pub(in crate::mail_address) fn start(&self) -> Result<Continuation> {
        let scope = Scope {
            binding: self.binding.clone(),
            revision: self.revision.clone(),
            direction: self.query.direction,
            oldest_second: self.query.oldest_second,
            newest_second: self.query.newest_second,
            initial_after: self.query.after,
        };
        match &self.continuation {
            Some(saved) if *saved.scope == scope => Ok(saved.clone()),
            Some(_) => Err(Failure::Continuation),
            None => Ok(Continuation {
                after: scope.initial_after,
                scope: Box::new(scope),
            }),
        }
    }
}

impl Continuation {
    pub(in crate::mail_address) fn query(&self) -> PageQuery {
        PageQuery {
            direction: self.scope.direction,
            oldest_second: self.scope.oldest_second,
            newest_second: self.scope.newest_second,
            after: self.after,
        }
    }

    pub(in crate::mail_address) fn advance(&mut self, position: Position) {
        self.after = Some(position);
    }
}

pub(crate) enum ScanPage {
    Complete(ReleasedPage),
    More(ReleasedPage, Continuation),
    Incomplete(#[cfg(test)] Incomplete),
}

pub(crate) struct ReleasedPage {
    pub rows: Vec<Row>,
    /// The checked first listing, including undated and excluded messages.
    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    pub inbox_count: usize,
}

#[cfg(test)]
pub(crate) struct Incomplete {
    pub reason: Failure,
    pub continuation: Continuation,
    _adapter_checked_rows: Vec<Row>,
}

impl ScanPage {
    pub(in crate::mail_address) fn incomplete(
        _reason: Failure,
        _continuation: Continuation,
        _adapter_checked_rows: Vec<Row>,
    ) -> Self {
        Self::Incomplete(
            #[cfg(test)]
            Incomplete {
                reason: _reason,
                continuation: _continuation,
                _adapter_checked_rows,
            },
        )
    }
}

#[cfg(test)]
impl Incomplete {
    pub(in crate::mail_address) fn adapter_checked_rows(&self) -> &[Row] {
        &self._adapter_checked_rows
    }
}

pub(crate) struct Row {
    pub reference: Reference,
}

impl Row {
    pub(in crate::mail_address) fn sender(&self) -> Option<&str> {
        match &self.reference.checked.facts.sender {
            Fact::Value(address) => Some(address),
            Fact::Absent | Fact::Unavailable => None,
        }
    }

    pub(in crate::mail_address) fn subject(&self) -> &str {
        match &self.reference.checked.facts.subject {
            Fact::Value(subject) => subject,
            Fact::Absent | Fact::Unavailable => "",
        }
    }

    pub(in crate::mail_address) fn received_second(&self) -> i64 {
        self.reference.checked.second
    }
}

#[derive(Clone)]
pub(crate) struct Reference {
    pub binding: Binding,
    #[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
    pub revision: Revision,
    pub(in crate::mail_address) checked: Checked,
}
