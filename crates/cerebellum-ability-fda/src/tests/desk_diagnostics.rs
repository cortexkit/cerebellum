//! The desk-only diagnostics against synthetic stores: each step at which the
//! mail body reader stops, and each reason a conversation's messages have no
//! text. Every reply must hold only fixed names and integers.

use super::*;

const STORE: &str = "55555555-A000-4000-B000-000000000001";
const STORE_2: &str = "55555555-A000-4000-B000-000000000002";
const INBOX: &str = "imap://account-A/Inbox";

/// An NSAttributedString typedstream whose text is `hello`.
const HELLO: &[u8] = b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+\x05hello\x86\x84\x02iI\x01\x05\x92\x84\x84\x84\x0cNSDictionary\x00\x94\x84\x01i\x00\x86\x86";

/// The same archive with five spaces as its text.
fn blank_archive() -> Vec<u8> {
    archive_with(b"\x05hello", b"\x05     ")
}

/// `HELLO` with the first occurrence of `from` replaced by `to`.
fn archive_with(from: &[u8], to: &[u8]) -> Vec<u8> {
    let at = HELLO.windows(from.len()).position(|w| w == from).unwrap();
    [&HELLO[..at], to, &HELLO[at + from.len()..]].concat()
}

/// The desk reply's per-step undecodable counts, keyed by step name.
fn undecodable_counts(reply: &Value) -> BTreeMap<String, u64> {
    reply
        .as_object()
        .unwrap()
        .iter()
        .filter_map(|(key, count)| {
            Some((
                key.strip_prefix("undecodable_")?.to_owned(),
                count.as_u64()?,
            ))
        })
        .filter(|(_, count)| *count > 0)
        .collect()
}

const STEP_KEYS: [&str; 13] = [
    "state",
    "step",
    "account_dir",
    "stores",
    "other_entries",
    "alternate",
    "frame",
    "versions",
    "highest_version",
    "mailbox_dir_elsewhere",
    "decode_step",
    "charset",
    "transfer",
];

