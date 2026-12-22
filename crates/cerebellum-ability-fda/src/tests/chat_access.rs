//! Which chats and messages picked addresses open, against synthetic stores
//! whose chat guids have the shape Messages writes: `;-;` for a one-to-one chat
//! and `;+;` for a group.

use super::*;

const ADA: &str = "h:+15551234567";
const BOB: &str = "h:bob@example.com";
const ONE_TO_ONE: &str = "iMessage;-;+15551234567";
const GROUP: &str = "iMessage;+;chat100";

/// One message row: (guid, seconds, from_me, handle, text, type).
type Row<'a> = (&'a str, i64, bool, Option<i64>, &'a str, Option<i64>);

/// A store with Ada as handle 1 and Bob as handle 2, and one chat whose only
/// remaining member is Ada.
fn chat_with(guid: &str, rows: &[Row<'_>]) -> (Fixture, Connection) {
    let fx = Fixture::new();
    let db = fx.database(CHAT_DB, Token::Messages);
    db.execute_batch(
        "INSERT INTO handle VALUES (1, '+15551234567'), (2, 'bob@example.com');
         INSERT INTO chat_handle_join VALUES (1, 1);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO chat VALUES (1, ?1, 'Title for Bob', 'f', 'iMessage')",
        [guid],
    )
    .unwrap();
    for (index, (guid, seconds, from_me, handle, text, kind)) in rows.iter().enumerate() {
        let rowid = i64::try_from(index).unwrap() + 1;
        db.execute(
            "INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text,
                associated_message_type) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                rowid,
                guid,
                seconds * 1_000_000_000,
                from_me,
                handle,
                text,
                kind
            ],
        )
        .unwrap();
        db.execute("INSERT INTO chat_message_join VALUES (1, ?1)", [rowid])
            .unwrap();
    }
    (fx, db)
}

fn list(helper: &mut Session, picks: &[&str]) -> Value {
    host_result(
        helper,
        Token::Messages,
        "conversations.list",
        json!({}),
        json!({"conversation":picks}),
    )["items"]
        .clone()
}

fn messages(helper: &mut Session, conversation: &str, picks: &[&str]) -> Value {
    helper.call(
        Token::Messages,
        "messages.list",
        json!({"conversation":conversation}),
        json!({"conversation":picks}),
    )
}

fn message_ids(reply: &Value) -> Vec<&str> {
    reply["value"]["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{reply}"))
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect()
}

#[test]
fn a_group_stays_closed_after_an_unpicked_member_left() {
    let rows: [Row<'_>; 3] = [
        ("from-bob", 1, false, Some(2), "bob secret", Some(0)),
        ("mine", 2, true, None, "to both", Some(0)),
        ("from-ada", 3, false, Some(1), "hello", Some(0)),
    ];
    // `any` is the service newer macOS versions write. A guid of another shape
    // says nothing about the chat, so it is treated as a group.
    for guid in [GROUP, "any;+;chat100", "SMS;+;chat100", "chat100"] {
        let (fx, _db) = chat_with(guid, &rows);
        let mut helper = fx.start();
        assert_eq!(list(&mut helper, &[ADA]), json!([]), "{guid}");
        assert_eq!(
            messages(&mut helper, guid, &[ADA]),
            json!({"type":"error","code":"ability_item_not_found"}),
            "{guid}"
        );
        // Both senders picked, or every chat, opens it.
        for picks in [&[ADA, BOB][..], &["all"][..]] {
            assert_eq!(
                message_ids(&messages(&mut helper, guid, picks)),
                ["from-ada", "mine", "from-bob"],
                "{guid} {picks:?}"
            );
        }
        helper.close();
    }
}

#[test]
fn a_group_event_or_message_without_a_known_sender_does_not_close_the_group() {
    let (fx, db) = chat_with(
        GROUP,
        &[
            ("event", 1, false, Some(0), "", Some(0)),
            ("unknown", 2, false, None, "who", Some(0)),
            ("from-ada", 3, false, Some(1), "hello", Some(0)),
        ],
    );
    let mut helper = fx.start();
    assert_eq!(
        message_ids(&messages(&mut helper, GROUP, &[ADA])),
        ["from-ada"]
    );
    // The group closes as soon as an unpicked sender's message is there.
    db.execute_batch(
        "INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text,
             associated_message_type) VALUES (9, 'late', 9000000000, 0, 2, 'bob', 0);
         INSERT INTO chat_message_join VALUES (1, 9);",
    )
    .unwrap();
    assert_eq!(list(&mut helper, &[ADA]), json!([]));
    helper.close();
}

/// Adds a membership record to the chat: (from_me, actor, action, about).
fn membership(db: &Connection, rowid: i64, record: (bool, Option<i64>, i64, Option<i64>)) {
    let (from_me, actor, action, about) = record;
    db.execute_batch("ALTER TABLE message ADD COLUMN group_action_type;")
        .ok();
    db.execute(
        "INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, associated_message_type,
            item_type, group_action_type, other_handle)
            VALUES (?1, 'record-' || ?1, 0, ?2, ?3, 0, 1, ?4, ?5)",
        rusqlite::params![rowid, from_me, actor, action, about],
    )
    .unwrap();
    db.execute("INSERT INTO chat_message_join VALUES (1, ?1)", [rowid])
        .unwrap();
}

