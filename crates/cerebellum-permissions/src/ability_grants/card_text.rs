//! Wording shared by ability consent cards and the settings-page check.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use cerebellum_ability::{
    app_command::AppCommand,
    label::{
        clean_app_description, clean_label, clean_mail_label, cut_label, is_address_label,
        mail_account_parts, mailbox_option_label, ANOTHER_MAIL_ACCOUNT, MAX_LABEL_BYTES,
    },
    page::ScopeChoice,
    tokens::ScopeCheck,
    Token,
};

use cerebellum_core::peer_route::Opener;

use super::{LinuxIdentity, MacosIdentity, WindowsIdentity};
use crate::{
    ability_catalog::wording::{acts_sentence, audit_sentence},
    agent_grants::agent_names::Names,
    consent_card::{
        words::{Ability, EVERY_MAILBOX},
        Fonso, Name, Phrase, Said,
    },
};

pub const BUSY_REMEDY: &str = "A turn-on card for this ability is already waiting. Answer it, or turn the ability on in this Fonso's settings.";
pub const SETUP_REMEDY: &str = "Finish setting this up on the computer, then try again.";
#[cfg(notes_reviewed)]
pub const NOTES_PERMISSION_REMEDY: &str = "macOS doesn't let Browser and Computer Use control Notes: ask the person to allow it when macOS asks, or in System Settings if they refused before.";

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
        Token::Notes => "Open Notes on your Mac, then try again.",
    }
}

/// Shown on the settings page when Messages lists nobody to pick beyond the
/// option covering every chat.
pub(super) const NO_CHATS: &str = "No chats yet.";
/// Shown on the settings page below an address that matches no contact, so a
/// sender whose address is a name can't be taken for a contact.
pub(super) const NO_MATCHING_CONTACT: &str = "No matching contact";
/// The option covering every chat, as the Messages helper labels it.
pub const ALL_CHATS: &str = "All chats";

/// The only option a turn-on card offers for a store with an id covering
/// everything.
pub fn covering_choice(all: &str) -> ScopeChoice {
    ScopeChoice {
        id: all.into(),
        label: ALL_CHATS.into(),
        account: None,
        kind: None,
        detail: None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Apps,
    Sites,
    Store(Token),
    AppCommands,
    PhotoshopCommands,
}

pub struct SectionText {
    pub label: Said,
    /// One of the listed items, such as "calendar".
    pub item_noun: Said,
    /// A fixed name for the kind of the listed items, such as "contact_group". The
    /// settings pages choose a whole sentence by it.
    pub item_kind: &'static str,
}

impl SectionKind {
    /// The section that lists this command. One section names one app.
    pub fn for_command(command: AppCommand) -> Self {
        match command {
            AppCommand::MailCreateDraft | AppCommand::MailSend => Self::AppCommands,
            AppCommand::PhotoshopDocuments | AppCommand::PhotoshopExport => Self::PhotoshopCommands,
        }
    }

    pub fn text(&self) -> SectionText {
        let (label, item_noun, item_kind) = match self {
            Self::Apps => (Phrase::AppsItMayUse, Phrase::NounApp, "app"),
            Self::Sites => (Phrase::SitesItMayOpen, Phrase::NounSite, "site"),
            Self::AppCommands => (
                Phrase::WritingInAppleMail,
                Phrase::NounMailCommand,
                "mail_command",
            ),
            Self::PhotoshopCommands => (Phrase::PhotoshopCommands, Phrase::NounCommand, "command"),
            Self::Store(Token::Calendar) => {
                (Phrase::CalendarsItMayRead, Phrase::NounCalendar, "calendar")
            }
            Self::Store(Token::Reminders) => (
                Phrase::ReminderListsItMayRead,
                Phrase::NounReminderList,
                "reminder_list",
            ),
            Self::Store(Token::Contacts) => (
                Phrase::ContactGroupsItMayRead,
                Phrase::NounContactGroup,
                "contact_group",
            ),
            Self::Store(Token::Messages) => (Phrase::ChatsItMayRead, Phrase::NounChat, "chat"),
            Self::Store(Token::Mail) => {
                (Phrase::MailboxesItMayRead, Phrase::NounMailbox, "mailbox")
            }
            #[cfg(notes_reviewed)]
            Self::Store(Token::Notes) => {
                // These words are provisional; published vocabulary editions cannot be changed.
                return SectionText {
                    label: Said::as_written("Note folders it may read"),
                    item_noun: Said::as_written("note folder"),
                    item_kind: "note_folder",
                };
            }
            #[cfg(not(notes_reviewed))]
            Self::Store(Token::Notes) => unreachable!("unreviewed Notes cannot be offered"),
        };
        SectionText {
            label: label.into(),
            item_noun: item_noun.into(),
            item_kind,
        }
    }
}

pub struct FleetIdentity {
    opener: Box<dyn Opener>,
}

impl FleetIdentity {
    pub fn new(opener: Box<dyn Opener>) -> Self {
        Self { opener }
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn for_test(opener: impl Opener + 'static) -> Self {
        Self::new(Box::new(opener))
    }

    /// Agents and Projects that knows only this Fonso, for the tests of sending email.
    #[cfg(all(any(test, permission_fixtures), app_commands_reviewed))]
    pub fn naming(agent_id: &str, name: &str) -> Self {
        use cerebellum_core::peer_route::{BoxFuture, ReachError, Route};

        #[derive(Clone)]
        struct Fleet(Vec<u8>);

        impl Opener for Fleet {
            fn open(&self) -> BoxFuture<'_, Result<Box<dyn Route>, ReachError>> {
                Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn Route>) })
            }
        }

        impl Route for Fleet {
            fn call<'a>(
                &'a mut self,
                _request: &'a [u8],
            ) -> BoxFuture<'a, Result<Vec<u8>, ReachError>> {
                Box::pin(async { Ok(self.0.clone()) })
            }
        }

        let agents = [serde_json::json!({"agentId": agent_id, "displayName": name})];
        let reply = serde_json::json!({"result": {"token": "fleet", "agents": agents}});
        Self::for_test(Fleet(serde_json::to_vec(&reply).unwrap()))
    }

    pub async fn name(&self, agent_id: &str) -> Option<String> {
        read_name(self.opener.as_ref(), agent_id).await
    }
}

