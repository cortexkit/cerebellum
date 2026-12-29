//! Correlation ranges for module-originated channel-zero requests.

use std::sync::atomic::{AtomicU64, Ordering};
use subc_protocol::{Flags, Priority};

/// Module-originated channel-0 correlations are partitioned by request family.
/// Each discriminant starts a range and ends the preceding one. An answer is
/// matched to its request by number alone, so two families must never share one.
#[repr(u64)]
#[derive(Clone, Copy, Debug)]
pub(crate) enum CorrelationRange {
    /// Requests that open or close the permission guide.
    PermissionSetup = 1 << 36,
    Scope = 1 << 40,
    Claim = 1 << 48,
    Launch = 1 << 52,
    Config = 1 << 56,
    Operator = 1 << 63,
}

impl CorrelationRange {
    const fn last(self) -> u64 {
        match self {
            Self::PermissionSetup => Self::Scope as u64 - 1,
            Self::Scope => Self::Claim as u64 - 1,
            Self::Claim => Self::Launch as u64 - 1,
            Self::Launch => Self::Config as u64 - 1,
            Self::Config => Self::Operator as u64 - 1,
            Self::Operator => u64::MAX,
        }
    }

    pub(crate) fn contains(self, corr: u64) -> bool {
        (self as u64..=self.last()).contains(&corr)
    }
}

pub(crate) struct Correlations {
    // Store the last issued value so even the operator range can issue its
    // inclusive endpoint without needing an out-of-range exhaustion sentinel.
    last_allocated: AtomicU64,
    last: u64,
}

impl Correlations {
    pub(crate) const fn new(range: CorrelationRange) -> Self {
        Self {
            last_allocated: AtomicU64::new(range as u64 - 1),
            last: range.last(),
        }
    }

    pub(crate) fn allocate(&self) -> Option<u64> {
        self.last_allocated
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                last.checked_add(1).filter(|next| *next <= self.last)
            })
            .ok()
            .map(|previous| previous + 1)
    }

    #[cfg(test)]
    pub(crate) fn seed_last_allocated(&mut self, last: u64) {
        *self.last_allocated.get_mut() = last;
    }
}

/// Control-channel flags: not binary, passive priority, not last.
pub fn control_flags() -> Flags {
    Flags::new(false, Priority::Passive, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn correlation_boundary_preserves_all_first_values() {
        for (range, first) in [
            (CorrelationRange::PermissionSetup, 1 << 36),
            (CorrelationRange::Scope, 1 << 40),
            (CorrelationRange::Claim, 1 << 48),
            (CorrelationRange::Launch, 1 << 52),
            (CorrelationRange::Config, 1 << 56),
            (CorrelationRange::Operator, 1 << 63),
        ] {
            let correlations = Correlations::new(range);
            assert_eq!(correlations.allocate(), Some(first));
            assert_eq!(correlations.allocate(), Some(first + 1));
        }
    }

    #[test]
    fn no_two_correlation_ranges_overlap() {
        use CorrelationRange::{Claim, Config, Launch, Operator, PermissionSetup, Scope};
        let all = [PermissionSetup, Scope, Claim, Launch, Config, Operator];
        for (index, range) in all.into_iter().enumerate() {
            // A new range does not compile here until it is added to `all`.
            match range {
                PermissionSetup | Scope | Claim | Launch | Config | Operator => {}
            }
            assert!(range as u64 <= range.last(), "{range:?} is empty");
            for other in &all[index + 1..] {
                assert!(
                    range.last() < *other as u64 || other.last() < range as u64,
                    "{range:?} and {other:?} share numbers"
                );
            }
        }
    }
}
