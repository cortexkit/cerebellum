use sha2::{Digest, Sha256};

/// A point in the order, not a reference to a mail that must still exist.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Position {
    pub received_second: i64,
    pub tie_breaker: [u8; 32],
}

impl Position {
    pub(super) fn for_number(account: &str, number: u64, received_second: i64) -> Self {
        // The fixed-width number is the last eight bytes, so unlike a joined
        // string this input can't confuse two account/number pairs.
        let mut hash = Sha256::new();
        hash.update(account.as_bytes());
        hash.update(number.to_be_bytes());
        Self {
            received_second,
            tie_breaker: hash.finalize().into(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Direction {
    #[cfg(test)]
    OldestFirst,
    NewestFirst,
}

impl Direction {
    pub(crate) fn advances(self, previous: Position, next: Position) -> bool {
        match self {
            #[cfg(test)]
            Self::OldestFirst => previous < next,
            Self::NewestFirst => previous > next,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct PageQuery {
    pub direction: Direction,
    /// Both time bounds are inclusive; `after` is exclusive in either direction.
    pub oldest_second: Option<i64>,
    pub newest_second: Option<i64>,
    pub after: Option<Position>,
    /// The smaller of the page size and the remaining scan allowance.
    pub limit: usize,
}

impl PageQuery {
    pub(crate) fn includes(self, position: Position) -> bool {
        self.oldest_second
            .is_none_or(|t| t <= position.received_second)
            && self
                .newest_second
                .is_none_or(|t| t >= position.received_second)
            && self
                .after
                .is_none_or(|after| self.direction.advances(after, position))
    }
}
