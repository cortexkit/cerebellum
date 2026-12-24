use cerebellum_ability::{
    app_command::{address_eq, address_parts, valid_domain},
    mail_address::same_mail_address,
};
use serde::{Deserialize, Serialize};

use super::Effect;

const PUBLIC_MAIL_DOMAINS: &str = include_str!("../../resources/public-mail-domains.txt");

/// Connected Devices' `self` machine id, not a local device fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct ComputerId(String);

impl ComputerId {
    pub(crate) fn from_connected_devices_self(id: String) -> Option<Self> {
        super::hex128(&id).then_some(Self(id))
    }

    pub(super) fn valid(&self) -> bool {
        super::hex128(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScopeError {
    RecipientsInvalid,
    DomainPublic,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RecipientScope {
    Exact { value: String },
    Domain { value: String },
    Anyone {},
}

impl RecipientScope {
    /// Validate the operator input before doing any Mail reads. The optional
    /// value is permitted only for an exact or a domain scope.
    pub(crate) fn parse(kind: &str, value: Option<&str>) -> Result<Self, ScopeError> {
        match (kind, value) {
            ("exact", Some(value)) if address_parts(value).is_some() => Ok(Self::Exact {
                value: value.into(),
            }),
            ("domain", Some(value)) if valid_domain(value) => {
                let value = value.to_ascii_lowercase();
                if public_domain(&value) {
                    return Err(ScopeError::DomainPublic);
                }
                Ok(Self::Domain { value })
            }
            ("anyone", None) => Ok(Self::Anyone {}),
            _ => Err(ScopeError::RecipientsInvalid),
        }
    }

    pub(super) fn canonical(&self) -> bool {
        match self {
            Self::Exact { value } => address_parts(value).is_some(),
            Self::Domain { value } => {
                valid_domain(value)
                    && !value.bytes().any(|b| b.is_ascii_uppercase())
                    && !public_domain(value)
            }
            Self::Anyone {} => true,
        }
    }

    pub(super) fn covers(&self, effect: Effect, recipient: &str) -> bool {
        match self {
            Self::Exact { value } => effect.names(value, recipient),
            Self::Domain { value } => address_parts(recipient)
                .is_some_and(|(_, domain)| value.eq_ignore_ascii_case(domain)),
            Self::Anyone {} => address_parts(recipient).is_some(),
        }
    }
}

impl Effect {
    /// Whether an address of a rule with this effect names `address`. An Allow
    /// names only the address as the person saw it. A Block names it in upper
    /// and lower case, because most mail systems deliver both to the same person.
    pub(super) fn names(self, in_rule: &str, address: &str) -> bool {
        match self {
            Self::Allow => address_eq(in_rule, address),
            Self::Block => same_mail_address(in_rule, address),
        }
    }
}

fn public_domain(domain: &str) -> bool {
    let registered = crate::public_suffix::registrable_domain(domain);
    PUBLIC_MAIL_DOMAINS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .any(|listed| listed == domain || Some(listed) == registered.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_mail_domains_match_the_plexus_pin() {
        use sha2::{Digest, Sha256};
        assert_eq!(
            format!("{:x}", Sha256::digest(PUBLIC_MAIL_DOMAINS)),
            "2f318389c89eb8c74e7106a5d8f78eaa9d3121256bc29ec8a797e2d8164c189c"
        );
    }

    #[test]
    fn scopes_require_the_right_value_and_public_mail_cannot_be_a_domain_scope() {
        for (kind, value) in [
            ("exact", None),
            ("exact", Some("")),
            ("exact", Some("Name <a@example.org>")),
            ("domain", None),
            ("domain", Some("")),
            ("domain", Some("@example.org")),
            ("anyone", Some("")),
            ("anyone", Some("example.org")),
            ("other", None),
        ] {
            assert_eq!(
                RecipientScope::parse(kind, value),
                Err(ScopeError::RecipientsInvalid)
            );
        }
        for domain in ["Gmail.COM", "mail.gmail.com", "mail.gmx.co.uk"] {
            assert_eq!(
                RecipientScope::parse("domain", Some(domain)),
                Err(ScopeError::DomainPublic)
            );
        }
        assert!(RecipientScope::parse("exact", Some("person@gmail.com")).is_ok());
        let unlisted = "a.test.unlisted-public-suffix-test";
        assert_eq!(
            crate::public_suffix::registrable_domain(unlisted).as_deref(),
            Some("test.unlisted-public-suffix-test")
        );
        assert!(RecipientScope::parse("domain", Some(unlisted)).is_ok());
        assert_eq!(
            RecipientScope::parse("domain", Some("Example.ORG")),
            Ok(RecipientScope::Domain {
                value: "example.org".into()
            })
        );
        assert!(serde_json::from_str::<RecipientScope>(r#"{"kind":"anyone","value":""}"#).is_err());
    }
}
