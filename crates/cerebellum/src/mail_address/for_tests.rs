pub(crate) use super::{
    apple::{
        for_tests::{
            assigned::{sample, trial_with, Trial},
            some_text,
            source::{confirmed_batch, first, reply, row, A, B, ONE, OTHER, TWO},
            Event, Fake, Letter, Mail, ADDRESS,
        },
        raw::{EventError, Fact, Value},
    },
    assigned::accounts::Property,
};

pub(crate) fn last_mail_second() -> u64 {
    super::LAST_MAIL_MS / 1_000
}
