use cerebellum_ability::{
    app_command::AppCommand,
    label::{clean_app_description, cut_label},
    Token,
};
use cerebellum_core::identity::PairedDevice;
use cerebellum_permissions::consent_card::{
    words::{Ability, HistoryNoun},
    Phrase,
};

use crate::{
    ability_grants::{
        card_picks::{OfferedPicks, PickOption, Target},
        card_text::{SectionKind, ALL_CHATS},
        GrantRow, Picks, Reach,
    },
    removal_reports::{By, Place, Pressed, Report, ReportLabel, SavePressed, SaveRows},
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
    let english = off_title(title, pair.1);
    let phrase = Phrase::TheAbility {
        ability: Ability::titled(pair.1, &english),
    };
    planes.consent_drain.history.append(Report::new(
        pair,
        ReportLabel::with_phrase(english, Some(phrase)),
        Pressed::AbilityOff,
        by(facts, false),
        pressed_at,
    ));
}

#[derive(Clone, Copy)]
enum Chats {
    All,
    Count(usize),
}

#[derive(Default)]
struct Removed {
    chats: Option<Chats>,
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

    fn line(mut self, ability_id: &str, title: &str) -> Option<ReportLabel> {
        let count_only = self.names.is_empty();
        let mut unnamed: usize = self.unnamed.iter().map(|(_, n)| *n).sum();
        if count_only {
            self.names = self
                .unnamed
                .iter()
                .map(|(noun, n)| super::chosen::number(noun, *n))
                .collect();
            unnamed = 0;
        }
        let keep_first = self.chats.is_some();
        if let Some(chats) = self.chats {
            let shown = match chats {
                Chats::All => ALL_CHATS.to_owned(),
                Chats::Count(n) => super::chosen::number("chat", n),
            };
            self.names.insert(0, shown);
        }
        let english = bounded(title, &self.names, unnamed, keep_first)?;
        let phrase = if count_only {
            // Only reuse the label if it shows every count, not a shortened list of choices.
            let suffix = format!(": {}", super::chosen::listed(self.names));
            english.strip_suffix(&suffix).and_then(|title| {
                let chat_count = self.chats.and_then(|chats| match chats {
                    Chats::All => None,
                    Chats::Count(n) => Some(("chat", n)),
                });
                count_phrase(
                    Ability::titled(ability_id, title),
                    chat_count
                        .into_iter()
                        .chain(self.unnamed.iter().map(|(noun, n)| (noun.as_str(), *n))),
                    matches!(self.chats, Some(Chats::All)),
                )
            })
        } else {
            None
        };
        Some(ReportLabel::with_phrase(english, phrase))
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

#[derive(Default)]
struct Counts {
    groups: Vec<(&'static str, usize)>,
    all_chats: bool,
}

fn count_phrase<'a>(
    ability: Ability,
    groups: impl IntoIterator<Item = (&'a str, usize)>,
    all_chats: bool,
) -> Option<Phrase> {
    let mut groups = groups.into_iter();
    if all_chats {
        return groups
            .next()
            .is_none()
            .then_some(Phrase::AbilityAllChats { ability });
    }
    let (noun, count) = groups.next()?;
    let noun = HistoryNoun::from_english(noun)?;
    let count = count as u64;
    match (groups.next(), groups.next()) {
        (None, _) => Some(Phrase::AbilityWithCount {
            ability,
            count,
            noun,
        }),
        (Some((second, n)), None) => Some(Phrase::AbilityWithTwoCounts {
            ability,
            count,
            noun,
            second_count: n as u64,
            second_noun: HistoryNoun::from_english(second)?,
        }),
        _ => None,
    }
}

impl Counts {
    fn is_empty(&self) -> bool {
        self.groups.is_empty() && !self.all_chats
    }

    fn add(&mut self, noun: &'static str) {
        if let Some((_, count)) = self.groups.iter_mut().find(|(kind, _)| *kind == noun) {
            *count += 1;
        } else {
            self.groups.push((noun, 1));
        }
    }

    fn line(self, ability_id: &str, title: &str) -> Option<ReportLabel> {
        let mut pieces: Vec<_> = self
            .all_chats
            .then(|| ALL_CHATS.to_owned())
            .into_iter()
            .collect();
        pieces.extend(
            self.groups
                .iter()
                .map(|(noun, n)| super::chosen::number(noun, *n)),
        );
        if pieces.is_empty() {
            return None;
        }
        let title = clean(title).unwrap_or_else(|| "Ability".into());
        let counts = super::chosen::listed(pieces);
        let counts = truncate(&counts, SCOPE_LABEL_BYTES - 2 - "…".len());
        let title = truncate(&title, SCOPE_LABEL_BYTES - 2 - counts.len());
        let phrase = count_phrase(
            Ability::titled(ability_id, &title),
            self.groups,
            self.all_chats,
        );
        Some(ReportLabel::with_phrase(
            format!("{title}: {counts}"),
            phrase,
        ))
    }
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    picks: &'a Picks,
    reach: &'a Reach,
    acts: bool,
}

type FindOption<'a> =
    dyn Fn(&Target) -> Option<(&'a OfferedPicks, &'static str, &'a PickOption)> + 'a;

fn missing<'a, 'b>(
    source: &'a [String],
    other: &'b [String],
) -> impl Iterator<Item = &'a String> + use<'a, 'b> {
    source
        .iter()
        .enumerate()
        .filter_map(move |(i, id)| (!other.contains(id) && !source[..i].contains(id)).then_some(id))
}

/// Compare both directions using the same effective coverage. An option that
/// disappeared from the offer still counts; it just has no label or known parent.
fn difference(
    source: Scope<'_>,
    other: Option<Scope<'_>>,
    option: &FindOption<'_>,
    mut legacy: Option<&mut Removed>,
) -> Counts {
    let label =
        |target: &Target| option(target).and_then(|(_, _, item)| clean(item.label.english()));
    let mut counts = Counts::default();
    for (from, to, noun, target) in [
        (
            &source.picks.apps,
            other.map_or(&[][..], |scope| scope.picks.apps.as_slice()),
            "app",
            Target::App as fn(String) -> Target,
        ),
        (
            &source.picks.sites,
            other.map_or(&[][..], |scope| scope.picks.sites.as_slice()),
            "site",
            Target::Site,
        ),
    ] {
        for id in missing(from, to) {
            counts.add(noun);
            if let Some(removed) = &mut legacy {
                removed.add(label(&target(id.clone())), noun);
            }
        }
    }
    for (key, from) in &source.picks.stores {
        let to = other
            .and_then(|scope| scope.picks.stores.get(key))
            .map_or(&[][..], Vec::as_slice);
        let Some(token) = Token::parse(key) else {
            for _ in missing(from, to) {
                counts.add("choice");
                if let Some(removed) = &mut legacy {
                    removed.add(None, "choice");
                }
            }
            continue;
        };
        let covering = token.info().scope_check.covering_id();
        if covering.is_some_and(|all| to.iter().any(|id| id == all)) {
            continue;
        }
        if token == Token::Messages {
            counts.all_chats = covering.is_some_and(|all| from.iter().any(|id| id == all));
            let count = if counts.all_chats {
                0
            } else {
                missing(from, to).count()
            };
            for _ in 0..count {
                counts.add("chat");
            }
            if let Some(removed) = &mut legacy {
                removed.chats = if counts.all_chats {
                    Some(Chats::All)
                } else {
                    (count > 0).then_some(Chats::Count(count))
                };
            }
            continue;
        }
        for id in missing(from, to) {
            let target = Target::Store {
                token,
                id: id.clone(),
            };
            let parent = option(&target).and_then(|(offer, section, item)| {
                let parent = offer.covered_by(section, &item.id)?;
                match offer.target(section, parent) {
                    Some(Target::Store { id, .. }) => Some(id),
                    _ => None,
                }
            });
            if parent.is_some_and(|id| from.contains(id) || to.contains(id)) {
                continue;
            }
            counts.add(match token {
                Token::Calendar => "calendar",
                Token::Reminders => "reminder list",
                Token::Contacts => "contact group",
                Token::Mail if cerebellum_ability::mailboxes::is_account_id(id) => "mail account",
                Token::Mail => "mailbox",
                Token::Notes => "note folder",
                Token::Messages => unreachable!("chats are counted separately"),
            });
            if let Some(removed) = &mut legacy {
                removed.add(
                    label(&target),
                    SectionKind::Store(token).text().item_noun.english(),
                );
            }
        }
    }
    let mut commands_removed = false;
    for command in source.reach.app_commands.iter().filter(|_| source.acts) {
        if !other.is_some_and(|scope| scope.acts && scope.reach.app_commands.contains(command)) {
            commands_removed = true;
            let section = AppCommand::ALL
                .into_iter()
                .find(|&known| command.matches(known))
                .map(SectionKind::for_command);
            counts.add(match section {
                Some(SectionKind::AppCommands) => "mail command",
                _ => "command",
            });
            if let Some(removed) = &mut legacy {
                let label = if command.matches(AppCommand::MailSend) {
                    Some("Send email".into())
                } else if command.matches(AppCommand::MailCreateDraft) {
                    Some("Create email drafts".into())
                } else {
                    None
                };
                removed.add(label, "command");
            }
        }
    }
    // Command abilities describe their scope in commands, not general actions.
    let general_actions = |scope: Scope<'_>| scope.acts && scope.reach.app_commands.is_empty();
    if general_actions(source) && !other.is_some_and(general_actions) {
        counts.add("action");
    }
    if source.acts && !other.is_some_and(|scope| scope.acts) && !commands_removed {
        if let Some(removed) = &mut legacy {
            removed.add(Some("Press, fill and type".into()), "action");
        }
    }
    counts
}

pub(super) struct Change {
    new: bool,
    given: Option<ReportLabel>,
    removed: Option<ReportLabel>,
    reduction: Option<ReportLabel>,
}

pub(super) fn change(
    title: &str,
    saved: Option<&GrantRow>,
    next: &super::AbilityVersion,
    picks: &Picks,
    offer: Option<&OfferedPicks>,
) -> Change {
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
    let before = saved.map(|row| Scope {
        picks: &row.picks,
        reach: &row.reach,
        acts: row.acts_allowed,
    });
    let after = Scope {
        picks,
        reach: &next.reach,
        acts: next.acts,
    };
    let widened = !difference(after, before, &option, None).is_empty();
    // History describes the whole saved scope, not just the new picks.
    let given = widened
        .then(|| difference(after, None, &option, None).line(&next.ability, title))
        .flatten();
    let mut legacy = Removed::default();
    let removed = before.and_then(|before| {
        difference(before, Some(after), &option, Some(&mut legacy)).line(&next.ability, title)
    });
    Change {
        new: saved.is_none(),
        given,
        removed,
        reduction: legacy.line(&next.ability, title),
    }
}

/// `checked` says whether the person was asked about this very save. A save that
/// only takes something away asks nobody.
pub(super) fn report_save<'a>(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    agent_id: &str,
    changes: impl IntoIterator<Item = (&'a str, Change)>,
    (pressed_at, checked): (u64, bool),
) {
    let changes: Vec<_> = changes.into_iter().collect();
    let has_given = changes.iter().any(|(_, change)| change.given.is_some());
    let mut rows = SaveRows::default();
    let mut new = false;
    for (ability, change) in changes {
        if let Some(label) = change.given {
            rows.given.push((ability.into(), label));
            new |= change.new;
        }
        // Decide privacy for the whole press before writing either half. An
        // acknowledgement or an older peer can't make names reappear later.
        let removed = if has_given {
            change.removed
        } else {
            change.reduction
        };
        if let Some(label) = removed {
            rows.removed.push((ability.into(), label));
        }
    }
    let pressed = match (rows.given.len(), rows.removed.len()) {
        (0, 0) => return,
        (0, _) => SavePressed::Reduced,
        (1, 0) if new => SavePressed::On,
        (1, 0) => SavePressed::Widened,
        _ => SavePressed::Changed,
    };
    planes.consent_drain.history.record_save(
        agent_id,
        pressed,
        by(facts, checked),
        pressed_at,
        rows,
    );
}

#[cfg(test)]
fn reduction(
    title: &str,
    saved: &GrantRow,
    next: &super::AbilityVersion,
    picks: &Picks,
    offer: Option<&OfferedPicks>,
) -> Option<String> {
    change(title, Some(saved), next, picks, offer)
        .reduction
        .map(|label| label.english().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ability_grants::{card_picks, AppCommandReach};
    use cerebellum_ability::{page::ScopeChoice, Platform};

    #[test]
    fn history_words_cover_two_counts_but_not_names_or_extra_kinds() {
        use serde_json::json;

        let id = "@example/unified";
        let row_words = |label| {
            json!(Report::new(
                ("agent", id),
                label,
                Pressed::AbilityReduced,
                By {
                    place: None,
                    device: None,
                    verified: false
                },
                0,
            )
            .unwrap())["rows"][0]["words"]
                .clone()
        };
        let two = Counts {
            groups: vec![("calendar", 1), ("chat", 2)],
            all_chats: false,
        };
        let label = two.line(id, "Unified").unwrap();
        assert_eq!(label.english(), "Unified: 1 calendar and 2 chats");
        assert_eq!(
            row_words(label),
            json!({"scope_label":{"code":"ability_with_two_counts","values":{
                "ability":{"id":id,"name":"Unified"}, "count":1, "noun":"noun_calendar",
                "second_count":2, "second_noun":"noun_chat",
            }}})
        );

        let three = Counts {
            groups: vec![("calendar", 1), ("chat", 2), ("app", 1)],
            all_chats: false,
        };
        let mixed_chats = Counts {
            groups: vec![("calendar", 1)],
            all_chats: true,
        };
        for counts in [three, mixed_chats] {
            assert!(row_words(counts.line(id, "Unified").unwrap()).is_null());
        }

        let named = Removed {
            chats: None,
            names: vec!["1 calendar".into()],
            unnamed: vec![],
        };
        let named = named.line(id, "Unified").unwrap();
        assert_eq!(named.english(), "Unified: 1 calendar");
        assert!(
            row_words(named).is_null(),
            "a name that looks like a count is still a name"
        );
    }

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
    fn new_action_and_command_scope_uses_units_not_operation_or_choice_names() {
        let mut saved = GrantRow {
            agent_id: "test-agent".into(),
            ability: "@example/ability-edit".into(),
            reach: Reach {
                apps: vec![],
                sites: vec![],
                stores: vec![],
                app_commands: vec![],
            },
            reach_digest: "sha256:test".into(),
            acts_allowed: true,
            picks: Picks {
                apps: vec![],
                sites: vec![],
                stores: Default::default(),
            },
            granted_at_ms: 0,
            machine_uuid: None,
        };
        saved.picks.apps.push("Synthetic Editor".into());
        let mut next = super::super::AbilityVersion {
            ability: saved.ability,
            reach: saved.reach.clone(),
            reach_digest: saved.reach_digest,
            acts: true,
        };
        let action = change("Notes", None, &next, &saved.picks, None);
        assert_eq!(
            action.given.as_ref().map(ReportLabel::english),
            Some("Notes: 1 app and 1 action")
        );
        saved.picks.apps.clear();
        let spec = AppCommand::MailSend.spec();
        next.reach.app_commands.push(AppCommandReach {
            platform: spec.platform.into(),
            app: spec.app.into(),
            command: spec.command.into(),
            operation: "synthetic_operation".into(),
            outside: spec.outside,
        });
        let command = change("Mail", None, &next, &saved.picks, None);
        assert_eq!(
            command.given.as_ref().map(ReportLabel::english),
            Some("Mail: 1 mail command")
        );

        next.reach.app_commands.clear();
        for command in [AppCommand::PhotoshopDocuments, AppCommand::PhotoshopExport] {
            let spec = command.spec();
            next.reach.app_commands.push(AppCommandReach {
                platform: spec.platform.into(),
                app: spec.app.into(),
                command: spec.command.into(),
                operation: "synthetic_operation".into(),
                outside: spec.outside,
            });
        }
        let photoshop = change("Photoshop", None, &next, &saved.picks, None);
        assert_eq!(
            photoshop.given.as_ref().map(ReportLabel::english),
            Some("Photoshop: 2 commands")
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

        picks
            .stores
            .insert(calendar.into(), vec!["new-calendar".into()]);
        picks.stores.insert(messages.into(), vec!["all".into()]);
        let swap = change("Unified Inbox", Some(&saved), &next, &picks, Some(&offer));
        assert_eq!(
            swap.given.as_ref().map(ReportLabel::english),
            Some("Unified Inbox: All chats and 1 calendar")
        );
        assert_eq!(
            swap.removed.as_ref().map(ReportLabel::english),
            Some("Unified Inbox: 1 calendar")
        );
        let add = change("Unified Inbox", None, &next, &saved.picks, Some(&offer));
        assert_eq!(
            add.given.as_ref().map(ReportLabel::english),
            Some("Unified Inbox: 1 calendar and 2 chats")
        );
        assert!(add.removed.is_none());
        let add = change(&"夏".repeat(200), None, &next, &saved.picks, Some(&offer));
        let label = add.given.as_ref().unwrap().english();
        assert!(label.ends_with(": 1 calendar and 2 chats"));
        assert!(label.len() <= SCOPE_LABEL_BYTES);
    }
}
