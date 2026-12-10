//! One offer and one id mapping for the consent card and settings page.

use std::{collections::BTreeMap, future::Future, sync::Arc};

use cerebellum_ability::{canonical::canonical_json_bytes, page::ScopeChoice, Platform, Token};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{card_text, Reach};
use crate::{terminal_arbiter::TerminalArbiter, AcceptedBindFacts, Planes};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickRequest {
    AttendedCall,
    DesktopChoices,
    PhoneChoices,
    Grant,
}

impl PickRequest {
    pub(crate) fn allows_setup(self) -> bool {
        matches!(self, Self::AttendedCall | Self::DesktopChoices)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum PickError {
    NothingToPick,
    SetupDeclined,
    StoreUnavailable {
        token: String,
        reason: &'static str,
    },
    /// The outer arbiter already owns the terminal reply.
    Stopped,
}

impl PickError {
    pub const fn code(&self) -> Option<&'static str> {
        match self {
            Self::NothingToPick => Some("ability_nothing_to_pick"),
            Self::SetupDeclined => Some("ability_setup_declined"),
            Self::StoreUnavailable { .. } => Some("ability_store_unavailable"),
            Self::Stopped => None,
        }
    }

    pub fn remedy(&self) -> Option<&'static str> {
        match self {
            Self::StoreUnavailable {
                reason: "setup_needed",
                ..
            } => Some(card_text::SETUP_REMEDY),
            _ => None,
        }
    }

    pub(crate) fn unavailable(token: &str, reason: &'static str) -> Self {
        Self::StoreUnavailable {
            token: token.into(),
            reason,
        }
    }
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub struct CardPicks {
    pub sections: Vec<Section>,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub struct Section {
    pub key: &'static str,
    pub kind: String,
    pub label: &'static str,
    pub min: usize,
    pub max: usize,
    pub options: Vec<PickOption>,
}

#[derive(Clone, Debug, Serialize, Eq, PartialEq)]
pub struct PickOption {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    App(String),
    Site(String),
    Store { token: Token, id: String },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OfferedPicks {
    pub card_picks: CardPicks,
    pub picks_digest: String,
    targets: BTreeMap<&'static str, BTreeMap<String, Target>>,
}

impl OfferedPicks {
    pub fn target(&self, section: &str, id: &str) -> Option<&Target> {
        self.targets.get(section)?.get(id)
    }

    /// Build an offer after the caller authorizes the settings operation or
    /// checks that the attended card supports `consent-card-picks/v1` and
    /// `card-presence/v1`. The name lookup must match the full installed app
    /// identity, not just the app title.
    pub async fn read(
        planes: &Planes,
        facts: &AcceptedBindFacts,
        gate: Arc<TerminalArbiter>,
        reach: &Reach,
        request: PickRequest,
        installed_name: impl FnMut(card_text::AppIdentity<'_>) -> Option<String>,
    ) -> Result<Self, PickError> {
        if gate.gate.stopped() {
            return Err(PickError::Stopped);
        }
        let plane = &planes.management.abilities;
        let result = build(reach, plane.platform, installed_name, |token| {
            plane.offer_choices(&planes.browser, facts, gate.clone(), token, request)
        })
        .await;
        if gate.gate.stopped() {
            return Err(PickError::Stopped);
        }
        result
    }
}

#[derive(Default)]
struct Sections {
    sections: Vec<Section>,
    targets: BTreeMap<&'static str, BTreeMap<String, Target>>,
}

impl Sections {
    fn add(
        &mut self,
        key: &'static str,
        kind: impl Into<String>,
        label: &'static str,
        entries: impl Iterator<Item = (PickOption, Target)>,
    ) -> bool {
        let (options, targets): (Vec<_>, BTreeMap<_, _>) = entries
            .map(|(option, target)| {
                let id = option.id.clone();
                (option, (id, target))
            })
            .unzip();
        if options.is_empty() {
            return true;
        }
        if options.len() != targets.len() {
            return false;
        }
        self.sections.push(Section {
            key,
            kind: kind.into(),
            label,
            min: 0,
            max: options.len(),
            options,
        });
        self.targets.insert(key, targets);
        true
    }

    fn finish(self) -> Result<OfferedPicks, PickError> {
        if self.sections.is_empty() {
            return Err(PickError::NothingToPick);
        }
        let card_picks = CardPicks {
            sections: self.sections,
        };
        let canonical = canonical_json_bytes(
            &serde_json::to_value(&card_picks).expect("pick sections serialize"),
        );
        let picks_digest = format!("sha256:{:x}", Sha256::digest(canonical));
        Ok(OfferedPicks {
            card_picks,
            picks_digest,
            targets: self.targets,
        })
    }
}

async fn build<F: Future<Output = Result<Vec<ScopeChoice>, PickError>>>(
    reach: &Reach,
    platform: Platform,
    mut installed_name: impl FnMut(card_text::AppIdentity<'_>) -> Option<String>,
    mut store_choices: impl FnMut(Token) -> F,
) -> Result<OfferedPicks, PickError> {
    let mut stores: Vec<_> = reach.stores.iter().collect();
    stores.sort_unstable();
    let mut listings = Vec::with_capacity(stores.len());
    for store in stores {
        let token = Token::parse(store)
            .ok_or_else(|| PickError::unavailable(store, "ability_token_unknown"))?;
        listings.push((token, store_choices(token).await?));
    }
    let mut sections = Sections::default();
    // Enumerate before filtering for the system: the reach digest sorts the
    // whole apps array, including entries without an identity for this host.
    let mut apps: Vec<_> = reach.apps.iter().collect();
    apps.sort_unstable_by(|a, b| a.title.cmp(&b.title));
    sections.add(
        "apps",
        "ability.apps",
        card_text::APPS,
        apps.into_iter().enumerate().filter_map(|(index, app)| {
            use card_text::AppIdentity::*;
            let identity = match platform {
                Platform::MacOs => app.macos.as_ref().map(MacOs),
                Platform::Windows => app.windows.as_ref().map(Windows),
                Platform::Linux => app.linux.as_ref().map(Linux),
            }?;
            let name = installed_name(identity);
            Some((
                PickOption {
                    id: index.to_string(),
                    label: card_text::app_option(identity, name.as_deref()),
                },
                Target::App(app.title.clone()),
            ))
        }),
    );
    let mut sites: Vec<_> = reach.sites.iter().collect();
    sites.sort_unstable();
    sections.add(
        "sites",
        "ability.sites",
        card_text::SITES,
        sites.into_iter().enumerate().map(|(index, site)| {
            (
                PickOption {
                    id: index.to_string(),
                    label: site.clone(),
                },
                Target::Site(site.clone()),
            )
        }),
    );
    for (token, choices) in listings {
        let key = token.info().scope_key;
        let labels = card_text::store_options(&choices);
        if !sections.add(
            key,
            format!("ability.store.{key}"),
            card_text::store_section(token),
            choices.into_iter().zip(labels).map(|(choice, label)| {
                (
                    PickOption {
                        id: choice.id.clone(),
                        label,
                    },
                    Target::Store {
                        token,
                        id: choice.id,
                    },
                )
            }),
        ) {
            return Err(PickError::unavailable(
                token.as_str(),
                "ability_source_failed",
            ));
        }
    }
    sections.finish()
}

#[cfg(test)]
mod tests;