fn steps(helper: &mut Session, mailbox: &str, id: &str) -> Value {
    let reply = helper.call(
        Token::Mail,
        "desk.mail_body_steps",
        json!({"id":id}),
        json!({"mailbox":[mailbox]}),
    );
    assert_eq!(reply["type"], "result", "{id}: {reply}");
    let value = reply["value"].clone();
    let fields = value.as_object().unwrap();
    assert_eq!(fields.len(), STEP_KEYS.len(), "{value}");
    for key in STEP_KEYS {
        let field = &fields[key];
        assert!(
            field.is_u64()
                || field.as_str().is_some_and(|name| name
                    .bytes()
                    .all(|b| { b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' })),
            "{key}: {field}"
        );
    }
    let printed = value.to_string();
    for private in ["account-", "Inbox", "fixture", STORE] {
        assert!(!printed.contains(private), "{printed}");
    }
    value
}

fn emlx_raw(file: &Path, content: &[u8]) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, content).unwrap();
}

/// A message nested in `depth` multipart containers.
fn nested(depth: usize) -> String {
    let mut message = "Content-Type: text/plain\r\n\r\ninner".to_owned();
    for level in 0..depth {
        message = format!(
            "Content-Type: multipart/mixed; boundary=b{level}\r\n\r\n--b{level}\r\n{message}\r\n--b{level}--\r\n"
        );
    }
    message
}

#[test]
fn mail_body_steps_name_where_each_body_read_stopped() {
    let fx = Fixture::new();
    fx.database(MAIL_DB, Token::Mail)
        .execute_batch(
            "INSERT INTO mailboxes VALUES (1, 'imap://account-A/Inbox'),
                (2, 'imap://account-A/Missing'), (3, 'imap://account-Z/Inbox'),
                (4, 'imap://account-A/Linked'), (5, 'imap://account-A/Empty'),
                (6, 'imap://account-A/Many'), (7, 'imap://account-A/%2E%2E');
             INSERT INTO messages SELECT value, 1, 0, NULL, NULL, 0, 0, 0 FROM json_each(
                '[1,2,3,4,5,6,7,8,9,10,11,13,14,15,23,24,25,26,3005,12001]');
             INSERT INTO messages VALUES (16, 1, 0, NULL, NULL, 0, 0, 1),
                (17, 2, 0, NULL, NULL, 0, 0, 0), (18, 3, 0, NULL, NULL, 0, 0, 0),
                (19, 4, 0, NULL, NULL, 0, 0, 0), (20, 5, 0, NULL, NULL, 0, 0, 0),
                (21, 6, 0, NULL, NULL, 0, 0, 0), (22, 7, 0, NULL, NULL, 0, 0, 0);",
        )
        .unwrap();
    let mail = fx.home.join("Library/Mail");
    let root = mail.join("V10");
    fs::create_dir_all(mail.join("V9/account-A/Missing.mbox")).unwrap();
    fs::create_dir_all(mail.join("V200-beta")).unwrap();
    let inbox = root.join("account-A/Inbox.mbox");
    let data = inbox.join(STORE).join("Data");
    fs::create_dir_all(&data).unwrap();
    fs::write(inbox.join("Info.plist"), "<plist/>").unwrap();
    let plain = |text: &str| format!("Content-Type: text/plain\r\n\r\n{text}");
    write_emlx(&data.join("Messages/1.emlx"), &plain("fixture body"));
    write_emlx(
        &data.join("Messages/2.emlx"),
        "Content-Type: text/html\r\n\r\n<p>fixture body</p>",
    );
    write_emlx(
        &data.join("Messages/3.emlx"),
        "Content-Type: text/plain; charset=x-fixture-unknown\r\n\r\nfixture body",
    );
    write_emlx(
        &data.join("Messages/25.emlx"),
        "Content-Type: text/html; charset=x-fixture-unknown\r\n\r\n<p>fixture body</p>",
    );
    write_emlx(
        &data.join("Messages/26.emlx"),
        "Content-Type: image/png\r\n\r\nfixture body",
    );
    write_emlx(
        &data.join("Messages/5.partial.emlx"),
        &plain("fixture body"),
    );
    write_emlx(
        &data.join("1/2/Messages/12001.emlx"),
        &plain("fixture body"),
    );
    write_emlx(&data.join("Messages/3005.emlx"), &plain("fixture body"));
    write_emlx(&data.join("Messages/16.emlx"), &plain("fixture body"));
    symlink(data.join("Messages/1.emlx"), data.join("Messages/6.emlx")).unwrap();
    for store in [STORE, STORE_2] {
        write_emlx(
            &inbox.join(store).join("Data/Messages/7.emlx"),
            &plain("fixture body"),
        );
        write_emlx(
            &inbox.join(store).join("Data/Messages/23.partial.emlx"),
            &plain("fixture body"),
        );
    }
    emlx_raw(&data.join("Messages/8.emlx"), b"33554433\nfixture body");
    emlx_raw(&data.join("Messages/9.emlx"), b"fixture\nbody");
    let padded = plain("fixture body");
    emlx_raw(
        &data.join("Messages/10.emlx"),
        format!("{}   \n{padded}", padded.len()).as_bytes(),
    );
    emlx_raw(
        &data.join("Messages/24.emlx"),
        format!("{}\t\n{padded}", padded.len()).as_bytes(),
    );
    emlx_raw(&data.join("Messages/11.emlx"), b"999\nfixture body");
    write_emlx(
        &data.join("Messages/13.emlx"),
        "Content-Type: multipart/mixed\r\n\r\nfixture body",
    );
    write_emlx(
        &data.join("Messages/14.emlx"),
        &nested(cerebellum_ability::mime::MAX_MIME_DEPTH + 2),
    );
    let parts = "--b\r\n\r\nx\r\n".repeat(cerebellum_ability::mime::MAX_MIME_PARTS + 1);
    write_emlx(
        &data.join("Messages/15.emlx"),
        &format!("Content-Type: multipart/mixed; boundary=b\r\n\r\n{parts}--b--\r\n"),
    );
    symlink(&inbox, root.join("account-A/Linked.mbox")).unwrap();
    let empty = root.join("account-A/Empty.mbox");
    write_emlx(&empty.join("Messages/20.emlx"), &plain("fixture body"));
    fs::write(empty.join("Info.plist"), "<plist/>").unwrap();
    let many = root.join("account-A/Many.mbox");
    for store in 0..=128 {
        fs::create_dir_all(many.join(format!("55555555-A000-4000-B000-{store:012}"))).unwrap();
    }

    let mut helper = fx.start();
    let not_checked = "not_checked";
    // (mailbox, id, state, step, alternate, frame)
    let cases = [
        (INBOX, "1", "ok", "ok", not_checked, not_checked),
        (INBOX, "2", "html", "html", not_checked, not_checked),
        (
            INBOX,
            "25",
            "undecodable",
            "html_undecodable",
            not_checked,
            not_checked,
        ),
        (INBOX, "26", "no_text", "no_text", not_checked, not_checked),
        (
            INBOX,
            "3",
            "undecodable",
            "plain_undecodable",
            not_checked,
            not_checked,
        ),
        (
            INBOX,
            "4",
            "not_downloaded",
            "file_absent",
            "none",
            not_checked,
        ),
        // Only the partial file exists, so the reader reads it.
        (INBOX, "5", "ok", "ok", not_checked, not_checked),
        (
            INBOX,
            "23",
            "undecodable",
            "multiple_partial",
            not_checked,
            not_checked,
        ),
        (
            INBOX,
            "12001",
            "not_downloaded",
            "file_absent",
            "unreversed",
            not_checked,
        ),
        (
            INBOX,
            "3005",
            "not_downloaded",
            "file_absent",
            "flat",
            not_checked,
        ),
        (
            INBOX,
            "6",
            "undecodable",
            "open_failed",
            not_checked,
            not_checked,
        ),
        (
            INBOX,
            "7",
            "undecodable",
            "multiple_full",
            not_checked,
            not_checked,
        ),
        (
            INBOX,
            "8",
            "undecodable",
            "too_large",
            not_checked,
            not_checked,
        ),
        (
            INBOX,
            "9",
            "undecodable",
            "frame_failed",
            not_checked,
            "no_digits",
        ),
        // Trailing spaces on the length line are accepted; a tab is not.
        (INBOX, "10", "ok", "ok", not_checked, not_checked),
        (
            INBOX,
            "24",
            "undecodable",
            "frame_failed",
            not_checked,
            "other",
        ),
        (
            INBOX,
            "11",
            "undecodable",
            "frame_failed",
            not_checked,
            "length_exceeds_file",
        ),
        (
            INBOX,
            "13",
            "undecodable",
            "mime_malformed",
            not_checked,
            not_checked,
        ),
        (
            INBOX,
            "14",
            "undecodable",
            "mime_too_deep",
            not_checked,
            not_checked,
        ),
        (
            INBOX,
            "15",
            "undecodable",
            "mime_too_many_parts",
            not_checked,
            not_checked,
        ),
    ];
    for (mailbox, id, state, step, alternate, frame) in cases {
        let value = steps(&mut helper, mailbox, id);
        // Rows 3 and 25 declare a charset the reader does not know; the
        // reply names neither the label nor any text.
        let (decode_step, charset, transfer) = match id {
            "3" | "25" => ("charset_unknown", "other", "absent"),
            _ => (not_checked, not_checked, not_checked),
        };
        let expected = json!({"state":state, "step":step, "account_dir":1, "stores":2,
            "other_entries":1, "alternate":alternate, "frame":frame, "versions":2,
            "highest_version":10, "mailbox_dir_elsewhere":0, "decode_step":decode_step,
            "charset":charset, "transfer":transfer});
        assert_eq!(value, expected, "{id}");
        // The diagnostic names the state messages.get reports for the same row.
        let got = helper.call(
            Token::Mail,
            "messages.get",
            json!({"id":id}),
            json!({"mailbox":[mailbox]}),
        );
        assert_eq!(got["value"]["item"]["body_state"], state, "{id}");
    }

    // (mailbox, id, state, step, account_dir, stores, other_entries, alternate, elsewhere)
    let elsewhere = [
        (
            "imap://account-A/Missing",
            "17",
            "not_downloaded",
            "mailbox_dir_missing",
            1,
            0,
            0,
            "none",
            1,
        ),
        (
            "imap://account-Z/Inbox",
            "18",
            "not_downloaded",
            "mailbox_dir_missing",
            0,
            0,
            0,
            "none",
            0,
        ),
        (
            "imap://account-A/Linked",
            "19",
            "undecodable",
            "mailbox_dir_failed",
            1,
            0,
            0,
            not_checked,
            0,
        ),
        (
            "imap://account-A/Empty",
            "20",
            "not_downloaded",
            "no_store_dir",
            1,
            0,
            2,
            "no_store",
            0,
        ),
        (
            "imap://account-A/Many",
            "21",
            "undecodable",
            "too_many_stores",
            1,
            129,
            0,
            not_checked,
            0,
        ),
        (
            "imap://account-A/%2E%2E",
            "22",
            "undecodable",
            "bad_location",
            0,
            0,
            0,
            not_checked,
            0,
        ),
    ];
    for (mailbox, id, state, step, account, stores, others, alternate, elsewhere) in elsewhere {
        let value = steps(&mut helper, mailbox, id);
        let expected = json!({"state":state, "step":step, "account_dir":account,
            "stores":stores, "other_entries":others, "alternate":alternate,
            "frame":not_checked, "versions":2, "highest_version":10,
            "mailbox_dir_elsewhere":elsewhere, "decode_step":not_checked,
            "charset":not_checked, "transfer":not_checked});
        assert_eq!(value, expected, "{id}");
        let got = helper.call(
            Token::Mail,
            "messages.get",
            json!({"id":id}),
            json!({"mailbox":[mailbox]}),
        );
        assert_eq!(got["value"]["item"]["body_state"], state, "{id}");
    }

    let not_found = json!({"type":"error","code":"ability_item_not_found"});
    let inbox_scope = json!({"mailbox":[INBOX]});
    for id in ["16", "17", "99", "01"] {
        assert_eq!(
            helper.call(
                Token::Mail,
                "desk.mail_body_steps",
                json!({"id":id}),
                inbox_scope.clone()
            ),
            not_found,
            "{id}"
        );
    }
    for (token, args, scope) in [
        (Token::Mail, json!({}), inbox_scope.clone()),
        (
            Token::Mail,
            json!({"id":"1", "extra":true}),
            inbox_scope.clone(),
        ),
        (Token::Mail, json!({"id":1}), inbox_scope.clone()),
        (
            Token::Mail,
            json!({"id":"1"}),
            json!({"mailbox":[INBOX, "imap://account-A/Empty"]}),
        ),
        (
            Token::Messages,
            json!({"id":"1"}),
            json!({"conversation":["fixture"]}),
        ),
    ] {
        assert_eq!(
            helper.call(token, "desk.mail_body_steps", args, scope),
            failure()
        );
    }
    helper.close();
}

#[test]
fn frame_shapes_name_the_length_line_without_its_digits() {
    for (head, size, shape) in [
        (b"12\n".as_slice(), 15, "digits_lf"),
        (b"12\r\n", 16, "digits_crlf"),
        (b"12  \n", 17, "digits_padded"),
        (b"12 \r\n", 17, "digits_padded"),
        (b"12  \n", 10, "length_exceeds_file"),
        (b"12\t\n", 16, "other"),
        (b"12\r \n", 17, "other"),
        (b" 12\n", 16, "leading_space"),
        (b"x\n", 10, "no_digits"),
        (b"1234567890", 10, "no_line_end"),
        (b"12x\n", 16, "other"),
        (b"0\n", 2, "zero_length"),
        (b"12\n", 14, "length_exceeds_file"),
        (b"99999999999999999999\n", 30, "length_overflow"),
    ] {
        assert_eq!(crate::desk::frame_shape(head, size), shape);
    }
}

#[test]
fn conversation_text_counts_name_why_each_message_has_no_text() {
    let fx = Fixture::new();
    let chat = fx.database(CHAT_DB, Token::Messages);
    chat.execute_batch(
        "ALTER TABLE message ADD COLUMN date_retracted INTEGER;
         ALTER TABLE message ADD COLUMN cache_has_attachments INTEGER;
         CREATE TABLE chat_recoverable_message_join (chat_id, message_id, delete_date);
         INSERT INTO chat VALUES (1, 'fixture', NULL, 'fallback', 'SMS'),
             (2, 'fixture-empty', NULL, 'fallback', 'SMS'),
             (3, 'fixture-unreadable', NULL, 'fallback', 'SMS');
         INSERT INTO chat_recoverable_message_join VALUES (1, 50, 0), (2, 51, 0), (2, 52, 0);",
    )
    .unwrap();
    let blank = blank_archive();
    // (ROWID, text, attributedBody, [associated, retracted, item, attachments])
    type Row<'a> = (i64, Option<&'a str>, Option<&'a [u8]>, [i64; 4]);
    let rows: [Row<'_>; 12] = [
        (1, Some("fixture text"), None, [0; 4]),
        (2, None, Some(HELLO), [0; 4]),
        (3, Some(""), Some(HELLO), [0; 4]),
        (4, None, Some(b"\x00".as_slice()), [0; 4]),
        (6, None, None, [2000, 0, 0, 0]),
        (7, None, None, [0, 5, 0, 0]),
        (8, None, None, [0, 0, 1, 0]),
        (9, None, None, [0, 0, 0, 1]),
        (10, None, Some(blank.as_slice()), [0; 4]),
        (11, Some(" "), None, [0; 4]),
        (12, None, None, [0; 4]),
        (13, Some(" "), Some(blank.as_slice()), [0; 4]),
    ];
    for (id, text, body, [associated, retracted, item, attachments]) in rows {
        chat.execute(
            "INSERT INTO message (ROWID, guid, date, is_from_me, text, attributedBody,
                associated_message_type, date_retracted, item_type, cache_has_attachments)
                VALUES (?1, 'guid-' || ?1, ?1 * 1000000000, 0, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![id, text, body, associated, retracted, item, attachments],
        )
        .unwrap();
    }
    // A text column holding a blob, which the reader cannot read as text,
    // in a conversation of its own because it also fails the reader's page.
    chat.execute_batch(
        "INSERT INTO message (ROWID, guid, date, is_from_me, text, associated_message_type,
             date_retracted, item_type, cache_has_attachments)
             VALUES (5, 'guid-5', 5000000000, 0, X'FF', 0, 0, 0, 0);
         INSERT INTO chat_message_join SELECT 1, ROWID FROM message WHERE ROWID <> 5;
         INSERT INTO chat_message_join VALUES (1, 999), (3, 5);",
    )
    .unwrap();
    drop(chat);

    let mut helper = fx.start();
    let counts = |helper: &mut Session, chat: &str| {
        let reply = helper.call(
            Token::Messages,
            "desk.conversation_text_counts",
            json!({"conversation":chat}),
            json!({"conversation":["all"]}),
        );
        assert_eq!(reply["type"], "result", "{reply}");
        assert!(!reply.to_string().contains("fixture"), "{reply}");
        reply["value"].clone()
    };
    let mut one_each = json!({"joined":13, "orphans":1, "recoverable":1, "absent_columns":0,
        "text":1, "body_text":1, "blank_shadows_body":1, "body_undecodable":1,
        "text_unreadable":0, "associated":1, "retracted":1, "event":1, "attachment_only":1,
        "body_empty":1, "text_blank":2, "both_empty":1});
    for step in cerebellum_ability::typedstream::Undecodable::ALL {
        one_each[format!("undecodable_{}", step.name())] = json!(0);
    }
    one_each["undecodable_not_blob"] = json!(0);
    // Row 4's one-byte body has no typedstream header; row 10 decodes to
    // spaces. Rows 3 and 13 have non-NULL text, so the reader never decodes
    // their bodies and they are not counted here.
    one_each["undecodable_header"] = json!(1);
    one_each["decoded_zero_length"] = json!(0);
    one_each["decoded_whitespace_only"] = json!(1);
    one_each["decoded_replacement_only"] = json!(0);
    // Row 10, the one empty body, has none of the columns that may say what
    // it is: this chat.db lacks all of them and the attachment table.
    for name in [
        "subject",
        "balloon_bundle_id",
        "payload_data",
        "message_summary_info",
        "date_edited",
        "expressive_send_style_id",
        "is_audio_message",
        "associated_message_guid",
        "is_empty",
        "attachment_rows",
    ] {
        one_each[format!("empty_{name}")] = json!(0);
    }
    one_each["empty_none"] = json!(1);
    one_each["empty_absent_columns"] = json!(10);
    assert_eq!(counts(&mut helper, "fixture"), one_each);
    let mut none = one_each.clone();
    for (_, count) in none.as_object_mut().unwrap() {
        *count = json!(0);
    }
    none["empty_absent_columns"] = json!(10);
    let mut unreadable = none.clone();
    none["recoverable"] = json!(2);
    assert_eq!(counts(&mut helper, "fixture-empty"), none);
    unreadable["joined"] = json!(1);
    unreadable["text_unreadable"] = json!(1);
    assert_eq!(counts(&mut helper, "fixture-unreadable"), unreadable);

    // The reader's own page agrees: two messages carry non-blank text.
    let page = helper.call(
        Token::Messages,
        "messages.list",
        json!({"conversation":"fixture"}),
        json!({"conversation":["all"]}),
    );
    let texts = page["value"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| {
            item["text"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
        })
        .count();
    assert_eq!(texts, 2);

    for (args, scope) in [
        (json!({}), json!({"conversation":["all"]})),
        (
            json!({"conversation":"fixture", "extra":true}),
            json!({"conversation":["all"]}),
        ),
        // The desk check binds one pick at a time.
        (
            json!({"conversation":"fixture"}),
            json!({"conversation":["h:one", "h:two"]}),
        ),
    ] {
        assert_eq!(
            helper.call(
                Token::Messages,
                "desk.conversation_text_counts",
                args,
                scope
            ),
            failure()
        );
    }
    assert_eq!(
        helper.call(
            Token::Messages,
            "desk.conversation_text_counts",
            json!({"conversation":"missing"}),
            json!({"conversation":["all"]})
        ),
        json!({"type":"error","code":"ability_item_not_found"})
    );
    // A pick from an earlier build names a chat, not an address.
    assert_eq!(
        helper.call(
            Token::Messages,
            "desk.conversation_text_counts",
            json!({"conversation":"fixture"}),
            json!({"conversation":["fixture"]})
        ),
        stale()
    );
    helper.close();
}

#[test]
fn conversation_text_counts_without_newer_columns_report_them_absent() {
    let fx = Fixture::new();
    fx.database(CHAT_DB, Token::Messages)
        .execute_batch(
            "INSERT INTO chat VALUES (1, 'fixture', NULL, 'fallback', 'SMS');
             INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text, attributedBody) VALUES
                 (1, 'guid-1', 1, 0, NULL, NULL, NULL);
             INSERT INTO chat_message_join VALUES (1, 1);",
        )
        .unwrap();
    let mut helper = fx.start();
    let reply = helper.call(
        Token::Messages,
        "desk.conversation_text_counts",
        json!({"conversation":"fixture"}),
        json!({"conversation":["all"]}),
    );
    // `date_retracted` and `cache_has_attachments`; the reader needs the others.
    assert_eq!(reply["value"]["absent_columns"], 2, "{reply}");
    assert_eq!(reply["value"]["recoverable"], Value::Null);
    assert_eq!(reply["value"]["both_empty"], 1);
    assert_eq!(reply["value"]["joined"], 1);
    helper.close();
}

