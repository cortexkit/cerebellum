use super::*;
use cerebellum_ability::{tokens::ScopeCheck, Token};

fn card(uid: &str, name: Option<&str>, addresses: &[&str]) -> Card {
    Card {
        uid: uid.into(),
        name: name.map(str::to_owned),
        addresses: addresses
            .iter()
            .map(|address| (*address).to_owned())
            .collect(),
        ambiguous: false,
    }
}

fn participant(handle: &str, last_date: Option<i64>) -> Participant {
    Participant {
        handle: handle.into(),
        last_date,
    }
}

fn ids(ids: &[&str]) -> BTreeSet<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn handles(handles: &[&str]) -> Vec<String> {
    handles.iter().map(|handle| (*handle).to_owned()).collect()
}

/// (id, label, detail) of each offered choice, in order.
fn offered(choices: &[ScopeChoice]) -> Vec<(&str, &str, Option<&str>)> {
    choices
        .iter()
        .map(|choice| {
            (
                choice.id.as_str(),
                choice.label.as_str(),
                choice.detail.as_deref(),
            )
        })
        .collect()
}

/// Whether a card holding `written` groups and authorizes the chat with
/// `handle`, checked through both the pick list and the read-time rule.
fn card_matches(written: &str, handle: &str) -> bool {
    let cards = [card("A:ABPerson", Some("Ada"), &[written])];
    let listed = choices(&cards, vec![participant(handle, None)]);
    let grouped = listed.iter().any(|choice| choice.id == "p:A:ABPerson");
    let rule = Rule::resolve(&ids(&["p:A:ABPerson"]), &cards).unwrap();
    let covered = rule.covering(&handles(&[handle])).is_some();
    assert_eq!(grouped, covered, "{written} vs {handle}");
    if !grouped {
        // A handle no card matches is offered by itself.
        assert!(
            listed
                .iter()
                .any(|choice| choice.id == format!("h:{handle}")),
            "{handle}"
        );
    }
    grouped
}

#[test]
fn all_chats_is_the_covering_id_the_messages_token_declares() {
    assert_eq!(
        Token::Messages.info().scope_check,
        ScopeCheck::Covering { all: ALL_CHATS }
    );
}

#[test]
fn a_card_number_matches_only_the_same_number_written_differently() {
    for (written, handle) in [
        ("+1 (555) 123-4567", "+15551234567"),
        ("+1 555.123.4567", "+15551234567"),
        (
            "\u{202a}+1\u{a0}555\u{2011}123\u{2011}4567\u{202c}",
            "+15551234567",
        ),
        ("(555) 123-4567", "5551234567"),
        ("07700 900123", "07700900123"),
        ("0044 7700 900123", "00447700900123"),
        ("33733", "33733"),
        ("Friend@Example.com", "friend@example.COM"),
        ("urn:biz:fixture", "urn:biz:fixture"),
    ] {
        assert!(card_matches(written, handle), "{written} vs {handle}");
    }
}

#[test]
fn no_country_trunk_prefix_or_extension_is_inferred() {
    for (written, handle) in [
        // A local number never stands for an international one, in any country.
        ("(555) 123-4567", "+15551234567"),
        ("5551234567", "+445551234567"),
        ("07700 900123", "+447700900123"),
        ("0044 7700 900123", "+447700900123"),
        ("1-555-123-4567", "+15551234567"),
        // Different countries.
        ("+1 555 123 4567", "+445551234567"),
        // Short numbers only match exactly.
        ("33733", "+133733"),
        ("+1 33733", "33733"),
        // Extensions, dialling codes and pauses are not separators.
        ("+1 555 123 4567 ext 89", "+15551234567"),
        ("+15551234567;89", "+15551234567"),
        ("+15551234567,89", "+15551234567"),
        ("*67 +1 555 123 4567", "+15551234567"),
        ("#31#5551234567", "5551234567"),
        ("+1 555/123 4567", "+15551234567"),
        ("1-800-FLOWERS", "+18003569377"),
        ("friend@example.com", "friend@example.org"),
    ] {
        assert!(!card_matches(written, handle), "{written} vs {handle}");
    }
}

