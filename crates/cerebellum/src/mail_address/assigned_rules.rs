//! Compare the checked header facts of one Inbox item with the rules of one
//! assignment. This does not decide which Fonso may read that assignment.

use cerebellum_ability::mail_address::incoming::{Fact, Facts};
use cortexkit_mail_source::{
    Address, Message, Precision, Received, Rule, RuleEntry, RuleHistory, Sender,
};
use serde::Deserialize;

use super::{assigned_fields::decimal_revision, LAST_MAIL_MS};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Earlier {
    revision: String,
    effective_ms: u64,
    until_ms: u64,
    rule: Rule,
}

pub(super) struct Rules {
    address: Address,
    history: RuleHistory,
}

impl Rules {
    pub(super) fn for_check(
        row: &crate::ability_grants::mail_limit::replies::Assignment,
    ) -> Option<(Self, u64)> {
        let effective = row.effective_ms()?;
        let earlier: Vec<Earlier> = serde_json::from_value(row.history().clone()).ok()?;
        let activation = earlier
            .first()
            .map_or(effective, |first| first.effective_ms);
        let rule = serde_json::from_value(row.rule().clone()).ok()?;
        let rules = Self::new(
            row.address(),
            earlier,
            row.revision().to_string(),
            effective,
            rule,
        )?;
        Some((rules, activation / 1_000))
    }

    /// The registry can drop an old prefix, skip pending edits and collapse
    /// edits in the same millisecond. Times must join; numbers need not.
    pub(super) fn new(
        address: &str,
        earlier: Vec<Earlier>,
        revision: String,
        effective_ms: u64,
        rule: Rule,
    ) -> Option<Self> {
        if earlier.len() >= 1_000 || effective_ms > LAST_MAIL_MS {
            return None;
        }
        let address = Address::parse(address).ok()?;
        let mut entries = Vec::with_capacity(earlier.len() + 1);
        let mut previous = 0;
        let mut until = None;
        for entry in earlier {
            let number = decimal_revision(&entry.revision)?;
            if number <= previous
                || entry.effective_ms >= entry.until_ms
                || entry.until_ms > effective_ms
                || until.is_some_and(|end| end != entry.effective_ms)
            {
                return None;
            }
            previous = number;
            until = Some(entry.until_ms);
            entries
                .push(RuleEntry::new(entry.revision, entry.effective_ms as i64, entry.rule).ok()?);
        }
        if decimal_revision(&revision)? <= previous || until.is_some_and(|end| end != effective_ms)
        {
            return None;
        }
        entries.push(RuleEntry::new(revision, effective_ms as i64, rule).ok()?);
        Some(Self {
            address,
            history: RuleHistory::new(entries).ok()?,
        })
    }

    /// `recipient` proves the address selected for this read, not any other
    /// address the same account receives. Pass that exact selection here.
    pub(super) fn admits(&self, selected: &str, facts: &Facts, received_second: i64) -> bool {
        if facts.recipient != Fact::Value(()) {
            return false;
        }
        let Ok(recipient) = Address::parse(selected) else {
            return false;
        };
        let Some(ms) = received_second.checked_mul(1_000) else {
            return false;
        };
        if !(0..=LAST_MAIL_MS as i64).contains(&ms) {
            return false;
        }
        let from = match &facts.sender {
            Fact::Value(s) => Address::parse(s).ok(),
            Fact::Absent | Fact::Unavailable => None,
        };
        let subject = match &facts.subject {
            Fact::Value(s) => Some(s.as_str()),
            Fact::Absent | Fact::Unavailable => None,
        };
        self.history.admits(
            &self.address,
            Message {
                recipients: &[recipient],
                from: from.as_ref().map_or(Sender::Unusable, Sender::One),
                subject,
                received: Some(Received::at(ms, Precision::Second)),
            },
        )
    }
}

#[cfg(test)]
mod tests;
