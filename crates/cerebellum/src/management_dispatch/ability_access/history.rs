use cerebellum_ability::{
    app_command::AppCommand,
    label::{clean_app_description, cut_label},
    Token,
};
use cerebellum_core::identity::PairedDevice;

use crate::{
    ability_grants::{
        card_picks::{OfferedPicks, Target},
        card_text::SectionKind,
        GrantRow, Picks,
    },
    removal_reports::{By, Place, Pressed, Report, ALL_CHATS_LABEL},
    AcceptedBindFacts, Planes,
};

const SCOPE_LABEL_BYTES: usize = 200;

pub(super) fn by(facts: &AcceptedBindFacts, verified: bool) -> By {
    let place = match facts.paired_device {
        Some(PairedDevice::ProductionPhone | PairedDevice::UnprovenPhone) => Some(Place::Phone),
        Some(PairedDevice::App) => Some(Place::PairedComputer),
        None if super::desktop_operator(facts) => Some(Place::ThisComputer),
        None => None,
    };
    By {
        place,
        device: facts.history_device.map(|device| device.as_str().into()),
        verified,
    }
}

fn clean(value: &str) -> Option<String> {
    // Keep readable words on one line without letting a name reorder the
    // title or the separators around it.
    let visible = value.replace(
        |c| matches!(c, '\u{61c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{206f}'),
        "",
    );
    clean_app_description(&visible)
}

fn truncate(value: &str, bytes: usize) -> String {
    const ELLIPSIS: &str = "…";
    if value.len() <= bytes {
        return value.into();
    }
    format!("{}{ELLIPSIS}", cut_label(value, bytes - ELLIPSIS.len()))
}

pub(super) fn off_title(title: Option<&str>, ability: &str) -> String {
    let title = title.and_then(clean).unwrap_or_else(|| ability.into());
    truncate(&title, SCOPE_LABEL_BYTES)
}

pub(super) fn report_off(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    pair: (&str, &str),
    title: Option<&str>,
    pressed_at: u64,
) {
    planes.consent_drain.history.append(Report::new(
        pair,
        off_title(title, pair.1),
        Pressed::AbilityOff,
        by(facts, false),
        pressed_at,
    ));
}

#[derive(Default)]
struct Removed {
    chats: Option<String>,
    names: Vec<String>,
    unnamed: Vec<(String, usize)>,
}

impl Removed {
    fn add(&mut self, label: Option<String>, noun: &str) {
        if let Some(label) = label {
            self.names.push(label);
        } else if let Some((_, count)) = self.unnamed.iter_mut().find(|(kind, _)| *kind == noun) {
            *count += 1;
        } else {
            self.unnamed.push((noun.to_owned(), 1));
        }
    }

    fn line(mut self, title: &str) -> Option<String> {
        let mut unnamed: usize = self.unnamed.iter().map(|(_, n)| *n).sum();
        if self.names.is_empty() {
            self.names = self
                .unnamed
                .into_iter()
                .map(|(noun, n)| super::chosen::number(&noun, n))
                .collect();
            unnamed = 0;
        }
        let keep_first = self.chats.is_some();
        if let Some(chats) = self.chats {
            self.names.insert(0, chats);
        }
        bounded(title, &self.names, unnamed, keep_first)
    }
}

fn bounded(title: &str, names: &[String], unnamed: usize, keep_first: bool) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let title = clean(title).unwrap_or_else(|| "Ability".into());
    if let ([name], 0) = (names, unnamed) {
        let minimum = if keep_first { name.len() } else { "…".len() };
        let title = truncate(&title, SCOPE_LABEL_BYTES - 2 - minimum);
        let name = truncate(name, SCOPE_LABEL_BYTES - title.len() - 2);
        return Some(format!("{title}: {name}"));
    }
    let count = |n, more| {
        if more {
            format!("{n} more")
        } else {
            format!("{n} choices")
        }
    };
    let fallback = count(names.len() + unnamed, false);
    // Leave room for "All chats" or the removed chat count, even when other
    // choices must be abbreviated.
    let minimum = if keep_first {
        names[0].len() + " and ".len() + count(names.len() - 1 + unnamed, true).len()
    } else {
        fallback.len()
    };
    let title = truncate(&title, SCOPE_LABEL_BYTES - minimum - 2);
    let room = SCOPE_LABEL_BYTES - title.len() - 2;
    for keep in (1..=names.len()).rev() {
        let more = names.len() - keep + unnamed;
        let mut pieces = names[..keep].to_vec();
        if more > 0 {
            pieces.push(count(more, true));
        }
        let names = super::chosen::listed(pieces);
        if names.len() <= room {
            return Some(format!("{title}: {names}"));
        }
    }
    Some(format!("{title}: {fallback}"))
}

