use super::{CardDetails, CardKind, CardRequest, GrantCardRequest, NotACard};
use crate::cingulate_client::features::CingulateFeatures;
use serde_json::Value;
use std::{collections::BTreeMap, ops::Deref, time::Duration};

/// A mixed collection of cards for wire comparisons. Each variant still
/// holds the actual request type accepted by the desk.
#[derive(Debug, Clone)]
pub(crate) enum FixtureCard {
    Ordinary(CardRequest),
    Grant(GrantCardRequest),
}

impl FixtureCard {
    /// Reuse a generic Cingulate vector under a chosen local kind for desk
    /// lifecycle tests. This deliberately skips the per-family payload checks
    /// the production builders apply: the vendored vectors are shaped like
    /// app cards and some carry option ids (such as `app_30m`) that no
    /// cerebellum producer emits. Builder validation is tested separately
    /// through `from_body`; this helper never exists in production builds.
    pub(crate) fn from_wire_vector(
        kind: CardKind,
        body: &Value,
        deadline: Duration,
        reference: Option<&str>,
        key: Option<&str>,
    ) -> Result<Self, NotACard> {
        assert!(
            !matches!(kind, CardKind::SecretUse | CardKind::AbilityTurnOn),
            "generic wire vectors have no dedicated filing or ability shape"
        );
        let details = super::map_wire_vector(kind, body, deadline, reference, key)?;
        if kind.requires_agent_grant_store() {
            Ok(Self::Grant(GrantCardRequest(details)))
        } else {
            Ok(Self::Ordinary(CardRequest(details)))
        }
    }

    pub(crate) fn from_body(
        kind: CardKind,
        body: &Value,
        deadline: Duration,
        reference: Option<&str>,
        key: Option<&str>,
    ) -> Result<Self, NotACard> {
        macro_rules! build {
            ($builder:path, $family:ident) => {
                $builder(body, deadline, reference, key).map(Self::$family)
            };
        }
        match kind {
            CardKind::WebsiteAccessInCall => {
                build!(GrantCardRequest::website_access_in_call, Grant)
            }
            CardKind::WebsiteAccessInAdvance => {
                build!(GrantCardRequest::website_access_in_advance, Grant)
            }
            CardKind::AppControl => build!(GrantCardRequest::app_control, Grant),
            CardKind::Takeover => build!(GrantCardRequest::takeover, Grant),
            CardKind::UserBrowserSite => build!(GrantCardRequest::user_browser_site, Grant),
            CardKind::LoginImport => build!(CardRequest::login_import, Ordinary),
            CardKind::LoginCapture => build!(CardRequest::login_capture, Ordinary),
            CardKind::ProfileReidentification => {
                build!(CardRequest::profile_reidentification, Ordinary)
            }
            CardKind::StuckProfileClearance => {
                build!(CardRequest::stuck_profile_clearance, Ordinary)
            }
            CardKind::SecretUse => CardRequest::secret_use(body).map(Self::Ordinary),
            CardKind::AbilityTurnOn => Err(NotACard("use an ability package fixture")),
        }
    }

    pub(crate) fn into_details(self) -> CardDetails {
        match self {
            Self::Ordinary(card) => card.into_details(),
            Self::Grant(card) => card.into_details(),
        }
    }

    pub(crate) fn for_features(self, features: CingulateFeatures) -> Self {
        match self {
            Self::Ordinary(card) => Self::Ordinary(CardRequest(card.0.for_features(features))),
            Self::Grant(card) => Self::Grant(GrantCardRequest(card.0.for_features(features))),
        }
    }

    pub(crate) fn everyday(self, device_check_setting: bool) -> Self {
        Self::Grant(self.grant().everyday(device_check_setting))
    }

    pub(crate) fn ordinary(self) -> CardRequest {
        match self {
            Self::Ordinary(card) => card,
            Self::Grant(_) => panic!("expected a card outside the unified grant store"),
        }
    }

    pub(crate) fn grant(self) -> GrantCardRequest {
        match self {
            Self::Grant(card) => card,
            Self::Ordinary(_) => panic!("expected a unified agent-grant card"),
        }
    }
}

impl CardKind {
    /// Whether production builds this kind as a `GrantCardRequest`, the type
    /// the desk sends only after checking the unified agent-grant store. The
    /// `consent_builders!` lists in the parent module are what production
    /// relies on; fixtures use this copy to pick the request type for a kind,
    /// and `legacy_builders_fix_their_card_kind_and_family` keeps the two in
    /// agreement. Keep it exhaustive so every new kind makes the choice.
    pub(crate) const fn requires_agent_grant_store(self) -> bool {
        match self {
            Self::WebsiteAccessInCall
            | Self::WebsiteAccessInAdvance
            | Self::AppControl
            | Self::Takeover
            | Self::UserBrowserSite => true,
            Self::LoginImport
            | Self::LoginCapture
            | Self::ProfileReidentification
            | Self::StuckProfileClearance
            | Self::SecretUse
            | Self::AbilityTurnOn => false,
        }
    }
}

impl Deref for FixtureCard {
    type Target = CardDetails;

    fn deref(&self) -> &CardDetails {
        match self {
            Self::Ordinary(card) => card,
            Self::Grant(card) => card,
        }
    }
}

/// Check the shared wire rules without producing a request for the desk.
pub(crate) fn validate_wire_vector(
    kind: CardKind,
    body: &Value,
    deadline: Duration,
    reference: Option<&str>,
    key: Option<&str>,
) -> Result<(), NotACard> {
    super::map_wire_vector(kind, body, deadline, reference, key).map(|_| ())
}

/// Recreate the wire stub used by the reader tests to register a saved offer.
/// It only carries the option ids needed by the scripted peer.
pub(crate) fn saved_user_browser_offer(
    grant_ids: Vec<String>,
    decline_id: String,
    next_steps: BTreeMap<String, String>,
) -> GrantCardRequest {
    GrantCardRequest(CardDetails {
        kind: CardKind::UserBrowserSite,
        params: serde_json::json!({"options": grant_ids.iter()
            .map(|id| serde_json::json!({"id":id})).collect::<Vec<_>>()}),
        grant_ids,
        decline_id,
        next_steps,
        everyday: None,
        words: None,
    })
}