#[test]
fn conversation_text_counts_name_each_decoder_refusal_and_empty_result() {
    let fx = Fixture::new();
    let chat = fx.database(CHAT_DB, Token::Messages);
    chat.execute(
        "INSERT INTO chat VALUES (1, 'fixture', NULL, 'fallback', 'SMS')",
        [],
    )
    .unwrap();
    // An array of integers in the attribute dictionary, which is refused.
    let array = archive_with(b"\x84\x01i\x00\x86\x86", b"\x84\x04[4i]\x00\x86\x86");
    // A one-entry attribute dictionary whose value is an NSData: its length,
    // then a `[4c]` byte array of four raw bytes, which the decoder skips.
    let data = archive_with(
        b"\x84\x01i\x00\x86\x86",
        b"\x84\x01i\x01\x92\x84\x96\x96\x1e__kIMDataDetectedAttributeName\x86\
          \x92\x84\x84\x84\x06NSData\x00\x94\x99\x04\x84\x04[4c]\x86\x00\xff\x84\x86\x86\x86",
    );
    let zero_length = archive_with(b"\x05hello", b"\x00");
    let replacement = archive_with(b"\x05hello", "\x04 \u{FFFC}".as_bytes());
    let blank = blank_archive();
    type Row<'a> = (i64, Option<&'a str>, Option<&'a [u8]>);
    let rows: [Row<'_>; 7] = [
        (2, None, Some(&array)),
        (8, None, Some(&data)),
        (3, None, Some(&HELLO[..HELLO.len() - 1])),
        (4, None, Some(&zero_length)),
        (5, None, Some(&replacement)),
        (6, None, Some(&blank)),
        // Blank text: the reader returns it and never decodes the body.
        (7, Some(" "), Some(&array)),
    ];
    for (id, text, body) in rows {
        chat.execute(
            "INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text, attributedBody)
                VALUES (?1, 'guid-' || ?1, ?1, 0, NULL, ?2, ?3)",
            rusqlite::params![id, text, body],
        )
        .unwrap();
    }
    // A text value where the body blob belongs.
    chat.execute_batch(
        "INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text, attributedBody)
             VALUES (1, 'guid-1', 1, 0, NULL, NULL, 'fixture');
         INSERT INTO chat_message_join SELECT 1, ROWID FROM message;",
    )
    .unwrap();
    drop(chat);

    let mut helper = fx.start();
    let reply = helper.call(
        Token::Messages,
        "desk.conversation_text_counts",
        json!({"conversation":"fixture"}),
        json!({"conversation":["all"]}),
    );
    assert_eq!(reply["type"], "result", "{reply}");
    assert!(!reply.to_string().contains("fixture"), "{reply}");
    let value = &reply["value"];
    assert_eq!(
        undecodable_counts(value),
        BTreeMap::from([
            ("array_type".to_owned(), 1),
            ("not_blob".to_owned(), 1),
            ("truncated".to_owned(), 1),
        ])
    );
    assert_eq!(value["body_undecodable"], 3, "{value}");
    assert_eq!(value["decoded_zero_length"], 1, "{value}");
    assert_eq!(value["decoded_whitespace_only"], 1, "{value}");
    assert_eq!(value["decoded_replacement_only"], 1, "{value}");
    // The zero-length and spaces-only bodies are empty; the placeholder
    // character counts as text, as the reader returns it, and so does the
    // body whose attributes hold a byte array.
    assert_eq!(value["body_empty"], 2, "{value}");
    assert_eq!(value["body_text"], 2, "{value}");
    assert_eq!(value["text_blank"], 1, "{value}");
    helper.close();
}