/// Compare against the row that the checked save would replace. The offer is
/// only a source of labels; a missing option still counts as a removed pick.
/// Messages labels can name people, so use only the saved and retained picks.
pub(super) fn reduction(
    title: &str,
    saved: &GrantRow,
    next: &super::AbilityVersion,
    picks: &Picks,
    offer: Option<&OfferedPicks>,
) -> Option<String> {
    let options = offer.map_or_else(Vec::new, OfferedPicks::choice_sections);
    let option = |target: &Target| {
        let offer = offer?;
        options.iter().find_map(|section| {
            section
                .options
                .iter()
                .find(|option| offer.target(section.key, &option.id) == Some(target))
                .map(|option| (offer, section.key, option))
        })
    };
    let label =
        |target: &Target| option(target).and_then(|(_, _, item)| clean(item.label.english()));
    let mut removed = Removed::default();
    for (before, after, range, target) in [
        (
            &saved.picks.apps,
            &picks.apps,
            SectionKind::Apps,
            Target::App as fn(String) -> Target,
        ),
        (
            &saved.picks.sites,
            &picks.sites,
            SectionKind::Sites,
            Target::Site,
        ),
    ] {
        for id in before.iter().filter(|id| !after.contains(id)) {
            removed.add(
                label(&target(id.clone())),
                &range.text().item_noun.english(),
            );
        }
    }
    for (key, before) in &saved.picks.stores {
        let after = picks.stores.get(key).map_or(&[][..], Vec::as_slice);
        let Some(token) = Token::parse(key) else {
            for _ in before.iter().filter(|id| !after.contains(id)) {
                removed.add(None, "choice");
            }
            continue;
        };
        let covering = token.info().scope_check.covering_id();
        if covering.is_some_and(|all| after.iter().any(|id| id == all)) {
            continue;
        }
        if token == Token::Messages {
            removed.chats = if covering.is_some_and(|all| before.iter().any(|id| id == all)) {
                Some(ALL_CHATS_LABEL.into())
            } else {
                let count = before.iter().filter(|id| !after.contains(id)).count();
                (count > 0).then(|| super::chosen::number("chat", count))
            };
            continue;
        }
        for id in before.iter().filter(|id| !after.contains(id)) {
            let target = Target::Store {
                token,
                id: id.clone(),
            };
            let covered = option(&target).is_some_and(|(offer, section, item)| {
                offer.covered_by(section, &item.id).is_some_and(|parent| {
                    matches!(offer.target(section, parent), Some(Target::Store { id, .. }) if after.contains(id))
                })
            });
            if !covered {
                removed.add(
                    label(&target),
                    &SectionKind::Store(token).text().item_noun.english(),
                );
            }
        }
    }
    if let Some(address) = &saved.picks.mail_address {
        if !picks
            .mail_address
            .as_ref()
            .is_some_and(|after| address.eq_ignore_ascii_case(after))
        {
            removed.add(None, "email address");
        }
    }
    let mut commands_removed = false;
    for command in &saved.reach.app_commands {
        if !next.acts || !next.reach.app_commands.contains(command) {
            commands_removed = true;
            let label = if command.matches(AppCommand::MailSend) {
                Some("Send email".into())
            } else if command.matches(AppCommand::MailCreateDraft) {
                Some("Create email drafts".into())
            } else {
                None
            };
            removed.add(label, &SectionKind::AppCommands.text().item_noun.english());
        }
    }
    if saved.acts_allowed && !next.acts && !commands_removed {
        removed.add(Some("Press, fill and type".into()), "action");
    }
    removed.line(title)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ability_grants::{card_picks, Reach};
    use cerebellum_ability::{page::ScopeChoice, Platform};

    #[test]
    fn history_labels_clean_controls_and_cut_at_utf8_or_name_boundaries() {
        assert_eq!(off_title(Some(" Cal\u{202e}endar\n "), "id"), "Calendar");
        assert_eq!(
            off_title(Some("\u{2066}"), "@example/ability-notes"),
            "@example/ability-notes"
        );
        let oversized = "夏".repeat(80);
        let single = bounded("Calendar", std::slice::from_ref(&oversized), 0, false).unwrap();
        assert!(single.starts_with("Calendar: 夏"));
        assert!(single.ends_with('…'));
        assert!(single.len() <= SCOPE_LABEL_BYTES);
        let multiple = bounded(
            "Calendar",
            &["Work".into(), oversized, "Family".into()],
            1,
            false,
        )
        .unwrap();
        assert_eq!(multiple, "Calendar: Work and 3 more");
    }

    #[test]
    fn replacing_an_email_address_still_reports_one_address_without_naming_it() {
        let saved = GrantRow::for_mail_address("test-agent", "old@example.invalid", "machine");
        let next = super::super::AbilityVersion {
            ability: saved.ability.clone(),
            reach: saved.reach.clone(),
            reach_digest: saved.reach_digest.clone(),
            acts: saved.acts_allowed,
        };
        let mut picks = saved.picks.clone();
        picks.mail_address = Some("new@example.invalid".into());
        assert_eq!(
            reduction("Mail to one address", &saved, &next, &picks, None).as_deref(),
            Some("Mail to one address: 1 email address")
        );
    }

    #[tokio::test]
    async fn mixed_store_reductions_keep_calendar_names_but_count_even_unlisted_chats() {
        let calendar = Token::Calendar.as_str();
        let messages = Token::Messages.as_str();
        let reach = Reach {
            stores: vec![calendar.into(), messages.into()],
            apps: vec![],
            sites: vec![],
            app_commands: vec![],
            mail_address: false,
        };
        let next = super::super::AbilityVersion {
            ability: "@example/unified-inbox".into(),
            reach: reach.clone(),
            reach_digest: "sha256:test".into(),
            acts: false,
        };
        let choice = |id: &str, label: &str| ScopeChoice {
            id: id.into(),
            label: label.into(),
            account: None,
            kind: None,
            detail: None,
        };
        let offer = card_picks::build(
            &reach,
            Platform::MacOs,
            card_picks::Surface::Settings,
            |_| None,
            |token| async move {
                Ok(match token {
                    Token::Calendar => vec![choice("work-calendar", "Work Calendar")],
                    Token::Messages => vec![choice("h:contact@example.invalid", "Named Contact")],
                    _ => unreachable!(),
                })
            },
        )
        .await
        .unwrap();
        let saved = GrantRow {
            agent_id: "test-agent".into(),
            ability: next.ability.clone(),
            reach,
            reach_digest: next.reach_digest.clone(),
            acts_allowed: false,
            picks: Picks {
                apps: vec![],
                sites: vec![],
                stores: [
                    (calendar.into(), vec!["work-calendar".into()]),
                    (
                        messages.into(),
                        vec!["h:contact@example.invalid".into(), "h:+12025550114".into()],
                    ),
                ]
                .into(),
                mail_address: None,
            },
            granted_at_ms: 1,
            machine_uuid: None,
        };
        let mut picks = saved.picks.clone();
        picks.stores.clear();
        assert_eq!(
            reduction("Unified Inbox", &saved, &next, &picks, Some(&offer)).as_deref(),
            Some("Unified Inbox: 2 chats and Work Calendar")
        );
        let long_title = "x".repeat(SCOPE_LABEL_BYTES);
        let bounded = reduction(&long_title, &saved, &next, &picks, Some(&offer)).unwrap();
        assert!(bounded.contains(": 2 chats"), "{bounded}");
        assert!(bounded.len() <= SCOPE_LABEL_BYTES, "{bounded}");
    }
}
