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

#[test]
fn all_chats_is_the_covering_id_the_messages_token_declares() {
    assert_eq!(
        Token::Messages.info().scope_check,
        ScopeCheck::Covering { all: ALL_CHATS }
    );
}

#[test]
fn phone_numbers_match_across_e164_local_and_written_forms() {
    let matches = |a: &str, b: &str| Address::parse(a).matches(&Address::parse(b));
    for (handle, written) in [
        ("+15551234567", "(555) 123-4567"),
        ("+15551234567", "1-555-123-4567"),
        ("+15551234567", "+1 555 123 4567"),
        ("+15551234567", "\u{202a}+1 (555) 123-4567\u{202c}"),
        ("+447700900123", "07700 900123"),
        ("+447700900123", "0044 7700 900123"),
        ("5551234567", "+1 (555) 123-4567"),
        ("15551234567", "555.123.4567"),
        ("33733", "33733"),
        ("Friend@Example.com", "friend@example.COM"),
        ("urn:biz:fixture", "urn:biz:fixture"),
    ] {
        assert!(matches(handle, written), "{handle} vs {written}");
        assert!(matches(written, handle), "{written} vs {handle}");
        assert_eq!(
            Address::parse(handle).bucket(),
            Address::parse(written).bucket(),
            "{handle} vs {written}"
        );
    }
    for (handle, written) in [
        // Different numbers, or a different country's full number.
        ("+15551234567", "(555) 123-4568"),
        ("+15551234567", "+44 555 123 4567"),
        // Short codes only match exactly, never as a suffix.
        ("33733", "+1 33733"),
        ("+14733733", "33733"),
        // A country code is at most three digits.
        ("+12345551234567", "5551234567"),
        // Letters mean it is not a number Messages stores.
        ("+18003569377", "1-800-FLOWERS"),
        ("friend@example.com", "friend@example.org"),
        ("+15551234567", "friend@example.com"),
    ] {
        assert!(!matches(handle, written), "{handle} vs {written}");
        assert!(!matches(written, handle), "{written} vs {handle}");
    }
}

#[test]
fn a_card_groups_all_its_participant_addresses_into_one_person() {
    let cards = [
        card(
            "A:ABPerson",
            Some("Ada Lovelace"),
            &["(555) 123-4567", "ada@example.com", "+1 555 000 0000"],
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
                Some("(555) 123-4567, ada@example.com")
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
        card("A:ABPerson", Some("Ada"), &["(555) 123-4567"]),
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
                Some("(555) 123-4567, +1 555 123 4567")
            ),
            ("p:M:ABPerson", "Ada", Some("ada@example.com")),
        ]
    );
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
            &["(555) 123-4567", "ada@example.com"],
        ),
        card("B:ABPerson", Some("Bob"), &["+44 7700 900123"]),
    ];
    let chat = |participants: &[&str]| -> Vec<String> {
        participants.iter().map(|p| (*p).to_owned()).collect()
    };
    let rule = Rule::resolve(&ids(&["p:A:ABPerson", "h:+15550001111"]), &cards).unwrap();
    let covering = |participants: &[&str]| rule.covering(&chat(participants));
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
    // A group with anyone else, someone else's chat, and a chat with no
    // other participant are not covered.
    assert_eq!(covering(&["+15551234567", "+447700900123"]), None);
    assert_eq!(covering(&["+447700900123"]), None);
    assert_eq!(covering(&[]), None);

    let all = Rule::resolve(&ids(&["all"]), &[]).unwrap();
    assert_eq!(all.covering(&chat(&[])).as_deref(), Some("all"));
    assert_eq!(
        all.covering(&chat(&["+447700900123"])).as_deref(),
        Some("all")
    );
}

#[test]
fn a_picked_card_that_is_gone_or_an_unknown_pick_is_stale() {
    let cards = [card("A:ABPerson", Some("Ada"), &["+15551234567"])];
    assert!(matches!(
        Rule::resolve(&ids(&["p:Gone:ABPerson"]), &cards),
        Err(Stale)
    ));
    assert!(matches!(
        Rule::resolve(&ids(&["chat-guid"]), &cards),
        Err(Stale)
    ));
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
