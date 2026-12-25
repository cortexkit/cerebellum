//! What the three levels of a website permission mean in a signed record.
//!
//! A record names its level by an id and a digest. The digest covers what the
//! level allows and the words that describe it, so two versions of this program
//! that mean different things by "Edit" can't take one for the other: the one
//! that doesn't know the digest refuses the record.
//!
//! **To change a level, add a second definition and keep the old one** for as
//! long as records with it can exist. The old one then needs its severity and
//! hazards written out, because it must go on allowing what it always did. A
//! test compares each digest with what the code says today and fails when the
//! two part ways.

use std::collections::BTreeSet;

use cingulate_grant::{canonicalize, Action, Effect};
use serde_json::json;

use crate::authorization::{HazardClass, Severity};
use crate::website_access::WebsiteAccessOffer;

/// One meaning of one level.
pub(super) struct Definition {
    pub(super) id: &'static str,
    /// The name of the level, as cards show it. Written out here and not read
    /// from the card's code, so that a new wording there can't change a digest.
    pub(super) name: &'static str,
    /// The whole sentence that a card shows for the level.
    pub(super) text: &'static str,
    /// What the signed sheet says after "Cedar may".
    pub(super) label: &'static str,
    pub(super) effect: Effect,
    pub(super) severity: Severity,
    pub(super) hazards: &'static [HazardClass],
    /// What [`Self::computed_digest`] gives for everything above but the label
    /// and the effect, which stand in the record itself.
    pub(super) digest: &'static str,
}

pub(super) const DEFINITIONS: &[Definition] = &[
    Definition {
        id: "browse",
        name: "Browse",
        text: "Read pages and click ordinary links and buttons.",
        label: "Read pages and click ordinary links and buttons",
        effect: Effect::Read,
        severity: WebsiteAccessOffer::Browse.severity(),
        hazards: WebsiteAccessOffer::Browse.hazards(),
        digest: "a9c0b019af58a4e3c5aa8e24210735d65010e4cd81b4ff172064b323689de896",
    },
    Definition {
        id: "edit",
        name: "Edit",
        text: "Browse, type and change form fields.",
        label: "Browse, type and change form fields",
        effect: Effect::Change,
        severity: WebsiteAccessOffer::Edit.severity(),
        hazards: WebsiteAccessOffer::Edit.hazards(),
        digest: "f17862143dcf2cacdabc55976fbb736920a517c0f7172759f82d8340b38956b9",
    },
    Definition {
        id: "full",
        name: "Full site access",
        text: "Read, click, fill in forms and make lasting changes. This includes saving, sending, posting and submitting sign-in forms, payment forms and forms the browser can't fully check.",
        label: "Read, click, fill in forms, sign in, pay and make lasting changes",
        effect: Effect::Send,
        severity: WebsiteAccessOffer::Full.severity(),
        hazards: WebsiteAccessOffer::Full.hazards(),
        digest: "bfd4a2448c9e9467f786b6055f808026b3ebd4b7d1b8c667172389a6ae9e9d35",
    },
];

impl Definition {
    /// SHA-256 of the canonical JSON of what the level allows and says.
    pub(super) fn computed_digest(&self) -> String {
        let hazards: Vec<_> = self.hazards.iter().map(|hazard| hazard.as_str()).collect();
        let meaning = json!({
            "level": self.id,
            "sentences": [self.name, self.text],
            "tier": self.severity.tier,
            "credential": self.severity.credential,
            "financial": self.severity.financial,
            "hazards": hazards,
        });
        let canonical = canonicalize(meaning.to_string().as_bytes())
            .expect("strings, booleans and small numbers have a canonical form");
        cortexkit_fleet_guard::cortexkit_fleet_records::fingerprint(&canonical)
    }

    /// The level as a record names it.
    pub(super) fn action(&self) -> Action {
        Action {
            id: self.id.into(),
            definition_digest: self.digest.into(),
            label: self.label.into(),
            effect: self.effect,
        }
    }

    /// Whether the digest still says what the code allows. If somebody changed
    /// a level and overlooked the failing test, its records are refused instead
    /// of being given the new meaning.
    fn holds(&self) -> bool {
        self.digest == self.computed_digest()
    }
}

/// The definition of what a card allows, for a new record.
pub(super) fn definition_of(
    severity: Severity,
    hazards: &BTreeSet<HazardClass>,
) -> Option<&'static Definition> {
    DEFINITIONS.iter().find(|definition| {
        definition.severity == severity
            && definition.hazards.len() == hazards.len()
            && definition.hazards.iter().all(|one| hazards.contains(one))
            && definition.holds()
    })
}

/// The definition that this action names, if this version knows exactly it: the
/// same id, digest, words and effect.
pub(super) fn definition(action: &Action) -> Option<&'static Definition> {
    DEFINITIONS.iter().find(|definition| {
        definition.id == action.id
            && definition.digest == action.definition_digest
            && definition.label == action.label
            && definition.effect == action.effect
            && definition.holds()
    })
}
