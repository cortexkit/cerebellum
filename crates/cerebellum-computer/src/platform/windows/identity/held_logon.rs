//! One proof of the console logon for all programs of one reading.
//!
//! Proving who is signed in at the console checks the signature of Windows'
//! own shell, which costs more than most other readings, and it says the same
//! for every program that is read in the same moment. It is never kept from
//! one reading to the next.

/// When the logon is compared with its proof again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Recheck {
    /// After each program, for a caller that uses a program's identity before
    /// the whole reading is over.
    EachProgram,
    /// Once, after the last program. Nothing may be used before
    /// [`HeldLogon::finish`] succeeds.
    AtEnd,
}

pub(super) struct HeldLogon<L> {
    held: Option<L>,
    recheck: Recheck,
}

impl<L> HeldLogon<L> {
    pub(super) fn new(recheck: Recheck) -> Self {
        Self {
            held: None,
            recheck,
        }
    }

    /// The logon, proven with `prove` by the first program that needs it. A
    /// failed proof isn't kept, so the next program tries again.
    pub(super) fn get<E>(&mut self, prove: impl FnOnce() -> Result<L, E>) -> Result<&L, E> {
        let held = match self.held.take() {
            Some(held) => held,
            None => prove()?,
        };
        Ok(self.held.insert(held))
    }

    /// The logon that an earlier step of the same program has proven.
    pub(super) fn held(&self) -> Option<&L> {
        self.held.as_ref()
    }

    /// Call when the readings of one program are done.
    pub(super) fn after_program<E>(
        &mut self,
        recheck: impl FnOnce(&L) -> Result<(), E>,
    ) -> Result<(), E> {
        match self.recheck {
            Recheck::EachProgram => self.compare(recheck),
            Recheck::AtEnd => Ok(()),
        }
    }

    /// Call when all programs are read. A logon that changed makes every one
    /// of their identities worthless.
    pub(super) fn finish<E>(&mut self, recheck: impl FnOnce(&L) -> Result<(), E>) -> Result<(), E> {
        match self.recheck {
            Recheck::EachProgram => Ok(()),
            Recheck::AtEnd => self.compare(recheck),
        }
    }

    fn compare<E>(&mut self, recheck: impl FnOnce(&L) -> Result<(), E>) -> Result<(), E> {
        let Some(held) = &self.held else {
            return Ok(());
        };
        let result = recheck(held);
        if result.is_err() {
            self.held = None;
        }
        result
    }
}

#[cfg(test)]
#[path = "held_logon_tests.rs"]
mod tests;