#[test]
fn conversation_text_counts_say_what_carries_each_empty_body() {
    let fx = Fixture::new();
    let chat = fx.database(CHAT_DB, Token::Messages);
    chat.execute_batch(
        "ALTER TABLE message ADD COLUMN subject TEXT;
         ALTER TABLE message ADD COLUMN balloon_bundle_id TEXT;
         ALTER TABLE message ADD COLUMN payload_data BLOB;
         ALTER TABLE message ADD COLUMN date_edited INTEGER;
         CREATE TABLE message_attachment_join (message_id, attachment_id);
         INSERT INTO chat VALUES (1, 'fixture', NULL, 'fallback', 'SMS');",
    )
    .unwrap();
    let empty = archive_with(b"\x05hello", b"\x00");
    // (ROWID, subject, balloon_bundle_id, payload_data, date_edited)
    type Row<'a> = (i64, Option<&'a str>, Option<&'a str>, Option<&'a [u8]>, i64);
    let rows: [Row<'_>; 6] = [
        (1, Some("fixture subject"), None, None, 0),
        (
            2,
            None,
            Some("fixture.balloon"),
            Some(b"\x01".as_slice()),
            0,
        ),
        (3, None, None, None, 700_000_000),
        (4, Some(" "), None, Some(b"".as_slice()), 0),
        (5, None, None, None, 0),
        (6, None, None, None, 0),
    ];
    for (id, subject, balloon, payload, edited) in rows {
        chat.execute(
            "INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text, attributedBody,
                subject, balloon_bundle_id, payload_data, date_edited)
                VALUES (?1, 'guid-' || ?1, ?1, 0, NULL, NULL, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![id, empty, subject, balloon, payload, edited],
        )
        .unwrap();
    }
    chat.execute_batch(
        "INSERT INTO chat_message_join SELECT 1, ROWID FROM message;
         INSERT INTO message_attachment_join VALUES (5, 1), (99, 2);",
    )
    .unwrap();
    drop(chat);

    let mut helper = fx.start();
    let reply = helper.call(
        Token::Messages,
        "desk.conversation_text_counts",
        json!({"conversation":"fixture"}),
        json!({"conversation":["all"]}),
    );
    assert_eq!(reply["type"], "result", "{reply}");
    assert!(!reply.to_string().contains("fixture"), "{reply}");
    let value = &reply["value"];
    assert_eq!(value["body_empty"], 6, "{value}");
    assert_eq!(value["decoded_zero_length"], 6, "{value}");
    for (name, count) in [
        ("subject", 1),
        ("balloon_bundle_id", 1),
        ("payload_data", 1),
        ("message_summary_info", 0),
        ("date_edited", 1),
        ("expressive_send_style_id", 0),
        ("is_audio_message", 0),
        ("associated_message_guid", 0),
        ("is_empty", 0),
        ("attachment_rows", 1),
        // Row 4's blank subject and empty payload say nothing; row 6 has
        // nothing at all.
        ("none", 2),
        // Five of the nine columns are missing; the attachment table exists.
        ("absent_columns", 5),
    ] {
        assert_eq!(value[format!("empty_{name}")], count, "{name}: {value}");
    }
    helper.close();
}

