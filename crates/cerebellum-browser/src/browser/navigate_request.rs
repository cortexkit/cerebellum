use super::{
    bounded_string, optional_integer, parse_severity, required_string, BrowserError, BrowserPlane,
    DEFAULT_READ_PAGE_MAX_BYTES,
};
use crate::browser_session::NavigationWait;
use cerebellum_permissions::authorization::Severity;
use serde_json::Value;

pub(crate) struct NavigateRequest<'a> {
    pub(crate) url: &'a str,
    pub(crate) scheme: &'a str,
    pub(crate) read_page: bool,
    pub(crate) read_max_bytes: usize,
    pub(crate) wait: NavigationWait,
    pub(crate) requested_severity: Severity,
}

impl BrowserPlane {
    /// Validate the navigation before the caller checks the destination's site grant.
    #[doc(hidden)]
    pub async fn validated_navigation_url<'a>(
        &self,
        args: &'a Value,
    ) -> Result<&'a str, BrowserError> {
        Ok(NavigateRequest::parse(self, args).await?.url)
    }
}

impl<'a> NavigateRequest<'a> {
    pub(crate) async fn parse(plane: &BrowserPlane, args: &'a Value) -> Result<Self, BrowserError> {
        let object = plane
            .validate_request(
                args,
                &[
                    "url",
                    "intent",
                    "wait",
                    "severity",
                    "read_page",
                    "max_bytes",
                ],
            )
            .await?;
        let url = required_string(object, "url", 1, 4096)?;
        let _intent = bounded_string(object, "intent", 0, 512)?;
        let invalid = |field: &str, reason_code| BrowserError::InvalidRequest {
            field: field.into(),
            reason_code,
        };
        let read_page = match object.get("read_page") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => return Err(invalid("read_page", "wrong_type")),
        };
        let read_max_bytes = optional_integer(object, "max_bytes", 1, 262_144)?.unwrap_or(
            if cerebellum_core::call_context::program() {
                262_144
            } else {
                DEFAULT_READ_PAGE_MAX_BYTES
            },
        ) as usize;
        let wait = match object.get("wait") {
            None => NavigationWait::Settle,
            Some(Value::String(value)) if value == "settle" => NavigationWait::Settle,
            Some(Value::String(value)) if value == "none" => NavigationWait::None,
            Some(Value::String(_)) => return Err(invalid("wait", "unsupported_value")),
            Some(_) => return Err(invalid("wait", "wrong_type")),
        };
        let requested_severity = parse_severity(object)?;
        let scheme = url.split_once(':').map_or("", |(scheme, _)| scheme);
        if scheme.is_empty()
            || !url.contains("://")
            || scheme.len() > 64
            || scheme.bytes().any(|byte| {
                !byte.is_ascii_lowercase()
                    && !byte.is_ascii_digit()
                    && byte != b'+'
                    && byte != b'-'
                    && byte != b'.'
            })
        {
            return Err(invalid("url", "unsupported_value"));
        }
        let authority = url
            .split_once("://")
            .and_then(|(_, rest)| rest.split(['/', '?', '#']).next())
            .unwrap_or_default();
        if authority.is_empty() || authority.bytes().any(|byte| byte.is_ascii_whitespace()) {
            return Err(invalid("url", "unsupported_value"));
        }
        if url.contains('@')
            && url.find("//").is_some_and(|start| {
                url[start + 2..]
                    .split('/')
                    .next()
                    .is_some_and(|authority| authority.contains('@'))
            })
        {
            return Err(invalid("url", "unsupported_value"));
        }
        Ok(Self {
            url,
            scheme,
            read_page,
            read_max_bytes,
            wait,
            requested_severity,
        })
    }
}
