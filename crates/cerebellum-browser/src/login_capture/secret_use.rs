//! One deadline-bounded `secret.use` on a fresh supervised claustrum route.
//!
//! Unlike cookie deposit, the response contains material. JSON strings are
//! decoded by the small closed-shape reader below: even escaped strings are
//! built directly in zeroizing storage, not in serde's ordinary scratch buffer.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use zeroize::Zeroizing;

use super::vault::{BoxFuture, CookieVault, VaultReachError};
use crate::browser::fill::{
    Approval, LoginMaterial, LoginMaterialSource, LoginVaultFeatures, LoginVaultFeaturesFuture,
    PendingLimitReason, SecretUseAnswer, SecretUseRefusalReason, SecretUseRequest, SourceFuture,
    SourceUnavailable, VaultCard,
};
use cerebellum_core::peer_route::CATALOG_DEADLINE;

/// Includes connection, authentication, route opening, and the single reply.
pub const SECRET_USE_DEADLINE: Duration = Duration::from_secs(15);

#[doc(hidden)]
pub enum CatalogQuery {
    VaultFeatures,
    AnnouncesAnswers,
}

/// Read a peer's declaration from the module's current daemon connection.
#[doc(hidden)]
pub trait VaultCatalog: Send + Sync {
    fn query(&self, query: CatalogQuery) -> BoxFuture<'_, Option<[bool; 2]>>;
}

pub struct VaultLoginSource {
    vault: Arc<dyn CookieVault>,
    deadline: Duration,
    catalog: Option<Arc<dyn VaultCatalog>>,
    last_features: Mutex<LoginVaultFeatures>,
}

impl VaultLoginSource {
    pub fn new(vault: Arc<dyn CookieVault>, deadline: Duration) -> Self {
        Self {
            vault,
            deadline,
            catalog: None,
            last_features: Mutex::default(),
        }
    }

    #[doc(hidden)]
    pub fn with_catalog(mut self, catalog: Arc<dyn VaultCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    async fn read_features(
        &self,
        provides: impl Future<Output = Option<[bool; 2]>>,
    ) -> LoginVaultFeatures {
        let reported = tokio::time::timeout(CATALOG_DEADLINE, provides).await;
        let mut last = self
            .last_features
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        // A missed catalog reply must not change who a question covers, or the
        // vault can open a second card for the same login.
        if let Ok(Some([workers_choice, edit])) = reported {
            *last = LoginVaultFeatures {
                workers_choice,
                edit,
            };
        }
        *last
    }
}

impl LoginMaterialSource for VaultLoginSource {
    fn enabled(&self) -> bool {
        self.catalog.is_none() || crate::browser::fill::FILL_LOGIN_ENABLED
    }

    fn features(&self) -> LoginVaultFeaturesFuture<'_> {
        Box::pin(async {
            let Some(catalog) = &self.catalog else {
                return LoginVaultFeatures::default();
            };
            self.read_features(catalog.query(CatalogQuery::VaultFeatures))
                .await
        })
    }

    fn announces_answers(&self) -> Pin<Box<dyn Future<Output = bool> + Send + '_>> {
        Box::pin(async {
            let Some(catalog) = &self.catalog else {
                return false;
            };
            let [announces, _] = tokio::time::timeout(
                CATALOG_DEADLINE,
                catalog.query(CatalogQuery::AnnouncesAnswers),
            )
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
            announces
        })
    }

    fn secret_use(&self, request: &SecretUseRequest) -> SourceFuture<'_> {
        let body = encode_request(request);
        Box::pin(async move {
            if !self.enabled() {
                return Ok(SecretUseAnswer::Refused { reason: None });
            }
            tokio::time::timeout(self.deadline, async {
                let mut route = match self.vault.open().await {
                    Ok(route) => route,
                    Err(error) if unavailable(&error) => return Err(SourceUnavailable),
                    Err(_) => return Ok(SecretUseAnswer::Refused { reason: None }),
                };
                match route.call(&body).await {
                    Ok(reply) => Ok(SecretUseAnswer::from_wire(Zeroizing::new(reply))),
                    Err(error) if unavailable(&error) => Err(SourceUnavailable),
                    Err(_) => Ok(SecretUseAnswer::Refused { reason: None }),
                }
                // Dropping the route closes its connection, also on cancellation.
            })
            .await
            .unwrap_or(Err(SourceUnavailable))
        })
    }
}

fn unavailable(error: &VaultReachError) -> bool {
    match error {
        VaultReachError::Unreachable | VaultReachError::Claim(_) => true,
        VaultReachError::RouteRefused { code } | VaultReachError::CallFailed { code } => {
            code.as_deref().is_none_or(|code| {
                matches!(
                    code,
                    "unknown_module"
                        | "module_warming"
                        | "module_reloading"
                        | "target_unavailable"
                        | "module_timeout"
                        | "route_closed"
                        | "unknown_channel"
                        | "stale_route_epoch"
                )
            })
        }
    }
}

