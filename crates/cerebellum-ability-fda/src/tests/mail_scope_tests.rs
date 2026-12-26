use super::*;
use std::collections::BTreeSet;

mod shared_writer_020 {
    use super::*;
    include!("../../tests/vectors/mail-scope-0.2.0/check_bound.rs");
}

const INBOX: &str = "imap://A1-B2/Inbox";
const JUNK: &str = "imap://a1-b2/Junk";
const SUBFOLDER: &str = "imap://a1-b2/Junk/Old";
const NEW: &str = "imap://a1-b2/New";

fn mail_fixture() -> (Fixture, Connection) {
    let fixture = Fixture::new();
    let db = fixture.database(MAIL_DB, Token::Mail);
    db.execute_batch(
        "INSERT INTO mailboxes VALUES (1, 'imap://A1-B2/Inbox'), (2, 'imap://a1-b2/Junk'),
            (3, 'imap://a1-b2/Junk/Old'), (4, 'local:///Inbox'), (5, 'imap://local/Other');
         INSERT INTO messages VALUES (1, 1, 2000, NULL, NULL, 0, 0, 0),
            (2, 2, 2000, NULL, NULL, 0, 0, 0), (3, 3, 2000, NULL, NULL, 0, 0, 0);",
    )
    .unwrap();
    (fixture, db)
}

fn mailbox_ids(reply: Value) -> BTreeSet<String> {
    reply["value"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn shared_writer_020_exact_match_refuses_an_account_before_reading_messages() {
    let (fixture, _) = mail_fixture();
    let mut store = fixture.store();
    let deadline = Instant::now() + Duration::from_secs(5);
    let prior = |store: &mut FdaStore, id| {
        let scope = validate_scope(Token::Mail, &json!({"mailbox":[id]})).unwrap();
        store.read(Token::Mail, deadline, |_, reader| {
            shared_writer_020::check_bound(reader, &scope)?;
            Ok(())
        })
    };
    assert!(prior(&mut store, INBOX).is_ok());
    assert!(matches!(
        prior(&mut store, "account:a1-b2"),
        Err(ErrorCode::AbilityScopeStale)
    ));
}

#[test]
fn account_picks_follow_current_mailboxes_but_not_junk_or_relocated_messages() {
    let (fixture, db) = mail_fixture();
    let mut helper = fixture.start();
    let account = json!({"mailbox":["account:a1-b2"]});
    let exact = json!({"mailbox":[INBOX, JUNK]});
    let list = "mailboxes.list";
    let get = "messages.get";
    assert_eq!(
        mailbox_ids(helper.call(Token::Mail, list, json!({}), account.clone())),
        BTreeSet::from([INBOX.into()])
    );
    assert_eq!(
        mailbox_ids(helper.call(Token::Mail, list, json!({}), exact.clone())),
        BTreeSet::from([INBOX.into(), JUNK.into()])
    );
    assert_eq!(
        mailbox_ids(helper.call(
            Token::Mail,
            list,
            json!({}),
            json!({"mailbox":["account:local"]})
        )),
        BTreeSet::from(["local:///Inbox".into()])
    );
    assert_eq!(
        helper.call(Token::Mail, get, json!({"id":"1"}), account.clone())["value"]["item"]
            ["mailbox"],
        INBOX
    );
    for (id, mailbox) in [("2", JUNK), ("3", SUBFOLDER)] {
        let denied = helper.call(Token::Mail, get, json!({"id":id}), account.clone());
        assert_eq!(
            denied,
            json!({"type":"error", "code":"ability_item_not_found"})
        );
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.list",
                json!({"mailbox":mailbox}),
                account.clone()
            ),
            failure()
        );
    }
    db.execute_batch(
        "INSERT INTO mailboxes VALUES (6, 'imap://a1-b2/New');
        INSERT INTO mailboxes VALUES (7, 'account:a1-b2');
        INSERT INTO messages VALUES (4, 6, 2000, NULL, NULL, 0, 0, 0);
        INSERT INTO messages VALUES (5, 7, 2000, NULL, NULL, 0, 0, 0);
        UPDATE messages SET mailbox = 2 WHERE ROWID = 1;",
    )
    .unwrap();
    assert_eq!(
        mailbox_ids(helper.call(Token::Mail, list, json!({}), account.clone())),
        BTreeSet::from([INBOX.into(), NEW.into()])
    );
    assert_eq!(
        mailbox_ids(helper.call(Token::Mail, list, json!({}), exact)),
        BTreeSet::from([INBOX.into(), JUNK.into()])
    );
    assert_eq!(
        helper.call(
            Token::Mail,
            "messages.list",
            json!({"mailbox":NEW}),
            account.clone()
        )["value"]["items"][0]["id"],
        "4"
    );
    assert_eq!(
        helper.call(Token::Mail, get, json!({"id":"1"}), account.clone()),
        json!({"type":"error", "code":"ability_item_not_found"})
    );
    assert_eq!(
        helper.call(Token::Mail, get, json!({"id":"5"}), account.clone()),
        json!({"type":"error", "code":"ability_item_not_found"})
    );
    assert_eq!(
        helper.call(
            Token::Mail,
            get,
            json!({"id":"1"}),
            json!({"mailbox":["account:a1-b2",JUNK]})
        )["value"]["item"]["mailbox"],
        JUNK
    );
    db.execute_batch("DELETE FROM mailboxes WHERE ROWID IN (1, 2, 3, 6);")
        .unwrap();
    assert_eq!(helper.call(Token::Mail, list, json!({}), account), stale());
    helper.close();
}

#[test]
fn five_hundred_exact_mailboxes_and_a_larger_account_page_without_losing_rows() {
    let fixture = Fixture::new();
    let db = fixture.database(MAIL_DB, Token::Mail);
    db.execute_batch(
        "WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<520)
        INSERT INTO mailboxes SELECT n, printf('imap://large/Box%03d', n) FROM seq;",
    )
    .unwrap();
    let mut helper = fixture.start();
    for (scope, count) in [
        (
            json!({"mailbox":(1..=500).map(|i| format!("imap://large/Box{i:03}")).collect::<Vec<_>>()}),
            500,
        ),
        (json!({"mailbox":["account:large"]}), 520),
    ] {
        let mut args = json!({"limit":200});
        let mut listed = BTreeSet::new();
        for expected_page in [200, 200, count - 400] {
            let reply = helper.call(Token::Mail, "mailboxes.list", args.clone(), scope.clone());
            let next = reply["value"]["next_cursor"].clone();
            let ids = mailbox_ids(reply);
            assert_eq!(ids.len(), expected_page);
            assert!(listed.is_disjoint(&ids));
            listed.extend(ids);
            if expected_page == 200 {
                assert!(next.is_string());
                args["cursor"] = next;
            } else {
                assert!(next.is_null());
            }
        }
        assert_eq!(
            listed,
            (1..=count)
                .map(|i| format!("imap://large/Box{i:03}"))
                .collect()
        );
    }
    helper.close();
}
