//! One offer and one id mapping for the consent card and settings page.

mod layers;

use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
};

use cerebellum_ability::{
    address::canonical_pick, app_command::AppCommand, canonical::canonical_json_bytes,
    label::is_label, page::ScopeChoice, scope::MAX_BOUND_IDS, Platform, Token,
};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::{card_text, card_text::SectionKind, scope_keys, AppCommandReach, GrantRow, Reach};
use crate::{
    cingulate_client::{desk::DeskSession, route::BoxFuture},
    consent_card::{words, Phrase, Said},
};

pub trait ChoiceReads: Sync {
    fn platform(&self) -> Platform;
    fn stopped(&self) -> bool;
    fn read_choices(
        &self,
        token: Token,
        request: PickRequest,
        saved: Vec<String>,
    ) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickRequest {
    AttendedCall,
    DesktopChoices,
    /// The system must not ask: a paired device cannot show its question on
    /// this computer, and a page that only shows the choices did not want one.
    ChoicesWithoutSetup,
    Grant,
}

impl PickRequest {
    pub fn allows_setup(self) -> bool {
        matches!(self, Self::AttendedCall | Self::DesktopChoices)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum PickError {
    CardUnsupported,
    CardTooLarge,
    NothingToPick,
    SetupDeclined {
        store: Token,
    },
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
            Self::CardUnsupported | Self::CardTooLarge => Some("ability_card_unsupported"),
            Self::NothingToPick => Some("ability_nothing_to_pick"),
            Self::SetupDeclined { .. } => Some("ability_setup_declined"),
            Self::StoreUnavailable { .. } => Some("ability_store_unavailable"),
            Self::Stopped => None,
        }
    }

    pub fn remedy(&self) -> Option<&'static str> {
        match self {
            Self::CardTooLarge => Some("Choose what this ability may read in Alfonso's settings."),
            #[cfg(notes_reviewed)]
            Self::StoreUnavailable {
                reason: "setup_needed",
                token,
            } if Token::parse(token) == Some(Token::Notes) => {
                Some(card_text::NOTES_PERMISSION_REMEDY)
            }
            Self::StoreUnavailable {
                reason: "setup_needed",
                ..
            } => Some(card_text::SETUP_REMEDY),
            Self::StoreUnavailable {
                reason: "source_missing",
                token,
            } => Token::parse(token).map(card_text::missing_source_remedy),
            _ => None,
        }
    }

    pub fn unavailable(token: &str, reason: &'static str) -> Self {
        // For the person it's the same as a Mac without the data, and the apps
        // have a sentence for that.
        let reason = match reason {
            "data_service_missing" => "source_missing",
            reason => reason,
        };
        Self::StoreUnavailable {
            token: token.into(),
            reason,
        }
    }
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct CardPicks {
    pub sections: Vec<Section>,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct Section {
    pub key: &'static str,
    pub kind: String,
    pub(crate) label: Said,
    pub min: usize,
    pub max: usize,
    pub options: Vec<PickOption>,
    /// Option ids to preselect when nothing is picked yet.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub default: Vec<String>,
    /// Option ids that must be the only pick in this section when picked.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub exclusive: Vec<String>,
    /// The apps offer a search box that filters `options` by label and detail.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub searchable: bool,
    /// Shown when `options` holds no person entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub empty: Option<&'static str>,
    item_noun: Said,
    /// Only the settings pages get it, see [`OfferedPicks::settings_sections`].
    #[serde(skip)]
    item_kind: &'static str,
}

impl Section {
    /// One of the listed items, such as "calendar".
    pub fn item_noun(&self) -> &str {
        self.item_noun.english()
    }

    fn words(&self) -> words::Section<'_> {
        fn row(option: &PickOption) -> (&str, words::Members<'_>) {
            let mut texts = vec![("label", &option.label)];
            texts.extend(option.detail.iter().map(|text| ("detail", text)));
            texts.extend(option.layers.name.iter().map(|text| ("name", text)));
            (&option.id, texts)
        }
        words::Section {
            key: self.key,
            label: &self.label,
            item_noun: &self.item_noun,
            rows: self.options.iter().map(row).collect(),
        }
    }
}

/// The most options a section offers. A covering-scope source caps its own
/// listing first (by recent activity); this keeps the apps' bound regardless.
pub const MAX_SECTION_OPTIONS: usize = 1_000;

#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct PickOption {
    pub id: String,
    pub label: Said,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<Said>,
    #[serde(flatten)]
    pub layers: PickLayers,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct PickLayers {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<Said>,
    #[serde(rename = "in", skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stays_out: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub more: Option<usize>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    App(String),
    Site(String),
    Store { token: Token, id: String },
    AppCommand(AppCommandReach),
}

#[derive(Clone, Debug, PartialEq)]
pub struct OfferedPicks {
    pub card_picks: CardPicks,
    pub picks_digest: String,
    targets: BTreeMap<&'static str, BTreeMap<String, Target>>,
    covered: BTreeMap<&'static str, BTreeMap<String, String>>,
}

impl OfferedPicks {
    pub fn choice_sections(&self) -> Vec<&Section> {
        self.card_picks.sections.iter().collect()
    }

