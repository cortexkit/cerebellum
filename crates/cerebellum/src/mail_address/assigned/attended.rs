use cerebellum_ability::mail_address::{incoming, valid_mail_address};

use super::{
    accounts::{Account, Property},
    Decision,
};

const ADDRESS: &str = "billing@example.com";
const SERVER: &str = "127.0.0.1";

/// Count raw accounts, not picker rows: an account without addresses has no row.
pub(in crate::mail_address) fn only_fixture(accounts: &[Account]) -> bool {
    let [account] = accounts else {
        return false;
    };
    matches!(account.enabled, Property::Value(true))
        && matches!(&account.incoming_server, Property::Value(Some(server)) if server == SERVER)
        && matches!(&account.addresses, Property::Value(addresses)
            if matches!(addresses.as_slice(), [Some(address)] if address.eq_ignore_ascii_case(ADDRESS)))
}

pub(in crate::mail_address) fn decide(facts: &incoming::Facts, _: i64) -> Decision {
    if matches!(&facts.sender, incoming::Fact::Value(sender) if valid_mail_address(sender)
        && sender.split_once('@').is_some_and(|(_, domain)| domain.eq_ignore_ascii_case("example.com")))
    {
        Decision::Match
    } else {
        Decision::NoMatch
    }
}
