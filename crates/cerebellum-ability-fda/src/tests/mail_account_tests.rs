use super::*;

const ACCOUNT_TABLE: &str = "CREATE TABLE ZACCOUNT (
    Z_PK INTEGER PRIMARY KEY, ZIDENTIFIER TEXT, ZACCOUNTDESCRIPTION TEXT,
    ZUSERNAME TEXT, ZPARENTACCOUNT INTEGER
)";

fn accounts(fx: &Fixture) -> Connection {
    let path = fx.home.join("Library/Accounts/Accounts4.sqlite");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    Connection::open(path).unwrap()
}

fn fixture_mailboxes(fx: &Fixture, urls: &[&str]) {
    let db = fx.database(MAIL_DB, Token::Mail);
    for (i, url) in urls.iter().enumerate() {
        db.execute("INSERT INTO mailboxes VALUES (?1, ?2)", (i + 1, url))
            .unwrap();
    }
}

fn choices(helper: &mut Session) -> Value {
    helper.request(json!({"method":"choices","token":Token::Mail,"key":"mailbox"}))
}

fn has_uuid(reply: &Value) -> bool {
    reply.to_string().as_bytes().windows(36).any(|window| {
        window.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
    })
}

#[test]
fn mailboxes_list_and_choices_use_mail_account_labels_without_exposing_uuid() {
    let fx = Fixture::new();
    let urls = [
        "imap://A0000000-0000-0000-0000-000000000001/Archive",
        "imap://A0000000-0000-0000-0000-000000000001/Inbox",
        "imap://A0000000-0000-0000-0000-000000000003/Inbox",
        "imap://A0000000-0000-0000-0000-000000000004/Inbox",
        "imap://A0000000-0000-0000-0000-000000000005/Junk%20Email",
        "imap://A0000000-0000-0000-0000-000000000006/Tasks",
        "imap://A0000000-0000-0000-0000-000000000007/Inbox",
        "imap://A0000000-0000-0000-0000-000000000008/Inbox",
        "imap://A0000000-0000-0000-0000-000000000009/Inbox",
        "local:///Saved",
    ];
    fixture_mailboxes(&fx, &urls);
    let accounts = accounts(&fx);
    accounts.execute_batch(ACCOUNT_TABLE).unwrap();
    for (id, name, address, parent) in [
        (1, Some("iCloud"), Some("one@icloud.test"), None),
        (2, Some("Google"), None, None),
        (3, Some(" \n"), Some("ada@example.com"), Some(2)),
        (4, Some("Google"), Some("zoe@example.com"), None),
        (5, None, None, None),
        (7, None, Some("address@example.com"), None),
        (8, Some("Work\nEx\u{202e}change"), None, None),
    ] {
        accounts
            .execute(
                "INSERT INTO ZACCOUNT VALUES (?1, ?2, ?3, ?4, ?5)",
                (
                    id,
                    format!("a0000000-0000-0000-0000-{id:012}"),
                    name,
                    address,
                    parent,
                ),
            )
            .unwrap();
    }
    accounts.execute(
        "INSERT INTO ZACCOUNT VALUES (9, 'a0000000-0000-0000-0000-000000000009', ?1, NULL, NULL)",
        ["é".repeat(150)],
    ).unwrap();
    // A non-text description on an unrelated account must not be read.
    accounts.execute_batch(
        "INSERT INTO ZACCOUNT VALUES (10, 'a0000000-0000-0000-0000-000000000010', X'00', NULL, NULL);",
    ).unwrap();
    drop(accounts);

    let expected = [
        ("Archive", "iCloud", None),
        ("Inbox", "iCloud", None),
        ("Inbox", "Google", Some("ada@example.com")),
        ("Inbox", "Google", Some("zoe@example.com")),
        ("Junk Email", "Another account 1", None),
        ("Tasks", "Another account 2", None),
        ("Inbox", "address@example.com", None),
        ("Inbox", "Work Exchange", None),
        ("Inbox", &"é".repeat(100), None),
        ("Saved", "On My Mac", None),
    ];
    let mut helper = fx.start();
    let mut picks = choices(&mut helper);
    let mut page = helper.call(
        Token::Mail,
        "mailboxes.list",
        json!({}),
        json!({"mailbox":urls}),
    );
    assert!(
        has_uuid(&picks) && has_uuid(&page),
        "UUID search positive control"
    );
    let picks_rows = picks["value"]["choices"].as_array_mut().unwrap();
    let page_rows = page["value"]["items"].as_array_mut().unwrap();
    let (accounts, boxes) = picks_rows.split_at_mut(9);
    assert_eq!(
        accounts[0]["id"],
        "account:a0000000-0000-0000-0000-000000000001"
    );
    assert_eq!(accounts[0]["detail"], "one@icloud.test");
    assert_eq!(accounts[1]["label"], "Google");
    assert_eq!(accounts[1]["detail"], "ada@example.com");
    assert_eq!(accounts[2]["label"], "Google");
    assert_eq!(accounts[2]["detail"], "zoe@example.com");
    assert_eq!(
        accounts[8],
        json!({"id":"account:local","label":"On My Mac"})
    );
    for row in accounts {
        row.as_object_mut().unwrap().remove("id");
    }
    assert_eq!(boxes.len(), urls.len());
    assert_eq!(page_rows.len(), urls.len());
    for (((pick, item), url), (title, account, address)) in
        boxes.iter_mut().zip(page_rows).zip(urls).zip(expected)
    {
        assert_eq!(pick["id"], url);
        assert_eq!(item["id"], url);
        assert_eq!(pick["label"], title);
        assert_eq!(item["title"], title);
        assert_eq!(pick["account"], account);
        assert_eq!(pick["detail"].as_str(), address);
        let account = address.map_or_else(
            || account.to_owned(),
            |address| format!("{account} ({address})"),
        );
        assert_eq!(item["account"], account);
        pick.as_object_mut().unwrap().remove("id");
        let members = item.as_object_mut().unwrap();
        members.remove("id");
        members.remove("mailbox");
    }
    assert!(!has_uuid(&picks), "{picks}");
    assert!(!has_uuid(&page), "{page}");
    helper.close();
}