#[derive(Serialize)]
struct Params<'a> {
    name: &'a str,
    coverage: &'static str,
    stamp: &'a serde_json::Value,
    target: Target<'a>,
}

#[derive(Serialize)]
struct Target<'a> {
    origin: &'a str,
}

/// Closed params, in contract order. The stamp is relayed without reconstruction.
pub fn encode_params(request: &SecretUseRequest) -> Vec<u8> {
    serde_json::to_vec(&Params {
        name: &request.name,
        coverage: request.coverage.as_str(),
        stamp: &request.stamp,
        target: Target {
            origin: &request.origin,
        },
    })
    .expect("JSON values and strings serialize")
}

fn encode_request(request: &SecretUseRequest) -> Vec<u8> {
    let mut body = b"{\"method\":\"secret.use\",\"params\":".to_vec();
    body.extend(encode_params(request));
    body.push(b'}');
    body
}

/// The member of a released login that says the person's permission was given for
/// signing in. Only this constant knows its name.
const SIGN_IN: &str = "sign_in";

/// No material is deserialized through serde: its escape decoder uses an
/// ordinary Vec. The input is owned by a Zeroizing buffer at the caller, and
/// every decoded string (including unknown keys) starts in Zeroizing storage.
pub(crate) fn decode_reply(bytes: &[u8]) -> SecretUseAnswer {
    let mut reader = Reader { bytes, at: 0 };
    reader
        .reply()
        .filter(|_| reader.end())
        .unwrap_or(SecretUseAnswer::Refused { reason: None })
}

enum Atom {
    Text(Zeroizing<String>),
    Number(u64),
    Flag(bool),
    Error(SecretUseAnswer),
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    fn space(&mut self) {
        while self
            .bytes
            .get(self.at)
            .is_some_and(|b| b" \n\r\t".contains(b))
        {
            self.at += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        self.space();
        if self.bytes.get(self.at) != Some(&byte) {
            return None;
        }
        self.at += 1;
        Some(())
    }

    fn end(&mut self) -> bool {
        self.space();
        self.at == self.bytes.len()
    }

    fn hex(&mut self) -> Option<u16> {
        let mut n = 0;
        for _ in 0..4 {
            let digit = (*self.bytes.get(self.at)? as char).to_digit(16)?;
            n = n * 16 + digit as u16;
            self.at += 1;
        }
        Some(n)
    }

    fn text(&mut self) -> Option<Zeroizing<String>> {
        self.eat(b'"')?;
        // Decoded UTF-8 cannot exceed the remaining encoded bytes. Reserving
        // that bound once prevents reallocations leaving old secret allocations.
        let mut out = Zeroizing::new(String::with_capacity(self.bytes.len() - self.at));
        loop {
            let byte = *self.bytes.get(self.at)?;
            self.at += 1;
            match byte {
                b'"' => return Some(out),
                b'\\' => {
                    let escape = *self.bytes.get(self.at)?;
                    self.at += 1;
                    out.push(match escape {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let first = self.hex()?;
                            let code = if (0xd800..=0xdbff).contains(&first) {
                                if self.bytes.get(self.at..self.at + 2)? != b"\\u" {
                                    return None;
                                }
                                self.at += 2;
                                let second = self.hex()?;
                                if !(0xdc00..=0xdfff).contains(&second) {
                                    return None;
                                }
                                0x10000 + ((first as u32 - 0xd800) << 10) + (second as u32 - 0xdc00)
                            } else {
                                first as u32
                            };
                            char::from_u32(code)?
                        }
                        _ => return None,
                    });
                }
                0..=0x1f => return None,
                0x20..=0x7f => out.push(byte as char),
                _ => {
                    let start = self.at - 1;
                    let len = match byte {
                        0xc2..=0xdf => 2,
                        0xe0..=0xef => 3,
                        0xf0..=0xf4 => 4,
                        _ => return None,
                    };
                    let raw = std::str::from_utf8(self.bytes.get(start..start + len)?).ok()?;
                    out.push_str(raw);
                    self.at = start + len;
                }
            }
        }
    }

    fn number(&mut self) -> Option<u64> {
        self.space();
        let start = self.at;
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        let raw = self.bytes.get(start..self.at)?;
        if raw.is_empty() || (raw.len() > 1 && raw[0] == b'0') {
            return None;
        }
        std::str::from_utf8(raw).ok()?.parse().ok()
    }

