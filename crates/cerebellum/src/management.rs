//! Management operations: asking for permission, and the operator's own tools.
//!
//! Separate from tool calls because the two surfaces take different request
//! envelopes and because what they do differs in kind. A tool call acts; a
//! management operation arranges the authority under which acting is possible.
//!
//! For the computer plane the authority is the app grant and the takeover
//! grant (see [`crate::computer_grants`]). A computer action asks for the grant
//! it needs itself and waits for the answer, so no separate opening call is
//! required before acting; `computer.open_target` remains for an operator who
//! wants to settle an application's grant ahead of time. Listing and revoking
//! the grants of every agent is Approvals' work, see [`crate::permissions`].

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex as SyncMutex, OnceLock};
use std::time::Duration;

use cerebellum_computer::app_state::session::AppStateSessions;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::ability_access::managed::Abilities;
use crate::authorization::GrantStore;
use crate::browser::login_press::DeclinedSites;
use crate::browser_standing_grants::StandingBrowserGrants;
use crate::cingulate_client::desk::Ending;
use crate::classification::canonical_grant_origin;
use crate::computer_capability::apps::{Apps, TargetResolver};
use crate::computer_grants::ComputerGrants;
use crate::profile::managed::{PendingLaunchRecoveryClear, PendingProfileRootRebind, Profiles};
use crate::profile::ProfileLifecycle;
use crate::website_grants::{
    browser_standing_grant_answer, browser_token_grant_answer, PendingBrowserGrant, Websites,
};

#[cfg(test)]
pub(crate) use crate::profile::managed::{launch_recovery_clear_question, sample_rebind_question};
#[cfg(test)]
pub(crate) use crate::website_grants::{website_offer, BrowserGrantChoice};

/// Settle an application's app grant ahead of any action on it.
pub const OPEN_TARGET: &str = "computer.open_target";
/// Ask a person to issue a hazard-scoped browser action grant.
pub const OPEN_GRANT: &str = "browser.open_grant";
/// Copy persistent encrypted login rows from the person's matching browser.
pub const IMPORT_LOGIN: &str = "browser.import_login";
/// Hand the route-owned browser window to the person for login.
pub const PRESENT: &str = "browser.present";
/// End or collect the result of a browser login handoff.
pub const RESUME: &str = "browser.resume";
/// Re-identify a moved or restored browser profile root without adopting profiles.
pub const REBIND_PROFILE_ROOT: &str = "browser.rebind_profile_root";
/// Capture a fresh login in a throwaway profile, for the operator to store.
pub const CAPTURE_LOGIN: &str = "browser.capture_login";
/// Clear a launch record startup recovery kept because it could not prove a
/// browser from before a restart gone. Operator-only: it is a management
/// operation, never a tool, so no model sees it in a tool catalog.
pub const CLEAR_LAUNCH_RECOVERY: &str = "browser.clear_launch_recovery";
/// Verify that the applied Automatic choice can find Chrome, without launching it.
pub const DETECT_BROWSER: &str = "browser.detect";
/// Check standing per-agent permissions without asking or touching a target.
pub const WOULD_ASK: &str = "grants.would_ask";
/// Remove the calling agent's own standing browser access, all of it or one
/// origin's. Only ever narrows, so it asks nobody.
pub const REVOKE_ACCESS: &str = "browser.revoke_access";
/// The supervising module reports that a head session's turn ended, so that
/// session's agent cursor badge comes off the screen now. The supervisor
/// only. Interim: to be replaced by a subscription to the harness module's
/// turn-ended event, after which core's direct call goes away.
pub const SESSION_TURN_ENDED: &str = "session.turn_ended";
pub const OPERATIONS: [&str; 28] = [
    cortexkit_role_tool_display::DISPLAY_READ,
    crate::management_dispatch::ability_access::CHOICES,
    crate::management_dispatch::ability_access::GRANT,
    crate::management_dispatch::ability_access::REVOKE,
    crate::management_dispatch::ability_access::GET,
    crate::management_dispatch::ability_access::LIST,
    crate::management_dispatch::ability_access::GUIDES,
    crate::management_dispatch::ability_access::AUTOMATIONS,
    WOULD_ASK,
    OPEN_TARGET,
    OPEN_GRANT,
    IMPORT_LOGIN,
    PRESENT,
    RESUME,
    REBIND_PROFILE_ROOT,
    CAPTURE_LOGIN,
    CLEAR_LAUNCH_RECOVERY,
    DETECT_BROWSER,
    REVOKE_ACCESS,
    crate::permissions::LIST,
    crate::permissions::REVOKE,
    crate::permissions::RECORD,
    crate::fleet_permissions::operations::DELIVER,
    crate::fleet_permissions::operations::HELD,
    crate::fleet_permissions::operations::RECOVERY_INVENTORY,
    crate::fleet_permissions::operations::CAUGHT_UP,
    crate::private_content::QUERY,
    SESSION_TURN_ENDED,
];

