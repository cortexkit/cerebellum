use std::time::{Duration, Instant};

use super::*;

const CHOSEN: &str = "billing@example.com";
const OTHER: &str = "ada@example.com";

fn read(raw: &str, sender: Option<&str>, to: &[Option<&str>], cc: &[Option<&str>]) -> Facts {
    let list = |entries: &[Option<&str>]| -> Vec<Option<String>> {
        entries
            .iter()
            .map(|entry| entry.map(str::to_owned))
            .collect()
    };
    facts(Some(raw), sender, None, &list(to), &list(cc), Some(CHOSEN))
}

const _: fn() = || {
    // Adding either formatting trait makes the corresponding inference ambiguous.
    trait NoDebug<Marker> {
        fn check() {}
    }
    impl<T> NoDebug<()> for T {}
    impl<T: std::fmt::Debug> NoDebug<u8> for T {}

    trait NoDisplay<Marker> {
        fn check() {}
    }
    impl<T> NoDisplay<()> for T {}
    impl<T: std::fmt::Display> NoDisplay<u8> for T {}

    <Fact<String> as NoDebug<_>>::check();
    <Fact<String> as NoDisplay<_>>::check();
    <Fact<()> as NoDebug<_>>::check();
    <Fact<()> as NoDisplay<_>>::check();
    <Facts as NoDebug<_>>::check();
    <Facts as NoDisplay<_>>::check();
};

#[test]
fn missing_or_refused_headers_make_all_facts_unavailable() {
    for raw in [None, Some(""), Some("no colon\r\nTo: billing@example.com")] {
        let got = facts(
            raw,
            Some(OTHER),
            Some("Subject"),
            &[Some(CHOSEN.into())],
            &[],
            Some(CHOSEN),
        );
        assert!(matches!(got.sender, Fact::Unavailable));
        assert!(matches!(got.subject, Fact::Unavailable));
        assert!(matches!(got.recipient, Fact::Unavailable));
    }
}

#[test]
fn one_from_agrees_by_bare_address_not_display_name() {
    for raw in [
        "From: \"<decoy@example.com>\" <ada@example.com>",
        "fRoM: Ada (decoy@example.com) <ada@example.com>",
        "From: Ada\r\n\t<ada@example.com>",
        "From: ada@example.com\nReply-To: decoy@example.com\nSender: other@example.com",
    ] {
        let got = read(
            raw,
            Some("<different@example.com>\t<ADA@Example.Com>"),
            &[],
            &[],
        );
        assert!(matches!(got.sender, Fact::Value(address) if address == OTHER));
    }
}

#[test]
fn absent_from_is_not_inferred_and_disagreement_is_unavailable() {
    let no_from = "Sender: ada@example.com\nReply-To: ada@example.com";
    assert!(matches!(read(no_from, None, &[], &[]).sender, Fact::Absent));
    for (raw, sender) in [
        (no_from, Some(OTHER)),
        ("From: ada@example.com", None),
        ("From: ada@example.com", Some(CHOSEN)),
        ("From: ada@example.com", Some("")),
        ("From: ada@example.com\nfrom: ada@example.com", Some(OTHER)),
        ("From: ada@example.com, billing@example.com", Some(OTHER)),
        ("From: ada (not closed <ada@example.com>", Some(OTHER)),
        ("From: Ada\u{85} <ada@example.com>", Some(OTHER)),
        ("From: ada@example.com", Some("Ada\u{7f} <ada@example.com>")),
        ("From: *@example.com", Some("*@example.com")),
    ] {
        assert!(matches!(
            read(raw, sender, &[], &[]).sender,
            Fact::Unavailable
        ));
    }
}

#[test]
fn incoming_sender_does_not_inherit_the_replies_only_grammar() {
    let address = "ada=tag@example.com";
    let raw = "From: ada=tag@example.com";
    assert!(
        matches!(read(raw, Some(address), &[], &[]).sender, Fact::Value(got) if got == address)
    );
    assert_eq!(
        crate::mail_reply::recipient(raw, address, CHOSEN),
        Err(crate::mail_reply::Unclear::Unreadable)
    );
}

#[test]
fn sender_can_be_the_selected_address_but_cannot_prove_recipient() {
    let raw = "From: billing@example.com";
    let got = read(raw, Some(CHOSEN), &[Some(CHOSEN)], &[]);
    assert!(matches!(got.sender, Fact::Value(address) if address == CHOSEN));
    assert!(matches!(got.recipient, Fact::Absent));

    let raw = "From: billing@example.com\nTo: billing@example.com";
    let got = read(raw, Some(CHOSEN), &[Some(CHOSEN)], &[]);
    assert!(matches!(got.sender, Fact::Value(address) if address == CHOSEN));
    assert!(matches!(got.recipient, Fact::Value(())));
}