#[test]
fn a_group_closes_when_an_unpicked_person_who_never_wrote_was_added_or_removed() {
    let rows: [Row<'_>; 2] = [
        ("mine", 1, true, None, "to both", Some(0)),
        ("from-ada", 2, false, Some(1), "hello", Some(0)),
    ];
    // Added or removed, by the person or by Ada, and an action not known.
    for (from_me, actor, action) in [
        (true, None, 1),
        (false, Some(1), 1),
        (true, Some(0), 0),
        (false, Some(1), 0),
        (true, None, 9),
    ] {
        let (fx, db) = chat_with(GROUP, &rows);
        let mut helper = fx.start();
        assert_eq!(
            list(&mut helper, &[ADA]).as_array().unwrap().len(),
            1,
            "the group opens before the record"
        );
        membership(&db, 9, (from_me, actor, action, Some(2)));
        let case = format!("from_me {from_me}, actor {actor:?}, action {action}");
        assert_eq!(list(&mut helper, &[ADA]), json!([]), "{case}");
        assert_eq!(
            messages(&mut helper, GROUP, &[ADA]),
            json!({"type":"error","code":"ability_item_not_found"}),
            "{case}"
        );
        for picks in [&[ADA, BOB][..], &["all"][..]] {
            let reply = messages(&mut helper, GROUP, picks);
            assert!(
                message_ids(&reply).starts_with(&["from-ada", "mine"]),
                "{case}: {reply}"
            );
        }
        helper.close();
    }
}

#[test]
fn a_membership_record_about_a_picked_or_unknown_person_keeps_the_group_open() {
    let (fx, db) = chat_with(GROUP, &[("from-ada", 1, false, Some(1), "hello", Some(0))]);
    membership(&db, 7, (true, None, 1, Some(1)));
    membership(&db, 8, (true, None, 1, None));
    membership(&db, 9, (true, None, 0, Some(0)));
    let mut helper = fx.start();
    let reply = messages(&mut helper, GROUP, &[ADA]);
    assert_eq!(message_ids(&reply)[0], "from-ada");
    // `other_handle` means something else in other kinds of row.
    db.execute_batch("UPDATE message SET item_type = 4, other_handle = 2 WHERE ROWID = 9")
        .unwrap();
    assert_eq!(list(&mut helper, &[ADA]).as_array().unwrap().len(), 1);
    helper.close();
}

/// Without the columns that hold membership records, a removed person could go
/// unnoticed, so nothing in such a store is read.
#[test]
fn a_store_without_membership_columns_is_not_read() {
    for column in ["item_type", "other_handle"] {
        let (fx, db) = chat_with(GROUP, &[("from-ada", 1, false, Some(1), "hello", Some(0))]);
        db.execute_batch(&format!("ALTER TABLE message DROP COLUMN {column}"))
            .unwrap();
        let mut helper = fx.start();
        assert_eq!(
            helper.status(&[Token::Messages]),
            status(&[(Token::Messages, "format_unrecognized")]),
            "{column}"
        );
        for picks in [ADA, "all"] {
            assert_eq!(
                messages(&mut helper, GROUP, &[picks]),
                failure(),
                "{column}"
            );
        }
        helper.close();
    }
}

/// People named both as senders and in records count once towards the limit.
#[test]
fn the_limit_on_people_in_one_chat_counts_each_person_once() {
    let (fx, db) = chat_with(GROUP, &[]);
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 3 UNION ALL SELECT i + 1 FROM n WHERE i < 1002)
         INSERT INTO handle SELECT i, '+15551234567' FROM n;
         INSERT INTO message (ROWID, guid, date, is_from_me, handle_id, text,
             associated_message_type, item_type)
             SELECT ROWID, 'm' || ROWID, ROWID * 1000000000, 0, ROWID, 'hello', 0, 0
             FROM handle WHERE ROWID > 2;
         INSERT INTO message (ROWID, guid, date, is_from_me, associated_message_type,
             item_type, other_handle)
             SELECT ROWID + 5000, 'r' || ROWID, 0, 1, 0, 1, ROWID FROM handle WHERE ROWID > 2;
         INSERT INTO chat_message_join SELECT 1, ROWID FROM message;",
    )
    .unwrap();
    let mut helper = fx.start();
    assert_eq!(
        message_ids(&messages(&mut helper, GROUP, &[ADA])).len(),
        100
    );
    db.execute_batch("UPDATE message SET other_handle = 1 WHERE ROWID = 5003")
        .unwrap();
    assert_eq!(messages(&mut helper, GROUP, &[ADA]), failure());
    helper.close();
}