/// Receive-to-terminal bounds for a Management-surface method. Flat browser
/// actions use the browser tool's larger park and maximum-work allowances.
pub fn call_limits(method: &str) -> Option<&'static crate::budgets::ManagementLimits> {
    crate::budgets::MANAGEMENT_LIMITS
        .iter()
        .find(|limits| limits.method == method)
}

/// How long a question the person usually answers from a phone may stay open:
/// a browser grant, or re-identifying the profile root.
///
/// Both are scoped decisions that change nothing until answered, and the agent
/// is only waiting, so the deadline is sized to how long a person takes to
/// notice a phone prompt rather than to a desk session. Measured: an operator
/// answered a grant after about 12 minutes, after a 5-minute deadline had
/// already expired it.
pub(crate) const PHONE_CONSENT_DEADLINE: Duration = Duration::from_secs(30 * 60);

/// The state a management route needs.
pub struct ManagementPlane {
    pub apps: Apps,
    pub websites: Websites,
    pub profiles: Profiles,
    pub abilities: Abilities,
}

/// What a consent question settled by `ask_id` is reported as on the next
/// request for the same thing, when the carrier said it could put the question
/// to nobody. The remedy deliberately does not say to wait or to ask again:
/// the new question goes out anyway, and it reaches nobody either until the
/// caller's consent route can reach a person.
pub(crate) fn previous_request_not_put_to_anyone(ask_id: &str) -> Value {
    json!({
        "ask_id": ask_id,
        "disposition": "not_put_to_anyone",
        "remedy": "the previous question was shown to no one; this one is put the same way and reaches no one either until the caller's consent route can put it to a person",
    })
}

/// Note how a consent question about `key` ended, for the next request about
/// the same thing. Only a question nobody was shown is remembered. Any ending
/// that shows a person was reached (an answer, or silence from someone who was
/// asked) clears an earlier note, since it is now stale. A question that could
/// not be sent, or one withdrawn before it ended, says nothing about whether a
/// person is reachable, so it leaves the note as it was.
pub(crate) fn note_reachability<K: Ord>(
    unreached: &SyncMutex<BTreeMap<K, String>>,
    key: K,
    ask_id: &str,
    ending: Option<&Ending>,
) {
    match ending {
        Some(Ending::NotPutToAnyone) => {
            unreached.lock().unwrap().insert(key, ask_id.to_string());
        }
        Some(Ending::Granted { .. } | Ending::Declined { .. } | Ending::NoAnswer) => {
            unreached.lock().unwrap().remove(&key);
        }
        Some(Ending::DeliveryFailed | Ending::Withdrawn | Ending::NoCard(_)) | None => {}
    }
}

pub(crate) fn ending_from_answer(answer: &Value) -> Ending {
    Ending::Granted {
        choice_id: answer["decision"].as_str().unwrap_or_default().to_string(),
    }
}

