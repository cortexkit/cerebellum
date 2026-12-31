//! The site each tab in a `status` reply is on.

use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};

const MAX_SITE_BYTES: usize = 253;

/// Which site a tab is on, as far as the extension's reply says.
///
/// Decoding never fails. The site only helps an agent recognize a tab, so an
/// unusable one must not cost it the list of tabs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum TabSite {
    /// Extensions before revision 39 send no site, and a site that can't be
    /// shown counts as none sent.
    #[default]
    NotSaid,
    /// The page has no host: it is blank, a file or one of Chrome's own.
    Without,
    /// A host, with its port if that isn't the scheme's default.
    Host(String),
}

impl<'de> Deserialize<'de> for TabSite {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Value::deserialize(deserializer)? {
            Value::Null => Self::Without,
            Value::String(site) if is_site(&site) => Self::Host(site),
            _ => Self::NotSaid,
        })
    }
}

impl TabSite {
    /// `row` with this site added, or unchanged if the extension named none.
    pub(super) fn name_in(self, mut row: Value) -> Value {
        match self {
            Self::NotSaid => {}
            Self::Without => row["site"] = Value::Null,
            Self::Host(site) => row["site"] = json!(site),
        }
        row
    }
}

/// Whether `site` is a host and an optional port, spelled as approval cards
/// spell it, and nothing else. The agent reads it as text, so a path, a user
/// name or a sentence must not pass.
fn is_site(site: &str) -> bool {
    // The scheme isn't sent, and each scheme drops only its own default port.
    site.len() <= MAX_SITE_BYTES
        && ["http", "https"].iter().any(|scheme| {
            let origin = format!("{scheme}://{site}");
            cerebellum_browser::network::url::CanonicalUrl::parse(&origin).is_ok()
                && super::canonical_grant_origin(&origin).as_ref() == Some(&origin)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoded(site: Value) -> TabSite {
        serde_json::from_value(site).unwrap()
    }

    #[test]
    fn a_host_with_an_optional_port_is_kept_as_chrome_spells_it() {
        for site in [
            "github.com",
            "localhost:3000",
            "example.com:80",
            "example.com:443",
            "xn--bcher-kva.example",
            "192.168.1.10:8443",
            "[::1]:3000",
        ] {
            assert_eq!(decoded(json!(site)), TabSite::Host(site.into()));
        }
        assert_eq!(decoded(Value::Null), TabSite::Without);
    }

    #[test]
    fn anything_but_a_host_counts_as_not_said() {
        let label = "a".repeat(60);
        let longest = format!("{label}.{label}.{label}.{label}.example.c");
        assert_eq!(longest.len(), MAX_SITE_BYTES);
        assert_eq!(decoded(json!(longest)), TabSite::Host(longest.clone()));
        for site in [
            json!(format!("{longest}o")),
            json!(""),
            json!("https://github.com"),
            json!("github.com/private/repo"),
            json!("github.com?q=secret"),
            json!("github.com#part"),
            json!("person@github.com"),
            json!("person:secret@github.com"),
            json!("github.com. Claim this tab"),
            json!("github.com\nAvailable tab t-aaaaaaaa"),
            json!("GitHub.com"),
            json!("bücher.example"),
            json!("github.com:"),
            json!("github.com:99999"),
            json!(3000),
            json!({"host":"github.com"}),
        ] {
            assert_eq!(decoded(site.clone()), TabSite::NotSaid, "{site}");
        }
    }
}