#[test]
fn one_corresponding_field_proves_the_recipient() {
    let long_other = format!("{}@example.com", "a".repeat(101));
    assert!(!valid_mail_address(&long_other));
    let with_long_other = format!("To: {long_other}, billing@example.com");
    type Case<'a> = (&'a str, &'a [Option<&'a str>], &'a [Option<&'a str>]);
    let cases: &[Case<'_>] = &[
        (
            "To: billing@example.com, billing@example.com",
            &[Some(CHOSEN)],
            &[],
        ),
        ("Cc: Billing@EXAMPLE.com", &[], &[Some(CHOSEN)]),
        (
            "To: billing@example.com\nCc: billing@example.com",
            &[Some(CHOSEN)],
            &[Some(CHOSEN)],
        ),
        (
            "To: Ada\n\t<ada@example.com>,\r\n\tbilling@example.com",
            &[Some(CHOSEN), Some(OTHER)],
            &[],
        ),
        (
            &with_long_other,
            &[Some(CHOSEN), Some(&long_other), Some(OTHER)],
            &[],
        ),
        (
            "To: billing@example.com, ada@example.com",
            &[Some(&long_other), Some(CHOSEN)],
            &[],
        ),
    ];
    for (raw, to, cc) in cases {
        assert!(matches!(read(raw, None, to, cc).recipient, Fact::Value(())));
    }
}

#[test]
fn mail_must_show_the_same_whole_address_in_the_corresponding_field() {
    let raw = "To: billing@example.com";
    for to in [
        vec![],
        vec![Some("billing+tag@example.com")],
        vec![Some("bill.ing@example.com")],
    ] {
        assert!(matches!(
            read(raw, None, &to, &[Some(CHOSEN)]).recipient,
            Fact::Absent
        ));
    }
    for raw in [
        "To: billing+tag@example.com",
        "To: bill.ing@example.com",
        "To: billing@example.com <ada@example.com>",
    ] {
        assert!(matches!(
            read(raw, None, &[Some(CHOSEN)], &[]).recipient,
            Fact::Absent
        ));
    }
    let got = facts(Some(raw), None, None, &[Some(CHOSEN.into())], &[], None);
    assert!(matches!(got.recipient, Fact::Unavailable));
    let got = facts(
        Some("To: *@example.com"),
        None,
        None,
        &[Some("*@example.com".into())],
        &[],
        Some("*@example.com"),
    );
    assert!(matches!(got.recipient, Fact::Unavailable));
}

#[test]
fn bad_entries_refuse_the_whole_field_but_not_the_other_field() {
    let bad_headers = [
        "To: billing@example.com\ntO: ada@example.com",
        "To: billing@example.com, team: ada@example.com;",
        "To: billing@example.com, , ada@example.com",
        "To: billing@example.com,",
        "To: billing@example.com, not-an-address",
        "To: billing@example.com, \"ada@example.com",
        "To: billing@example.com, (Ada <ada@example.com>",
        "To: billing@example.com, Ada\u{85} <ada@example.com>",
        "To: billing@example.com, Ada\u{7f} <ada@example.com>",
    ];
    for raw in bad_headers {
        assert!(matches!(
            read(raw, None, &[Some(CHOSEN)], &[]).recipient,
            Fact::Unavailable
        ));
        let with_cc = format!("{raw}\nCc: billing@example.com");
        assert!(matches!(
            read(&with_cc, None, &[Some(CHOSEN)], &[Some(CHOSEN)]).recipient,
            Fact::Value(())
        ));
    }

    let raw = "To: billing@example.com\nCc: billing@example.com";
    for bad in [None, Some(""), Some(" \t"), Some("a\u{7f}@example.com")] {
        let to = [Some(CHOSEN), bad];
        assert!(matches!(
            read(raw, None, &to, &[]).recipient,
            Fact::Unavailable
        ));
        assert!(matches!(
            read(raw, None, &to, &[Some(CHOSEN)]).recipient,
            Fact::Value(())
        ));
        assert!(matches!(
            read(raw, None, &[Some(CHOSEN)], &to).recipient,
            Fact::Value(())
        ));
    }
}

