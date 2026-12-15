//! Terms for a new website approval, shared by both browser targets.

use crate::authorization::{
    HazardClass, Severity, COMPOSE, MAX_GRANTABLE_TIER, MUTATE_DURABLE, MUTATE_REVERSIBLE, OBSERVE,
};
use crate::management::BrowserGrantChoice;
use std::collections::BTreeSet;

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the live setting does not yet select a mode")
)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum WebsiteAccessMode {
    #[default]
    ByLevel,
    FullSite,
}

/// A grantable demand reduced to its minimum site offer, before the mode widens it.
pub(crate) struct WebsiteAccessDemand {
    minimum: WebsiteAccessOffer,
}

impl WebsiteAccessDemand {
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the website card writers do not yet use this policy"
        )
    )]
    pub(crate) fn new(severity: Severity, hazards: &BTreeSet<HazardClass>) -> Option<Self> {
        if !(OBSERVE..=MAX_GRANTABLE_TIER).contains(&severity.tier)
            || !hazards
                .iter()
                .all(|hazard| HazardClass::ALL.contains(hazard))
        {
            return None;
        }
        let minimum = if severity.tier == MUTATE_DURABLE
            || severity.credential
            || severity.financial
            || !hazards.is_empty()
        {
            WebsiteAccessOffer::Full
        } else if severity.tier == MUTATE_REVERSIBLE {
            WebsiteAccessOffer::Edit
        } else {
            WebsiteAccessOffer::Browse
        };
        Some(Self { minimum })
    }

    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the website card writers do not yet use this policy"
        )
    )]
    pub(crate) fn offer(&self, mode: WebsiteAccessMode) -> WebsiteAccessOffer {
        match mode {
            WebsiteAccessMode::ByLevel => self.minimum,
            WebsiteAccessMode::FullSite => WebsiteAccessOffer::Full,
        }
    }

    /// Whether public-site terms could cover this demand. The caller still checks
    /// that the remaining sites are public, the agent can hold the grant, and the
    /// current settings permit offering it.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the website card writers do not yet use this policy"
        )
    )]
    pub(crate) fn allows_all_public(&self) -> bool {
        self.minimum != WebsiteAccessOffer::Full
    }
}

/// Immutable action terms. Scope, duration and the right to offer a choice are
/// decided separately by the card path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WebsiteAccessOffer {
    Browse,
    Edit,
    Full,
}

impl WebsiteAccessOffer {
    pub(crate) const fn severity(self) -> Severity {
        match self {
            Self::Browse => Severity::new(COMPOSE, false, false),
            Self::Edit => Severity::new(MUTATE_REVERSIBLE, false, false),
            Self::Full => Severity::new(MUTATE_DURABLE, true, true),
        }
    }

    pub(crate) const fn hazards(self) -> &'static [HazardClass] {
        match self {
            Self::Browse | Self::Edit => &[],
            Self::Full => &HazardClass::ALL,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InvalidFrozenWebsiteOffer;

/// Derive the public alternative of a new-format card without using live settings
/// or the original demand. Pass the card's frozen granting IDs (not its decline
/// ID), after matching them against the card being settled. The caller must still
/// verify that the particular answered ID was offered.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the versioned website card reader does not yet use this policy"
    )
)]
pub(crate) fn all_public_offer(
    site_severity: Severity,
    site_hazards: &BTreeSet<HazardClass>,
    offered_grant_ids: &[impl AsRef<str>],
) -> Result<Option<WebsiteAccessOffer>, InvalidFrozenWebsiteOffer> {
    let site = [
        WebsiteAccessOffer::Browse,
        WebsiteAccessOffer::Edit,
        WebsiteAccessOffer::Full,
    ]
    .into_iter()
    .find(|offer| {
        offer.severity() == site_severity
            && offer.hazards().len() == site_hazards.len()
            && offer
                .hazards()
                .iter()
                .all(|hazard| site_hazards.contains(hazard))
    })
    .ok_or(InvalidFrozenWebsiteOffer)?;

    if offered_grant_ids.is_empty() {
        return Err(InvalidFrozenWebsiteOffer);
    }
    let choices = [
        BrowserGrantChoice::SiteThirtyMinutes,
        BrowserGrantChoice::OriginAlways,
        BrowserGrantChoice::AllSitesThirtyMinutes,
        BrowserGrantChoice::AllSitesAlways,
    ];
    let mut seen = BTreeSet::new();
    let mut public = false;
    for id in offered_grant_ids {
        let id = id.as_ref();
        let choice = choices
            .into_iter()
            .find(|choice| choice.option_id() == id)
            .ok_or(InvalidFrozenWebsiteOffer)?;
        if !seen.insert(id) {
            return Err(InvalidFrozenWebsiteOffer);
        }
        public |= choice.all_sites();
    }

    Ok(public.then_some(match site {
        WebsiteAccessOffer::Browse => WebsiteAccessOffer::Browse,
        WebsiteAccessOffer::Edit | WebsiteAccessOffer::Full => WebsiteAccessOffer::Edit,
    }))
}

#[cfg(test)]
mod tests;
