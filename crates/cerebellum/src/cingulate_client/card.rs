//! Cerebellum's consent cards, as Cingulate `consent.request` params.
//!
//! The browser, computer and login card builders render a `{"params": ...}`
//! body. This adapter preserves the phone's display text and choices while
//! converting most kinds to Cingulate's generic consent request, whose schema
//! rejects unknown fields. For those kinds the differences are:
//!
//! - `expires_in_ms` preserves the legacy deadline for older servers. Feature
//!   negotiation removes it only when Cingulate advertises no-expiry support;
//!   the bounded in-call wait never determines the card's lifetime.
//! - The originating call's key travels as `requester_ref` (opaque
//!   correlation, no dedup meaning), not `call_key`, which Cingulate refuses.
//! - `requestedSchema` is dropped: Cingulate checks it against the option
//!   ids and then discards it, so it adds nothing a closed option list does
//!   not already say.
//! - An option's `next_step` (what the agent should do after choosing it, such
//!   as "call present and sign in yourself") is taken off the card. It is an
//!   instruction to the agent, not a choice for the operator, and Cingulate
//!   refuses unknown option keys. It is kept here, by option id, for
//!   cerebellum's reply to the agent.
//!
//! SecretUse instead carries the dedicated `secret_use` body untouched. Its
//! statement determines display and expiry; none of the generic fields above
//! may be added to that filing.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::time::Duration;

use cerebellum_ability::package::Package;
use serde_json::{json, Value};

use crate::ability_grants::{card_picks::OfferedPicks, card_text};

use super::{subject, wire};

#[cfg(test)]
pub(crate) mod fixtures;

/// Local card families. SecretUse files `kind: "secret_use"`; the others file
/// generic `kind: "consent"` cards.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum CardKind {
    /// Browser site access asked while the browser call is held open.
    WebsiteAccessInCall,
    /// Browser site access asked ahead by `open_grant`.
    WebsiteAccessInAdvance,
    AppControl,
    Takeover,
    LoginImport,
    LoginCapture,
    /// The managed profile root changed identity and must be re-identified.
    ProfileReidentification,
    /// A browser profile stuck in launch recovery, to be cleared.
    StuckProfileClearance,
    /// Access to one site in the person's own signed-in browser.
    UserBrowserSite,
    /// The vault's request to release a saved login to `browser.fill_login`.
    SecretUse,
    /// Turn on an ability for one agent, with the person's picks and check.
    AbilityTurnOn,
}

impl CardKind {
    pub const ALL: [Self; 11] = [
        Self::WebsiteAccessInCall,
        Self::WebsiteAccessInAdvance,
        Self::AppControl,
        Self::Takeover,
        Self::LoginImport,
        Self::LoginCapture,
        Self::ProfileReidentification,
        Self::StuckProfileClearance,
        Self::UserBrowserSite,
        Self::SecretUse,
        Self::AbilityTurnOn,
    ];

    /// Whether an approval of this card is consumed once rather than becoming
    /// a grant. An approval that arrives after the call that raised the card
    /// stopped waiting is recorded as single-use: the agent's next call of the
    /// same tool with the same arguments acts on it once and reports its
    /// execution back to Cingulate.
    pub fn single_use(self) -> bool {
        matches!(self, Self::LoginImport | Self::LoginCapture)
    }
}

/// A card that does not use the unified agent-grant store.
/// Ability approval, for example, uses a separate store.
#[derive(Debug, Clone, PartialEq)]
pub struct CardRequest(CardDetails);

/// A card that must check the unified agent-grant store before sending, even
/// if the card also offers a one-call choice.
///
/// ```compile_fail,E0308
/// use cerebellum::cingulate_client::{card::GrantCardRequest, desk::DeskSession};
///
/// async fn send(session: &mut DeskSession<'_>, card: GrantCardRequest) {
///     session.raise(card, "app").await.unwrap();
/// }
/// ```
///
/// ```compile_fail,E0308
/// use cerebellum::cingulate_client::{card::GrantCardRequest, desk::DeskSession};
///
/// async fn send(session: &mut DeskSession<'_>, card: GrantCardRequest) {
///     session.raise_detached(card, "app").await.unwrap();
/// }
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct GrantCardRequest(CardDetails);

/// Shared request and answer metadata. A request exposes these fields for
/// reading, but cannot be built or relabelled by editing them.
#[derive(Debug, Clone, PartialEq)]
pub struct CardDetails {
    pub kind: CardKind,
    /// The `consent.request` params, exactly as sent.
    pub params: Value,
    /// Option ids whose effect is to grant.
    pub grant_ids: Vec<String>,
    /// The decline option's id, which is also the card's default.
    pub decline_id: String,
    /// What cerebellum tells the agent after each option, by option id. Never
    /// on the card.
    pub next_steps: BTreeMap<String, String>,
}

impl CardDetails {
    pub(crate) fn requires_device_check(&self) -> bool {
        self.params["require_presence"] == Value::Bool(true)
    }
}