#[test]
fn a_one_to_one_chat_hides_an_unpicked_second_address_and_stays_open() {
    let (fx, _db) = chat_with(
        ONE_TO_ONE,
        &[
            ("from-ada", 1, false, Some(1), "hello", Some(0)),
            ("second-address", 2, false, Some(2), "other", Some(0)),
        ],
    );
    let mut helper = fx.start();
    assert_eq!(
        message_ids(&messages(&mut helper, ONE_TO_ONE, &[ADA])),
        ["from-ada"]
    );
    assert_eq!(
        list(&mut helper, &[ADA])[0]["last_message_ms"],
        978307201000_i64
    );
    helper.close();
}

#[test]
fn a_reaction_never_repeats_a_hidden_message() {
    let quoted = "Loved \u{201c}bob secret\u{201d}";
    let mut rows: Vec<Row<'_>> = vec![
        ("plain", 1, false, Some(1), "hello", Some(0)),
        ("untyped", 2, false, Some(1), "older row", None),
        ("app-2", 3, false, Some(1), "app", Some(2)),
        ("app-3", 4, true, None, "app", Some(3)),
    ];
    // Reactions added (2000 to 2007) and removed (3000 to 3007), stickers,
    // and numbers not known to be anything.
    let kinds = (2000..=2007)
        .chain(3000..=3007)
        .chain([1000, 1, 4, 4000, -1]);
    let hidden: Vec<_> = kinds.map(|kind| (kind, format!("type-{kind}"))).collect();
    for (index, (kind, guid)) in hidden.iter().enumerate() {
        let from_me = index % 2 == 0;
        let handle = (!from_me).then_some(1);
        rows.push((guid, 10, from_me, handle, quoted, Some(*kind)));
    }
    for guid in [ONE_TO_ONE, GROUP] {
        let (fx, _db) = chat_with(guid, &rows);
        let mut helper = fx.start();
        let reply = messages(&mut helper, guid, &[ADA]);
        assert_eq!(
            message_ids(&reply),
            ["app-3", "app-2", "untyped", "plain"],
            "{guid}"
        );
        assert!(!reply.to_string().contains("bob secret"), "{reply}");
        // A hidden reaction does not date the chat either.
        assert_eq!(
            list(&mut helper, &[ADA])[0]["last_message_ms"],
            978307204000_i64
        );
        // "All chats" shows reactions as before.
        assert_eq!(
            message_ids(&messages(&mut helper, guid, &["all"])).len(),
            rows.len()
        );
        helper.close();
    }
}

#[test]
fn pages_without_reactions_have_no_gap_repeat_or_early_end() {
    // Runs of reactions longer than a page, at the start, between the messages
    // and at the end, some sharing a message's time.
    let mut rows: Vec<Row<'_>> = Vec::new();
    let reactions: Vec<_> = (0..12).map(|n| format!("r{n:02}")).collect();
    for (n, guid) in reactions.iter().enumerate() {
        let seconds = [50, 50, 50, 50, 30, 30, 30, 30, 5, 5, 5, 5][n];
        rows.push((
            guid,
            seconds,
            true,
            None,
            "Liked \u{201c}x\u{201d}",
            Some(2001),
        ));
    }
    for (guid, seconds) in [("m5", 50), ("m4", 40), ("m3", 30), ("m2", 20), ("m1", 10)] {
        rows.push((guid, seconds, false, Some(1), "text", Some(0)));
    }
    let (fx, _db) = chat_with(ONE_TO_ONE, &rows);
    let mut helper = fx.start();
    let scope = json!({"conversation":[ADA]});
    for (limit, pages) in [
        (
            1,
            vec![vec!["m5"], vec!["m4"], vec!["m3"], vec!["m2"], vec!["m1"]],
        ),
        (2, vec![vec!["m5", "m4"], vec!["m3", "m2"], vec!["m1"]]),
        (5, vec![vec!["m5", "m4", "m3", "m2", "m1"]]),
    ] {
        assert_eq!(
            list_pages(
                &mut helper,
                Token::Messages,
                json!({"conversation":ONE_TO_ONE,"limit":limit}),
                &scope
            ),
            pages,
            "limit {limit}"
        );
    }
    helper.close();
}

#[test]
fn a_saved_address_is_listed_with_its_contact_name_after_its_chat_is_gone() {
    let (fx, _db) = chat_with(ONE_TO_ONE, &[]);
    fx.contacts(CONTACTS_ROOT_DB)
        .execute_batch(
            "INSERT INTO ZABCDRECORD VALUES (1, 'Old Friend', NULL, NULL);
             INSERT INTO ZABCDEMAILADDRESS VALUES (1, 'old@example.com');",
        )
        .unwrap();
    let mut helper = fx.start();
    let request = json!({"method":"choices","token":Token::Messages,"key":"conversation",
        "saved":["h:old@example.com", "h:gone@example.com", "h:boss@example.com\u{200b}"]});
    assert_eq!(
        helper.request(request)["value"]["choices"],
        json!([
            {"id":"all","label":"All chats"},
            {"id":"h:+15551234567","label":"+15551234567"},
            {"id":"h:gone@example.com","label":"gone@example.com"},
            {"id":"h:old@example.com","label":"Old Friend","detail":"old@example.com"},
        ])
    );
    helper.close();
}