    /// The sections as the settings pages get them. Approvals refuses a card with a member
    /// that it doesn't know, so the kind of the items never stands on one.
    pub fn settings_sections(&self) -> Vec<serde_json::Value> {
        let section = |section: &Section| {
            let mut sent = serde_json::to_value(section).expect("a section serializes");
            sent["item_kind"] = section.item_kind.into();
            sent
        };
        self.card_picks.sections.iter().map(section).collect()
    }

    /// The texts of the sections for the facts of a card.
    pub(crate) fn words(&self) -> Vec<words::Section<'_>> {
        self.card_picks
            .sections
            .iter()
            .map(Section::words)
            .collect()
    }

    pub fn target(&self, section: &str, id: &str) -> Option<&Target> {
        self.targets.get(section)?.get(id)
    }

    pub fn covered_by(&self, section: &str, id: &str) -> Option<&str> {
        self.covered.get(section)?.get(id).map(String::as_str)
    }

    pub fn account_summary(&self, section: &str, option: &PickOption) -> Option<String> {
        match self.target(section, &option.id) {
            Some(Target::Store {
                token: Token::Mail,
                id,
            }) if cerebellum_ability::mailboxes::is_account_id(id) => {
                layers::account_summary(option.label.english())
            }
            _ => None,
        }
    }

    /// Whether a store is offered through the id covering everything in it.
    pub(crate) fn covers_a_whole_store(&self) -> bool {
        self.targets
            .values()
            .flat_map(BTreeMap::values)
            .any(|target| {
                matches!(target, Target::Store { token, id }
                    if token.info().scope_check.covering_id() == Some(id.as_str()))
            })
    }

    /// Whether app commands are all the ability offers.
    pub(crate) fn offers_only_app_commands(&self) -> bool {
        let mut targets = self.targets.values().flat_map(BTreeMap::values).peekable();
        targets.peek().is_some() && targets.all(|target| matches!(target, Target::AppCommand(_)))
    }

    /// Whether commands for Photoshop are offered, which only macOS does.
    pub(crate) fn commands_photoshop(&self) -> bool {
        self.targets
            .values()
            .flat_map(BTreeMap::values)
            .any(|target| {
                matches!(target, Target::AppCommand(declared)
                    if declared.matches(AppCommand::PhotoshopDocuments)
                        || declared.matches(AppCommand::PhotoshopExport))
            })
    }