// Every exposed generic consent builder fixes both the local kind and the
// request type; the shared wire adapter is private to this module.
macro_rules! consent_builders {
    ($request:ident { $($builder:ident => $kind:ident),+ $(,)? }) => {
        impl $request {
            $(pub fn $builder(
                body: &Value,
                deadline: Duration,
                requester_ref: Option<&str>,
                dedup_key: Option<&str>,
            ) -> Result<Self, NotACard> {
                map_consent(CardKind::$kind, body, deadline, requester_ref, dedup_key).map(Self)
            })+

            pub(crate) fn with_device_check(mut self, required: bool) -> Self {
                if required && self.kind != CardKind::SecretUse {
                    self.0.params["require_presence"] = Value::Bool(true);
                }
                self
            }

            pub(crate) fn into_details(self) -> CardDetails {
                self.0
            }
        }

        impl Deref for $request {
            type Target = CardDetails;

            fn deref(&self) -> &CardDetails {
                &self.0
            }
        }
    };
}

consent_builders!(CardRequest {
    login_import => LoginImport,
    login_capture => LoginCapture,
    profile_reidentification => ProfileReidentification,
    stuck_profile_clearance => StuckProfileClearance,
});

consent_builders!(GrantCardRequest {
    website_access_in_call => WebsiteAccessInCall,
    website_access_in_advance => WebsiteAccessInAdvance,
    app_control => AppControl,
    takeover => Takeover,
    user_browser_site => UserBrowserSite,
});

/// Build the request and its deduplication key from the package and offer. The
/// requester contract has no preselection field. The request omits
/// `requester_ref` so another call for the same offer sends the same bytes.
pub fn ability_turn_on(
    agent_id: &str,
    alfonso_name: Option<&str>,
    package: &Package,
    offer: &OfferedPicks,
) -> (String, CardRequest) {
    let manifest = package.manifest();
    let ability = manifest["name"].as_str().expect("validated ability name");
    let title = manifest["title"].as_str().expect("validated ability title");
    let version = manifest["version"]
        .as_str()
        .expect("validated ability version");
    let (publisher, _) = ability.split_once('/').expect("validated publisher scope");
    let acts = ability_acts(package);
    let subject = subject::ability_turn_on(agent_id, ability, package.reach_digest(), acts);
    let card = CardRequest(CardDetails {
        kind: CardKind::AbilityTurnOn,
        params: json!({
            "kind": wire::KIND_CONSENT,
            "title": card_text::title(title, alfonso_name),
            "prompt": card_text::prompt(publisher, version, acts).join("\n"),
            "scope": {"ability": ability},
            "target": {"kind": "ability", "label": title},
            "options": [
                {"id": "allow", "effect": "grant", "label": card_text::ALLOW},
                {"id": "decline", "effect": "decline", "label": card_text::DECLINE},
            ],
            "default": "decline",
            "on_expiry": "deny",
            "expires_in_ms": ABILITY_TURN_ON_EXPIRES_MS,
            "material_damage": false,
            "urgency": "normal",
            "late_execution": "notify_only",
            "dedup_key": &subject,
            "card_picks": offer.card_picks,
            "picks_digest": offer.picks_digest,
        }),
        grant_ids: vec!["allow".into()],
        decline_id: "decline".into(),
        next_steps: BTreeMap::new(),
    })
    .with_device_check(true);
    (subject, card)
}

pub(crate) const ABILITY_TURN_ON_EXPIRES_MS: u64 = 30 * 60 * 1000;

pub(crate) fn catalog_ability_turn_on(
    agent_id: &str,
    alfonso_name: Option<&str>,
    package: &Package,
    offer: &OfferedPicks,
    identity: &crate::ability_catalog::reconcile::CatalogIdentity,
) -> (String, CardRequest) {
    let (subject, mut card) = ability_turn_on(agent_id, alfonso_name, package, offer);
    // The desk checks the full dedup key as the registry subject, so it can
    // distinguish an update or reinstall even when the reach is unchanged.
    let key = format!("{subject}#{}#{}", identity.version, identity.incarnation);
    card.0.params["dedup_key"] = json!(&key);
    (key, card)
}

pub(crate) fn ability_acts(package: &Package) -> bool {
    package.manifest()["operations"]
        .as_array()
        .expect("validated operations")
        .iter()
        .any(|operation| operation["acts"] == true)
}

/// Why a rendered body could not become a request. Only a bug in a card
/// builder causes it. The card is then never raised, and the caller should
/// end the call as `Ending::DeliveryFailed`: a defect on this side, not a
/// person who could not be reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotACard(pub &'static str);

fn body_params(body: &Value) -> Result<serde_json::Map<String, Value>, NotACard> {
    body.get("params")
        .and_then(Value::as_object)
        .cloned()
        .ok_or(NotACard("the body has no params object"))
}

