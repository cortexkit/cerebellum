//! The source against a stand-in for Mail that answers each event.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::{
    super::{
        assigned::accounts::Account,
        page::{Direction, PageQuery},
        MailWorker,
    },
    raw::{Fact, Value},
    *,
};
use crate::test_support::HANG_GUARD;

use super::for_tests::*;

mod assigned;

fn soon() -> Instant {
    Instant::now() + HANG_GUARD
}

fn query(direction: Direction) -> PageQuery {
    PageQuery {
        direction,
        oldest_second: None,
        newest_second: None,
        after: None,
    }
}
