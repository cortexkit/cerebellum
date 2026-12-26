use cerebellum_ability::app_command::{address_eq, address_parts, valid_domain};
use cingulate_grant::may_be_one_mailbox;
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

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum RecipientScope {
    Exact { value: String },
    Domain { value: String },
    Anyone {},
}

impl RecipientScope {
    /// `None` for anything that isn't an address, a domain or everybody, and for a domain
    /// where anybody can have an address. Everybody has no value.
    pub(crate) fn parse(kind: &str, value: Option<&str>) -> Option<Self> {
        match (kind, value) {
            ("exact", Some(value)) if address_parts(value).is_some() => Some(Self::Exact {
                value: value.into(),
            }),
            ("domain", Some(value)) if valid_domain(value) => {
                let value = value.to_ascii_lowercase();
                (!public_domain(&value)).then_some(Self::Domain { value })
            }
            ("anyone", None) => Some(Self::Anyone {}),
            _ => None,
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
                .is_some_and(|(_, domain)| effect.names_domain(value, domain)),
            Self::Anyone {} => address_parts(recipient).is_some(),
        }
    }
}

impl Effect {
    /// Whether an address of a rule with this effect names `address`. An Allow
    /// names only the address as the person saw it. A Block names every
    /// spelling that may reach the same mailbox, by the same rule as a "Don't
    /// allow" that counts on several computers.
    pub(super) fn names(self, in_rule: &str, address: &str) -> bool {
        match self {
            Self::Allow => address_eq(in_rule, address),
            Self::Block => may_be_one_mailbox(in_rule, address),
        }
    }

    /// The same for a whole domain. Someone who refuses "example.com" doesn't want
    /// emails to "mail.example.com" either, and a refusal that counts on several
    /// computers says so too. An Allow stays with exactly the domain that was shown.
    fn names_domain(self, in_rule: &str, domain: &str) -> bool {
        let below = || {
            domain
                .len()
                .checked_sub(in_rule.len() + 1)
                .is_some_and(|dot| {
                    domain.as_bytes()[dot] == b'.'
                        && domain[dot + 1..].eq_ignore_ascii_case(in_rule)
                })
        };
        in_rule.eq_ignore_ascii_case(domain) || self == Self::Block && below()
    }
}

fn public_domain(domain: &str) -> bool {
    let registered = crate::public_suffix::registrable_domain(domain);
    PUBLIC_MAIL_DOMAINS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .any(|listed| listed == domain || Some(listed) == registered.as_deref())
}

/// Two addresses, and whether a "Don't allow" for one of them also holds for the
/// other.
#[cfg(test)]
pub(crate) const SPELLINGS: &[(&str, &str, bool)] = &[
    ("boss@example.org", "BOSS@Example.ORG", true),
    ("boss@example.org", "boss+x@example.org", true),
    ("Boss+first@example.org", "boss+x+y@example.org", true),
    ("boss+first@example.org", "boss@example.org", true),
    ("boss@example.org", "b.oss@example.org", false),
    ("boss@example.org", "boss2+boss@example.org", false),
    ("boss@example.org", "boss+x@mail.example.org", false),
    ("b.oss@gmail.com", "bo.ss@gmail.com", true),
    ("boss@gmail.com", "B.O.S.S+x@GoogleMail.com", true),
    ("b.oss+x@googlemail.com", "boss@gmail.com", true),
    ("boss@gmail.com", "bos@gmail.com", false),
    ("boss@gmail.com", "boss@mail.gmail.com", false),
    ("boss@gmail.com", "boss@example.org", false),
    ("boss@icloud.com", "Boss@ME.com", true),
    ("boss+x@mac.com", "boss@icloud.com", true),
    ("boss@me.com", "boss@mac.com", true),
    ("b.oss@icloud.com", "boss@me.com", false),
    ("boss@icloud.com", "boss@example.org", false),
    ("boss@icloud.com", "boss@proton.me", false),
    ("bo.ss@proton.me", "B-o_ss+x@ProtonMail.com", true),
    ("boss@pm.me", "b_oss@proton.me", true),
    ("boss@protonmail.com", "bo-ss@pm.me", true),
    ("boss@proton.me", "bos@pm.me", false),
    ("boss@protonmail.ch", "bo.ss@proton.me", true),
    ("boss@yandex.ru", "Boss+x@ya.ru", true),
    ("boss@yandex.com", "boss@yandex.com.tr", true),
    ("boss@yandex.kz", "boss@yandex.by", true),
    ("the.boss@yandex.ru", "the-boss@ya.ru", true),
    ("the.boss@yandex.ru", "theboss@yandex.ru", false),
    ("the.boss@yandex.ru", "the_boss@yandex.ru", false),
    ("boss@yandex.ru", "boss@yandex.example.org", false),
    ("boss@yandex.ru", "boss@mail.yandex.ru", false),
    ("bo-ss@example.org", "boss@example.org", false),
    // Mail can also list a sender that no email can be sent to.
    ("o&neil@example.org", "O&Neil+x@example.org", true),
];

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
    fn only_a_block_names_every_spelling_of_a_mailbox() {
        for (in_rule, address, same) in SPELLINGS {
            for (one, other) in [(in_rule, address), (address, in_rule)] {
                assert_eq!(Effect::Block.names(one, other), *same, "{one} {other}");
                assert!(!Effect::Allow.names(one, other), "{one} {other}");
            }
        }
        assert!(Effect::Allow.names("boss+x@example.org", "boss+x@Example.org"));
    }

    #[test]
    fn only_a_block_for_a_domain_covers_what_is_below_it() {
        let scope = RecipientScope::Domain {
            value: "example.org".into(),
        };
        for (recipient, block, allow) in [
            ("a@example.org", true, true),
            ("a@Example.org", true, true),
            ("a@mail.example.org", true, false),
            ("a@deep.Mail.example.ORG", true, false),
            ("a@notexample.org", false, false),
            ("a@example.org.evil.test", false, false),
            ("a@org", false, false),
        ] {
            assert_eq!(scope.covers(Effect::Block, recipient), block, "{recipient}");
            assert_eq!(scope.covers(Effect::Allow, recipient), allow, "{recipient}");
        }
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
            assert_eq!(RecipientScope::parse(kind, value), None);
        }
        for domain in ["Gmail.COM", "mail.gmail.com", "mail.gmx.co.uk"] {
            assert_eq!(RecipientScope::parse("domain", Some(domain)), None);
        }
        assert!(RecipientScope::parse("exact", Some("person@gmail.com")).is_some());
        let unlisted = "a.test.unlisted-public-suffix-test";
        assert_eq!(
            crate::public_suffix::registrable_domain(unlisted).as_deref(),
            Some("test.unlisted-public-suffix-test")
        );
        assert!(RecipientScope::parse("domain", Some(unlisted)).is_some());
        assert_eq!(
            RecipientScope::parse("domain", Some("Example.ORG")),
            Some(RecipientScope::Domain {
                value: "example.org".into()
            })
        );
        assert!(serde_json::from_str::<RecipientScope>(r#"{"kind":"anyone","value":""}"#).is_err());
    }
}