#[test]
fn a_local_number_on_a_card_authorizes_neither_country_s_number() {
    let cards = [card("L:ABPerson", Some("Local"), &["5551234567"])];
    let participants = vec![
        participant("+15551234567", None),
        participant("+445551234567", None),
    ];
    assert_eq!(
        offered(&choices(&cards, participants)),
        [
            ("all", "All chats", None),
            ("h:+15551234567", "+15551234567", None),
            ("h:+445551234567", "+445551234567", None),
        ]
    );
    let rule = Rule::resolve(&ids(&["p:L:ABPerson"]), &cards).unwrap();
    for handle in ["+15551234567", "+445551234567"] {
        assert_eq!(rule.covering(&handles(&[handle])), None, "{handle}");
    }
}

#[test]
fn a_card_groups_all_its_participant_addresses_into_one_person() {
    let cards = [
        card(
            "A:ABPerson",
            Some("Ada Lovelace"),
            &["+1 (555) 123-4567", "ada@example.com", "+1 555 000 0000"],
        ),
        card("B:ABPerson", Some("Bob"), &["+44 7700 900123"]),
        // A card with no participant address is no one to pick.
        card("C:ABPerson", Some("Nobody"), &["+1 555 999 9999"]),
    ];
    let choices = choices(
        &cards,
        vec![
            participant("+15551234567", Some(10)),
            participant("ADA@example.com", Some(20)),
            participant("+447700900123", None),
        ],
    );
    assert_eq!(
        offered(&choices),
        [
            ("all", "All chats", None),
            (
                "p:A:ABPerson",
                "Ada Lovelace",
                Some("+1 (555) 123-4567, ada@example.com")
            ),
            ("p:B:ABPerson", "Bob", Some("+44 7700 900123")),
        ]
    );
}

#[test]
fn unmatched_participants_are_people_labelled_by_their_handle() {
    let cards = [
        card("A:ABPerson", Some("Ada"), &["+15551234567"]),
        // A card without a name is labelled by its matching address.
        card("N:ABPerson", None, &["nameless@example.com"]),
    ];
    let choices = choices(
        &cards,
        vec![
            participant("+15551234567", None),
            participant("+15550001111", None),
            participant("stranger@example.com", None),
            participant("nameless@example.com", None),
        ],
    );
    assert_eq!(
        offered(&choices),
        [
            ("all", "All chats", None),
            ("h:+15550001111", "+15550001111", None),
            ("p:A:ABPerson", "Ada", Some("+15551234567")),
            (
                "p:N:ABPerson",
                "nameless@example.com",
                Some("nameless@example.com")
            ),
            ("h:stranger@example.com", "stranger@example.com", None),
        ]
    );
}

#[test]
fn copies_of_one_card_in_two_accounts_are_offered_once() {
    let cards = [
        card("Z:ABPerson", Some("Ada"), &["+1 555 123 4567"]),
        card("A:ABPerson", Some("Ada"), &["+1 (555) 123-4567"]),
        // Same name, different chats: a different person.
        card("M:ABPerson", Some("Ada"), &["ada@example.com"]),
    ];
    let choices = choices(
        &cards,
        vec![
            participant("+15551234567", None),
            participant("ada@example.com", None),
        ],
    );
    assert_eq!(
        offered(&choices),
        [
            ("all", "All chats", None),
            (
                "p:A:ABPerson",
                "Ada",
                Some("+1 (555) 123-4567, +1 555 123 4567")
            ),
            ("p:M:ABPerson", "Ada", Some("ada@example.com")),
        ]
    );
}

#[test]
fn an_ambiguous_card_id_is_neither_offered_nor_resolved() {
    let mut twice = card("D:ABPerson", Some("Dup"), &["+15551234567"]);
    twice.ambiguous = true;
    let cards = [twice];
    assert_eq!(
        offered(&choices(&cards, vec![participant("+15551234567", None)])),
        [
            ("all", "All chats", None),
            ("h:+15551234567", "+15551234567", None),
        ]
    );
    assert!(matches!(
        Rule::resolve(&ids(&["p:D:ABPerson"]), &cards),
        Err(Unresolved::Stale)
    ));
    // Two cards under one id are just as ambiguous.
    let cards = [
        card("D:ABPerson", Some("Dup"), &["+15551234567"]),
        card("D:ABPerson", Some("Other"), &["+445551234567"]),
    ];
    assert!(matches!(
        Rule::resolve(&ids(&["p:D:ABPerson"]), &cards),
        Err(Unresolved::Stale)
    ));
}

