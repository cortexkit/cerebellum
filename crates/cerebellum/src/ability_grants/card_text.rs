//! Wording shared by ability consent cards and the settings-page check.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

use cerebellum_ability::{page::ScopeChoice, Platform, Token};

use super::{LinuxIdentity, MacosIdentity, WindowsIdentity};
use crate::{
    ability_catalog::wording::{acts_sentence, audit_sentence},
    computer_capability::cursor::agent_names::Names,
    login_capture::vault::{ClaustrumVault, CookieVault},
};

pub const ALLOW: &str = "Allow";
pub const DECLINE: &str = "Decline";
pub const BUSY_REMEDY: &str = "A turn-on card for this ability is already waiting. Answer it, or turn the ability on in this Fonso's settings.";
pub const SETUP_REMEDY: &str = "Finish setting this up on the computer, then try again.";

pub(super) enum SectionKind {
    Apps,
    Sites,
    /// A personal store on the given platform. The platform decides what Mail
    /// offers: accounts on macOS, Outlook folders on Windows.
    Store(Token, Platform),
}

pub(super) struct SectionText {
    pub label: &'static str,
    pub item_noun: &'static str,
    /// Shown when the section lists nobody to pick beyond a rule covering
    /// everything ("All chats").
    pub empty: Option<&'static str>,
}

impl SectionKind {
    pub(super) fn text(&self) -> SectionText {
        let (label, item_noun) = match self {
            Self::Apps => ("Apps it may use", "app"),
            Self::Sites => ("Sites it may open", "site"),
            Self::Store(Token::Calendar, _) => ("Calendars it may read", "calendar"),
            Self::Store(Token::Reminders, _) => ("Reminder lists it may read", "reminder list"),
            Self::Store(Token::Contacts, _) => ("Contact groups it may read", "contact group"),
            Self::Store(Token::Messages, _) => ("Chats it may read", "conversation"),
            Self::Store(Token::Mail, Platform::MacOs) => ("Accounts it may read", "account"),
            Self::Store(Token::Mail, _) => ("Mailboxes it may read", "mailbox"),
        };
        SectionText {
            label,
            item_noun,
            empty: match self {
                Self::Store(Token::Messages, _) => Some("No chats yet."),
                _ => None,
            },
        }
    }
}

pub struct FleetIdentity {
    route: Box<dyn CookieVault>,
}

impl FleetIdentity {
    pub fn supervised(connection_file: PathBuf, module_id: String) -> Self {
        Self {
            route: Box::new(ClaustrumVault::management(
                connection_file,
                module_id,
                "entorhinal",
            )),
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(route: impl CookieVault + 'static) -> Self {
        Self {
            route: Box::new(route),
        }
    }

    pub async fn name(&self, agent_id: &str) -> Option<String> {
        read_name(self.route.as_ref(), agent_id).await
    }
}

async fn read_name(route: &dyn CookieVault, agent_id: &str) -> Option<String> {
    // Use the same fleet-identity request and decoder as the agent cursor,
    // but do not use a cached name when the read is unavailable.
    tokio::time::timeout(Duration::from_secs(1), async {
        let mut names = Names::default();
        let mut route = route.open().await.ok()?;
        let response = route.call(&names.request()).await.ok()?;
        if !names.apply(&response) {
            return None;
        }
        names.known(agent_id)
    })
    .await
    .ok()
    .flatten()
}

fn alfonso_name(name: Option<&str>) -> &str {
    name.unwrap_or("this Fonso")
}

pub fn title(ability_title: &str, name: Option<&str>) -> String {
    match name {
        Some(name) => format!("Let {name} use {ability_title}?"),
        // The card's own header names the Fonso, so a missing name needs no stand-in here.
        None => format!("Allow {ability_title}?"),
    }
}

pub fn summary(ability_title: &str, name: Option<&str>) -> String {
    format!("Turn on {ability_title} for {}", alfonso_name(name))
}

pub fn prompt(publisher_scope: &str, version: &str, acts: bool) -> Vec<String> {
    let mut lines = vec![format!("{publisher_scope} · version {version}")];
    if let Some(sentence) = audit_sentence(publisher_scope) {
        lines.push(sentence.into());
    }
    lines.push(acts_sentence(acts).into());
    lines
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppIdentity<'a> {
    MacOs(&'a MacosIdentity),
    Windows(&'a WindowsIdentity),
    Linux(&'a LinuxIdentity),
}

pub fn app_option(identity: AppIdentity<'_>, installed_name: Option<&str>) -> String {
    let identity = match identity {
        AppIdentity::MacOs(identity) => match &identity.team_id {
            Some(team) => format!("{} ({team})", identity.bundle_id),
            None => identity.bundle_id.clone(),
        },
        AppIdentity::Windows(identity) => format!("{} {}", identity.publisher, identity.exe),
        AppIdentity::Linux(identity) => identity.desktop_id.clone(),
    };
    match installed_name {
        Some(name) => format!("{name} · {identity}"),
        None => identity,
    }
}

pub fn store_options(token: Token, choices: &[ScopeChoice]) -> Vec<String> {
    fn counts<K: Eq + std::hash::Hash>(keys: impl Iterator<Item = K>) -> HashMap<K, usize> {
        let mut counts = HashMap::new();
        for key in keys {
            *counts.entry(key).or_default() += 1;
        }
        counts
    }

    // Messages shows the address below the name, so matching names don't need
    // a suffix unless the address line also matches.
    let details: Vec<_> = choices
        .iter()
        .map(|choice| {
            (token == Token::Messages)
                .then_some(choice.detail.as_deref())
                .flatten()
                .filter(|detail| !detail.is_empty())
        })
        .collect();
    let source = counts(
        choices
            .iter()
            .zip(&details)
            .map(|(choice, &detail)| (choice.label.as_str(), detail)),
    );
    let qualified: Vec<_> = choices
        .iter()
        .zip(&details)
        .map(|(choice, &detail)| match choice.account.as_deref() {
            Some(account)
                if !account.is_empty() && source[&(choice.label.as_str(), detail)] > 1 =>
            {
                format!("{} · {account}", choice.label)
            }
            _ => choice.label.clone(),
        })
        .collect();
    let step_one = counts(
        qualified
            .iter()
            .zip(&details)
            .map(|(label, &detail)| (label.as_str(), detail)),
    );
    let mut used = HashMap::<_, HashSet<_>>::new();
    let mut next_suffix = HashMap::new();
    choices
        .iter()
        .zip(&qualified)
        .zip(details.iter().copied())
        .map(|((choice, base), detail)| {
            let used = used.entry(detail).or_default();
            let key = (base.as_str(), detail);
            // A label does not collide with its own source or step-one label.
            let another_source =
                source.get(&key).copied().unwrap_or(0) > usize::from(choice.label == *base);
            let label = if another_source || step_one[&key] > 1 || used.contains(base) {
                let suffix = next_suffix.entry(key).or_insert(1);
                loop {
                    let candidate = format!("{base} · {suffix}");
                    *suffix += 1;
                    // This suffix is not the choice's own source label: a
                    // qualified base starts with the entire source label.
                    if !source.contains_key(&(candidate.as_str(), detail))
                        && !step_one.contains_key(&(candidate.as_str(), detail))
                        && !used.contains(&candidate)
                    {
                        break candidate;
                    }
                }
            } else {
                base.clone()
            };
            used.insert(label.clone());
            label
        })
        .collect()
}

#[cfg(test)]
mod tests;