#[test]
fn a_payload_over_the_value_limit_is_counted_and_a_refused_read_is_named() {
    let fx = Fixture::new();
    let chat = fx.database(CHAT_DB, Token::Messages);
    chat.execute_batch(
        "ALTER TABLE message ADD COLUMN balloon_bundle_id TEXT;
         ALTER TABLE message ADD COLUMN payload_data BLOB;
         INSERT INTO chat VALUES (1, 'fixture', NULL, 'fallback', 'SMS'),
                                 (2, 'fixture-large-body', NULL, 'fallback', 'SMS');",
    )
    .unwrap();
    // A link preview whose payload (here 300 KiB) is larger than the
    // reader's 256 KiB SQLite value limit. The reader's own page never
    // selects the payload, and the diagnostic only asks whether it is set.
    let empty = archive_with(b"\x05hello", b"\x00");
    chat.execute(
        "INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text, attributedBody,
            balloon_bundle_id, payload_data) VALUES (1, 'guid-1', 1, 0, NULL, NULL, ?1,
            'fixture.balloon', zeroblob(300 * 1024))",
        [&empty],
    )
    .unwrap();
    // A body over the same limit, which both the reader and the diagnostic
    // select, so SQLite refuses the read.
    chat.execute_batch(
        "INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text, attributedBody,
            balloon_bundle_id, payload_data) VALUES (2, 'guid-2', 2, 0, NULL, NULL, zeroblob(300 * 1024),
            NULL, NULL);
         INSERT INTO chat_message_join VALUES (1, 1), (2, 2);",
    )
    .unwrap();
    drop(chat);

    let mut helper = fx.start();
    let scope = json!({"conversation":["all"]});
    let page = helper.call(
        Token::Messages,
        "messages.list",
        json!({"conversation":"fixture"}),
        scope.clone(),
    );
    assert_eq!(page["value"]["items"][0]["text_state"], "absent", "{page}");
    let reply = helper.call(
        Token::Messages,
        "desk.conversation_text_counts",
        json!({"conversation":"fixture"}),
        scope,
    );
    assert_eq!(reply["type"], "result", "{reply}");
    let value = &reply["value"];
    assert_eq!(value["body_empty"], 1, "{value}");
    assert_eq!(value["empty_balloon_bundle_id"], 1, "{value}");
    assert_eq!(value["empty_payload_data"], 1, "{value}");

    let reply = helper.call(
        Token::Messages,
        "desk.conversation_text_counts",
        json!({"conversation":"fixture-large-body"}),
        json!({"conversation":["all"]}),
    );
    assert_eq!(
        reply,
        json!({"type":"result", "value":{"unavailable":"too_big"}})
    );
    helper.close();
}

