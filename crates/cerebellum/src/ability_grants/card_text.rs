//! Wording shared by ability consent cards and the settings-page check.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

use cerebellum_ability::{
    label::{
        clean_app_description, clean_label, clean_mail_label, cut_label, is_address_label,
        mailbox_option_label, ANOTHER_MAIL_ACCOUNT, MAX_LABEL_BYTES,
    },
    page::ScopeChoice,
    tokens::ScopeCheck,
    Token,
};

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

/// What to do when a computer has nothing that this store could read. A new
/// computer has no mail database, for example, until Apple Mail was opened once.
/// Each store is read on one system only when its data can be missing: Apple's
/// apps on a Mac, and the desktop's own data service on Linux.
pub(super) fn missing_source_remedy(token: Token) -> &'static str {
    match token {
        Token::Mail => "Open Apple Mail on the computer, add an account and wait until your mail is there. Then try again.",
        Token::Messages => "Open Messages on the computer, sign in and wait until your chats are there. Then try again.",
        Token::Calendar => "Install GNOME Calendar or Evolution on the computer and add a calendar. Then try again.",
        Token::Reminders => "Install Evolution on the computer and add a task list. Then try again.",
        Token::Contacts => "Install GNOME Contacts or Evolution on the computer and add an address book. Then try again.",
    }
}

/// Shown on the settings page when Messages lists nobody to pick beyond the
/// option covering every chat.
pub(super) const NO_CHATS: &str = "No chats yet.";
/// Shown on the settings page below an address that matches no contact, so a
/// sender whose address is a name can't be taken for a contact.
pub(super) const NO_MATCHING_CONTACT: &str = "No matching contact";
/// The option covering every chat, as the Messages helper labels it.
const ALL_CHATS: &str = "All chats";

/// The only option a turn-on card offers for a store with an id covering
/// everything.
pub(crate) fn covering_choice(all: &str) -> ScopeChoice {
    ScopeChoice {
        id: all.into(),
        label: ALL_CHATS.into(),
        account: None,
        kind: None,
        detail: None,
    }
}

/// The card's line for such a store: the card can't list people, so it says
/// where they can be picked. Provisional: this wording is not final.
pub fn specific_picks_line(ability_title: &str) -> String {
    format!("To choose specific people instead, turn {ability_title} on in Abilities.")
}

pub(super) enum SectionKind {
    Apps,
    Sites,
    Store(Token),
    AppCommands,
}

pub(super) struct SectionText {
    pub label: &'static str,
    pub item_noun: &'static str,
}

impl SectionKind {
    pub(super) fn text(&self) -> SectionText {
        let (label, item_noun) = match self {
            Self::Apps => ("Apps it may use", "app"),
            Self::Sites => ("Sites it may open", "site"),
            Self::AppCommands => ("Writing in Apple Mail", "command"),
            Self::Store(Token::Calendar) => ("Calendars it may read", "calendar"),
            Self::Store(Token::Reminders) => ("Reminder lists it may read", "reminder list"),
            Self::Store(Token::Contacts) => ("Contact groups it may read", "contact group"),
            Self::Store(Token::Messages) => ("Chats it may read", "chat"),
            Self::Store(Token::Mail) => ("Mailboxes it may read", "mailbox"),
        };
        SectionText { label, item_noun }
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
        // The operator confirmation refuses a text with characters that show
        // nothing or change its direction, so a name loses them here.
        names
            .known(agent_id)
            .and_then(|name| clean_app_description(&name))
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

/// A store's choice with a label and detail that can be shown, or `None` when
/// it must be left out. Names come from the person's data and are cleaned; a
/// name with nothing left falls back to the choice's address or account.
///
/// Where picks are addresses, the address identifies what is granted, so it is
/// shown exactly or the choice is left out, also when an invisible character
/// would make it look like another address. It is the detail, or the label of
/// a choice without a detail or with an empty one.
pub(super) fn presentable(token: Token, mut choice: ScopeChoice) -> Option<ScopeChoice> {
    if token == Token::Mail {
        if cerebellum_ability::mailboxes::is_account_id(&choice.id) {
            let key = choice.id.strip_prefix("account:").expect("account id");
            let display = |text: &str| {
                clean_mail_label(text).filter(|text| {
                    !text.eq_ignore_ascii_case(key) && !text.eq_ignore_ascii_case(&choice.id)
                })
            };
            choice.label = display(&choice.label).unwrap_or_else(|| ANOTHER_MAIL_ACCOUNT.into());
            choice.detail = choice.detail.as_deref().and_then(display);
            choice.account = None;
            return Some(choice);
        }
        // An older Mail helper can send the URL authority as the account. It
        // is not a name, and a missing title must not fall back to the URL.
        let url = choice.id.split_once("://");
        let authority = url.map(|(_, tail)| tail.split(['/', '?', '#']).next().unwrap_or(""));
        choice.account = if url.is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("local")) {
            Some("On My Mac".into())
        } else {
            choice
                .account
                .as_deref()
                .and_then(clean_mail_label)
                .filter(|name| !authority.is_some_and(|key| name.eq_ignore_ascii_case(key)))
        };
        choice.detail = choice.detail.as_deref().and_then(clean_mail_label);
        choice.label = clean_mail_label(&choice.label).unwrap_or_else(|| "Mailbox".into());
        return Some(choice);
    }
    choice.account = choice.account.as_deref().and_then(clean_label);
    if let ScopeCheck::Covering { all } = token.info().scope_check {
        let address = choice
            .detail
            .as_deref()
            .filter(|detail| !detail.is_empty())
            .unwrap_or(&choice.label);
        if choice.id != all && !is_address_label(address) {
            return None;
        }
        choice.label = clean_label(&choice.label).or_else(|| choice.detail.clone())?;
    } else {
        choice.detail = choice.detail.as_deref().and_then(clean_label);
        choice.label = clean_label(&choice.label)
            .or_else(|| choice.detail.clone())
            .or_else(|| choice.account.clone())
            .or_else(|| clean_label(&choice.id))?;
    }
    Some(choice)
}

fn mail_option(choice: &ScopeChoice, suffix: &str) -> String {
    mailbox_option_label(
        choice.account.as_deref().unwrap_or(ANOTHER_MAIL_ACCOUNT),
        choice.detail.as_deref(),
        &choice.label,
        suffix,
    )
}

/// The labels of `presentable` choices, told apart where names repeat. Mail
/// shows the account on every row.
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
            _ if token == Token::Mail => mail_option(choice, ""),
            Some(account)
                if !account.is_empty() && source[&(choice.label.as_str(), detail)] > 1 =>
            {
                let label = format!("{} · {account}", choice.label);
                cut_label(&label, MAX_LABEL_BYTES).to_owned()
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
                    let end = format!(" · {suffix}");
                    let candidate = if token == Token::Mail {
                        mail_option(choice, &end)
                    } else {
                        format!("{}{end}", cut_label(base, MAX_LABEL_BYTES - end.len()))
                    };
                    *suffix += 1;
                    // This suffix is not the choice's own source label: an
                    // uncut base starts with the entire source label, and a
                    // cut one only skips a suffix.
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