    /// Any value: whether it is `true`. A value of another type is no such
    /// statement, and must not keep the login from being filled.
    fn flag(&mut self) -> Option<bool> {
        self.space();
        let rest = self.bytes.get(self.at..)?;
        for (word, meaning) in [(&b"true"[..], true), (b"false", false), (b"null", false)] {
            if rest.starts_with(word) {
                self.at += word.len();
                return Some(meaning);
            }
        }
        match rest.first()? {
            b'"' => self.text().map(|_| ()),
            b'{' => self.object(|reader, _| reader.flag()).map(|_| ()),
            b'[' => self.list(),
            _ => self.any_number(),
        }?;
        Some(false)
    }

    fn list(&mut self) -> Option<()> {
        self.eat(b'[')?;
        if self.eat(b']').is_some() {
            return Some(());
        }
        loop {
            self.flag()?;
            if self.eat(b']').is_some() {
                return Some(());
            }
            self.eat(b',')?;
        }
    }

    /// A number in any JSON form. Its value doesn't matter.
    fn any_number(&mut self) -> Option<()> {
        let start = self.at;
        while self
            .bytes
            .get(self.at)
            .is_some_and(|byte| byte.is_ascii_digit() || b"+-.eE".contains(byte))
        {
            self.at += 1;
        }
        serde_json::from_slice::<serde_json::Number>(self.bytes.get(start..self.at)?)
            .ok()
            .map(|_| ())
    }

    fn object<T>(
        &mut self,
        mut value: impl FnMut(&mut Self, &str) -> Option<T>,
    ) -> Option<Vec<(Zeroizing<String>, T)>> {
        self.eat(b'{')?;
        let mut fields = Vec::new();
        self.space();
        if self.bytes.get(self.at) == Some(&b'}') {
            self.at += 1;
            return Some(fields);
        }
        loop {
            let key = self.text()?;
            if fields.iter().any(|(previous, _)| previous == &key) {
                return None;
            }
            self.eat(b':')?;
            let item = value(self, &key)?;
            fields.push((key, item));
            self.space();
            match self.bytes.get(self.at)? {
                b'}' => {
                    self.at += 1;
                    return Some(fields);
                }
                b',' => self.at += 1,
                _ => return None,
            }
        }
    }

    fn reply(&mut self) -> Option<SecretUseAnswer> {
        let mut wrapper =
            self.object(|reader, key| (key == "result").then(|| reader.result()).flatten())?;
        (wrapper.len() == 1).then(|| wrapper.remove(0).1)
    }

