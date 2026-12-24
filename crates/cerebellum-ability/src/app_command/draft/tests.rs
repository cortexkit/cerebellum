use serde_json::{json, Value};

use crate::{
    app_command::{
        check_body, decode, AppCommand, CommandArgs, DraftReason, DraftReason::*, MailDraft,
    },
    label::is_invisible,
    package::review_manifest,
};

const COMMAND: AppCommand = AppCommand::MailCreateDraft;
const VALID: &str = r#"{"to":["test@example.com"],"subject":"s","body":"b"}"#;
const PRIVATE: &str = "draft-no-echo-f711";

fn accepted(raw: impl AsRef<[u8]>) -> MailDraft {
    let CommandArgs::MailCreateDraft(draft) = decode(COMMAND, raw.as_ref()).unwrap() else {
        panic!("the draft command selected a different decoder");
    };
    draft
}

fn assert_refusal(command: AppCommand, raw: &[u8], field: &str, reason: DraftReason) {
    let error = decode(command, raw).err().expect("expected draft refusal");
    for text in [&error.field, &error.to_string(), &format!("{error:?}")] {
        assert!(!text.contains(PRIVATE));
        assert!(!text.chars().any(char::is_control));
    }
    assert_eq!((error.field.as_str(), error.reason), (field, reason));
}

fn refused(raw: impl AsRef<[u8]>, field: &str, reason: DraftReason) {
    assert_refusal(COMMAND, raw.as_ref(), field, reason);
}

fn request(to: Vec<Value>, subject: &str, body: &str) -> String {
    json!({"to": to, "subject": subject, "body": body}).to_string()
}

fn one(address: &str) -> String {
    request(vec![json!(address)], "s", "b")
}

#[test]
fn preserves_exact_decoded_strings_and_recipient_order() {
    let draft = accepted(
        r#"{"body":" \t café\n ","to":["First+tag@EXAMPle.com","first+tag@example.com"],"subject":" e\u0301 "}"#,
    );
    assert_eq!(
        draft.to(),
        ["First+tag@EXAMPle.com", "first+tag@example.com"]
    );
    assert_eq!(draft.subject(), " e\u{0301} ");
    assert_eq!(draft.body(), " \t café\n ");
}

#[test]
fn caps_raw_bytes_even_when_the_document_has_a_duplicate() {
    // Whitespace changes the encoded size without changing the decoded fields.
    const LIMIT: usize = 512 * 1024;
    let sized = |text: &str, len| format!("{}{}", text, " ".repeat(len - text.len()));
    accepted(sized(VALID, LIMIT));
    refused(sized(VALID, LIMIT + 1), "", TooLarge);

    let duplicate = r#"{"to":["test@example.com"],"subject":"s","body":"b","body":"b"}"#;
    refused(sized(duplicate, LIMIT), "", DuplicateMember);
    refused(sized(duplicate, LIMIT + 1), "", TooLarge);
}