impl ManagementPlane {
    pub fn with_agent_grants(mut self, grants: Arc<crate::agent_grants::AgentGrants>) -> Self {
        // A store without the person's files. With them it was joined before the
        // records were looked at, and that stays.
        grants.fleet.publish_mail_to(&self.abilities.email_rules);
        self.websites.unified_grants = Some(Arc::clone(&grants));
        self.apps.computer_grants =
            Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::clone(&grants)));
        self.websites.browser_grants = Arc::new(Mutex::new(
            GrantStore::default()
                .with_declined_sites(Arc::clone(&self.websites.declined_sites))
                .with_standing_grants(Arc::clone(&self.websites.standing_browser_grants))
                .with_public_web_baseline(Arc::clone(&self.websites.signed_in_domains))
                .with_agent_grants(grants),
        ));
        self
    }

    pub fn agent_grants(&self) -> &Arc<crate::agent_grants::AgentGrants> {
        self.apps.agent_grants()
    }

    /// A plane whose computer grants live in memory and are never offered
    /// "always". For tests and isolated callers.
    pub fn new(resolver: Arc<dyn TargetResolver>) -> Self {
        Self::with_computer_grants(resolver, Arc::new(ComputerGrants::in_memory()))
    }

    /// A plane over computer grants the caller opened, which is how a running
    /// module attaches the operator's durable store.
    pub fn with_computer_grants(
        resolver: Arc<dyn TargetResolver>,
        computer_grants: Arc<ComputerGrants>,
    ) -> Self {
        let standing_browser_grants = Arc::new(StandingBrowserGrants::in_memory());
        let signed_in_domains = Arc::new(crate::browser_signed_in::SignedInDomains::default());
        let declined_sites = Arc::<DeclinedSites>::default();
        Self {
            abilities: Abilities {
                abilities: crate::ability::AbilityPlane::default(),
                ability_grants: Some(Arc::new(crate::ability_grants::AbilityGrants::in_memory())),
                email_rules: crate::email_rules::Store::default(),
                email_computer: OnceLock::new(),
                #[cfg(any(test, app_commands_test_support))]
                email_fixture: Default::default(),
                #[cfg(feature = "test-support")]
                ability_package_folder: None,
                ability_fleet_identity: OnceLock::new(),
                #[cfg(any(test, app_commands_test_support))]
                ability_access_fixture: Default::default(),
            },
            apps: Apps {
                computer_grants,
                app_state_sessions: Arc::new(AppStateSessions::new()),
                resolver,
                names_check: Arc::default(),
            },
            websites: Websites {
                unified_grants: None,
                browser_consent: crate::browser_consent::BrowserCards::default(),
                browser_grants: Arc::new(Mutex::new(
                    GrantStore::default()
                        .with_declined_sites(Arc::clone(&declined_sites))
                        .with_standing_grants(Arc::clone(&standing_browser_grants))
                        .with_public_web_baseline(Arc::clone(&signed_in_domains)),
                )),
                standing_browser_grants,
                declined_sites,
                signed_in_domains,
                pending_browser_grants: SyncMutex::new(BTreeMap::new()),
                agent_website_order: SyncMutex::default(),
                unreached_browser_grants: SyncMutex::new(BTreeMap::new()),
            },
            profiles: Profiles::new(),
        }
    }

    /// Install-time flow checks count implicit public browsing and durable
    /// permissions, but not conversation grants: a flow can outlive its conversation.
    pub(crate) fn would_ask(&self, request: &WouldAskRequest) -> Value {
        let items: Vec<Value> = request
            .items
            .iter()
            .map(|item| {
                if let Some(grant) = &item.grant {
                    let grant = match grant {
                        Ok(grant) => grant,
                        Err(field) => return json!({"tool":"unknown","target":"","verdict":"invalid_grant","reason":"invalid_grant","field":field}),
                    };
                    let tool = grant["tool"].as_str().unwrap();
                    let target = if tool == "browser_use" {
                        grant["subject"]["origin"].as_str().map(str::to_owned).unwrap_or_else(|| format!("https://{}", grant["subject"]["domain"].as_str().unwrap()))
                    } else { grant["target"].as_str().unwrap().to_owned() };
                    let (verdict, reason) = if tool == "browser_use" {
                        if self.websites.unified_grants.is_some() { self.websites.agent_browser_answer(self.agent_grants(), &request.agent_id, &target, grant["level"].as_u64(), grant["subject"]["domain"].as_str()) } else { browser_token_grant_answer(&self.websites.standing_browser_grants, &self.websites.signed_in_domains, &request.agent_id, grant, &target) }
                    } else if self.apps.computer_grants.has_exact_standing_app_grant(&request.agent_id, &target, grant["signer"].as_str().unwrap()) {
                        ("yes", "standing_grant")
                    } else { ("would_ask", "no_standing_grant") };
                    return json!({"tool":tool,"target":target,"verdict":verdict,"reason":reason});
                }
                let target = item.target.as_str().unwrap_or("null");
                let valid = if item.tool == "browser_use" {
                    canonical_grant_origin(target).as_deref() == Some(target)
                } else {
                    !target.is_empty()
                        && target != "null"
                        && target
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
                };
                let (verdict, reason) = if !valid {
                    ("no", "invalid_target")
                } else if item.tool == "browser_use" {
                    if self.websites.unified_grants.is_some() { self.websites.agent_browser_answer(self.agent_grants(), &request.agent_id, target, item.level, None) } else {
                    browser_standing_grant_answer(
                        &self.websites.standing_browser_grants,
                        &self.websites.signed_in_domains,
                        &request.agent_id,
                        target,
                        item.level,
                    ) }
                } else if self
                    .apps.computer_grants
                    .has_standing_app_grant(&request.agent_id, target)
                {
                    // The running app's signer is checked only at call time; this
                    // install-time query must not resolve or inspect a process.
                    ("yes", "standing_grant")
                } else {
                    ("would_ask", "no_standing_grant")
                };
                json!({"tool":item.tool,"target":target,"verdict":verdict,"reason":reason})
            })
            .collect();
        json!({"items":items})
    }

    /// Forget everything the computer plane holds for a conversation whose
    /// last route unbound: its grants, open questions, and element ids.
    /// An id outliving its conversation would
    /// let a later conversation with the same key act on elements it never
    /// read.
    /// Windows rebind refusals are cleared at scope end, not by conversation
    /// label, since multiple live scopes can share a label.
    pub fn end_conversation(&self, conversation_key: &str) {
        self.apps.computer_grants.end_conversation(conversation_key);
        self.apps
            .app_state_sessions
            .end_conversation(conversation_key);
    }

    /// Close the consent question `ask_id`, whichever plane asked it, so an
    /// answer that arrives afterwards writes no grant. Returns whether a
    /// question was open. Ask ids are unique across both planes.
    pub async fn withdraw_consent_question(&self, ask_id: &str) -> bool {
        let computer = self.apps.computer_grants.withdraw_question_by_id(ask_id);
        let browser = self
            .websites
            .pending_browser_grants
            .lock()
            .unwrap()
            .remove(ask_id)
            .is_some();
        if browser {
            self.websites.forget_agent_website(ask_id);
        }
        computer || browser
    }

    /// Build a plane against an explicitly held registry, for isolated callers and tests.
    pub fn with_profile_lifecycle(
        resolver: Arc<dyn TargetResolver>,
        profile_lifecycle: Arc<ProfileLifecycle>,
    ) -> Self {
        let mut plane = Self::new(resolver);
        plane.profiles.profile_lifecycle = Some(profile_lifecycle);
        plane
    }

    pub(crate) fn record_prepared_consent(&self, question: &Question, id: &str) {
        match &question.prepared {
            PreparedConsent::Browser(pending) => {
                self.websites
                    .pending_browser_grants
                    .lock()
                    .unwrap()
                    .entry(id.into())
                    .or_insert_with(|| pending.clone());
            }
            PreparedConsent::Rebind(pending) => {
                self.profiles
                    .pending_profile_root_rebinds
                    .lock()
                    .unwrap()
                    .insert(id.into(), pending.clone());
            }
            PreparedConsent::Clear(pending) => {
                self.profiles
                    .pending_launch_recovery_clears
                    .lock()
                    .unwrap()
                    .insert(id.into(), pending.clone());
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn consent_subject(
        &self,
        kind: crate::cingulate_client::card::CardKind,
        ask_id: &str,
    ) -> Option<String> {
        use crate::cingulate_client::{card::CardKind, subject};
        match kind {
            CardKind::WebsiteAccessInCall | CardKind::WebsiteAccessInAdvance => self
                .websites
                .pending_browser_grants
                .lock()
                .unwrap()
                .get(ask_id)
                .map(PendingBrowserGrant::subject),
            CardKind::ProfileReidentification => self
                .profiles
                .pending_profile_root_rebinds
                .lock()
                .unwrap()
                .get(ask_id)
                .map(PendingProfileRootRebind::subject),
            CardKind::StuckProfileClearance => self
                .profiles
                .pending_launch_recovery_clears
                .lock()
                .unwrap()
                .get(ask_id)
                .map(|p| {
                    subject::stuck_profile_clearance(
                        &p.preview.agent_project_id,
                        p.preview.sequence,
                    )
                }),
            _ => None,
        }
    }

    pub(crate) fn rekey_consent(
        &self,
        kind: crate::cingulate_client::card::CardKind,
        old: &str,
        new: Option<&str>,
    ) {
        fn rekey<T>(map: &SyncMutex<BTreeMap<String, T>>, old: &str, new: Option<&str>) {
            let mut map = map.lock().unwrap();
            if let Some(pending) = map.remove(old) {
                if let Some(new) = new {
                    map.insert(new.to_string(), pending);
                }
            }
        }
        use crate::cingulate_client::card::CardKind;
        match kind {
            CardKind::WebsiteAccessInCall | CardKind::WebsiteAccessInAdvance => {
                rekey(&self.websites.pending_browser_grants, old, new);
                self.websites
                    .agent_website_order
                    .lock()
                    .unwrap()
                    .forget(old);
            }
            CardKind::ProfileReidentification => {
                rekey(&self.profiles.pending_profile_root_rebinds, old, new)
            }
            CardKind::StuckProfileClearance => {
                rekey(&self.profiles.pending_launch_recovery_clears, old, new)
            }
            _ => {}
        }
    }
}
/// A permission snapshot not yet filed under a consent-service card id.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum PreparedConsent {
    Browser(PendingBrowserGrant),
    Rebind(PendingProfileRootRebind),
    Clear(PendingLaunchRecoveryClear),
}

/// A question to put to the user, and how long it stays one.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub(crate) prepared: PreparedConsent,
    pub ask_id: String,
    pub body: Value,
    pub deadline: Duration,
}

