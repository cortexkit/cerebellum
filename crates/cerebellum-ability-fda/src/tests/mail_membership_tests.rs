use super::*;

const INBOX: &str = "imap://gmail/Inbox";
const HOME: &str = "imap://gmail/%5BGmail%5D/All%20Mail";
const OTHER: &str = "imap://gmail/AAA";
const SPAM: &str = "imap://gmail/%5BGmail%5D/Spam";

fn assert_gmail_membership(sparse_limit: i64, indexes: bool) {
    let fx = Fixture::new();
    let db = fx.database(MAIL_DB, Token::Mail);
    db.execute_batch(
        "CREATE INDEX recipients_in_order ON recipients(message, type, position);
         CREATE TABLE labels (message_id INTEGER, mailbox_id INTEGER, extra TEXT,
             PRIMARY KEY (message_id, mailbox_id, extra)) WITHOUT ROWID;
         INSERT INTO mailboxes VALUES
             (1, 'imap://gmail/Inbox'), (2, 'imap://gmail/%5BGmail%5D/All%20Mail'),
             (3, 'imap://gmail/%5BGmail%5D/Spam'), (4, 'imap://gmail/AAA'),
             (5, 'imap://other/All Mail'), (6, 'imap://gmail/%54rash/Old');
         INSERT INTO messages VALUES
             (9, 1, 2000, NULL, NULL, 0, 0, 0), (10, 2, 2000, NULL, NULL, 0, 0, 0),
             (11, 2, 5000, NULL, NULL, 0, 0, 1), (12, 3, 5000, NULL, NULL, 0, 0, 0),
             (13, 5, 6000, NULL, NULL, 0, 0, 0), (14, 6, 7000, NULL, NULL, 0, 0, 0),
             (15, 2, -1, NULL, NULL, 0, 0, NULL), (16, 2, 0, NULL, NULL, 0, 0, 0),
             (17, 2, NULL, NULL, NULL, 0, 0, 0), (18, 2, 9223372036854776, NULL, NULL, 0, 0, 0),
             (19, 2, -9223372036854776, NULL, NULL, 0, 0, 0), (20, 2, 8000, NULL, NULL, 0, 0, 0),
             (21, 2, 2000, NULL, NULL, 0, 0, 0), (22, 2, 2000, NULL, NULL, 0, 0, 0),
             (23, 2, 2000, NULL, NULL, 0, 0, 0);
         INSERT INTO labels VALUES (9, 1, 'both'), (10, 1, 'label'), (10, 1, 'duplicate'),
             (10, 4, 'also'), (11, 1, 'deleted'), (12, 1, 'spam'), (13, 1, 'foreign'), (14, 1, 'trash'),
             (15, 1, 'negative'), (16, 1, 'zero'), (17, 1, 'null'), (18, 1, 'overflow'),
             (19, 1, 'underflow'), (21, 1, 'tie'), (22, 1, 'tie'), (23, 1, 'tie');
         INSERT INTO addresses VALUES (1, 'to@example.test', NULL), (2, 'cc@example.test', 'CC');
         INSERT INTO recipients VALUES (10, 2, 1, 1), (10, 1, 0, 0), (10, 2, 2, 0);",
    ).unwrap();
    if indexes {
        db.execute_batch(
            "CREATE INDEX message_home_date ON messages(mailbox, date_received);
            CREATE INDEX label_mailbox ON labels(mailbox_id);",
        )
        .unwrap();
    }
    drop(db);

    for (folder, text) in [
        ("[Gmail].mbox/All Mail.mbox", "home body"),
        ("Inbox.mbox", "wrong body"),
    ] {
        write_emlx(&fx.home.join(format!("Library/Mail/V10/gmail/{folder}/55555555-A000-4000-B000-000000000001/Data/Messages/10.emlx")),
            &format!("Subject: body\r\n\r\n{text}"));
    }
    let mut helper = fx.start_with_anchor_and_limit(fx.home.clone(), Some(sparse_limit));
    let scope = json!({"mailbox":[INBOX]});
    assert_eq!(
        list_pages(
            &mut helper,
            Token::Mail,
            json!({"mailbox":INBOX,"limit":2}),
            &scope
        ),
        [
            vec!["10", "21"],
            vec!["22", "23"],
            vec!["9", "15"],
            vec!["16", "17"],
            vec!["18", "19"]
        ]
    );
    let list = |helper: &mut Session, mailbox, scope, since_ms| {
        host_result(
            helper,
            Token::Mail,
            "messages.list",
            json!({"mailbox":mailbox, "since_ms":since_ms}),
            scope,
        )
    };
    let value = list(&mut helper, INBOX, scope.clone(), 1_999_999);
    let items = value["items"].as_array().unwrap();
    assert_eq!(
        items
            .iter()
            .map(|item| item["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["10", "21", "22", "23", "9"]
    );
    assert!(items.iter().all(|item| item["mailbox"] == INBOX));
    assert_eq!(
        items[0]["to"],
        json!([{"address":"to@example.test","name":null}])
    );
    assert_eq!(
        items[0]["cc"],
        json!([{"address":"cc@example.test","name":"CC"}])
    );
    assert_eq!(
        list(&mut helper, SPAM, json!({"mailbox":[SPAM]}), 0)["items"][0]["id"],
        "12"
    );

    let get = |helper: &mut Session, id, scope| {
        helper.call(Token::Mail, "messages.get", json!({"id":id}), scope)
    };
    for (scope, shown) in [
        (scope.clone(), INBOX),
        (json!({"mailbox":[INBOX,OTHER]}), OTHER),
        (json!({"mailbox":[INBOX,HOME,OTHER]}), HOME),
        (json!({"mailbox":["account:gmail"]}), HOME),
    ] {
        let reply = get(&mut helper, "10", scope);
        assert_eq!(reply["value"]["item"]["mailbox"], shown, "{reply}");
        assert_eq!(reply["value"]["item"]["body"], "home body");
    }
    for id in ["11", "12", "13", "14", "20", "999"] {
        assert_eq!(
            get(&mut helper, id, scope.clone()),
            json!({"type":"error","code":"ability_item_not_found"})
        );
    }
    assert_eq!(
        get(&mut helper, "12", json!({"mailbox":[SPAM]}))["value"]["item"]["mailbox"],
        SPAM
    );
    helper.close();
}

#[test]
fn gmail_paging_reads_labels_first_at_the_sparse_limit() {
    assert_gmail_membership(15, false);
}

#[test]
fn gmail_paging_reads_homes_first_above_the_sparse_limit_even_with_a_label_index() {
    assert_gmail_membership(14, true);
}

#[test]
fn gmail_dense_label_paging_still_works_without_mailbox_indexes() {
    assert_gmail_membership(14, false);
}

#[test]
fn absent_or_incomplete_labels_keep_direct_membership() {
    for schema in [
        "",
        "CREATE TABLE labels (message_id, other); INSERT INTO labels VALUES (2, 1);",
        "CREATE TABLE labels (other, mailbox_id); INSERT INTO labels VALUES (2, 1);",
    ] {
        let fx = Fixture::new();
        let db = fx.database(MAIL_DB, Token::Mail);
        db.execute_batch(
            "INSERT INTO mailboxes VALUES (1, 'imap://gmail/Inbox'), (2, 'imap://gmail/%5BGmail%5D/All%20Mail');
             INSERT INTO messages VALUES (1, 1, 2000, NULL, NULL, 0, 0, 0), (2, 2, 3000, NULL, NULL, 0, 0, 0);",
        ).unwrap();
        db.execute_batch(schema).unwrap();
        drop(db);
        let mut helper = fx.start();
        let scope = json!({"mailbox":[INBOX]});
        assert_eq!(
            list_pages(
                &mut helper,
                Token::Mail,
                json!({"mailbox":INBOX,"limit":1}),
                &scope
            ),
            [vec!["1"]]
        );
        assert_eq!(
            helper.call(
                Token::Mail,
                "messages.get",
                json!({"id":"1"}),
                scope.clone()
            )["value"]["item"]["mailbox"],
            INBOX
        );
        assert_eq!(
            helper.call(Token::Mail, "messages.get", json!({"id":"2"}), scope),
            json!({"type":"error","code":"ability_item_not_found"})
        );
        helper.close();
    }
}
