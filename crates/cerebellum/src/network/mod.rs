//! The address policy that tells public addresses from local ones, and the
//! reading of URLs. Neither opens a socket or asks a resolver.

pub use cerebellum_permissions::authorization::address_policy;
pub mod url;

pub use address_policy::{
    fixture as address_policy_fixture, fixture_digest as address_policy_fixture_digest,
    AddressClass, AddressPolicy, AddressPolicyArtifact, AddressPolicyError, PolicyClassLists,
    ADDRESS_POLICY_FIXTURE, ADDRESS_POLICY_SCHEMA,
};
pub use url::{parse_canonical_url, parse_url, CanonicalUrl, UrlParseError};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checked_in_address_policy_is_parseable() {
        let policy = address_policy_fixture().unwrap();
        assert_eq!(policy.artifact().schema, ADDRESS_POLICY_SCHEMA);
        assert_eq!(policy.digest(), address_policy_fixture_digest());
    }
}
