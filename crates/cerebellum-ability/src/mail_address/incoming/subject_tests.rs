use std::time::{Duration, Instant};

use super::{facts, Fact, MAX_FIELD_BYTES, MAX_FIELD_WORDS};

fn subject(block: Option<&str>, shown: Option<&str>) -> Fact<String> {
    facts(block, None, shown, &[], &[], None).subject
}

fn agrees(block: &str, shown: &str) {
    assert!(matches!(subject(Some(block), Some(shown)), Fact::Value(value) if value == shown));
}

#[test]
fn missing_is_not_empty_and_a_refused_block_is_not_absent() {
    let other = "X-Extra: value\n\tSubject: in a continuation\n\nSubject: in a body";
    assert!(matches!(subject(Some(other), None), Fact::Absent));
    agrees("Subject:", "");
    agrees("Subject: \t \t\r\nX-Extra: value", "");
    for (block, shown) in [
        (Some(other), Some("")),
        (Some("Subject:"), None),
        (Some("Subject: settled"), None),
        (Some("Subject: settled"), Some("")),
        (None, None),
        (None, Some("settled")),
        (Some(""), None),
        (Some("broken\nSubject: settled"), Some("settled")),
    ] {
        assert!(matches!(subject(block, shown), Fact::Unavailable));
    }
}

#[test]
fn encoded_words_decode_and_only_the_space_between_them_disappears() {
    agrees(
        "X-Extra: value\r\nsUbJeCt :\t Ticket =?UTF-8?q?caf=C3=A9?=\r\n\t =?utf-8?B?5pel5pys6Kqe?=  now\r\n",
        "Ticket café日本語  now",
    );
    agrees("Subject: =?us-ascii?Q?two_words=3F?=", "two words?");
    agrees("Subject: =?iso-8859-1?Q?caf=E9?=", "café");
    agrees("Subject: =?utf-8?q?A=09B?=", "A\tB");
    agrees("Subject: Café =?utf-8?B?w6k=?= end", "Café é end");
    agrees("Subject: cost = 2", "cost = 2");
}

#[test]
fn only_whitespace_containing_a_fold_can_vary() {
    for wire in ["A\r\n  B", "A\n\tB", "A \t\n \n\tB"] {
        let block = format!("Subject: {wire}\nX-Extra: other");
        for shown in ["A B", "A\tB", "A    \t B"] {
            agrees(&block, shown);
        }
        for shown in ["AB", "A\nB", "A\u{a0}B"] {
            assert!(matches!(
                subject(Some(&block), Some(shown)),
                Fact::Unavailable
            ));
        }
    }
    agrees("Subject: A  B\t", "A  B\t");
    agrees("Subject: A\n =?utf-8?Q?=09?=\n B", "A \t B");
    for (block, shown) in [
        ("Subject: A  B", "A B"),
        ("Subject: A\tB", "A B"),
        ("Subject: A \n\tB  C", "A B C"),
        ("Subject: A\n =?utf-8?Q?=09?=\n B", "A   B"),
        ("Subject: A ", "A"),
    ] {
        assert!(matches!(
            subject(Some(block), Some(shown)),
            Fact::Unavailable
        ));
    }
}

#[test]
fn malformed_words_replacements_and_disagreement_are_unavailable() {
    for (wire, shown) in [
        ("A\nsubject: A", "A"),
        ("A", "B"),
        ("A\u{fffd}", "A\u{fffd}"),
        ("=?utf-8?Q?=EF=BF=BD?=", "\u{fffd}"),
        ("=?utf-8?Q?=FF?=", "\u{fffd}"),
        ("=?utf-8?Q?=C3?= =?utf-8?Q?=A9?=", "é"),
        ("=?us-ascii?Q?=C3=A9?=", "é"),
        ("=?utf-8?Q?text=G0?=", "text=G0"),
        ("=?utf-8?Q?text?", "text"),
        ("=?utf-8?Q?two words?=", "two words"),
        ("=?utf-8?B?A===?=", ""),
        ("=?utf-8?X?text?=", "text"),
        ("=?made-up?Q?text?=", "text"),
        ("=?utf-8?Q??=", ""),
        ("A\u{7f}", "A\u{7f}"),
        ("A\u{85}", "A\u{85}"),
        ("=?utf-8?Q?A=0AB?=", "A B"),
        ("A\0", "A\0"),
    ] {
        let block = format!("Subject: {wire}");
        assert!(matches!(
            subject(Some(&block), Some(shown)),
            Fact::Unavailable
        ));
    }
}

#[test]
fn field_limits_are_inclusive_and_the_value_is_not_cut() {
    let word = "=?utf-8?B?eA==?=";
    let encoded = word.repeat(MAX_FIELD_WORDS);
    let literal = "y".repeat(MAX_FIELD_BYTES - encoded.len());
    let shown = format!("{}{literal}", "x".repeat(MAX_FIELD_WORDS));
    agrees(&format!("Subject:\t {encoded}{literal}"), &shown);
    let too_large = format!("Subject: {encoded}{literal}y");
    let too_many = format!("Subject: {encoded}{word}");
    assert!(matches!(
        subject(Some(&too_large), Some(&format!("{shown}y"))),
        Fact::Unavailable
    ));
    assert!(matches!(
        subject(Some(&too_many), Some(&"x".repeat(MAX_FIELD_WORDS + 1))),
        Fact::Unavailable
    ));
}

#[test]
fn bad_subject_does_not_invalidate_other_fields() {
    let shown = "ada@example.com";
    let selected = "billing@example.com";
    let got = facts(
        Some("From: ada@example.com\nTo: billing@example.com\nSubject: =?utf-8?Q?broken"),
        Some(shown),
        Some("broken"),
        &[Some(selected.into())],
        &[],
        Some(selected),
    );
    assert!(matches!(got.sender, Fact::Value(address) if address == shown));
    assert!(matches!(got.recipient, Fact::Value(())));
    assert!(matches!(got.subject, Fact::Unavailable));
}

#[test]
fn hostile_subject_settles_in_under_one_second() {
    let value = format!("{}{}", "=?".repeat(MAX_FIELD_WORDS), "?=x".repeat(42_000));
    assert!(value.len() <= MAX_FIELD_BYTES);
    assert_eq!(value.matches("=?").count(), MAX_FIELD_WORDS);
    let block = format!("Subject: {value}");
    assert!(crate::mime::raw_headers(&block).is_ok());

    let start = Instant::now();
    let got = subject(Some(&block), Some("different"));
    let elapsed = start.elapsed();
    assert!(matches!(got, Fact::Unavailable));
    eprintln!("hostile Subject: {elapsed:?}");
    assert!(elapsed < Duration::from_secs(1), "Subject took {elapsed:?}");
}