impl Question {
    pub(crate) fn subject(&self) -> String {
        use crate::cingulate_client::subject;
        match &self.prepared {
            PreparedConsent::Browser(pending) => pending.subject(),
            PreparedConsent::Rebind(pending) => pending.subject(),
            PreparedConsent::Clear(pending) => subject::stuck_profile_clearance(
                &pending.preview.agent_project_id,
                pending.preview.sequence,
            ),
        }
    }
}

pub(crate) struct WouldAskItem {
    tool: String,
    target: Value,
    level: Option<u64>,
    grant: Option<Result<Value, String>>,
}
pub(crate) struct WouldAskRequest {
    pub agent_id: String,
    pub flow_id: String,
    items: Vec<WouldAskItem>,
}
pub(crate) struct WouldAskRequestError {
    pub field: String,
    pub reason: &'static str,
}

pub(crate) fn parse_would_ask(
    params: &serde_json::Map<String, Value>,
) -> Result<WouldAskRequest, WouldAskRequestError> {
    let error = |field: &str, reason| WouldAskRequestError {
        field: field.to_string(),
        reason,
    };
    if let Some(field) = params
        .keys()
        .filter(|k| !matches!(k.as_str(), "agent_id" | "flow_id" | "items"))
        .min()
    {
        return Err(error(field, "unknown_field"));
    }
    let agent_id = params
        .get("agent_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| error("agent_id", "missing_field"))?
        .to_string();
    let flow_id = params
        .get("flow_id")
        .and_then(Value::as_str)
        .filter(|s| (1..=256).contains(&s.len()) && s.bytes().all(|b| (33..=126).contains(&b)))
        .ok_or_else(|| error("flow_id", "invalid_value"))?
        .to_string();
    let items = params
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| error("items", "wrong_type"))?;
    if !(1..=64).contains(&items.len()) {
        return Err(error("items", "out_of_range"));
    }
    let mut parsed = Vec::new();
    for (index, item) in items.iter().enumerate() {
        let prefix = format!("items[{index}]");
        let item = item
            .as_object()
            .ok_or_else(|| error(&prefix, "wrong_type"))?;
        if let Some(token) = item.get("grant") {
            if item.len() != 1 {
                return Err(error(&format!("{prefix}.grant"), "unknown_field"));
            }
            let decoded = token
                .as_str()
                .ok_or_else(|| error(&format!("{prefix}.grant"), "wrong_type"))?;
            parsed.push(WouldAskItem {
                tool: "browser_use".into(),
                target: json!(""),
                level: None,
                grant: Some(decode_grant(decoded)),
            });
            continue;
        }
        if let Some(field) = item
            .keys()
            .filter(|k| !matches!(k.as_str(), "tool" | "target" | "level"))
            .min()
        {
            return Err(error(&format!("{prefix}.{field}"), "unknown_field"));
        }
        let tool = item
            .get("tool")
            .and_then(Value::as_str)
            .filter(|t| matches!(*t, "browser_use" | "computer_use"))
            .ok_or_else(|| error(&format!("{prefix}.tool"), "invalid_value"))?;
        let target = item
            .get("target")
            .ok_or_else(|| error(&format!("{prefix}.target"), "missing_field"))?;
        if !target.is_string() && !(tool == "browser_use" && target.is_null()) {
            return Err(error(&format!("{prefix}.target"), "wrong_type"));
        }
        let level = match item.get("level") {
            None => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .filter(|v| (1..=4).contains(v))
                    .ok_or_else(|| error(&format!("{prefix}.level"), "out_of_range"))?,
            ),
        };
        parsed.push(WouldAskItem {
            tool: tool.to_string(),
            target: target.clone(),
            level,
            grant: None,
        });
    }
    Ok(WouldAskRequest {
        agent_id,
        flow_id,
        items: parsed,
    })
}

