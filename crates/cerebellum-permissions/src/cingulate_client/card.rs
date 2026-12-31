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
use serde_json::{json, Map, Value};

use crate::ability_grants::{card_picks::OfferedPicks, card_text};
use crate::consent_card::{
    words::{Ability, Texts},
    Fonso, Phrase, Said,
};

use super::{subject, wire};

#[cfg(any(test, permission_fixtures))]
pub mod fixtures;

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

/// Every grant option id a takeover card may carry: exactly the takeover
/// choices `ComputerGrants::offered_choices` produces. A computer-grants test
/// builds each holder's takeover card through this check, in every build
/// profile. Answers to older cards that carried other ids are read elsewhere;
/// this list governs only what is sent.
pub const TAKEOVER_GRANT_CHOICES: [&str; 3] = ["allow_once", "computer_30m", "computer_always"];

/// A card that does not use the unified agent-grant store.
/// Ability approval, for example, uses a separate store.
#[derive(Debug, Clone, PartialEq)]
pub struct CardRequest(CardDetails);

/// A card that must check the unified agent-grant store before sending, even
/// if the card also offers a one-call choice.
///
/// ```compile_fail,E0308
/// use cerebellum_permissions::cingulate_client::{card::GrantCardRequest, desk::DeskSession};
///
/// async fn send(session: &mut DeskSession<'_>, card: GrantCardRequest) {
///     session.raise(card, "app").await.unwrap();
/// }
/// ```
///
/// ```compile_fail,E0308
/// use cerebellum_permissions::cingulate_client::{card::GrantCardRequest, desk::DeskSession};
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
    /// Set only on an everyday card, for which the person decides in Approvals
    /// whether allowing it needs the device check. Holds our own older
    /// setting, which is used with an approval service that can't decide.
    /// `for_features` turns this into request members right before sending.
    pub(super) everyday: Option<bool>,
    /// The facts of the card's texts, from which the apps make the sentences in
    /// the person's language. `for_features` puts them into the request if the
    /// approval service takes them.
    pub(super) words: Option<Value>,
}

