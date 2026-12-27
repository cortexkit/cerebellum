//! What was picked for an ability, in the line that the person confirms on their
//! device. "Turn on Calendar for Lin" alone doesn't say which calendars.

use std::collections::{BTreeMap, BTreeSet};

use crate::ability_grants::card_picks::{OfferedPicks, Target};

/// The picks from one personal store.
pub(super) struct Chosen {
    /// One of them, such as "calendar".
    noun: String,
    /// As the settings page shows them.
    labels: Vec<String>,
}

/// The picks from the personal stores in the offer. The option that covers a whole
/// store isn't among them: the line already says "(all chats)" for it.
pub(super) fn of(offer: &OfferedPicks, selections: &BTreeMap<String, Vec<String>>) -> Vec<Chosen> {
    let mut chosen = Vec::new();
    for section in offer.choice_sections() {
        if section.key == "mailbox"
            && section
                .options
                .iter()
                .any(|option| option.layers.name.is_some())
        {
            let picked: BTreeSet<_> = selections
                .get(section.key)
                .into_iter()
                .flatten()
                .map(String::as_str)
                .collect();
            let mut accounts = Vec::new();
            let mut boxes = Vec::new();
            for option in &section.options {
                if !picked.contains(option.id.as_str())
                    || offer
                        .covered_by(section.key, &option.id)
                        .is_some_and(|parent| picked.contains(parent))
                {
                    continue;
                }
                if let Some(summary) = offer.account_summary(section.key, option) {
                    accounts.push(summary);
                } else if option.layers.stays_out
                    && option
                        .layers
                        .parent
                        .as_ref()
                        .is_some_and(|parent| picked.contains(parent.as_str()))
                {
                    let name = option.layers.name.as_ref().unwrap_or(&option.label);
                    boxes.push(name.english().to_owned());
                } else {
                    boxes.push(option.label.english().to_owned());
                }
            }
            if !accounts.is_empty() {
                chosen.push(Chosen {
                    noun: "mail account".into(),
                    labels: accounts,
                });
            }
            if !boxes.is_empty() {
                chosen.push(Chosen {
                    noun: section.item_noun().to_owned(),
                    labels: boxes,
                });
            }
            continue;
        }
        let picked = selections.get(section.key).into_iter().flatten();
        let labels: Vec<_> = picked
            .filter(|id| {
                matches!(offer.target(section.key, id), Some(Target::Store { token, id })
                    if token.info().scope_check.covering_id() != Some(id.as_str()))
            })
            .filter_map(|id| section.options.iter().find(|option| option.id == *id))
            .map(|option| option.label.english().to_owned())
            .collect();
        if !labels.is_empty() {
            chosen.push(Chosen {
                noun: section.item_noun().to_owned(),
                labels,
            });
        }
    }
    chosen
}

/// The line with the names of the picks, or with their number if the names don't fit
/// in `limit` characters. `plain` is the line without them, for the Fonso's name.
pub(super) fn line(
    plain: impl Fn(Option<&str>) -> String,
    name: Option<&str>,
    chosen: &[Chosen],
    limit: usize,
) -> String {
    let fits = |line: &String| line.chars().count() <= limit;
    // A line that is too long without the picks is refused as it always was.
    if chosen.is_empty() || !fits(&plain(name)) {
        return plain(name);
    }
    let labels = || chosen.iter().flat_map(|chosen| &chosen.labels);
    // A name with a quotation mark could look like two names.
    if !labels().any(|label| label.contains(['“', '”'])) {
        let names = labels().map(|label| format!("“{label}”")).collect();
        let named = format!("{}: {}", plain(name), listed(names));
        if fits(&named) {
            return named;
        }
    }
    let counts = listed(chosen.iter().map(count).collect());
    let counted = |name| format!("{} ({counts})", plain(name));
    // A long name of the Fonso makes way for the number. A line that is still too long
    // is refused, so nobody confirms one that says nothing about the picks.
    Some(counted(name))
        .filter(fits)
        .unwrap_or_else(|| counted(None))
}

