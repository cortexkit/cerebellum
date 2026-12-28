//! What each kind of card is about, as the one string the desk files it
//! under (`RaisedCard::subject`).
//!
//! A call that needs a card first looks for an open one this session raised
//! about the same subject (`ConsentDesk::open_card_for`) and waits on it
//! rather than putting a second card to the person. So two calls asking the
//! same thing must build the same string, and calls asking different things
//! must never: each kind has exactly one function here, and every flow builds
//! its subject through it.
//!
//! Each subject is a JSON array whose first element names the family, so
//! subjects of different kinds never collide (a takeover and a profile
//! re-identification are both keyed by the conversation alone) and the parts
//! can be read back: a late answer to a login card is applied on the
//! session's next call, possibly after a restart, and the subject is all
//! that survives to say which conversation, capability and parameters it
//! approved. Both website-access kinds share one family on purpose: a
//! navigate that needs the same origins as an open `open_grant` card joins
//! that card instead of putting a second card about the same sites to the
//! person.

use serde_json::{json, Value};

use crate::computer_grants::LoginCapability;

fn encode(parts: Value) -> String {
    parts.to_string()
}

/// Browser site access, asked in the call or ahead: the conversation and the
/// origins, sorted so the same origins asked in another order are the same
/// card.
fn website(conversation_key: &str, origins: &[String]) -> String {
    let mut origins = origins.to_vec();
    origins.sort();
    encode(json!(["website", conversation_key, origins]))
}

/// `CardKind::WebsiteAccessInCall`. The same string as
/// [`website_access_in_advance`] for the same conversation and origins, so
/// an in-call request joins an open card asked ahead (see the module doc).
pub fn website_access_in_call(conversation_key: &str, origins: &[String]) -> String {
    website(conversation_key, origins)
}

/// `CardKind::WebsiteAccessInAdvance`. The same string as
/// [`website_access_in_call`] for the same conversation and origins, so
/// an in-call request joins an open card asked ahead (see the module doc).
pub fn website_access_in_advance(conversation_key: &str, origins: &[String]) -> String {
    website(conversation_key, origins)
}

/// `CardKind::AppControl`: one app in one conversation.
pub fn app_control(conversation_key: &str, bundle_identity: &str) -> String {
    encode(json!(["app", conversation_key, bundle_identity]))
}

/// The conversation and the app of a subject built by [`app_control`], and whether
/// its card demands the device check. `None` for any other subject.
pub(crate) fn app_parts(subject: &str) -> Option<(String, String, bool)> {
    let (subject, device_check) = match subject.strip_suffix(DEVICE_CHECK) {
        Some(subject) => (subject, true),
        None => (subject, false),
    };
    let [family, conversation, app] = serde_json::from_str::<[String; 3]>(subject).ok()?;
    (family == "app").then_some((conversation, app, device_check))
}

/// `CardKind::Takeover`: the whole computer, in one conversation.
pub fn takeover(conversation_key: &str) -> String {
    encode(json!(["takeover", conversation_key]))
}

/// A timed takeover card uses the id of its in-memory approval entry.
#[cfg(takeover_timed_approval_reviewed)]
pub(crate) fn timed_takeover(id: &str) -> String {
    encode(json!(["timed_takeover", id]))
}

fn capability_name(capability: LoginCapability) -> &'static str {
    match capability {
        LoginCapability::ImportLogin => "import_login",
        LoginCapability::CaptureLogin => "capture_login",
    }
}

fn login(conversation_key: &str, capability: LoginCapability, parameters: &str) -> String {
    encode(json!([
        "login",
        conversation_key,
        capability_name(capability),
        parameters
    ]))
}

/// `CardKind::LoginImport`: one `browser.import_login` call, by its exact
/// parameters, in one conversation.
pub fn login_import(conversation_key: &str, parameters: &str) -> String {
    login(conversation_key, LoginCapability::ImportLogin, parameters)
}

/// `CardKind::LoginCapture`: one `browser.capture_login` call, by its exact
/// parameters, in one conversation.
pub fn login_capture(conversation_key: &str, parameters: &str) -> String {
    login(conversation_key, LoginCapability::CaptureLogin, parameters)
}

/// The parts of a login card's subject, read back from the registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginSubject {
    pub conversation_key: String,
    pub capability: LoginCapability,
    pub parameters: String,
}

/// Read a subject built by [`login_import`] or [`login_capture`] back into
/// its parts. `None` for any other subject.
pub fn login_parts(subject: &str) -> Option<LoginSubject> {
    let parts: Vec<String> = serde_json::from_str(subject).ok()?;
    let [family, conversation_key, capability, parameters] = <[String; 4]>::try_from(parts).ok()?;
    if family != "login" {
        return None;
    }
    let capability = match capability.as_str() {
        "import_login" => LoginCapability::ImportLogin,
        "capture_login" => LoginCapability::CaptureLogin,
        _ => return None,
    };
    Some(LoginSubject {
        conversation_key,
        capability,
        parameters,
    })
}

/// `CardKind::ProfileReidentification`: one conversation's re-identification
/// of the managed profile root.
pub fn profile_reidentification(conversation_key: &str) -> String {
    encode(json!(["profile_reidentification", conversation_key]))
}

/// `CardKind::StuckProfileClearance`: one stuck launch of one project's
/// browser profile, by its launch sequence.
pub fn stuck_profile_clearance(agent_project_id: &str, sequence: u64) -> String {
    encode(json!([
        "stuck_profile_clearance",
        agent_project_id,
        sequence
    ]))
}

/// `CardKind::SecretUse`: one vault request to release a saved login, in one
/// conversation.
pub fn secret_use(conversation_key: &str, request_id: &str) -> String {
    encode(json!(["secret_use", conversation_key, request_id]))
}

pub(crate) fn secret_use_request_id(subject: &str) -> Option<String> {
    let parts: Vec<String> = serde_json::from_str(subject).ok()?;
    let [family, _, request_id] = <[String; 3]>::try_from(parts).ok()?;
    (family == "secret_use").then_some(request_id)
}

/// `CardKind::UserBrowserSite`: one site in the person's own browser.
pub fn user_browser_site(origin: &str) -> String {
    encode(json!(["user_browser_site", origin]))
}

/// `CardKind::AbilityTurnOn`: one agent's requested access to an ability's
/// reach and authority. The session, call, and current pick listing are not inputs.
pub fn ability_turn_on(agent_id: &str, ability: &str, reach_digest: &str, acts: bool) -> String {
    encode(json!([
        "ability_turn_on",
        agent_id,
        ability,
        reach_digest,
        acts
    ]))
}

const DEVICE_CHECK: &str = ":require_presence=true";

/// A call requiring a device check cannot join a card raised without one.
/// `required` is what the card itself demands. A card for which Approvals
/// decides demands nothing: Approvals changes such an open card in place when
/// the person flips the switch there, so a later call may join it.
pub(crate) fn with_device_check(mut subject: String, required: bool) -> String {
    if required {
        subject.push_str(DEVICE_CHECK);
    }
    subject
}
