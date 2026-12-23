//! Wording shared by ability consent cards and the settings-page check.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

use cerebellum_ability::{
    label::{clean_app_description, clean_label, cut_label, is_address_label, MAX_LABEL_BYTES},
    page::ScopeChoice,
    tokens::ScopeCheck,
    Token,
};

use super::{LinuxIdentity, MacosIdentity, WindowsIdentity};
#[cfg(any(test, organizer_changes_reviewed))]
use crate::ability_changes::image::StoredOperation;
use crate::{
    ability_catalog::wording::{acts_sentence, audit_sentence},
    computer_capability::cursor::agent_names::Names,
    login_capture::vault::{ClaustrumVault, CookieVault},
};

pub const ALLOW: &str = "Allow";
pub const DECLINE: &str = "Decline";
pub const BUSY_REMEDY: &str = "A turn-on card for this ability is already waiting. Answer it, or turn the ability on in this Fonso's settings.";
pub const SETUP_REMEDY: &str = "Finish setting this up on the computer, then try again.";

/// Provisional wording for a read grant to an ability with change operations.
#[cfg(organizer_changes_reviewed)]
pub(crate) const ORGANIZER_READ_ONLY: &str =
    "This gives the Fonso read access only. Making changes is a separate setting.";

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
            Self::AppCommands => ("Apple Mail commands", "command"),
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

/// How a settings confirmation names an ability whose items can also be
/// changed. It says what the Fonso can do after the save. This wording is not
/// final.
pub(crate) fn title_with_access(ability_title: &str, changes: bool) -> String {
    let access = if changes {
        "read and change"
    } else {
        "read only"
    };
    format!("{ability_title} ({access})")
}

/// Added to a settings confirmation when the saved permissions to make changes
/// can't be read and the save therefore withdraws all of them. This wording is
/// not final.
pub(crate) const ALL_CHANGES_OFF: &str =
    ". It first turns off changes and standing approvals for every Fonso on this computer.";

/// The apps show these after a removal in Permissions that turned off all
/// changes, because the one standing approval couldn't be removed alone. The
/// wording is not final. Permissions takes at most 200 characters.
#[cfg(any(test, organizer_changes_reviewed))]
pub(crate) const ALL_CHANGES_NOW_OFF: &str =
    "The saved approvals couldn't be read, so no Fonso on this computer can change Calendar, Contacts or Reminders now. You can turn it on again for each.";
/// The same while a change is still running or ended with an unknown result.
#[cfg(any(test, organizer_changes_reviewed))]
pub(crate) const ALL_CHANGES_NOW_OFF_BUT_ONE: &str = "The saved approvals couldn't be read, so no Fonso on this computer can change Calendar, Contacts or Reminders now. One change already handed over may still be saved.";

/// The settings reply when the computer can't tell whether a permission to
/// make changes was withdrawn or saved. This wording is not final.
#[cfg(any(test, organizer_changes_reviewed))]
pub(crate) const SAVE_UNCONFIRMED: &str =
    "This computer couldn't confirm the change. Check the Fonso's access before trying again.";

/// How Permissions names a standing approval for changes: the action, and the
/// place with its account. The apps show the second right below the first, so it
/// doesn't repeat the action. This wording is not final.
#[cfg(any(test, organizer_changes_reviewed))]
pub(crate) fn standing_rule_labels(
    operation: StoredOperation,
    place: &str,
    account: &str,
) -> (&'static str, String) {
    use StoredOperation::*;
    // A contacts place can be a group or a whole account, so it is not named as
    // either.
    let (action, kind) = match operation {
        RemindersComplete => ("Mark reminders as done", "The list"),
        RemindersReopen => ("Mark reminders as not done", "The list"),
        RemindersCreate => ("Create reminders", "The list"),
        RemindersEdit => ("Edit reminders", "The list"),
        RemindersDelete => ("Delete reminders", "The list"),
        EventsCreate => ("Create events", "The calendar"),
        EventsEdit => ("Edit events", "The calendar"),
        EventsDelete => ("Delete events", "The calendar"),
        ContactsCreate => ("Create contacts", "The contacts in"),
        ContactsEdit => ("Edit contacts", "The contacts in"),
        ContactsDelete => ("Delete contacts", "The contacts in"),
    };
    // Names come from the person's data, so they lose line breaks here.
    let place = clean_label(place).unwrap_or_else(|| "Untitled".into());
    let account = clean_label(account).map_or_else(String::new, |account| format!(" ({account})"));
    (action, format!("{kind} “{place}”{account}"))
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

/// The labels of `presentable` choices, told apart where names repeat. A long
/// name is cut to leave room for what tells it apart.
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
                    let candidate =
                        format!("{}{end}", cut_label(base, MAX_LABEL_BYTES - end.len()));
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