#[test]
fn more_than_the_cap_keeps_the_most_recently_active_people() {
    let participants = (0..1_200)
        .map(|n| participant(&format!("person{n:04}@example.com"), Some(n)))
        .chain([participant("never@example.com", None)])
        .collect();
    let choices = choices(&[], participants);
    assert_eq!(choices.len(), 1_000);
    assert_eq!(choices[0].id, ALL_CHATS);
    let kept: BTreeSet<_> = choices[1..].iter().map(|c| c.label.as_str()).collect();
    assert_eq!(kept.len(), MAX_PEOPLE);
    // The 999 latest (201 to 1199) are kept; older and undated ones are not.
    assert!(kept.contains("person0201@example.com"));
    assert!(kept.contains("person1199@example.com"));
    assert!(!kept.contains("person0200@example.com"));
    assert!(!kept.contains("never@example.com"));
    // What is kept is offered by name.
    assert!(choices[1..]
        .windows(2)
        .all(|pair| pair[0].label < pair[1].label));
}

#[test]
fn chosen_people_cover_their_chats_and_groups_only_when_everyone_else_is_chosen() {
    let cards = [
        card(
            "A:ABPerson",
            Some("Ada"),
            &["+1 (555) 123-4567", "ada@example.com"],
        ),
        card("B:ABPerson", Some("Bob"), &["+44 7700 900123"]),
    ];
    let rule = Rule::resolve(&ids(&["p:A:ABPerson", "h:+15550001111"]), &cards).unwrap();
    let covering = |participants: &[&str]| rule.covering(&handles(participants));
    // One-to-one chats with a chosen person, by any of the card's addresses,
    // including a chat that did not exist when the person was picked.
    assert_eq!(covering(&["+15551234567"]).as_deref(), Some("p:A:ABPerson"));
    assert_eq!(
        covering(&["ada@example.com"]).as_deref(),
        Some("p:A:ABPerson")
    );
    assert_eq!(
        covering(&["+15550001111"]).as_deref(),
        Some("h:+15550001111")
    );
    // A group whose other participants are all chosen.
    assert_eq!(
        covering(&["+15551234567", "+15550001111"]).as_deref(),
        Some("h:+15550001111")
    );
    // A mixed group with anyone else, including a number that only looks like
    // a chosen one in another country, is not covered; nor is someone else's
    // chat or a chat with no other participant.
    assert_eq!(covering(&["+15551234567", "+447700900123"]), None);
    assert_eq!(covering(&["+15551234567", "+445551234567"]), None);
    assert_eq!(covering(&["+447700900123"]), None);
    assert_eq!(covering(&[]), None);

    let all = Rule::resolve(&ids(&["all"]), &[]).unwrap();
    assert_eq!(all.covering(&handles(&[])).as_deref(), Some("all"));
    assert_eq!(
        all.covering(&handles(&["+447700900123"])).as_deref(),
        Some("all")
    );
}

#[test]
fn bound_picks_that_do_not_resolve_are_refused() {
    let cards = [card("A:ABPerson", Some("Ada"), &["+15551234567"])];
    for (picks, refusal) in [
        (&["p:Gone:ABPerson"][..], Unresolved::Stale),
        (&["chat-guid"][..], Unresolved::Stale),
        (&["all", "p:A:ABPerson"][..], Unresolved::Mixed),
        (&["all", "h:+15551234567"][..], Unresolved::Mixed),
    ] {
        assert!(
            matches!(Rule::resolve(&ids(picks), &cards), Err(ref e) if *e == refusal),
            "{picks:?}"
        );
    }
    assert!(!needs_cards(&ids(&["all", "p:A:ABPerson"])));
    assert!(!needs_cards(&ids(&["h:+15551234567"])));
    assert!(needs_cards(&ids(&["p:A:ABPerson"])));
}

#[test]
fn card_names_prefer_given_and_family_name_then_organization() {
    assert_eq!(
        card_name(Some(" Ada "), Some("Lovelace"), Some("Org")).as_deref(),
        Some("Ada Lovelace")
    );
    assert_eq!(
        card_name(None, Some("Lovelace"), None).as_deref(),
        Some("Lovelace")
    );
    assert_eq!(
        card_name(Some(""), None, Some("Org")).as_deref(),
        Some("Org")
    );
    assert_eq!(card_name(None, None, Some(" ")), None);
}