impl CardRequest {
    /// Validate and pass through the dedicated `secret_use` body, without adding
    /// any metadata from the generic consent schema.
    pub fn secret_use(body: &Value) -> Result<Self, NotACard> {
        let params = body_params(body)?;
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Filing {
            kind: String,
            secret_use: Items,
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Items {
            items: Vec<Item>,
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Item {
            request_id: String,
            statement_b64url: String,
        }
        let filing: Filing = serde_json::from_value(Value::Object(params.clone()))
            .map_err(|_| NotACard("invalid secret_use body"))?;
        if filing.kind != "secret_use"
            || filing.secret_use.items.len() != 1
            || filing
                .secret_use
                .items
                .iter()
                .any(|item| item.request_id.is_empty() || item.statement_b64url.is_empty())
        {
            return Err(NotACard("invalid secret_use item"));
        }
        Ok(Self(CardDetails {
            kind: CardKind::SecretUse,
            params: Value::Object(params),
            grant_ids: vec!["allow".into()],
            decline_id: "decline".into(),
            next_steps: BTreeMap::new(),
        }))
    }
}

/// Turn a rendered generic consent body into request and answer metadata.
fn map_consent(
    kind: CardKind,
    body: &Value,
    deadline: Duration,
    requester_ref: Option<&str>,
    dedup_key: Option<&str>,
) -> Result<CardDetails, NotACard> {
    let mut params = body_params(body)?;
    if params.get("kind").and_then(Value::as_str) != Some(wire::KIND_CONSENT) {
        return Err(NotACard("the body is not a consent card"));
    }
    if params.contains_key("at_console") {
        return Err(NotACard("the body contains at_console"));
    }
    params.remove("requestedSchema");
    params.remove("call_key");
    params.insert(
        "expires_in_ms".into(),
        Value::from(u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX)),
    );
    let mut next_steps = BTreeMap::new();
    let mut grant_ids = Vec::new();
    let mut decline_id = None;
    let mut safe_grant = false;
    let default_id = params.get("default").cloned().unwrap_or(Value::Null);
    let denies_on_expiry = params.get("on_expiry").is_some_and(|value| value == "deny");
    let options = params
        .get_mut("options")
        .and_then(Value::as_array_mut)
        .ok_or(NotACard("the card has no options"))?;
    for option in options.iter_mut() {
        let option = option
            .as_object_mut()
            .ok_or(NotACard("an option is not an object"))?;
        let id = option
            .get("id")
            .and_then(Value::as_str)
            .ok_or(NotACard("an option has no id"))?
            .to_string();
        let danger = match option.get("group") {
            None | Some(Value::Null) => false,
            Some(Value::String(group)) if group == "danger" => true,
            _ => return Err(NotACard("unknown option group")),
        };
        if let Some(Value::String(step)) = option.remove("next_step") {
            next_steps.insert(id.clone(), step);
        }
        match option.get("effect").and_then(Value::as_str) {
            Some("grant") => {
                safe_grant |= !danger;
                grant_ids.push(id);
            }
            Some("decline") => decline_id = Some(id),
            _ => return Err(NotACard("an option is neither a grant nor the decline")),
        }
    }
    let decline_id = decline_id.ok_or(NotACard("the card has no decline option"))?;
    let default = options
        .iter()
        .find(|option| option["id"] == default_id)
        .ok_or(NotACard("the default must name an option"))?;
    if default["effect"] != "decline" || default["group"] == "danger" || !denies_on_expiry {
        return Err(NotACard(
            "consent requires a non-danger decline default and on_expiry deny",
        ));
    }
    if !grant_ids.is_empty() && !safe_grant {
        return Err(NotACard(
            "at least one grant must be outside the danger group",
        ));
    }
    if let Some(reference) = requester_ref.filter(|reference| wire::is_requester_ref(reference)) {
        params.insert("requester_ref".into(), Value::from(reference));
    }
    if let Some(key) = dedup_key {
        params.insert("dedup_key".into(), Value::from(key));
    }
    Ok(CardDetails {
        kind,
        params: Value::Object(params),
        grant_ids,
        decline_id,
        next_steps,
    })
}

/// The fields of a generic consent card the operator's phone renders, in a form two cards
/// can be compared by. Cingulate's phone projection carries the request's
/// display fields unchanged, so equal projections are equal phone cards.
pub fn phone_visible(params: &Value) -> Value {
    const SHOWN: [&str; 15] = [
        "kind",
        "title",
        "prompt",
        "target",
        "facts",
        "options",
        "default",
        "urgency",
        "on_expiry",
        "scope",
        "expires_in_ms",
        "material_damage",
        "late_execution",
        "duration",
        "preview",
    ];
    let mut shown = serde_json::Map::new();
    for key in SHOWN {
        if let Some(value) = params.get(key) {
            shown.insert(key.to_string(), value.clone());
        }
    }
    if let Some(Value::Array(options)) = shown.get_mut("options") {
        for option in options {
            if let Some(option) = option.as_object_mut() {
                option
                    .retain(|key, _| matches!(key.as_str(), "id" | "label" | "effect" | "detail"));
            }
        }
    }
    Value::Object(shown)
}