#[test]
fn mail_accounts_with_an_empty_wal_supply_both_labels() {
    let fx = Fixture::new();
    let billing = "imap://A0000000-0000-0000-0000-000000000001/INBOX";
    let orders = "imap://A0000000-0000-0000-0000-000000000002/INBOX";
    fixture_mailboxes(&fx, &[billing, orders]);
    accounts(&fx)
        .execute_batch(&format!(
            "{ACCOUNT_TABLE};
             INSERT INTO ZACCOUNT VALUES
             (1, 'A0000000-0000-0000-0000-000000000001', 'Local Billing', NULL, NULL),
             (2, 'A0000000-0000-0000-0000-000000000002', 'Local Orders', NULL, NULL);"
        ))
        .unwrap();
    checkpoint_to_empty_wal(&fx.home.join("Library/Accounts/Accounts4.sqlite"));

    let mut helper = fx.start();
    assert_eq!(
        choices(&mut helper),
        json!({"type":"result","value":{"choices":[
            {"id":"account:a0000000-0000-0000-0000-000000000001","label":"Local Billing"},
            {"id":"account:a0000000-0000-0000-0000-000000000002","label":"Local Orders"},
            {"id":billing,"label":"INBOX","account":"Local Billing"},
            {"id":orders,"label":"INBOX","account":"Local Orders"}
        ]}}),
    );
    helper.close();
}

#[test]
fn mail_accounts_missing_locked_or_unrecognized_do_not_stop_the_list() {
    let fx = Fixture::new();
    let id = "ews://83454453-AB44-448A-8C21-F23CCAA8883F/Inbox";
    fixture_mailboxes(&fx, &[id]);
    let mut helper = fx.start();
    let expect_fallback = |helper: &mut Session| {
        assert_eq!(
            choices(helper),
            json!({"type":"result","value":{"choices":[
                {"id":"account:83454453-ab44-448a-8c21-f23ccaa8883f","label":"Another account"},
                {"id":id,"label":"Inbox","account":"Another account"}
            ]}})
        );
        assert_eq!(
            helper.call(
                Token::Mail,
                "mailboxes.list",
                json!({}),
                json!({"mailbox":[id]})
            ),
            json!({"type":"result","value":{"items":[
                {"id":id,"title":"Inbox","account":"Another account","truncated":[]}
            ]}}),
        );
    };
    expect_fallback(&mut helper);

    let accounts = accounts(&fx);
    accounts
        .execute_batch(
            "CREATE TABLE ZACCOUNT (ZIDENTIFIER TEXT, NEW_SCHEMA TEXT);
         INSERT INTO ZACCOUNT VALUES ('83454453-AB44-448A-8C21-F23CCAA8883F', 'Not this column');",
        )
        .unwrap();
    expect_fallback(&mut helper);
    accounts.execute_batch("DROP TABLE ZACCOUNT").unwrap();
    accounts.execute_batch(ACCOUNT_TABLE).unwrap();
    accounts.execute_batch(
        "INSERT INTO ZACCOUNT VALUES (1, '83454453-ab44-448a-8c21-f23ccaa8883f', 'Exchange', NULL, NULL);",
    ).unwrap();
    assert_eq!(
        choices(&mut helper)["value"]["choices"][1]["account"],
        "Exchange"
    );
    accounts.execute_batch("BEGIN EXCLUSIVE").unwrap();
    expect_fallback(&mut helper);
    accounts.execute_batch("ROLLBACK").unwrap();
    assert_eq!(
        choices(&mut helper)["value"]["choices"][1]["account"],
        "Exchange"
    );
    helper.close();
}