pub(crate) fn would_ask_result_schema() -> Value {
    json!({"type":"object","required":["items"],"additionalProperties":false,"properties":{
        "items":{"type":"array","items":{
            "type":"object","required":["tool","target","verdict","reason"],"additionalProperties":false,
            "properties":{
                "tool":{"type":"string","enum":["browser_use","computer_use","unknown"]},
                "target":{"type":"string"},
                "verdict":{"type":"string","enum":["yes","no","would_ask","invalid_grant"]},
                "reason":{"type":"string","enum":["public_web_baseline","standing_grant","no_standing_grant","level_above_grant","app_signer_not_eligible_for_always","browser_standing_grants_unavailable","invalid_target","invalid_grant"]},
                "field":{"type":"string"}
            }
        }}
    }})
}

/// A stateless description of a missing permission, not an authorization credential.
/// The checksum rejects damaged or edited descriptions; possession grants no access.
pub(crate) fn encode_grant(value: Value) -> String {
    let bytes = serde_json::to_vec(&value).expect("grant description serializes");
    use sha2::{Digest, Sha256};
    format!(
        "g1.{}.{:x}",
        cerebellum_core::serde_base64::encode(&bytes),
        Sha256::digest(&bytes)
    )
}

pub(crate) fn decode_grant(token: &str) -> Result<Value, String> {
    let encoded = token.strip_prefix("g1.").ok_or("version")?;
    let (encoded, checksum) = encoded.rsplit_once('.').ok_or("encoding")?;
    let bytes = cerebellum_core::serde_base64::decode(encoded).map_err(|_| "encoding")?;
    use sha2::{Digest, Sha256};
    if format!("{:x}", Sha256::digest(&bytes)) != checksum {
        return Err("checksum".into());
    }
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "encoding")?;
    let object = value.as_object().ok_or("grant")?;
    let tool = value["tool"].as_str().ok_or("tool")?;
    let fields: &[&str] = match tool {
        "browser_use" => &["tool", "subject", "level"],
        "computer_use" => &["tool", "target", "signer", "level"],
        _ => return Err("tool".into()),
    };
    for field in object.keys() {
        if !fields.contains(&field.as_str()) {
            return Err(field.clone());
        }
    }
    if !value["level"]
        .as_u64()
        .is_some_and(|v| (1..=4).contains(&v))
    {
        return Err("level".into());
    }
    if tool == "browser_use" {
        let subject: crate::browser_standing_grants::StandingSubject =
            serde_json::from_value(value["subject"].clone()).map_err(|_| "subject")?;
        if matches!(
            subject,
            crate::browser_standing_grants::StandingSubject::AllSites
        ) {
            return Err("subject".into());
        }
    } else {
        if value["level"] != 4 {
            return Err("level".into());
        }
        if !value["target"].as_str().is_some_and(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        }) {
            return Err("target".into());
        }
        if !value["signer"].as_str().is_some_and(|s| !s.is_empty()) {
            return Err("signer".into());
        }
    }
    if encode_grant(value.clone()) != token {
        return Err("encoding".into());
    }
    Ok(value)
}

pub(crate) mod retained_browser_ops;
#[cfg(test)]
mod retained_browser_ops_tests;
