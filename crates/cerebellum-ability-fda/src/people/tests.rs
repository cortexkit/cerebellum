use super::*;
use cerebellum_ability::{label::MAX_LABEL_BYTES, tokens::ScopeCheck, Token};

fn names(entries: &[(&str, &[&str])]) -> ContactNames {
    let mut names = ContactNames::new();
    for (name, addresses) in entries {
        for address in *addresses {
            let owners = names.entry(Address::parse(address)).or_default();
            if !name.is_empty() {
                owners.insert((*name).into());
            }
        }
    }
    names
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

/// A Contacts label and the read-time rule must agree on address matching.
fn card_matches(written: &str, handle: &str) -> bool {
    let listed = choices(
        &names(&[("Ada", &[written])]),
        vec![participant(handle, None)],
        &[],
    );
    let grouped = listed[1].label == "Ada";
    let rule = Rule::resolve(&ids(&[&format!("h:{written}")])).unwrap();
    let covered = rule.covering(&handles(&[handle])).is_some();
    assert_eq!(grouped, covered, "{written} vs {handle}");
    if !grouped {
        // A handle no card matches is offered by itself.
        assert_eq!(listed[1].label, Address::parse(handle).canonical());
        assert!(listed[1].detail.is_none());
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
    let names = names(&[("Local", &["5551234567"])]);
    let participants = vec![
        participant("+15551234567", None),
        participant("+445551234567", None),
    ];
    assert_eq!(
        offered(&choices(&names, participants, &[])),
        [
            ("all", "All chats", None),
            ("h:+15551234567", "+15551234567", None),
            ("h:+445551234567", "+445551234567", None),
        ]
    );
    let rule = Rule::resolve(&ids(&["h:5551234567"])).unwrap();
    for handle in ["+15551234567", "+445551234567"] {
        assert_eq!(rule.covering(&handles(&[handle])), None, "{handle}");
    }
}

#[test]
fn each_distinct_participant_address_is_one_choice_even_on_the_same_card() {
    let names = names(&[
        (
            "Ada Lovelace",
            &["+1 (555) 123-4567", "ada@example.com", "+1 555 000 0000"],
        ),
        ("Bob", &["+44 7700 900123"]),
        ("Nobody", &["+1 555 999 9999"]),
    ]);
    let choices = choices(
        &names,
        vec![
            participant("+15551234567", Some(10)),
            participant("+1 (555) 123-4567", Some(30)),
            participant("ADA@example.com", Some(20)),
            participant("+447700900123", None),
        ],
        &[],
    );
    assert_eq!(
        offered(&choices),
        [
            ("all", "All chats", None),
            ("h:+15551234567", "Ada Lovelace", Some("+15551234567")),
            ("h:ada@example.com", "Ada Lovelace", Some("ada@example.com")),
            ("h:+447700900123", "Bob", Some("+447700900123")),
        ]
    );
}

#[test]
fn unmatched_participants_are_labelled_by_their_address() {
    let names = names(&[
        ("Ada", &["+15551234567"]),
        // A card without a name is labelled by its matching address.
        ("", &["nameless@example.com"]),
    ]);
    let choices = choices(
        &names,
        vec![
            participant("+15551234567", None),
            participant("+15550001111", None),
            participant("stranger@example.com", None),
            participant("nameless@example.com", None),
        ],
        &[],
    );
    assert_eq!(
        offered(&choices),
        [
            ("all", "All chats", None),
            ("h:+15550001111", "+15550001111", None),
            ("h:+15551234567", "Ada", Some("+15551234567")),
            (
                "h:nameless@example.com",
                "nameless@example.com",
                Some("nameless@example.com")
            ),
            ("h:stranger@example.com", "stranger@example.com", None),
        ]
    );
}

#[test]
fn repeated_names_are_deduplicated_and_shared_addresses_name_each_contact() {
    let names = names(&[
        ("Bea", &["+1 555 123 4567"]),
        ("Ada", &["+1 555 123 4567"]),
        ("Ada", &["+1 (555) 123-4567"]),
        ("Ada", &["ada@example.com"]),
    ]);
    let choices = choices(
        &names,
        vec![
            participant("+15551234567", None),
            participant("ada@example.com", None),
        ],
        &[],
    );
    assert_eq!(
        offered(&choices),
        [
            ("all", "All chats", None),
            ("h:ada@example.com", "Ada", Some("ada@example.com")),
            ("h:+15551234567", "Ada, Bea", Some("+15551234567")),
        ]
    );
}

#[test]
fn joined_names_are_capped_but_an_unshowable_address_is_not_offered() {
    let first = "a".repeat(150);
    let last = "é".repeat(200);
    let names = names(&[(&first, &["+15551234567"]), (&last, &["+15551234567"])]);
    let too_long = "é".repeat(101);
    let choices = choices(
        &names,
        vec![
            participant("+15551234567", None),
            participant(&too_long, None),
        ],
        &[],
    );
    assert_eq!(choices.len(), 2);
    assert_eq!(choices[1].detail.as_deref(), Some("+15551234567"));
    assert_eq!(choices[1].label, format!("{first}, {}", "é".repeat(24)));
    assert_eq!(choices[1].label.len(), MAX_LABEL_BYTES);
}

#[test]
fn names_and_addresses_with_unshowable_characters_leave_only_valid_labels() {
    let cases = [
        ("Ada\nLovelace", "+15550000001", "Ada Lovelace"),
        ("Bea\tB", "+15550000002", "Bea B"),
        ("Cy\u{2028}C", "+15550000003", "Cy C"),
        // Nothing readable is left, so the address names the option.
        ("  \u{2029} ", "+15550000004", "+15550000004"),
        ("\u{200f}\u{200f}", "+15550000005", "+15550000005"),
        ("\u{200f}דנה", "+15550000006", "\u{200f}דנה"),
        ("👩‍👩‍👧 Family", "+15550000007", "👩‍👩‍👧 Family"),
    ];
    let mut names = ContactNames::new();
    let mut participants = Vec::new();
    for (name, address, _) in cases {
        let owners = names.entry(Address::parse(address)).or_default();
        owners.extend(card_name(Some(name), None, None));
        participants.push(participant(address, None));
    }
    // An address is never cleaned: it would then name someone else.
    for refused in [
        "ada\n@example.com",
        "ada\u{2028}@example.com",
        "biz\tchat",
        "\u{feff}",
        // These look exactly like another address.
        "boss@example.com\u{200b}",
        "boss\u{202e}@example.com",
        "Mo\u{2060}m",
    ] {
        participants.push(participant(refused, None));
    }
    let choices = choices(&names, participants, &[]);
    assert_eq!(choices.len(), 1 + cases.len());
    for (name, address, label) in cases {
        let choice = choices
            .iter()
            .find(|choice| choice.id == format!("h:{address}"))
            .unwrap();
        assert_eq!(choice.label, label, "{name:?}");
        assert_eq!(choice.detail.as_deref(), Some(address));
    }
}

#[test]
fn more_than_the_cap_keeps_the_most_recently_active_distinct_addresses() {
    let participants = (0..1_200)
        .map(|n| participant(&format!("person{n:04}@example.com"), Some(n)))
        .chain([
            participant("never@example.com", None),
            participant("Person0000@Example.com", Some(1_200)),
            participant("Person1199@Example.com", None),
        ])
        .collect();
    let choices = choices(&ContactNames::new(), participants, &[]);
    assert_eq!(choices.len(), 1_000);
    assert_eq!(choices[0].id, ALL_CHATS);
    let kept: BTreeSet<_> = choices[1..].iter().map(|c| c.label.as_str()).collect();
    assert_eq!(kept.len(), MAX_PEOPLE);
    // Recent aliases count once, with the most recent date for the address.
    assert!(kept.contains("person0000@example.com"));
    assert!(kept.contains("person0202@example.com"));
    assert!(kept.contains("person1199@example.com"));
    assert!(!kept.contains("person0201@example.com"));
    assert!(!kept.contains("never@example.com"));
    // What is kept is offered by name.
    assert!(choices[1..]
        .windows(2)
        .all(|pair| pair[0].label < pair[1].label));
}

#[test]
fn a_saved_address_is_always_listed_within_the_same_cap() {
    let participants = |count| -> Vec<_> {
        (0..count)
            .map(|n| {
                participant(
                    &format!("person{n:04}@example.com"),
                    Some(i64::from(n) + 10),
                )
            })
            .chain([participant("old@example.com", Some(1))])
            .collect()
    };
    let names = names(&[("Old Friend", &["old@example.com"])]);
    let saved = ["h:old@example.com", "h:gone@example.com", "p:A:ABPerson"].map(str::to_owned);
    let listed = choices(&names, participants(1_000), &saved);
    assert_eq!(listed.len(), 1_000);
    let find = |id: &str| listed.iter().find(|choice| choice.id == id);
    let old = find("h:old@example.com").unwrap();
    assert_eq!(
        (old.label.as_str(), old.detail.as_deref()),
        ("Old Friend", Some("old@example.com"))
    );
    // One that no chat names any more is listed too.
    assert_eq!(
        find("h:gone@example.com").unwrap().label,
        "gone@example.com"
    );
    // The two take the places of the least recently active addresses.
    assert!(find("h:person0002@example.com").is_none());
    assert!(find("h:person0003@example.com").is_some());
    // Without a saved pick the older address drops off the list.
    assert!(!choices(&names, participants(1_000), &[])
        .iter()
        .any(|choice| choice.id == "h:old@example.com"));
    // A saved address that a chat names is listed once.
    let few = choices(&names, participants(1), &saved);
    assert_eq!(few.len(), 4);
}

#[test]
fn a_saved_address_that_cannot_be_offered_grants_nothing_and_keeps_the_others() {
    let hidden = "h:boss@example.com\u{200b}";
    let too_long = format!("h:{}", "a".repeat(MAX_LABEL_BYTES + 1));
    let rule = Rule::resolve(&ids(&[hidden, &too_long, "h:ada@example.com"])).unwrap();
    for handle in [&hidden[2..], &too_long[2..], "boss@example.com"] {
        assert_eq!(rule.covering_handle(handle), None, "{handle:?}");
    }
    assert_eq!(
        rule.covering_handle("ada@example.com"),
        Some("h:ada@example.com")
    );
    // Direction marks around a phone number only lay it out.
    let rule = Rule::resolve(&ids(&["h:\u{202a}+15551234567\u{202c}"])).unwrap();
    assert!(rule.covering_handle("+15551234567").is_some());
}

#[test]
fn chosen_addresses_cover_their_chats_and_groups_only_when_each_address_is_chosen() {
    let rule = Rule::resolve(&ids(&["h:+15551234567", "h:+15550001111"])).unwrap();
    let covering = |participants: &[&str]| rule.covering(&handles(participants));
    assert_eq!(
        covering(&["+1 (555) 123-4567"]).as_deref(),
        Some("h:+15551234567")
    );
    assert_eq!(covering(&["ada@example.com"]), None);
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

    let all = Rule::resolve(&ids(&["all"])).unwrap();
    assert_eq!(all.covering(&handles(&[])).as_deref(), Some("all"));
    assert_eq!(
        all.covering(&handles(&["+447700900123"])).as_deref(),
        Some("all")
    );
}

#[test]
fn bound_picks_that_do_not_resolve_are_refused() {
    for (picks, refusal) in [
        (&["p:Gone:ABPerson"][..], Unresolved::Stale),
        (&["h:+15551234567", "p:A:ABPerson"][..], Unresolved::Stale),
        (&["chat-guid"][..], Unresolved::Stale),
        (&["all", "p:A:ABPerson"][..], Unresolved::Mixed),
        (&["all", "h:+15551234567"][..], Unresolved::Mixed),
    ] {
        assert!(
            matches!(Rule::resolve(&ids(picks)), Err(ref e) if *e == refusal),
            "{picks:?}"
        );
    }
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
    assert_eq!(
        card_name(Some("\n"), Some("\u{200f}"), Some("Org\nLtd")).as_deref(),
        Some("Org Ltd")
    );
}