    /// What can be offered without reading any store: the apps, sites and
    /// commands of a saved grant's reach, whether picked or not, and its store
    /// picks. An option id depends only on the reach or on the store and the
    /// saved id, so these ids are the ones a live offer gives the same choices.
    /// The store options have no labels: this offer maps a request and is never
    /// shown. `None` when there is nothing to offer.
    pub fn from_saved(row: &GrantRow, platform: Platform) -> Option<Self> {
        let mut sections = Sections::default();
        sections.add_apps_and_sites(&row.reach, platform, |_| None);
        for (name, ids) in &row.picks.stores {
            let token = Token::parse(name)?;
            // A live offer spells each address one way, also one that was
            // saved in an older spelling.
            let ids: BTreeSet<_> = match token.info().scope_check.covering_id() {
                Some(_) => ids.iter().map(|id| canonical_pick(id)).collect(),
                None => ids.iter().cloned().collect(),
            };
            let entries = ids.into_iter().map(|id| {
                let option = PickOption {
                    id: store_option_id(token, platform, &id),
                    label: Said::as_written(""),
                    detail: None,
                    layers: PickLayers::default(),
                };
                (option, Target::Store { token, id })
            });
            if !sections.add(SectionKind::Store(token), SectionShape::default(), entries) {
                return None;
            }
        }
        sections.add_app_commands(&row.reach, platform).ok()?;
        sections
            .finish(Surface::Settings, &BTreeSet::new(), platform)
            .ok()
    }

    /// Preselect nothing in the sections of `tokens`. Used for scopes a saved
    /// grant already named: the person picks there, rather than starting from
    /// a default such as "All chats".
    pub fn without_defaults(&mut self, tokens: &[Token]) {
        let mut changed = false;
        for section in &mut self.card_picks.sections {
            if tokens
                .iter()
                .any(|token| token.info().scope_key == section.key)
                && !section.default.is_empty()
            {
                section.default.clear();
                changed = true;
            }
        }
        if changed {
            self.picks_digest = picks_digest(&self.card_picks);
        }
    }