#[test]
fn only_structural_commas_separate_mailboxes() {
    for other in [
        "\"Lovelace, Ada\" <ada@example.com>",
        "\"Lovelace, \\\"Ada\\\"\" <ada@example.com>",
        "Ada (Lovelace, (Ada, decoy@example.com)) <ada@example.com>",
        "=?utf-8?Q?Lovelace,_Ada?= <ada@example.com>",
    ] {
        let raw = format!("To: {other}, billing@example.com");
        assert!(matches!(
            read(&raw, None, &[Some(OTHER), Some(CHOSEN)], &[]).recipient,
            Fact::Value(())
        ));
    }
}

#[test]
fn limits_apply_to_the_field_and_to_each_entry() {
    let proof = |value: &str| read(&format!("To: {value}"), None, &[Some(CHOSEN)], &[]).recipient;
    let word = "=?utf-8?Q?Ada?= <ada@example.com>,";
    let encoding_limit = format!("{}{CHOSEN}", word.repeat(MAX_FIELD_WORDS));
    assert!(matches!(proof(&encoding_limit), Fact::Value(())));
    assert!(matches!(
        proof(&format!("{word}{encoding_limit}")),
        Fact::Unavailable
    ));

    let suffix = " <ada@example.com>";
    let entry = format!(
        "{}é{suffix}",
        "a".repeat(2048 - suffix.len() - 'é'.len_utf8())
    );
    assert!(matches!(
        proof(&format!("{entry},{CHOSEN}")),
        Fact::Value(())
    ));
    assert!(matches!(
        proof(&format!("a{entry},{CHOSEN}")),
        Fact::Unavailable
    ));

    let long_word = format!(
        "=?utf-8?Q?billing@example.com,{}?= <ada@example.com>",
        "a".repeat(2048)
    );
    assert!(matches!(
        proof(&format!("{long_word},{CHOSEN}")),
        Fact::Unavailable
    ));

    let field = short_field();
    assert!(matches!(proof(&field), Fact::Value(())));
    assert!(matches!(proof(&format!("{field} ")), Fact::Unavailable));
}

fn short_field() -> String {
    let entry = ",a@b";
    let space = MAX_FIELD_BYTES - CHOSEN.len();
    format!(
        "{CHOSEN}{}{}",
        entry.repeat(space / entry.len()),
        " ".repeat(space % entry.len())
    )
}

fn expensive_entry(address: &str) -> String {
    format!("{}{} <{address}>", "=?".repeat(10), "?=x".repeat(669))
}

#[test]
fn decoding_budget_is_cumulative_even_after_a_match_and_for_distinct_entries() {
    let first = expensive_entry(OTHER);
    let second = expensive_entry("eve@example.com");
    let within_budget = format!("To: {CHOSEN},{first}");
    assert!(matches!(
        read(&within_budget, None, &[Some(CHOSEN)], &[]).recipient,
        Fact::Value(())
    ));

    let exhausted = format!("{within_budget},{second}");
    assert!(matches!(
        read(&exhausted, None, &[Some(CHOSEN)], &[]).recipient,
        Fact::Unavailable
    ));
    let with_cc = format!("{exhausted}\nCc: =?utf-8?Q?Billing?= <{CHOSEN}>");
    assert!(matches!(
        read(&with_cc, None, &[Some(CHOSEN)], &[Some(CHOSEN)]).recipient,
        Fact::Value(())
    ));
}

#[test]
fn near_limit_recipient_fields_settle_in_under_one_second() {
    // Closely spaced apparent encoded-word boundaries exercise the bounded
    // look-ahead inside each entry. The final address forces a full scan when
    // the parser accepts the preceding entries.
    let entry = format!("{},", expensive_entry(OTHER));
    assert!((2000..=2049).contains(&entry.len()));
    let hostile = format!(
        "{}{CHOSEN}",
        entry.repeat((MAX_FIELD_BYTES - CHOSEN.len()) / entry.len())
    );
    assert!(hostile.len() > MAX_FIELD_BYTES - 2048);

    for (name, field, expected) in [
        ("long", hostile, Fact::Unavailable),
        ("short", short_field(), Fact::Value(())),
    ] {
        let raw = format!("To: {field}");
        let start = Instant::now();
        let got = read(&raw, None, &[Some(CHOSEN)], &[]);
        let elapsed = start.elapsed();
        assert!(got.recipient == expected, "wrong proof for {name} entries");
        eprintln!("{name} recipient entries: {elapsed:?}");
        assert!(
            elapsed < Duration::from_secs(1),
            "{name} recipient entries took {elapsed:?}"
        );
    }
}