#[test]
fn sqlite_refusals_have_fixed_names() {
    use rusqlite::ffi;
    let name = |code: i32| {
        desk::sql_failure_name(&rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
    };
    let cases = [
        (ffi::SQLITE_BUSY, "busy"),
        (ffi::SQLITE_BUSY_RECOVERY, "busy_recovery"),
        (ffi::SQLITE_BUSY_SNAPSHOT, "busy"),
        (ffi::SQLITE_LOCKED, "locked"),
        (ffi::SQLITE_INTERRUPT, "deadline"),
        (ffi::SQLITE_IOERR_FSTAT, "wal_size"),
        (ffi::SQLITE_IOERR_SHMOPEN, "wal_index"),
        (ffi::SQLITE_IOERR_SHMSIZE, "wal_index"),
        (ffi::SQLITE_IOERR_SHMLOCK, "wal_index"),
        (ffi::SQLITE_IOERR_SHMMAP, "wal_index"),
        (ffi::SQLITE_IOERR_READ, "io_read"),
        (ffi::SQLITE_IOERR_ACCESS, "io_other"),
        (ffi::SQLITE_CANTOPEN, "cantopen"),
        (ffi::SQLITE_PROTOCOL, "protocol"),
        (ffi::SQLITE_TOOBIG, "too_big"),
        (ffi::SQLITE_READONLY_RECOVERY, "read_only"),
        (ffi::SQLITE_CORRUPT, "sqlite_other"),
    ];
    for (code, expected) in cases {
        assert_eq!(name(code), expected, "{code}");
    }
    assert_eq!(
        desk::sql_failure_name(&rusqlite::Error::InvalidQuery),
        "not_sqlite"
    );
    let mut named: Vec<_> = cases.iter().map(|(_, name)| *name).collect();
    named.push("not_sqlite");
    for name in desk::UNAVAILABLE_NAMES {
        assert!(named.contains(&name), "{name}");
    }
    for name in named {
        assert!(desk::UNAVAILABLE_NAMES.contains(&name), "{name}");
    }
}