    /// Begin an attended turn-on only after coverage misses. A covered call
    /// does not use this path; an unsupported peer can't trigger a store read.
    pub fn read_attended_miss<'a, F, S>(
        session: &DeskSession<'_>,
        source: S,
        reach: &'a Reach,
        installed_name: F,
    ) -> impl Future<Output = Result<Self, PickError>> + use<'a, F, S>
    where
        F: FnMut(card_text::AppIdentity<'_>) -> Option<String>,
        S: ChoiceReads + 'a,
    {
        // Check the approval service's features before waiting on a personal
        // store, without holding a reference to the desk session across the wait.
        let checked = session
            .check_ability_turn_on()
            .map_err(|_| PickError::CardUnsupported);
        let surface = if session
            .features()
            .is_some_and(|features| features.card_pick_layers)
        {
            Surface::LayeredCard
        } else {
            Surface::Card
        };
        async move {
            checked?;
            Self::read_from_source(
                &source,
                reach,
                PickRequest::AttendedCall,
                surface,
                None,
                installed_name,
            )
            .await
        }
    }

    /// Build an offer for an authorized settings operation. Attended calls
    /// use `read_attended_miss` to check the peer before reading any stores.
    /// Match installed app names by full identity, not just the app title.
    /// `saved` is this agent's grant, if any: the addresses it picked are
    /// offered even when the store would leave them out of its listing.
    pub async fn read(
        source: impl ChoiceReads,
        reach: &Reach,
        request: PickRequest,
        saved: Option<&GrantRow>,
        installed_name: impl FnMut(card_text::AppIdentity<'_>) -> Option<String>,
    ) -> Result<Self, PickError> {
        if request == PickRequest::AttendedCall {
            return Err(PickError::CardUnsupported);
        }
        Self::read_from_source(
            &source,
            reach,
            request,
            Surface::Settings,
            saved,
            installed_name,
        )
        .await
    }

    async fn read_from_source(
        source: &impl ChoiceReads,
        reach: &Reach,
        request: PickRequest,
        surface: Surface,
        saved: Option<&GrantRow>,
        installed_name: impl FnMut(card_text::AppIdentity<'_>) -> Option<String>,
    ) -> Result<Self, PickError> {
        if source.stopped() {
            return Err(PickError::Stopped);
        }
        let platform = source.platform();
        let saved_mail = saved
            .map(|row| row.preselected_picks(reach, |_, _| true))
            .and_then(|mut picks| picks.stores.remove(Token::Mail.as_str()))
            .unwrap_or_default()
            .into_iter()
            .map(|id| store_option_id(Token::Mail, platform, &id))
            .collect();
        let result = build_with_saved(
            reach,
            platform,
            surface,
            &saved_mail,
            installed_name,
            |token| source.read_choices(token, request, saved_addresses(saved, reach, token)),
        )
        .await;
        if source.stopped() {
            return Err(PickError::Stopped);
        }
        result
    }
}

/// The addresses a saved grant picked for `token`, if its picks are addresses.
/// A pick saved with an earlier meaning is not one.
fn saved_addresses(saved: Option<&GrantRow>, reach: &Reach, token: Token) -> Vec<String> {
    let (Some(row), Some(all)) = (saved, token.info().scope_check.covering_id()) else {
        return Vec::new();
    };
    row.preselected_picks(reach, |_, id| id != all)
        .stores
        .remove(token.as_str())
        .unwrap_or_default()
}

// Store ids may be too long or use characters Cingulate refuses. Both the
// settings page and the card use this stable id; only the mapping uses the
// original id, which is what we save and use to call the personal store.
// A scope whose ids changed meaning hashes a different name than its token,
// so an id from an offer made with the earlier meaning is never offered again.
fn store_option_id(token: Token, platform: Platform, source_id: &str) -> String {
    let digest = format!(
        "{:x}",
        Sha256::digest(format!(
            "{}\n{source_id}",
            scope_keys::option_domain(token, platform)
        ))
    );
    format!("s{}", &digest[..24])
}

#[derive(Default)]
struct Sections {
    sections: Vec<Section>,
    targets: BTreeMap<&'static str, BTreeMap<String, Target>>,
}

/// Where an offer is shown. The two shapes have different digests, so an
/// answer to a card is never read as a settings choice or the reverse.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Surface {
    /// Settings uses layered choices, and can keep picks beyond the display cap.
    Settings,
    /// A turn-on card in the Approvals service, whose sections hold plain
    /// options only. A store with an id covering everything offers just that
    /// id there; see `AbilityPlane::card_choices`.
    Card,
    LayeredCard,
}

impl Surface {
    fn is_card(self) -> bool {
        self != Self::Settings
    }
}

/// The section members a covering-scope store sets.
#[derive(Default)]
struct SectionShape {
    min: usize,
    label: Option<Phrase>,
    empty: Option<&'static str>,
    default: Vec<String>,
    exclusive: Vec<String>,
    searchable: bool,
}

impl Sections {
    fn add(
        &mut self,
        section_kind: SectionKind,
        shape: SectionShape,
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
        let text = section_kind.text();
        // A grant binds at most `MAX_BOUND_IDS` ids per store, so a store
        // section never asks for more, however many options it lists.
        let (key, kind, max) = match section_kind {
            SectionKind::Apps => ("apps", "ability.apps".into(), options.len()),
            SectionKind::Sites => ("sites", "ability.sites".into(), options.len()),
            SectionKind::AppCommands | SectionKind::PhotoshopCommands => {
                ("app_commands", "ability.app_commands".into(), options.len())
            }
            SectionKind::Store(token) => {
                let key = token.info().scope_key;
                (
                    key,
                    format!("ability.store.{key}"),
                    options.len().min(MAX_BOUND_IDS),
                )
            }
        };
        self.sections.push(Section {
            key,
            kind,
            label: shape.label.map(Said::from).unwrap_or(text.label),
            min: shape.min,
            max,
            options,
            default: shape.default,
            exclusive: shape.exclusive,
            searchable: shape.searchable,
            empty: shape.empty,
            item_noun: text.item_noun,
            item_kind: text.item_kind,
        });
        self.targets.insert(key, targets);
        true
    }

    fn add_apps_and_sites(
        &mut self,
        reach: &Reach,
        platform: Platform,
        mut installed_name: impl FnMut(card_text::AppIdentity<'_>) -> Option<String>,
    ) {
        // Enumerate before filtering for the system: the reach digest sorts the
        // whole apps array, including entries without an identity for this host.
        let mut apps: Vec<_> = reach.apps.iter().collect();
        apps.sort_unstable_by(|a, b| a.title.cmp(&b.title));
        self.add(
            SectionKind::Apps,
            SectionShape::default(),
            apps.into_iter().enumerate().filter_map(|(index, app)| {
                use card_text::AppIdentity::*;
                let identity = match platform {
                    Platform::MacOs => app.macos.as_ref().map(MacOs),
                    Platform::Windows => app.windows.as_ref().map(Windows),
                    Platform::Linux => app.linux.as_ref().map(Linux),
                }?;
                let name = installed_name(identity);
                let label = card_text::app_option(identity, name.as_deref());
                // An identity or origin is what the person agrees to, so one that
                // can't be shown whole is left out rather than cut.
                is_label(&label).then(|| {
                    (
                        PickOption {
                            id: index.to_string(),
                            label: Said::as_written(label),
                            detail: None,
                            layers: PickLayers::default(),
                        },
                        Target::App(app.title.clone()),
                    )
                })
            }),
        );
        let mut sites: Vec<_> = reach.sites.iter().collect();
        sites.sort_unstable();
        self.add(
            SectionKind::Sites,
            SectionShape::default(),
            sites
                .into_iter()
                .enumerate()
                .filter(|(_, site)| is_label(site))
                .map(|(index, site)| {
                    (
                        PickOption {
                            id: index.to_string(),
                            label: Said::as_written(site),
                            detail: None,
                            layers: PickLayers::default(),
                        },
                        Target::Site(site.clone()),
                    )
                }),
        );
    }

    fn add_app_commands(&mut self, reach: &Reach, platform: Platform) -> Result<(), PickError> {
        let mut commands = Vec::new();
        let mut heading = None;
        for declaration in &reach.app_commands {
            let Some(command) = AppCommand::ALL
                .into_iter()
                .find(|&command| platform == Platform::MacOs && declaration.matches(command))
            else {
                return Err(PickError::NothingToPick);
            };
            let kind = SectionKind::for_command(command);
            // One heading names one app. Each built-in ability keeps to one, so refuse
            // any other instead of listing an email command under Photoshop.
            if *heading.get_or_insert(kind) != kind {
                return Err(PickError::NothingToPick);
            }
            let label = match command {
                AppCommand::MailCreateDraft => Phrase::CreateDraftInMail,
                AppCommand::MailSend => Phrase::SendEmailInMail,
                AppCommand::PhotoshopDocuments => Phrase::SeePhotoshopDocuments,
                AppCommand::PhotoshopExport => Phrase::ExportPhotoshopDocument,
            };
            commands.push((
                PickOption {
                    id: command.spec().command.into(),
                    label: label.into(),
                    detail: None,
                    layers: PickLayers::default(),
                },
                Target::AppCommand(declaration.clone()),
            ));
        }
        // Commands are granted all or none: a saved row records the whole reach.
        let shape = SectionShape {
            min: commands.len(),
            ..SectionShape::default()
        };
        if let Some(kind) = heading {
            if !self.add(kind, shape, commands.into_iter()) {
                return Err(PickError::NothingToPick);
            }
        }
        Ok(())
    }

    fn finish(
        mut self,
        surface: Surface,
        saved_mail: &BTreeSet<String>,
        platform: Platform,
    ) -> Result<OfferedPicks, PickError> {
        if self.sections.is_empty() {
            return Err(PickError::NothingToPick);
        }
        if surface.is_card() || platform == Platform::MacOs {
            layers::cut(&mut self, surface, saved_mail, platform)?;
        }
        let mut covered = BTreeMap::new();
        for section in &mut self.sections {
            for option in &mut section.options {
                if let Some(parent) = option
                    .layers
                    .parent
                    .as_ref()
                    .filter(|_| !option.layers.stays_out)
                {
                    covered
                        .entry(section.key)
                        .or_insert_with(BTreeMap::new)
                        .insert(option.id.clone(), parent.clone());
                }
                if surface == Surface::Card {
                    option.layers = PickLayers::default();
                    option.detail = None;
                }
            }
        }
        let card_picks = CardPicks {
            sections: self.sections,
        };
        let picks_digest = picks_digest(&card_picks);
        Ok(OfferedPicks {
            card_picks,
            picks_digest,
            targets: self.targets,
            covered,
        })
    }
}

fn picks_digest(card_picks: &CardPicks) -> String {
    // The item noun names the listed items for the operator's display.
    // It rides on the card and the settings sections from the same table,
    // but it is not part of the picks digest, so strip it before hashing
    // to keep the digest byte-identical for the same options.
    let mut digest_value = serde_json::to_value(card_picks).expect("pick sections serialize");
    if let Some(sections) = digest_value
        .get_mut("sections")
        .and_then(|sections| sections.as_array_mut())
    {
        for section in sections {
            if let Some(section) = section.as_object_mut() {
                section.remove("item_noun");
            }
        }
    }
    let canonical = canonical_json_bytes(&digest_value);
    format!("sha256:{:x}", Sha256::digest(canonical))
}

#[cfg(any(test, permission_fixtures))]
pub async fn build<F: Future<Output = Result<Vec<ScopeChoice>, PickError>>>(
    reach: &Reach,
    platform: Platform,
    surface: Surface,
    installed_name: impl FnMut(card_text::AppIdentity<'_>) -> Option<String>,
    store_choices: impl FnMut(Token) -> F,
) -> Result<OfferedPicks, PickError> {
    build_with_saved(
        reach,
        platform,
        surface,
        &BTreeSet::new(),
        installed_name,
        store_choices,
    )
    .await
}

async fn build_with_saved<F: Future<Output = Result<Vec<ScopeChoice>, PickError>>>(
    reach: &Reach,
    platform: Platform,
    surface: Surface,
    saved_mail: &BTreeSet<String>,
    installed_name: impl FnMut(card_text::AppIdentity<'_>) -> Option<String>,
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
    sections.add_apps_and_sites(reach, platform, installed_name);
    for (token, listed) in listings {
        let mut shape = SectionShape::default();
        let mut choices: Vec<_> = listed
            .into_iter()
            .filter_map(|choice| card_text::presentable(token, choice))
            .collect();
        let covering = token.info().scope_check.covering_id();
        if let Some(all) = covering.filter(|_| surface.is_card()) {
            // Whatever a source listed, a card never names anyone.
            choices = vec![card_text::covering_choice(all)];
            shape.min = 1;
        } else if let Some(all) = covering {
            // The rule covering everything comes first, then the rest by name.
            choices.sort_by(|a, b| {
                (b.id == all)
                    .cmp(&(a.id == all))
                    .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
                    .then_with(|| a.label.cmp(&b.label))
                    .then_with(|| a.id.as_bytes().cmp(b.id.as_bytes()))
            });
            choices.truncate(MAX_SECTION_OPTIONS);
            if choices.iter().any(|choice| choice.id == all) {
                shape.default = vec![store_option_id(token, platform, all)];
                shape.exclusive = shape.default.clone();
            }
            shape.searchable = true;
            shape.empty = Some(card_text::NO_CHATS);
        }
        if token == Token::Mail && platform == Platform::MacOs {
            shape.label = Some(Phrase::MailItMayRead);
            if !sections.add(
                SectionKind::Store(token),
                shape,
                layers::mail(choices, platform)?.into_iter(),
            ) {
                return Err(PickError::unavailable(
                    token.as_str(),
                    "choice_id_collision",
                ));
            }
            continue;
        }
        let labels = card_text::store_options(token, &choices);
        if !sections.add(
            SectionKind::Store(token),
            shape,
            choices.into_iter().zip(labels).map(|(choice, label)| {
                let label = card_text::store_row(token, &choice, label);
                // The labels are settled first: this line is the same for
                // every unmatched address, so it tells none of them apart.
                let unmatched = covering.is_some_and(|all| choice.id != all);
                // An empty detail means that not all of Contacts could be read,
                // so the address may be in it: then nothing is said.
                let detail = if token == Token::Mail {
                    // The address, if needed, is already part of the account label.
                    None
                } else {
                    choice
                        .detail
                        .or_else(|| unmatched.then(|| card_text::NO_MATCHING_CONTACT.to_owned()))
                        .filter(|detail| !detail.is_empty())
                };
                (
                    PickOption {
                        id: store_option_id(token, platform, &choice.id),
                        label,
                        detail: detail.map(Said::as_written),
                        layers: PickLayers::default(),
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
                "choice_id_collision",
            ));
        }
    }
    sections.add_app_commands(reach, platform)?;
    sections.finish(surface, saved_mail, platform)
}

#[cfg(test)]
mod tests;