/// "3 calendars".
fn count(chosen: &Chosen) -> String {
    number(&chosen.noun, chosen.labels.len())
}

pub(super) fn number(noun: &str, count: usize) -> String {
    match count {
        1 => format!("1 {noun}"),
        _ if noun.ends_with(['x', 's']) => format!("{count} {noun}es"),
        _ => format!("{count} {noun}s"),
    }
}

pub(super) fn listed(mut items: Vec<String>) -> String {
    match items.pop() {
        Some(last) if !items.is_empty() => format!("{} and {last}", items.join(", ")),
        last => last.unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: usize = 200;

    fn picked(noun: &str, labels: &[&str]) -> Chosen {
        Chosen {
            noun: noun.into(),
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        }
    }

    fn calendar(name: Option<&str>) -> String {
        format!("Turn on Calendar for {}", name.unwrap_or("this Fonso"))
    }

    #[test]
    fn the_line_names_what_was_picked() {
        let work = picked("calendar", &["Work"]);
        let three = picked("calendar", &["Work", "Home", "Family"]);
        for (chosen, expected) in [
            (vec![], "Turn on Calendar for Lin"),
            (vec![work], "Turn on Calendar for Lin: “Work”"),
            (
                vec![three],
                "Turn on Calendar for Lin: “Work”, “Home” and “Family”",
            ),
            (
                vec![
                    picked("calendar", &["Work"]),
                    picked("contact group", &["Friends"]),
                ],
                "Turn on Calendar for Lin: “Work” and “Friends”",
            ),
        ] {
            assert_eq!(line(calendar, Some("Lin"), &chosen, LIMIT), expected);
        }
    }

    #[test]
    fn the_line_says_how_many_when_the_names_dont_fit() {
        let long = "x".repeat(90);
        let three = picked("calendar", &[&long, &long, "Home"]);
        assert_eq!(
            line(calendar, Some("Lin"), &[three], LIMIT),
            "Turn on Calendar for Lin (3 calendars)"
        );
        let two = [
            picked("mailbox", &[&long, &long]),
            picked("contact group", &["Friends"]),
        ];
        assert_eq!(
            line(calendar, None, &two, LIMIT),
            "Turn on Calendar for this Fonso (2 mailboxes and 1 contact group)"
        );
        // Exactly at the limit the names still fit, and with one letter more they don't.
        let room = LIMIT - "Turn on Calendar for Lin: “”".chars().count();
        for (letters, names) in [(room, true), (room + 1, false)] {
            let work = picked("calendar", &[&"y".repeat(letters)]);
            let said = line(calendar, Some("Lin"), &[work], LIMIT);
            assert_eq!(said.contains("yyy"), names, "{said}");
            assert_eq!(said.ends_with("(1 calendar)"), !names, "{said}");
        }
        // A long name of the Fonso makes way for what was picked.
        let name = "n".repeat(LIMIT - "Turn on Calendar for ".len());
        assert_eq!(
            line(
                calendar,
                Some(&name),
                &[picked("calendar", &["Work"])],
                LIMIT
            ),
            "Turn on Calendar for this Fonso (1 calendar)"
        );
        // One that didn't fit before either is refused by whoever sends the line.
        let name = "n".repeat(LIMIT);
        let line = line(
            calendar,
            Some(&name),
            &[picked("calendar", &["Work"])],
            LIMIT,
        );
        assert_eq!(line, calendar(Some(&name)));
    }

    #[test]
    fn a_name_that_could_look_like_two_is_only_counted() {
        let odd = picked("calendar", &["Work” and “Home"]);
        assert_eq!(
            line(calendar, Some("Lin"), &[odd], LIMIT),
            "Turn on Calendar for Lin (1 calendar)"
        );
    }
}