impl CardDetails {
    /// Whether this card demands the check itself. For an everyday card that
    /// is known only after `for_features`.
    pub(crate) fn requires_device_check(&self) -> bool {
        self.params["require_presence"] == Value::Bool(true)
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn words(&self) -> Option<&Value> {
        self.words.as_ref()
    }

    /// Take the facts of the texts out of the request, so that the card is shown
    /// in English. Says whether there were any.
    pub(super) fn drop_words(&mut self) -> bool {
        self.params
            .as_object_mut()
            .is_some_and(|params| params.remove("words").is_some())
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

            pub fn into_details(self) -> CardDetails {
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

impl CardRequest {
    /// Demand the device check whatever the person's settings say.
    fn with_device_check(mut self) -> Self {
        self.0.params["require_presence"] = Value::Bool(true);
        self
    }
}

impl GrantCardRequest {
    /// Mark an everyday card. `device_check_setting` is our own older setting.
    /// Cards that must always ask are `CardRequest`s, which have no such mark.
    pub fn everyday(mut self, device_check_setting: bool) -> Self {
        self.0.everyday = Some(device_check_setting);
        self
    }
}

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
    let named = Ability {
        id: ability.to_owned(),
        title: title.to_owned(),
    };
    let shows_photoshop = offer.commands_photoshop();
    let show_acts = !(shows_photoshop && offer.offers_only_app_commands());
    let mut prompt = card_text::prompt(publisher, version, show_acts.then_some(acts));
    #[cfg(organizer_changes_reviewed)]
    if manifest["operations"]
        .as_array()
        .expect("validated operations")
        .iter()
        .any(|operation| operation["changes"] == true)
    {
        prompt.push(Phrase::OrganizerTurnOnReadOnly);
    }
    if offer.covers_a_whole_store() {
        // The card can't list people, so it says where they can be picked.
        prompt.push(Phrase::ChoosePeopleInAbilities {
            ability: named.clone(),
        });
    }
    if shows_photoshop {
        prompt.extend([
            Phrase::PhotoshopExportLocation,
            Phrase::PhotoshopPermissionPrompt,
        ]);
    }
    let prompt = Said::lines(prompt.into_iter().map(Said::from));
    let fonso = alfonso_name.map(|name| Fonso {
        id: agent_id.to_owned(),
        name: name.to_owned(),
    });
    let title = Said::from(card_text::title(named.clone(), fonso));
    let target = Said::from(Phrase::TheAbility { ability: named });
    let (allow, decline) = (Said::from(Phrase::Allow), Said::from(Phrase::Decline));
    let words = Texts {
        title: &title,
        prompt: &prompt,
        target: &target,
        facts: &[],
        options: vec![
            ("allow", vec![("label", &allow)]),
            ("decline", vec![("label", &decline)]),
        ],
        transient_preview: None,
        preview_notes: &[],
        picks: offer.words(),
    }
    .words();
    let subject = subject::ability_turn_on(agent_id, ability, package.reach_digest(), acts);
    let card = CardRequest(CardDetails {
        kind: CardKind::AbilityTurnOn,
        params: json!({
            "kind": wire::KIND_CONSENT,
            "title": title,
            "prompt": prompt,
            "scope": {"ability": ability},
            "target": {"kind": "ability", "label": target},
            "options": [
                {"id": "allow", "effect": "grant", "label": allow},
                {"id": "decline", "effect": "decline", "label": decline},
            ],
            "default": "decline",
            "on_expiry": "deny",
            "expires_in_ms": ABILITY_TURN_ON_EXPIRES_MS,
            "material_damage": false,
            "urgency": "normal",
            "late_execution": "notify_only",
            "dedup_key": &subject,
            "card_picks": &offer.card_picks,
            "picks_digest": offer.picks_digest,
        }),
        grant_ids: vec!["allow".into()],
        decline_id: "decline".into(),
        next_steps: BTreeMap::new(),
        everyday: None,
        words,
    })
    .with_device_check();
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

/// Check the fields that distinguish one generic consent family from another.
/// The shared adapter otherwise checks only invariants common to every card,
/// which would let a builder relabel another family's target, scope and picks.
fn validate_family(kind: CardKind, params: &Map<String, Value>) -> Result<(), NotACard> {
    let scope = params.get("scope").and_then(Value::as_object);
    let valid = match kind {
        CardKind::WebsiteAccessInCall | CardKind::WebsiteAccessInAdvance => {
            target_is(params, "site")
                && scope.is_some_and(|scope| {
                    has_keys(scope, &["origins", "tier"], &["hazards"])
                        && string_array(scope, "origins", true)
                        && integer(scope, "tier")
                        && optional_string_array(scope, "hazards")
                })
                && options_are(
                    params,
                    "deny",
                    &[
                        "allow_30m",
                        "allow_origin_always",
                        "allow_all_sites_30m",
                        "allow_all_sites_always",
                    ],
                )
        }
        CardKind::AppControl => {
            target_is(params, "app")
                && scope.is_some_and(|scope| {
                    has_keys(scope, &["app"], &["team_id", "apple_anchored"])
                        && non_empty_string(scope, "app")
                        && (!scope.contains_key("team_id") || non_empty_string(scope, "team_id"))
                        && (!scope.contains_key("apple_anchored")
                            || scope["apple_anchored"].as_bool().is_some())
                })
                && app_options_are(params)
        }
        CardKind::Takeover => {
            scope.is_some_and(|scope| {
                let whole_machine = target_is(params, "machine")
                    && has_keys(scope, &["takeover"], &[])
                    && scope["takeover"] == "machine";
                let timed_app = target_is(params, "app")
                    && has_keys(scope, &["app", "takeover", "duration_ms"], &[])
                    && non_empty_string(scope, "app")
                    && scope["takeover"] == "mouse"
                    && integer(scope, "duration_ms");
                whole_machine || timed_app
            }) && takeover_options_are(params)
        }
        CardKind::UserBrowserSite => {
            target_is(params, "site")
                && scope.is_some_and(|scope| {
                    has_keys(
                        scope,
                        &["browser", "origins", "severity_tier", "hazards"],
                        &[],
                    ) && scope["browser"] == "user"
                        && string_array(scope, "origins", true)
                        && integer(scope, "severity_tier")
                        && string_array(scope, "hazards", false)
                })
                && options_are(
                    params,
                    "deny",
                    &[
                        "allow_30m",
                        "allow_origin_always",
                        "allow_all_sites_30m",
                        "allow_all_sites_always",
                    ],
                )
        }
        CardKind::LoginImport => {
            target_is(params, "site")
                && scope.is_some_and(|scope| {
                    has_keys(scope, &["origin"], &[]) && non_empty_string(scope, "origin")
                })
                && options_are_where(params, "deny", |id| {
                    id == "hand_off"
                        || id
                            .strip_prefix("transfer:")
                            .is_some_and(|browser| !browser.is_empty())
                })
        }
        CardKind::LoginCapture => {
            target_is(params, "site")
                && scope.is_some_and(|scope| {
                    has_keys(scope, &["credential_domain", "account"], &[])
                        && non_empty_string(scope, "credential_domain")
                        && non_empty_string(scope, "account")
                })
                && options_are(params, "deny", &["allow"])
        }
        CardKind::ProfileReidentification => {
            target_is(params, "machine")
                && scope.is_some_and(|scope| {
                    has_keys(scope, &["old_identity", "new_identity", "generation"], &[])
                        && object(scope, "old_identity")
                        && object(scope, "new_identity")
                        && integer(scope, "generation")
                })
                && options_are(params, "deny", &["allow"])
        }
        CardKind::StuckProfileClearance => {
            target_is(params, "machine")
                && scope.is_some_and(|scope| {
                    has_keys(scope, &["profile_uuid", "sequence"], &[])
                        && non_empty_string(scope, "profile_uuid")
                        && integer(scope, "sequence")
                })
                && options_are(params, "keep", &["clear"])
        }
        CardKind::SecretUse | CardKind::AbilityTurnOn => false,
    };
    if valid {
        Ok(())
    } else {
        Err(NotACard("the body does not match the card family"))
    }
}

fn target_is(params: &Map<String, Value>, kind: &str) -> bool {
    params
        .get("target")
        .and_then(Value::as_object)
        .is_some_and(|target| {
            has_keys(target, &["kind", "label"], &[])
                && target["kind"] == kind
                && non_empty_string(target, "label")
        })
}

fn has_keys(object: &Map<String, Value>, required: &[&str], optional: &[&str]) -> bool {
    required.iter().all(|key| object.contains_key(*key))
        && object
            .keys()
            .all(|key| required.contains(&key.as_str()) || optional.contains(&key.as_str()))
}

fn non_empty_string(object: &Map<String, Value>, key: &str) -> bool {
    object
        .get(key)
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty())
}

fn integer(object: &Map<String, Value>, key: &str) -> bool {
    object.get(key).and_then(Value::as_u64).is_some()
}

fn object(object: &Map<String, Value>, key: &str) -> bool {
    object.get(key).and_then(Value::as_object).is_some()
}

fn string_array(object: &Map<String, Value>, key: &str, non_empty: bool) -> bool {
    object
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(|values| {
            (!non_empty || !values.is_empty())
                && values
                    .iter()
                    .all(|value| value.as_str().is_some_and(|value| !value.is_empty()))
        })
}

fn optional_string_array(object: &Map<String, Value>, key: &str) -> bool {
    !object.contains_key(key) || string_array(object, key, false)
}

/// An app card offers either the app grants or, on a process card, only
/// `allow_running_app`. That choice approves one running process, and its
/// answer is honoured only for a process subject. The payload of a process
/// card has the same target and scope as any other app card, so the card is
/// told apart the way `ComputerGrants` builds it: for a process subject the
/// whole choice list is replaced by that one grant and the decline. Offered
/// next to any other grant, it is a choice no producer makes.
fn app_options_are(params: &Map<String, Value>) -> bool {
    options_are(
        params,
        "deny",
        &[
            "allow_30m",
            "allow_always",
            "allow_once",
            "computer_30m",
            "computer_always",
        ],
    ) || options_are(params, "deny", &["allow_running_app"])
}

fn takeover_options_are(params: &Map<String, Value>) -> bool {
    options_are(params, "deny", &TAKEOVER_GRANT_CHOICES)
}

fn options_are(params: &Map<String, Value>, decline: &str, grants: &[&str]) -> bool {
    options_are_where(params, decline, |id| grants.contains(&id))
}

fn options_are_where(
    params: &Map<String, Value>,
    decline: &str,
    is_grant: impl Fn(&str) -> bool,
) -> bool {
    params
        .get("options")
        .and_then(Value::as_array)
        .is_some_and(|options| {
            options.iter().all(|option| {
                option.as_object().is_some_and(|option| {
                    let id = option.get("id").and_then(Value::as_str);
                    let effect = option.get("effect").and_then(Value::as_str);
                    match (id, effect) {
                        (Some(id), Some("grant")) => is_grant(id),
                        (Some(id), Some("decline")) => id == decline,
                        _ => false,
                    }
                })
            })
        })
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
            everyday: None,
            words: None,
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
    let params = body_params(body)?;
    validate_family(kind, &params)?;
    let mut card = map_consent_params(kind, params, deadline, requester_ref, dedup_key)?;
    card.words = body.get("words").cloned();
    Ok(card)
}

/// Adapt a Cingulate wire vector for desk lifecycle tests. Those tests reuse
/// one generic body under each local kind to focus on protocol lifecycle, not
/// payload validation. Production generic builders use `map_consent` instead.
#[cfg(test)]
fn map_wire_vector(
    kind: CardKind,
    body: &Value,
    deadline: Duration,
    requester_ref: Option<&str>,
    dedup_key: Option<&str>,
) -> Result<CardDetails, NotACard> {
    map_consent_params(kind, body_params(body)?, deadline, requester_ref, dedup_key)
}

fn map_consent_params(
    kind: CardKind,
    mut params: Map<String, Value>,
    deadline: Duration,
    requester_ref: Option<&str>,
    dedup_key: Option<&str>,
) -> Result<CardDetails, NotACard> {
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
        everyday: None,
        words: None,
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
