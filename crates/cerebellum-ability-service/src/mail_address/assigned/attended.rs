#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
use cerebellum_ability::mail_address::{incoming, valid_mail_address};

use super::accounts::{Account, Property};
#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
use super::Decision;

const ADDRESS: &str = "billing@example.com";
const SERVER: &str = "127.0.0.1";

/// Count raw accounts, not picker rows: an account without addresses has no row.
#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
pub(in crate::mail_address) fn only_fixture(accounts: &[Account]) -> bool {
    let [account] = accounts else {
        return false;
    };
    is_fixture_account(account, ADDRESS)
}

fn is_fixture_account(account: &Account, expected: &str) -> bool {
    matches!(account.enabled, Property::Value(true))
        && matches!(&account.incoming_server, Property::Value(Some(server)) if server == SERVER)
        && matches!(&account.addresses, Property::Value(addresses)
            if matches!(addresses.as_slice(), [Some(address)] if address.eq_ignore_ascii_case(expected)))
}

#[cfg(any(
    any(test, ability_fixtures),
    all(feature = "desk-probe", mail_source_reviewed)
))]
pub(in crate::mail_address) fn only_pair(accounts: &[Account]) -> bool {
    let [first, second] = accounts else {
        return false;
    };
    [(first, second), (second, first)]
        .iter()
        .any(|(billing, orders)| {
            is_fixture_account(billing, ADDRESS) && is_fixture_account(orders, "orders@example.com")
        })
}

#[cfg(any(test, all(feature = "desk-probe", target_os = "macos")))]
pub(in crate::mail_address) fn decide(facts: &incoming::Facts, _: i64) -> Decision {
    if matches!(&facts.sender, incoming::Fact::Value(sender) if valid_mail_address(sender)
        && sender.split_once('@').is_some_and(|(_, domain)| domain.eq_ignore_ascii_case("example.com")))
    {
        Decision::Match
    } else {
        Decision::NoMatch
    }
}