    fn result(&mut self) -> Option<SecretUseAnswer> {
        let mut fields = self.object(|reader, key| match key {
            "status" | "kind" | "username" | "password" | "totp" | "request_id"
            | "statement_b64url" => reader.text().map(Atom::Text),
            "expires_at_ms" => reader.number().map(Atom::Number),
            SIGN_IN => reader.flag().map(Atom::Flag),
            "error" => {
                let error = reader.object(|reader, key| match key {
                    "code" | "class" | "reason" => reader.text(),
                    _ => None,
                })?;
                if !(2..=3).contains(&error.len()) {
                    return None;
                }
                let find = |name: &str| {
                    error
                        .iter()
                        .find(|(key, _)| key.as_str() == name)
                        .map(|(_, value)| value.as_str())
                };
                let code = find("code")?;
                find("class")?;
                if code == "pending_limit" {
                    return Some(Atom::Error(SecretUseAnswer::PendingLimit {
                        reason: find("reason").map(|word| match word {
                            "declined" => PendingLimitReason::Declined,
                            _ => PendingLimitReason::Other,
                        }),
                    }));
                }
                // An unknown reason word still refuses, but carries no
                // explanation this build can vouch for.
                let reason = find("reason").and_then(SecretUseRefusalReason::from_word);
                Some(Atom::Error(SecretUseAnswer::Refused { reason }))
            }
            _ => None,
        })?;
        if fields.len() == 1 && fields[0].0.as_str() == "error" {
            let Atom::Error(answer) = fields.remove(0).1 else {
                return None;
            };
            return Some(answer);
        }
        let take = |fields: &mut Vec<(Zeroizing<String>, Atom)>, name: &str| {
            let i = fields.iter().position(|(key, _)| key.as_str() == name)?;
            Some(fields.remove(i).1)
        };
        let text = |fields: &mut Vec<(Zeroizing<String>, Atom)>, name| match take(fields, name)? {
            Atom::Text(value) => Some(value),
            _ => None,
        };
        match text(&mut fields, "status")?.as_str() {
            "released" => {
                if text(&mut fields, "kind")?.as_str() != "site_login" {
                    return None;
                }
                let username = text(&mut fields, "username")?;
                let password = text(&mut fields, "password")?;
                let totp = if fields.iter().any(|(key, _)| key.as_str() == "totp") {
                    Some(text(&mut fields, "totp")?)
                } else {
                    None
                };
                let sign_in = matches!(take(&mut fields, SIGN_IN), Some(Atom::Flag(true)));
                fields
                    .is_empty()
                    .then_some(SecretUseAnswer::Released(LoginMaterial {
                        username,
                        password,
                        totp,
                        sign_in,
                    }))
            }
            // Whether a statement is present says who files the card: with one
            // this module does, without one the vault already has.
            "approval_required" => {
                if fields.is_empty() {
                    return Some(SecretUseAnswer::VaultAsksPerson(None));
                }
                let request_id = text(&mut fields, "request_id")?;
                let Atom::Number(expires_at_ms) = take(&mut fields, "expires_at_ms")? else {
                    return None;
                };
                if request_id.is_empty() {
                    return None;
                }
                let request_id = request_id.to_string();
                if fields.is_empty() {
                    return Some(SecretUseAnswer::VaultAsksPerson(Some(VaultCard {
                        request_id,
                        expires_at_ms,
                    })));
                }
                let statement = text(&mut fields, "statement_b64url")?;
                (fields.is_empty() && !statement.is_empty()).then(|| {
                    SecretUseAnswer::ApprovalRequired(Approval {
                        request_id,
                        statement_b64url: statement.to_string(),
                        expires_at_ms,
                    })
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    const REQUEST: &[u8] = include_bytes!(
        "../../../cerebellum/tests/vectors/secret-use-v1/use.request.site_login.json"
    );
    const EXPLICIT: &[u8] = include_bytes!(
        "../../../cerebellum/tests/vectors/secret-use-v1/use.request.site_login.explicit_scope.json"
    );
    const RELEASED: &[u8] = include_bytes!(
        "../../../cerebellum/tests/vectors/secret-use-v1/use.result.released.site_login.json"
    );
    const APPROVAL: &[u8] = include_bytes!(
        "../../../cerebellum/tests/vectors/secret-use-v1/use.result.approval_required.json"
    );
    const ERROR: &[u8] =
        include_bytes!("../../../cerebellum/tests/vectors/secret-use-v1/error.result.json");

    fn reply(result: &[u8]) -> SecretUseAnswer {
        let mut bytes = Zeroizing::new(b"{\"result\":".to_vec());
        bytes.extend_from_slice(result);
        bytes.push(b'}');
        SecretUseAnswer::from_wire(bytes)
    }

    #[test]
    fn tagged_goldens_are_byte_pinned_and_request_encoding_is_exact() {
        for (bytes, hash) in [
            (
                REQUEST,
                "13939f01aa00751599cab852bc546701dd6d69c1ff76fec3f6b614d1a95662d7",
            ),
            (
                RELEASED,
                "a1bb04d56aedb6545cc3c9fbc11a74155355a46fb290b7b0244ce07f66715d0f",
            ),
            (
                APPROVAL,
                "c227bd0d37abaff792b2e8efba14ecdf0238fc2b0269c3cce7a5d3f4a0f7abf9",
            ),
            (
                ERROR,
                "1ce8024a92bdadd867448f905e5cbae002d60327776bfdb01875a87f2711b99e",
            ),
        ] {
            assert_eq!(format!("{:x}", Sha256::digest(bytes)), hash);
        }
        let original: serde_json::Value = serde_json::from_slice(REQUEST).unwrap();
        let request = SecretUseRequest {
            name: original["name"].as_str().unwrap().into(),
            coverage: crate::browser::fill::SecretUseCoverage::Scope,
            stamp: original["stamp"].clone(),
            origin: original["target"]["origin"].as_str().unwrap().into(),
        };
        assert_eq!(encode_params(&request), EXPLICIT);
        let mut encoded: serde_json::Value =
            serde_json::from_slice(&encode_params(&request)).unwrap();
        assert_eq!(
            encoded.as_object_mut().unwrap().remove("coverage"),
            Some("scope".into())
        );
        assert_eq!(encoded, original);
        let mut expected = b"{\"method\":\"secret.use\",\"params\":".to_vec();
        expected.extend_from_slice(EXPLICIT);
        expected.push(b'}');
        assert_eq!(encode_request(&request), expected);
    }

    #[test]
    fn fill_login_encodes_worker_choice_without_changing_the_other_params() {
        use crate::browser::fill::SecretUseCoverage;

        let request = SecretUseRequest {
            name: "work".into(),
            coverage: SecretUseCoverage::AgentAndWorkers,
            stamp: serde_json::json!({"scope_ref": "test-head"}),
            origin: "https://login.example".into(),
        };
        assert_eq!(
            encode_params(&request),
            br#"{"name":"work","coverage":"agent_and_workers","stamp":{"scope_ref":"test-head"},"target":{"origin":"https://login.example"}}"#
        );
    }

    #[test]
    fn tagged_replies_decode_without_plaintext_json_values() {
        let SecretUseAnswer::Released(material) = reply(RELEASED) else {
            panic!("released golden")
        };
        assert_eq!(material.username.as_str(), "alice");
        assert_eq!(material.password.as_str(), "correct horse");
        assert_eq!(material.totp.as_ref().unwrap().as_str(), "123456");
        assert!(!format!("{material:?}").contains("correct horse"));
        let SecretUseAnswer::ApprovalRequired(approval) = reply(APPROVAL) else {
            panic!("approval golden")
        };
        assert_eq!(approval.request_id, "01HF7YAT000000000000000001");
        assert_eq!(approval.expires_at_ms, 1700000600000);
        let parsed: serde_json::Value = serde_json::from_slice(APPROVAL).unwrap();
        assert_eq!(approval.statement_b64url, parsed["statement_b64url"]);
        assert!(matches!(
            reply(ERROR),
            SecretUseAnswer::Refused { reason: None }
        ));
        for (code, class) in [
            ("not_found", "permanent"),
            ("limit_exceeded", "context_overflow"),
            ("approval_invalid", "permanent"),
            ("phone_not_registered", "permanent"),
            ("phone_key_conflict", "permanent"),
            ("deposit_conflict", "permanent"),
            ("name_exists", "permanent"),
            ("secret_setup_incomplete", "permanent"),
            ("pairing_unavailable", "transient"),
            ("store_error", "transient"),
            ("future_code", "future_class"),
        ] {
            let result = format!(r#"{{"error":{{"code":"{code}","class":"{class}"}}}}"#);
            assert!(matches!(
                reply(result.as_bytes()),
                SecretUseAnswer::Refused { reason: None }
            ));
        }
    }

    #[test]
    fn closed_shapes_refuse_duplicates_unknowns_wrong_types_and_wrong_kinds() {
        for invalid in [
            br#"{"status":"released","kind":"site_login","username":"u","password":"p","extra":"secret"}"#.as_slice(),
            br#"{"status":"released","kind":"site_login","username":"u","password":"p","password":"p"}"#,
            br#"{"status":"released","kind":"site_login","username":"u","password":"p","totp":null}"#,
            br#"{"status":"released","kind":"agent_api_key","username":"u","password":"p"}"#,
            br#"{"status":"released","kind":"site_login","username":"u"}"#,
            br#"{"status":"approval_required","request_id":"r","statement_b64url":"s","expires_at_ms":01}"#,
            br#"{"status":"approval_required","request_id":"r","statement_b64url":"s","expires_at_ms":1.0}"#,
            br#"{"error":{"code":"not_found","class":"permanent"},"status":"released","kind":"site_login","username":"u","password":"p"}"#,
            br#"{"status":"released","kind":"site_login","username":"u","password":"\ud800"}"#,
            br#"{"status":"released","kind":"site_login","username":"u","password":"\q"}"#,
            br#"{"status":"released","kind":"site_login","username":"u","password":"p",}"#,
        ] {
            assert!(matches!(
                reply(invalid),
                SecretUseAnswer::Refused { reason: None }
            ));
        }
        for invalid in [
            br#"{"result":{}} trailing"#.as_slice(),
            br#"{"result":{},"result":{}}"#,
            br#"{"result":{},"extra":"p"}"#,
            br#"{"result":{"error":{"code":"not_found","class":"permanent","reason":"unknown_name"}},"reason":"unknown_name"}"#,
        ] {
            assert!(matches!(
                decode_reply(invalid),
                SecretUseAnswer::Refused { reason: None }
            ));
        }
    }

    #[test]
    fn an_approval_without_a_statement_is_the_vaults_own_card() {
        assert!(matches!(
            reply(br#"{"status":"approval_required"}"#),
            SecretUseAnswer::VaultAsksPerson(None)
        ));
        let SecretUseAnswer::VaultAsksPerson(Some(card)) =
            reply(br#"{"status":"approval_required","request_id":"r","expires_at_ms":7}"#)
        else {
            panic!("the vault's own card");
        };
        assert_eq!(
            card,
            VaultCard {
                request_id: "r".into(),
                expires_at_ms: 7
            }
        );
        for invalid in [
            // Only one of the two card members.
            r#"{"status":"approval_required","request_id":"r"}"#,
            r#"{"status":"approval_required","expires_at_ms":7}"#,
            // A statement without the rest of the old form.
            r#"{"status":"approval_required","statement_b64url":"s"}"#,
            r#"{"status":"approval_required","request_id":"r","statement_b64url":"s"}"#,
            r#"{"status":"approval_required","expires_at_ms":7,"statement_b64url":"s"}"#,
            // A member that belongs to neither form.
            r#"{"status":"approval_required","kind":"site_login"}"#,
            r#"{"status":"approval_required","extra":"x"}"#,
            r#"{"status":"approval_required","request_id":"r","expires_at_ms":7,"kind":"site_login"}"#,
            r#"{"status":"approval_required","request_id":"r","expires_at_ms":7,"extra":"x"}"#,
            r#"{"status":"approval_required","request_id":"r","expires_at_ms":7,"statement_b64url":"s","kind":"site_login"}"#,
            // Empty or mistyped values, and a repeated member.
            r#"{"status":"approval_required","request_id":"","expires_at_ms":7}"#,
            r#"{"status":"approval_required","request_id":"r","expires_at_ms":"7"}"#,
            r#"{"status":"approval_required","request_id":7,"expires_at_ms":7}"#,
            r#"{"status":"approval_required","status":"approval_required"}"#,
        ] {
            assert_refused_reason(reply(invalid.as_bytes()), None);
        }
    }

    #[test]
    fn pending_limit_keeps_no_reason_apart_from_an_unknown_one() {
        for (body, expected) in [
            (
                r#"{"error":{"code":"pending_limit","class":"transient"}}"#,
                None,
            ),
            (
                r#"{"error":{"code":"pending_limit","class":"transient","reason":"declined"}}"#,
                Some(PendingLimitReason::Declined),
            ),
            (
                r#"{"error":{"code":"pending_limit","class":"transient","reason":"future"}}"#,
                Some(PendingLimitReason::Other),
            ),
        ] {
            let SecretUseAnswer::PendingLimit { reason } = reply(body.as_bytes()) else {
                panic!("{body}");
            };
            assert_eq!(reason, expected, "{body}");
        }
        for refused in [
            r#"{"error":{"code":"pending_limit"}}"#,
            r#"{"error":{"code":"pending_limit","class":"transient","extra":"x"}}"#,
            r#"{"error":{"code":"not_found","class":"permanent","reason":"declined"}}"#,
        ] {
            assert_refused_reason(reply(refused.as_bytes()), None);
        }
    }

    fn assert_refused_reason(answer: SecretUseAnswer, expected: Option<SecretUseRefusalReason>) {
        match answer {
            SecretUseAnswer::Refused { reason } => assert_eq!(reason, expected),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// Pre-tag samples: sample vault refusals captured before the vault tagged
    /// this reply format. Each one is a real refusal for a named reason (or, for
    /// `another_caller`, for a caller the vault gives no reason to), so the test
    /// checks our reader against what the vault actually sent, not what we guessed.
    #[test]
    fn published_reason_samples_decode_with_their_reason_and_another_caller_without_one() {
        const SAMPLES: &[u8] =
            include_bytes!("../../../cerebellum/tests/vectors/secret-use-v1/reason/samples.json");
        const SUMS: &str =
            include_str!("../../../cerebellum/tests/vectors/secret-use-v1/reason/SHA256SUMS");

        let listed = SUMS
            .lines()
            .find_map(|line| line.strip_suffix("  samples.json"))
            .expect("SHA256SUMS lists samples.json");
        assert_eq!(
            listed,
            "218fcc82aa7910e371810d5ef2212cb3eebbf333c57f311c7fcf620f59f68e83"
        );
        assert_eq!(format!("{:x}", Sha256::digest(SAMPLES)), listed);

        let samples: serde_json::Value = serde_json::from_slice(SAMPLES).unwrap();
        let samples = samples.as_array().unwrap();
        assert_eq!(samples.len(), 9);
        let mut seen = Vec::new();
        for sample in samples {
            let caller = sample["caller"].as_str().unwrap();
            let case = sample["case"].as_str().unwrap();
            let expected = match (caller, case) {
                ("reserved:aft" | "reserved:cerebellum", "unknown_name") => {
                    Some(SecretUseRefusalReason::UnknownName)
                }
                ("reserved:aft" | "reserved:cerebellum", "other_destination") => {
                    Some(SecretUseRefusalReason::OtherDestination)
                }
                ("reserved:aft" | "reserved:cerebellum", "no_fonso") => {
                    Some(SecretUseRefusalReason::NoFonso)
                }
                ("reserved:aft" | "reserved:cerebellum", "computer_removed") => {
                    Some(SecretUseRefusalReason::ComputerRemoved)
                }
                ("reserved:cingulate", "another_caller") => None,
                other => panic!("unaccounted published sample: {other:?}"),
            };
            let frame = serde_json::to_vec(&sample["response"]).unwrap();
            assert_refused_reason(SecretUseAnswer::from_wire(Zeroizing::new(frame)), expected);
            seen.push((caller.to_owned(), case.to_owned()));
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 9, "all nine published cases are exercised once");
    }

    /// Replies recorded from the vault, before it tagged them, for a login that
    /// a person allowed once, for a day, until removed, and before cards spoke
    /// of signing in.
    #[test]
    fn recorded_releases_cover_signing_in_only_where_the_person_allowed_it() {
        const SAMPLES: &[u8] =
            include_bytes!("../../../cerebellum/tests/vectors/secret-use-v1/sign-in/samples.json");
        assert_eq!(
            format!("{:x}", Sha256::digest(SAMPLES)),
            "4c4b014ddcdc9fba1fa35d9673a08a7fab0b7c0d1b76c412465dbb30b3537e87"
        );

        let cases: serde_json::Value = serde_json::from_slice(SAMPLES).unwrap();
        let mut releases = Vec::new();
        for case in cases.as_array().unwrap() {
            let name = case["case"].as_str().unwrap();
            for step in case["steps"].as_array().unwrap() {
                // `listed` holds rows of the vault's lists, which we don't read.
                let Some(response) = step.get("response") else {
                    continue;
                };
                let step = step["step"].as_str().unwrap();
                let frame = Zeroizing::new(serde_json::to_vec(response).unwrap());
                match SecretUseAnswer::from_wire(frame) {
                    SecretUseAnswer::Released(material) => {
                        releases.push((name, step, material.sign_in));
                    }
                    SecretUseAnswer::VaultAsksPerson(Some(_)) => {}
                    other => panic!("{name} {step}: {other:?}"),
                }
            }
        }
        assert_eq!(
            releases,
            [
                ("signs_in_once", "released", true),
                ("signs_in_for_a_day", "released", true),
                ("signs_in_for_a_day", "next_use", true),
                ("signs_in_until_removed", "released", true),
                ("signs_in_until_removed", "next_use", true),
                ("older_permission_for_the_use_alone", "released", false),
                ("older_permission_for_the_use_alone", "next_use", false),
            ]
        );
    }

    #[test]
    fn refusal_reason_is_an_optional_third_member_and_unknown_words_mean_no_reason() {
        for (word, expected) in [
            ("unknown_name", Some(SecretUseRefusalReason::UnknownName)),
            (
                "other_destination",
                Some(SecretUseRefusalReason::OtherDestination),
            ),
            ("no_fonso", Some(SecretUseRefusalReason::NoFonso)),
            (
                "computer_removed",
                Some(SecretUseRefusalReason::ComputerRemoved),
            ),
        ] {
            let body = format!(
                r#"{{"error":{{"code":"not_found","class":"permanent","reason":"{word}"}}}}"#
            );
            assert_refused_reason(reply(body.as_bytes()), expected);
        }

        for without_reason in [
            // Missing reason: older vaults and callers the vault does not tell.
            br#"{"error":{"code":"not_found","class":"permanent"}}"#.as_slice(),
            // A newer vault's unknown word still refuses, never another outcome
            // and never a guessed reason. Old builds also answer Refused here.
            br#"{"error":{"code":"not_found","class":"permanent","reason":"future_reason"}}"#,
            br#"{"error":{"code":"not_found","class":"permanent","reason":""}}"#,
            // Duplicate keys are refused whole, never keeping the first value.
            br#"{"error":{"code":"not_found","class":"permanent","reason":"unknown_name","reason":"unknown_name"}}"#,
            br#"{"error":{"code":"not_found","class":"permanent","reason":"unknown_name","reason":"other_destination"}}"#,
            br#"{"error":{"code":"not_found","class":"permanent","code":"not_found","reason":"unknown_name"}}"#,
            // A fourth member in `error`, a different third member, or a
            // missing `code` or `class` fails the closed shape.
            br#"{"error":{"code":"not_found","class":"permanent","reason":"unknown_name","extra":"x"}}"#,
            br#"{"error":{"code":"not_found","class":"permanent","extra":"x"}}"#,
            br#"{"error":{"code":"not_found","reason":"unknown_name"}}"#,
            br#"{"error":{"class":"permanent","reason":"unknown_name"}}"#,
            // `reason` must be a text string inside `error` alone.
            br#"{"error":{"code":"not_found","class":"permanent","reason":null}}"#,
            br#"{"error":{"code":"not_found","class":"permanent","reason":1}}"#,
            br#"{"error":{"code":"not_found","class":"permanent","reason":["unknown_name"]}}"#,
            br#"{"error":{"code":"not_found","class":"permanent"},"reason":"unknown_name"}"#,
            br#"{"status":"released","kind":"site_login","username":"u","password":"p","reason":"unknown_name"}"#,
            br#"{"status":"approval_required","request_id":"r","statement_b64url":"s","expires_at_ms":1,"reason":"unknown_name"}"#,
        ] {
            assert_refused_reason(reply(without_reason), None);
        }

        assert_refused_reason(
            reply(
                br#"{"error":{"reason":"unknown\u005fname","class":"permanent","code":"not_found"}}"#,
            ),
            Some(SecretUseRefusalReason::UnknownName),
        );
    }

    #[test]
    fn escaped_and_utf8_material_decode_directly_and_optional_totp_is_absent() {
        let SecretUseAnswer::Released(material) = reply(r#"{"password":"p\u00e9\ud83d\ude00\n\"\\\/\b\f\r\t","username":"ü","kind":"site_login","status":"released"}"#.as_bytes()) else { panic!("escaped login") };
        assert_eq!(material.username.as_str(), "ü");
        assert_eq!(material.password.as_str(), "pé😀\n\"\\/\u{8}\u{c}\r\t");
        assert!(material.totp.is_none());
    }

    /// These answers are made up, not samples that a vault has sent.
    #[test]
    fn sign_in_counts_only_as_true_and_never_keeps_the_login_back() {
        let login = r#"{"status":"released","kind":"site_login","username":"u","password":"p""#;
        for (member, expected) in [
            ("", false),
            (r#","sign_in":true"#, true),
            (r#","sign_in" : false"#, false),
            (r#","sign_in":"true""#, false),
            (r#","sign_in":null"#, false),
            (r#","sign_in":1"#, false),
            (r#","sign_in":-1.5e3"#, false),
            (r#","sign_in":[true, []]"#, false),
            (r#","sign_in":{"value":true}"#, false),
        ] {
            let answer = reply(format!("{login}{member}}}").as_bytes());
            let SecretUseAnswer::Released(material) = answer else {
                panic!("{member}: {answer:?}");
            };
            assert_eq!(material.sign_in, expected, "{member}");
            assert_eq!(material.password.as_str(), "p");
        }
        for broken in [
            r#","sign_in":yes"#,
            r#","sign_in":[true"#,
            r#","sign_in":true,"sign_in":true"#,
        ] {
            assert_refused_reason(reply(format!("{login}{broken}}}").as_bytes()), None);
        }
    }

    struct ScriptVault {
        reply: Option<Result<Vec<u8>, VaultReachError>>,
        closed: Arc<std::sync::atomic::AtomicBool>,
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_vault_catalog_read_does_not_change_the_question() {
        use std::future::{pending, ready};

        let source = VaultLoginSource::new(
            Arc::new(ScriptVault {
                reply: None,
                closed: Arc::default(),
            }),
            SECRET_USE_DEADLINE,
        );
        let first = source.read_features(ready(None)).await;
        assert!(!first.workers_choice && !first.edit);
        let read = source.read_features(ready(Some([true, true]))).await;
        assert!(read.workers_choice && read.edit);
        let missing = source.read_features(ready(None)).await;
        assert!(missing.workers_choice && missing.edit);
        let timed_out = source.read_features(pending()).await;
        assert!(timed_out.workers_choice && timed_out.edit);
        let downgraded = source.read_features(ready(Some([false, false]))).await;
        assert!(!downgraded.workers_choice && !downgraded.edit);
    }

    struct Route {
        reply: Option<Result<Vec<u8>, VaultReachError>>,
        closed: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Drop for Route {
        fn drop(&mut self) {
            self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    impl CookieVault for ScriptVault {
        fn open(
            &self,
        ) -> super::super::vault::BoxFuture<
            '_,
            Result<Box<dyn super::super::vault::VaultRoute>, VaultReachError>,
        > {
            let route: Box<dyn super::super::vault::VaultRoute> = Box::new(Route {
                reply: self.reply.clone(),
                closed: self.closed.clone(),
            });
            Box::pin(async { Ok(route) })
        }
    }

    impl super::super::vault::VaultRoute for Route {
        fn call<'a>(
            &'a mut self,
            _: &'a [u8],
        ) -> super::super::vault::BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
            let answer = self.reply.take();
            Box::pin(async move {
                match answer {
                    Some(reply) => reply,
                    None => std::future::pending().await,
                }
            })
        }
    }

    #[tokio::test]
    async fn transport_refusals_are_uniform_but_loss_and_timeout_are_unavailable() {
        let request = SecretUseRequest {
            name: "login".into(),
            coverage: crate::browser::fill::SecretUseCoverage::Scope,
            stamp: serde_json::json!({}),
            origin: "https://x.test".into(),
        };
        for (response, unavailable) in [
            (
                Some(Err(VaultReachError::CallFailed {
                    code: Some("invalid_params".into()),
                })),
                false,
            ),
            (
                Some(Err(VaultReachError::CallFailed {
                    code: Some("new_refusal".into()),
                })),
                false,
            ),
            (
                Some(Err(VaultReachError::CallFailed {
                    code: Some("module_timeout".into()),
                })),
                true,
            ),
            (Some(Err(VaultReachError::Unreachable)), true),
            (None, true),
        ] {
            let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let source = VaultLoginSource::new(
                Arc::new(ScriptVault {
                    reply: response,
                    closed: closed.clone(),
                }),
                Duration::from_millis(10),
            );
            let answer = source.secret_use(&request).await;
            assert_eq!(answer.is_err(), unavailable);
            if let Ok(answer) = answer {
                assert!(matches!(answer, SecretUseAnswer::Refused { reason: None }));
            }
            assert!(closed.load(std::sync::atomic::Ordering::SeqCst));
        }
    }
}
