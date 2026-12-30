use crate::journal::{CallOriginRecord, JournalIdentity, OriginCarrier};
use serde::Serialize;

// Diagnostic labels should fit in one short, bounded field.
const LABEL: usize = 64;
// Conversation keys can combine a scope, an epoch and multiple stamped IDs.
const SESSION: usize = 128;
// A DNS name may use 253 bytes before the scheme and port are added.
const ORIGIN: usize = 270;

fn safe<'a>(value: &'a str, max: usize, punctuation: &[u8], upper: bool) -> &'a str {
    let allowed = |b: u8| {
        (b.is_ascii_alphanumeric() && (upper || !b.is_ascii_uppercase()))
            || punctuation.contains(&b)
    };
    if (1..=max).contains(&value.len()) && value.bytes().all(allowed) {
        value
    } else {
        "other"
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Code(String);
impl Code {
    /// Codes are short machine labels, not messages or tool arguments.
    pub fn new(value: &str) -> Self {
        Self(safe(value, LABEL, b"_.", false).into())
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Place(PlaceKind);
#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
enum PlaceKind {
    Site(String),
    App(String),
    Ability(String),
    Unknown(&'static str),
}
impl Place {
    /// Credentials and anything after the authority are not diagnostic data.
    pub fn site(url: &str) -> Self {
        // HTTP parsers can treat a backslash as a path separator, not user info.
        let origin = reduce_url_to_origin(url.split('\\').next().unwrap_or_default());
        let host = origin.split_once("://").map_or("null", |(_, host)| host);
        let valid = if host.starts_with('[') {
            host.parse::<std::net::SocketAddr>().is_ok()
                || format!("{host}:80").parse::<std::net::SocketAddr>().is_ok()
        } else {
            host.split_once(':')
                .is_none_or(|(_, p)| p.parse::<u16>().is_ok())
        };
        if !valid {
            return Self::unknown();
        }
        Self(PlaceKind::Site(
            safe(&origin, ORIGIN, b".:-/[]", false).into(),
        ))
    }
    pub fn app(identifier: &str) -> Self {
        let leaf = identifier.rsplit(['/', '\\']).next().unwrap_or_default();
        Self(PlaceKind::App(safe(leaf, LABEL, b"._-", true).into()))
    }
    /// Only pass the name of a resolved package or a declared ability token.
    pub fn ability(token: &str) -> Self {
        Self(PlaceKind::Ability(
            safe(token, LABEL, b"/_.@-", false).into(),
        ))
    }
    pub fn unknown() -> Self {
        Self(PlaceKind::Unknown("other"))
    }
}

/// Keep only the HTTP(S) origin for the activity note, not credentials or paths.
fn reduce_url_to_origin(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => return "null".to_string(),
    };
    if scheme != "http" && scheme != "https" {
        return "null".to_string();
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, value)| value);
    if authority.is_empty() {
        return "null".to_string();
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let Some(close) = stripped.find(']') else {
            return "null".to_string();
        };
        (
            &authority[..close + 2],
            authority[close + 2..].strip_prefix(':'),
        )
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };
    if host.is_empty() {
        return "null".to_string();
    }
    let host = host.to_ascii_lowercase();
    let default_port = if scheme == "http" { "80" } else { "443" };
    match port {
        Some(port) if !port.is_empty() && port != default_port => {
            format!("{scheme}://{host}:{port}")
        }
        _ => format!("{scheme}://{host}"),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Who(Box<Attribution>);
#[derive(Clone, Debug, Serialize)]
struct Attribution {
    agent: String,
    session: String,
    by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    flow: Option<String>,
}
impl Who {
    /// Attribute calls using the admitted identity and optional automation flow ID.
    pub fn new(identity: &JournalIdentity, flow: Option<&str>) -> Self {
        Self::for_call(
            &identity.agent_project_id,
            &identity.conversation_key,
            &identity.principal,
            &identity.origin,
            flow,
        )
    }

    /// Attribute a note from a call, as stamped on its admitted route.
    pub fn for_call(
        agent: &str,
        session: &str,
        principal: &str,
        origin: &CallOriginRecord,
        flow: Option<&str>,
    ) -> Self {
        let caller = match origin {
            CallOriginRecord::Relayed {
                carrier: OriginCarrier::Reserved { module_id },
                ..
            } => module_id,
            _ => principal.strip_prefix("reserved:").unwrap_or(principal),
        };
        Self::attributed(agent, session, caller, flow)
    }

    /// Attribute maintenance done by the module, not by a live call.
    pub fn module(agent: Option<&str>) -> Self {
        Self::attributed(agent.unwrap_or("other"), "other", "cerebellum", None)
    }

    fn attributed(agent: &str, session: &str, caller: &str, flow: Option<&str>) -> Self {
        let id = |value, limit| safe(value, limit, b"_.:-", true).to_owned();
        Self(Box::new(Attribution {
            agent: id(agent, LABEL),
            session: id(session, SESSION),
            by: id(caller, LABEL),
            flow: flow.map(|value| id(value, LABEL)),
        }))
    }
}

/// A bounded diagnostic fact: names must come from static key, role or mode labels.
#[derive(Clone, Debug)]
pub enum Detail {
    Key(&'static str),
    Element(&'static str),
    Fronting(&'static str),
    ItemsRead(usize),
    Reason(Code),
    Cause(Code),
}
impl Detail {
    pub(super) fn field(self) -> (&'static str, serde_json::Value) {
        use serde_json::json;
        let label = |value| json!(safe(value, LABEL, b"_.-+", true));
        match self {
            Self::Key(value) => ("key", label(value)),
            Self::Element(value) => ("element", label(value)),
            Self::Fronting(value) => ("fronting", label(value)),
            Self::ItemsRead(value) => ("items", json!(value)),
            Self::Reason(value) => ("reason", json!(value)),
            Self::Cause(value) => ("cause", json!(value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::reduce_url_to_origin;

    #[test]
    fn origin_drops_login_material_path_query_and_fragment() {
        assert_eq!(
            reduce_url_to_origin(
                "https://user:password@HOST.example:8443/private?code=secret#fragment"
            ),
            "https://host.example:8443"
        );
        assert_eq!(
            reduce_url_to_origin("https://host.example:443/private"),
            "https://host.example"
        );
        assert_eq!(
            reduce_url_to_origin("http://[::1]:80/private"),
            "http://[::1]"
        );
        assert_eq!(reduce_url_to_origin("file:///private"), "null");
    }
}