fn evidence(fx: &Fixture, urls: &[&str]) -> Connection {
    fixture_mailboxes(fx, urls);
    let db = Connection::open(fx.home.join(MAIL_DB)).unwrap();
    // Use only the leading keys needed by inference. The recipient index
    // mirrors the UNIQUE(message, type, position) in the published schema.
    db.execute_batch(
        "CREATE INDEX fixture_mailbox ON messages(mailbox);
         CREATE UNIQUE INDEX fixture_recipient ON recipients(message, type, position);",
    )
    .unwrap();
    db
}

fn message(db: &Connection, id: i64, mailbox: i64, date: i64, sender: i64, deleted: i64) {
    db.execute(
        "INSERT INTO messages (ROWID, mailbox, date_received, sender, deleted) VALUES (?1, ?2, ?3, ?4, ?5)",
        (id, mailbox, date, sender, deleted),
    )
    .unwrap();
}

fn recipient(db: &Connection, message: i64, address: i64, kind: i64, position: i64) {
    db.execute(
        "INSERT INTO recipients VALUES (?1, ?2, ?3, ?4)",
        (message, address, kind, position),
    )
    .unwrap();
}

fn display_for(picks: &Value, id: &str) -> Value {
    picks["value"]["choices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pick| pick["id"] == id)
        .unwrap()
        .clone()
}

#[test]
fn mail_accounts_infer_their_own_address_not_the_list_or_forwarder() {
    let fx = Fixture::new();
    let account = "account:a0000000-0000-0000-0000-000000000001";
    let inbox = "imap://A0000000-0000-0000-0000-000000000001/folders/iN%42Ox";
    let archive = "imap://A0000000-0000-0000-0000-000000000001/Archive";
    let db = evidence(
        &fx,
        &[
            inbox,
            archive,
            "imap://a0000000-0000-0000-0000-000000000001/Sent Mail",
            "imap://a0000000-0000-0000-0000-000000000001/Trash/Nested",
            "imap://a0000000-0000-0000-0000-000000000001/Junk%20Email",
            "imap://a0000000-0000-0000-0000-000000000001/%5BGmail%5D/Spam",
            "imap://a0000000-0000-0000-0000-000000000002/Sent",
        ],
    );
    db.execute_batch(
        "INSERT INTO addresses (ROWID, address) VALUES
        (1, 'Ada@example.com'), (2, 'ADA@EXAMPLE.COM'), (3, 'ada@example.com'),
        (4, 'list@example.org'), (5, 'alias@example.org'), (6, 'forwarder@example.org'),
        (7, 'bcc@example.org'), (8, 'aaa@example.org');",
    )
    .unwrap();
    for id in 1..=200 {
        // IDs run opposite to dates. The oldest message and the deleted one
        // would both vote for other senders if admitted to the sample.
        message(&db, id, 1, 202 - id, 4, 0);
        recipient(&db, id, 4, 0, 0);
        recipient(&db, id, 7, 2, 0);
        if id <= 140 {
            recipient(&db, id, 5, 0, 1);
            recipient(&db, id, 6, 1, 0);
        }
    }
    recipient(&db, 1, 1, 0, 2);
    recipient(&db, 1, 2, 1, 1);
    recipient(&db, 2, 1, 1, 1);
    recipient(&db, 5, 8, 1, 1);
    message(&db, 201, 1, 1, 4, 0);
    recipient(&db, 201, 8, 0, 0);
    // Either extra message would let this sender tie and sort before Ada.
    message(&db, 202, 1, 400, 4, 1);
    recipient(&db, 202, 8, 0, 0);
    for (id, mailbox, sender, deleted) in [
        (301, 3, 3, 0),
        (302, 4, 4, 0),
        (303, 5, 5, 0),
        (304, 6, 6, 0),
        (305, 7, 5, 0),
        (306, 3, 7, 0),
        (307, 3, 8, 0),
        (308, 3, 6, 1),
    ] {
        message(&db, id, mailbox, id, sender, deleted);
    }
    drop(db);

    let mut helper = fx.start();
    let picks = choices(&mut helper);
    assert_eq!(
        display_for(&picks, account),
        json!({"id":account,"label":"Ada@example.com","detail":"Ada@example.com"})
    );
    assert_eq!(display_for(&picks, archive)["account"], "Ada@example.com");
    let page = helper.call(
        Token::Mail,
        "mailboxes.list",
        json!({}),
        json!({"mailbox":[archive]}),
    );
    assert_eq!(page["value"]["items"][0]["account"], "Ada@example.com");
    helper.close();
}

#[test]
fn mail_accounts_use_inbox_consensus_only_with_enough_distinct_messages() {
    let fx = Fixture::new();
    let urls: Vec<_> = (1..=5)
        .map(|n| format!("imap://a0000000-0000-0000-0000-{n:012}/Inbox"))
        .collect();
    let db = evidence(&fx, &urls.iter().map(String::as_str).collect::<Vec<_>>());
    db.execute_batch(
        "INSERT INTO addresses (ROWID, address) VALUES
        (1, 'Orders@example.com'), (2, 'orders@EXAMPLE.COM');",
    )
    .unwrap();
    for (mailbox, total, votes) in [(1, 10, 6), (2, 8, 5), (3, 5, 4), (4, 9, 5), (5, 8, 8)] {
        for i in 1..=total {
            let id = mailbox * 100 + i;
            message(&db, id, mailbox, i, 1, 0);
            if i <= votes {
                recipient(&db, id, 1, 1, 0);
                if i < 4 {
                    recipient(&db, id, 2, 0, 0);
                }
            }
        }
    }
    drop(db);
    let accounts = accounts(&fx);
    accounts.execute_batch(ACCOUNT_TABLE).unwrap();
    accounts
        .execute_batch(
            "INSERT INTO ZACCOUNT VALUES
        (5, 'a0000000-0000-0000-0000-000000000005', 'Work', NULL, NULL);",
        )
        .unwrap();
    drop(accounts);

    let mut helper = fx.start();
    let picks = choices(&mut helper);
    for (index, label) in [
        "Orders@example.com",
        "Orders@example.com",
        "Another account 1",
        "Another account 2",
        "Work",
    ]
    .into_iter()
    .enumerate()
    {
        let mailbox = display_for(&picks, &urls[index]);
        assert_eq!(mailbox["account"], label);
        // Equal account names with the same address are not repeated on the
        // mailbox row. Account choices still have the ordinary address detail.
        assert!(mailbox.get("detail").is_none());
        let pick = display_for(
            &picks,
            &format!("account:a0000000-0000-0000-0000-{:012}", index + 1),
        );
        assert_eq!(pick["detail"].as_str(), (index < 2).then_some(label));
    }
    helper.close();
}

#[test]
fn mail_accounts_skip_unindexed_missing_schema_or_expired_evidence() {
    let fx = Fixture::new();
    let inbox = "imap://a0000000-0000-0000-0000-000000000001/Inbox";
    let db = evidence(&fx, &[inbox]);
    db.execute_batch("INSERT INTO addresses (ROWID, address) VALUES (1, 'ada@example.com');")
        .unwrap();
    for id in 1..=5 {
        message(&db, id, 1, id, 1, 0);
        recipient(&db, id, 1, 0, 0);
    }

    // Call the optional part directly, as if the index changed after the
    // primary mailbox read. The primary source recognition remains strict.
    let home = StoreDirectory::fixture_home(&fx.home).unwrap();
    let root = home.open_directory(Path::new("Library/Mail/V10")).unwrap();
    let label = |deadline| {
        mail_accounts::labels(&home, &root, vec![inbox.to_owned()], deadline).unwrap()[0]
            .account
            .name
            .clone()
    };
    let ample = || Instant::now() + Duration::from_secs(5);
    assert_eq!(label(ample()), "ada@example.com");
    assert_eq!(label(Instant::now()), "Another account");
    db.execute_batch("DROP INDEX fixture_mailbox").unwrap();
    assert_eq!(label(ample()), "Another account");
    db.execute_batch(
        "CREATE INDEX fixture_mailbox ON messages(mailbox); DROP INDEX fixture_recipient;",
    )
    .unwrap();
    assert_eq!(label(ample()), "Another account");
    db.execute_batch("DROP TABLE recipients").unwrap();
    assert_eq!(label(ample()), "Another account");
}