#[test]
fn scans_original_bytes_and_never_echoes_decoded_keys_or_bad_json() {
    accepted(r#"{"t\u006f":["test@example.com"],"subject":"s","body":"b"}"#);
    refused(
        r#"{"to":["test@example.com"],"t\u006f":["test@example.com"],"subject":"s","body":"b"}"#,
        "",
        DuplicateMember,
    );
    refused(
        r#"{"to":["test@example.com"],"subject":"s","body":"b","draft-no-echo-f711\u0001":0,"\u0064raft-no-echo-f711\u0001":1}"#,
        "",
        DuplicateMember,
    );
    refused(
        r#"{"to":[{"draft-no-echo-f711\u0001":0,"draft-no-echo-f711\u0001":1}],"subject":"s","body":"b"}"#,
        "",
        DuplicateMember,
    );
    refused(
        r#"{"to":["test@example.com"],"subject":"s","body":"b","draft-no-echo-f711\u0001":0}"#,
        "",
        MemberUnknown,
    );
    refused(format!("{VALID}{PRIVATE}"), "", NotJson);
    refused(b"\xff", "", NotJson);
    refused(VALID.trim_end_matches('}'), "", NotJson);
    refused(
        VALID.replace(r#""subject":"s""#, r#""subject":-0.1"#),
        "/subject",
        WrongType,
    );
}

#[test]
fn checks_structure_in_a_fixed_order_before_values() {
    accepted(VALID);
    refused("[]", "", WrongType);
    refused(
        VALID.replacen(r#""to""#, r#""draft-no-echo-f711\u0001""#, 1),
        "",
        MemberUnknown,
    );

    let good: Value = serde_json::from_str(VALID).unwrap();
    for key in ["to", "subject", "body"] {
        let mut missing = good.clone();
        missing.as_object_mut().unwrap().remove(key);
        refused(missing.to_string(), "", MemberMissing);
        missing["from"] = json!("sender@example.com");
        refused(missing.to_string(), "", MemberMissing);
    }
    for (key, pointer) in [("to", "/to"), ("subject", "/subject"), ("body", "/body")] {
        let mut wrong_type = good.clone();
        wrong_type[key] = Value::Null;
        refused(wrong_type.to_string(), pointer, WrongType);
    }
    refused(
        r#"{"to":["bad",1],"subject":"s","body":"b"}"#,
        "/to/1",
        WrongType,
    );
    refused(r#"{"to":[],"subject":1,"body":"b"}"#, "/subject", WrongType);
    refused(
        r#"{"to":[null,1],"subject":1,"body":1}"#,
        "/to/0",
        WrongType,
    );
    refused(
        r#"{"to":["test@example.com"],"subject":1,"body":1}"#,
        "/subject",
        WrongType,
    );
    refused(r#"{"to":null,"subject":1,"body":1}"#, "/to", WrongType);
    refused(r#"{"to":null,"subject":1}"#, "", MemberMissing);
    refused(r#"{"to":[],"subject":"s","body":1}"#, "/body", WrongType);
    refused(
        r#"{"to":[],"subject":"s","body":1,"from":1}"#,
        "/body",
        WrongType,
    );
    refused(
        r#"{"to":["test@example.com"],"subject":"s","body":"","from":"bad"}"#,
        "/body",
        LengthOutOfRange,
    );
}

#[test]
fn checks_recipient_count_after_all_types() {
    let mut to: Vec<_> = (0..50)
        .map(|i| json!(format!("test{i}@example.com")))
        .collect();
    assert_eq!(accepted(request(to.clone(), "s", "b")).to().len(), 50);
    to.push(json!("test50@example.com"));
    refused(request(to.clone(), "s", "b"), "/to", CountOutOfRange);
    to[0] = Value::Null;
    refused(request(to, "s", "b"), "/to/0", WrongType);
    refused(request(vec![], "s", "b"), "/to", CountOutOfRange);
}

#[test]
fn only_conservative_ascii_addr_specs_are_accepted() {
    let address = "A1_b+c-d.E9@sub-domain.example.com";
    assert_eq!(accepted(one(address)).to(), [address]);
    for bad in [
        "",
        "test",
        "@example.com",
        "test@",
        "test@@example.com",
        ".test@example.com",
        "test.@example.com",
        "t..est@example.com",
        "test@example",
        "test@.example.com",
        "test@example..com",
        "test@example.com.",
        "test@-example.com",
        "test@example-.com",
        "test@ex_ample.com",
        "tést@example.com",
        "test@éxample.com",
        " test@example.com",
        "test@example.com ",
        "\"test\"@example.com",
        "test%name@example.com",
        "Example <test@example.com>",
        "test@example.com,other@example.com",
        "test@example.com\r\nBcc: other@example.com",
        PRIVATE,
    ] {
        refused(one(bad), "/to/0", AddressInvalid);
    }
}

#[test]
fn address_byte_limits_are_inclusive() {
    let local = "a".repeat(64);
    accepted(one(&format!("{local}@example.com")));
    refused(
        one(&format!("{local}a@example.com")),
        "/to/0",
        AddressInvalid,
    );

    let label = "a".repeat(63);
    accepted(one(&format!("test@{label}.example.com")));
    refused(
        one(&format!("test@{label}a.example.com")),
        "/to/0",
        AddressInvalid,
    );

    let limit = format!("{local}@{label}.{label}.{}", "b".repeat(61));
    assert_eq!(limit.len(), 254);
    accepted(one(&limit));
    refused(one(&format!("{limit}b")), "/to/0", AddressInvalid);
}

#[test]
fn recipient_uniqueness_uses_only_domain_case_folding_and_reports_the_later_index() {
    let mut to = vec![
        json!("First@EXAMPLE.com"),
        json!("first@example.com"),
        json!("other@example.com"),
    ];
    accepted(request(to.clone(), "s", "b"));
    to[2] = json!("First@example.COM");
    refused(request(to.clone(), "s", "b"), "/to/2", NotUnique);
    to[1] = json!("bad");
    refused(request(to, "s", "b"), "/to/1", AddressInvalid);
    refused(
        request(
            vec![
                json!("First@example.com"),
                json!("First@example.com"),
                json!("bad"),
            ],
            "s",
            "b",
        ),
        "/to/1",
        NotUnique,
    );
}

fn text_request(subject: &str, body: &str) -> String {
    request(vec![json!("test@example.com")], subject, body)
}

#[test]
fn subject_scalar_and_body_byte_limits_precede_control_checks() {
    let subject = "é".repeat(200);
    let body = "é".repeat(32_768);
    let draft = accepted(text_request(&subject, &body));
    assert_eq!(draft.subject(), subject);
    assert_eq!(draft.body(), body);
    for too_long in [format!("{subject}é"), format!("{subject}\t")] {
        refused(text_request(&too_long, &body), "/subject", LengthOutOfRange);
    }
    for too_long in [format!("{body}b"), format!("{body}\r")] {
        refused(text_request(&subject, &too_long), "/body", LengthOutOfRange);
    }
    refused(text_request("", &body), "/subject", LengthOutOfRange);
    refused(text_request(&subject, ""), "/body", LengthOutOfRange);
    refused(text_request("\t", ""), "/subject", TextControl);
}

#[test]
fn accepts_joined_text_but_not_joiners_or_unicode_whitespace_alone() {
    for text in ["👩\u{200d}💻", "می\u{200c}روم"] {
        let draft = accepted(text_request(text, text));
        assert_eq!(draft.subject(), text);
        assert_eq!(draft.body(), text);
    }
    for blank in [
        "\u{200c}",
        "\u{200d}",
        "\u{3000}\u{a0}",
        "\u{3000}\u{200d}",
        "\u{2800}\u{3164}",
        "\u{fe0f}",
    ] {
        refused(text_request(blank, "b"), "/subject", Blank);
        refused(text_request("s", blank), "/body", Blank);
    }
    assert_eq!(accepted(text_request("s", "\t b\n")).body(), "\t b\n");
    refused(text_request("s", "\t\n"), "/body", Blank);
    refused(text_request("\t", "b"), "/subject", TextControl);
}

#[test]
fn rejects_control_and_bidi_characters_without_echoing_text() {
    accepted(text_request(PRIVATE, PRIVATE));
    for c in [
        '\0', '\r', '\u{007f}', '\u{00ad}', '\u{feff}', '\u{061c}', '\u{200e}', '\u{200f}',
        '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}',
        '\u{2068}', '\u{2069}',
    ] {
        let text = format!("{PRIVATE}{c}");
        refused(text_request(&text, "b"), "/subject", TextControl);
        refused(text_request("s", &text), "/body", TextControl);
    }
    for c in ['\n', '\t', '\u{2028}', '\u{2029}'] {
        let text = format!("{PRIVATE}{c}");
        refused(text_request(&text, "b"), "/subject", TextControl);
        assert_eq!(accepted(text_request("s", &text)).body(), text);
    }
}

#[test]
fn ordinary_greetings_and_composed_emoji_are_accepted() {
    for text in [
        // Japanese, Persian, Hindi, Sinhala and Urdu.
        "こんにちは。お世話になっております。\u{3000}山田です。",
        "سلام، امیدوارم خوب باشید. من می\u{200c}آیم و کتاب\u{200c}ها را می\u{200c}آورم.",
        "नमस्ते, आप कैसे हैं? दुःख की बात है, पर र\u{94d}\u{200d}या और क\u{94d}\u{200c}ष भी लिखते हैं।",
        "ශ\u{dca}\u{200d}රී ලංකාව",
        "السلام علیکم، آپ کیسے ہیں؟",
        "שלום, מה שלומך?",
        "안녕하세요",
        // Families, a couple, jobs, skin tones, flags, keycaps, and signs that
        // are a text or an emoji.
        "👨\u{200d}👩\u{200d}👧\u{200d}👦 👩\u{200d}❤\u{fe0f}\u{200d}💋\u{200d}👨",
        "👩🏽\u{200d}💻 🕵\u{fe0f}\u{200d}♂\u{fe0f} 🏋🏿\u{200d}♀\u{fe0f}",
        "👍🏻👍🏿 👋🏾",
        "🇩🇪🇯🇵 🏳\u{fe0f}\u{200d}🌈 🏴\u{200d}☠\u{fe0f}",
        "1\u{fe0f}\u{20e3} #\u{fe0f}\u{20e3} *\u{fe0f}\u{20e3} 2\u{20e3}",
        "❤\u{fe0f} ❤\u{fe0e} ©\u{fe0f} ㊗\u{fe0f} ☺\u{fe0f}!",
    ] {
        let draft = accepted(text_request(text, text));
        assert_eq!((draft.subject(), draft.body()), (text, text));
    }
}

#[test]
fn text_that_the_person_cannot_see_is_refused() {
    let hidden = |text: &str| {
        refused(text_request(text, "b"), "/subject", TextControl);
        refused(text_request("s", text), "/body", TextControl);
    };
    for c in ('\0'..=char::MAX).filter(|c| is_invisible(*c)) {
        // Behind a letter, a space, an emoji's own selector and by itself.
        for before in ["Thanks!", "x", " ", "❤\u{fe0f}", "日"] {
            hidden(&format!("Thanks{before}{c}"));
            hidden(&format!("Thanks{before}{c}more"));
        }
    }
    for text in [
        // A second selector, a joiner without its second half, two joiners.
        "❤\u{fe0f}\u{fe0e}",
        "👩\u{200d}",
        "👩\u{200d} 💻",
        "👩\u{200d}\u{200d}💻",
        "👩\u{200c}💻",
        "👩\u{e0100}",
        "می\u{200c}\u{200c}روم",
        "می\u{200c} روم",
        "a\u{200d}b",
        "1\u{fe0f}",
        "1\u{fe0f}2",
        // The parts of a flag that aren't a flag.
        "🏴\u{e0067}\u{e007f}",
    ] {
        hidden(text);
    }
}

#[test]
fn text_far_below_the_rest_is_refused() {
    let below = |gap: &str| text_request("s", &format!("Thanks!{gap}and more"));
    for gap in [
        "\n".repeat(6),
        "\n \t".repeat(5) + "\n",
        "\n\u{3000}\u{a0}\n\n \n\n\n".into(),
        "\u{2028}\u{2029}\n".repeat(2),
    ] {
        accepted(below(&gap));
        refused(below(&format!("{gap}\n")), "/body", TextControl);
    }
    // Any number of them, as long as something stands in between.
    accepted(below(&"\n\n\n.\n\n\n".repeat(50)));
    // The same within one line, whatever kind of space it is.
    for space in [" ", "\u{a0}", "\u{3000}"] {
        accepted(below(&space.repeat(200)));
        refused(below(&space.repeat(201)), "/body", TextControl);
        accepted(below(&format!("{}.", space.repeat(150)).repeat(10)));
    }
    refused(
        text_request("s", &format!("{}Hi", "\n".repeat(6))),
        "/body",
        TextControl,
    );
}

#[test]
fn package_operation_schema_does_not_select_the_command_decoder() {
    let manifest = br#"{
        "format":"ck-ability/1",
        "name":"@acme/ability-drafts",
        "version":"1.0.0",
        "title":"Drafts",
        "operations":[{"name":"draft.compose","title":"Draft","summary":"Prepares a draft.","acts":true,
            "input":{"type":"object","properties":{"subject":{"type":"string"},"body":{"type":"string"}},
                "required":["subject","body"],"additionalProperties":false},
            "output":{"type":"object","properties":{},"required":[],"additionalProperties":false}}],
        "reach":{"apps":[],"sites":[],"stores":[],"app_commands":[
            {"platform":"macos","app":"com.apple.mail","command":"create_draft","operation":"draft.compose","outside":true}
        ]},
        "platforms":["macos"]
    }"#;
    let reviewed = review_manifest(manifest).unwrap();
    let [binding] = reviewed.commands() else {
        panic!("expected one checked command");
    };
    assert_eq!(binding.operation(), "draft.compose");
    assert_eq!(binding.command(), COMMAND);
    // The operation's schema requires only these two strings, but the host also requires `to`.
    assert_refusal(
        binding.command(),
        br#"{"subject":"s","body":"b"}"#,
        "",
        MemberMissing,
    );
    assert!(decode(binding.command(), VALID.as_bytes()).is_ok());
}

#[test]
fn pins_draft_reason_spellings() {
    for (reason, word) in [
        (TooLarge, "too_large"),
        (NotJson, "not_json"),
        (DuplicateMember, "duplicate_member"),
        (MemberUnknown, "member_unknown"),
        (MemberMissing, "member_missing"),
        (WrongType, "wrong_type"),
        (CountOutOfRange, "count_out_of_range"),
        (AddressInvalid, "address_invalid"),
        (FromInvalid, "from_invalid"),
        (NotUnique, "not_unique"),
        (LengthOutOfRange, "length_out_of_range"),
        (TextControl, "text_control"),
        (Blank, "blank"),
    ] {
        assert_eq!(reason.as_str(), word);
    }
}

#[test]
fn an_email_put_together_here_follows_the_rules_of_a_decoded_one() {
    let new = |from, to: &[&str], subject, body| MailDraft::new(from, to, subject, body);
    let ada = "ada@example.com";
    let draft = new(Some(ada), &["bob@example.com"], "Re: s", "b\n").unwrap();
    assert_eq!(draft.from(), Some(ada));
    assert_eq!(draft.to(), ["bob@example.com"]);
    assert_eq!((draft.subject(), draft.body()), ("Re: s", "b\n"));

    let long = "x".repeat(201);
    for (from, to, subject, body, field, reason) in [
        (
            ada,
            "o'brien@example.com",
            "s",
            "b",
            "/to/0",
            AddressInvalid,
        ),
        (
            ada,
            "\"a b\"@example.com",
            "s",
            "b",
            "/to/0",
            AddressInvalid,
        ),
        (ada, ada, long.as_str(), "b", "/subject", LengthOutOfRange),
        (ada, ada, "s\nBcc: x", "b", "/subject", TextControl),
        (ada, ada, "s", " \n", "/body", Blank),
        (ada, ada, "s", "b\0", "/body", TextControl),
        ("Ada <ada@example.com>", ada, "s", "b", "/from", FromInvalid),
    ] {
        let error = new(Some(from), &[to], subject, body).err().unwrap();
        assert_eq!((error.field.as_str(), error.reason), (field, reason));
    }
    assert_eq!(check_body("Line\n\tand another"), Ok(()));
    assert_eq!(check_body(""), Err(LengthOutOfRange));
}