async fn read_name(opener: &dyn Opener, agent_id: &str) -> Option<String> {
    // Use the same fleet-identity request and decoder as the agent cursor,
    // but do not use a cached name when the read is unavailable.
    tokio::time::timeout(Duration::from_secs(1), async {
        let mut names = Names::default();
        let mut route = opener.open().await.ok()?;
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

pub(crate) fn title(ability: Ability, fonso: Option<Fonso>) -> Phrase {
    match fonso {
        Some(fonso) => Phrase::LetFonsoUseAbility { fonso, ability },
        // The card's own header names the Fonso, so a missing name needs no stand-in here.
        None => Phrase::AllowAbility { ability },
    }
}

pub fn summary(ability_title: &str, name: Option<&str>) -> String {
    format!("Turn on {ability_title} for {}", alfonso_name(name))
}

/// Photoshop lists its commands directly, so its card omits the generic acts line.
pub(crate) fn prompt(publisher_scope: &str, version: &str, acts: Option<bool>) -> Vec<Phrase> {
    let mut lines = vec![Phrase::PublisherAndVersion {
        publisher: Name::new(publisher_scope),
        version: Name::new(version),
    }];
    lines.extend(audit_sentence(publisher_scope));
    lines.extend(acts.map(acts_sentence));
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
    #[cfg(notes_reviewed)]
    if token == Token::Notes {
        choice.label = clean_label(&choice.label)?;
        choice.detail = Some(clean_label(choice.detail.as_deref()?)?);
        return Some(choice);
    }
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

/// Which account without a readable name this is, if it's one. The program that reads
/// mail numbers them if there are several.
fn unnamed_account(name: &str) -> Option<Phrase> {
    let rest = name.strip_prefix(ANOTHER_MAIL_ACCOUNT)?;
    let number = match rest.strip_prefix(' ') {
        None if rest.is_empty() => None,
        None => return None,
        Some(digits) => Some(digits.parse().ok()?),
    };
    let phrase = Phrase::AnotherAccount { number };
    (phrase.english() == name).then_some(phrase)
}

/// The name of a mail account in its own row.
pub(super) fn account_name(name: &str) -> Said {
    unnamed_account(name).map_or_else(|| Said::as_written(name), Said::from)
}

/// The row that covers a whole mail account. `suffix` tells rows apart that would look
/// the same.
pub(super) fn account_row(name: &str, address: Option<&str>, suffix: Option<usize>) -> Said {
    let suffix = suffix.map(|suffix| suffix.to_string());
    let after = suffix.as_ref().map_or(0, |text| " · ".len() + text.len());
    let room = MAX_LABEL_BYTES - " · ".len() - EVERY_MAILBOX.len() - after;
    let (name, address) = mail_account_parts(name, address, room);
    let address = address.map(Name::new);
    let row = match unnamed_account(&name) {
        Some(Phrase::AnotherAccount { number }) => Phrase::AccountWithoutJunk {
            account: None,
            address,
            number,
        },
        _ => Phrase::AccountWithoutJunk {
            account: Some(Name::new(name)),
            address,
            number: None,
        },
    };
    Said::dots(std::iter::once(row.into()).chain(suffix.map(Said::as_written)))
}

/// A choice of a store with its label from [`store_options`].
pub(super) fn store_row(token: Token, choice: &ScopeChoice, label: String) -> Said {
    if token.info().scope_check.covering_id() == Some(&choice.id) && label == ALL_CHATS {
        return Phrase::AllChats.into();
    }
    if token == Token::Mail {
        let account = choice.account.as_deref().unwrap_or(ANOTHER_MAIL_ACCOUNT);
        let mailbox = label.strip_prefix(account);
        let mailbox = mailbox.and_then(|rest| rest.strip_prefix(" · "));
        if let Some((account, mailbox)) = unnamed_account(account).zip(mailbox) {
            return Said::dots([account.into(), Said::as_written(mailbox)]);
        }
    }
    Said::as_written(label)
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
            (matches!(token, Token::Messages | Token::Notes))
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
