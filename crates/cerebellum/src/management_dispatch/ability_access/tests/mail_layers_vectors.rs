use super::{grant, *};
use std::path::Path;

const MAIL: &str = "@cortexkit/ability-mail";
const WRITE: &str = "CEREBELLUM_WRITE_ABILITY_ACCESS_LAYERS_VECTORS";
const ICLOUD: &str = "account:abc00001";
const INBOX: &str = "imap://ABC00001/Inbox";
const JUNK: &str = "imap://abc00001/Junk";
const GOOGLE_INBOX: &str = "imap://abc00002/Inbox";

fn choice(id: &str, name: &str, account: Option<&str>, detail: Option<&str>) -> ScopeChoice {
    ScopeChoice {
        id: id.into(),
        label: name.into(),
        account: account.map(str::to_owned),
        kind: None,
        detail: detail.map(str::to_owned),
    }
}

fn listing() -> Vec<ScopeChoice> {
    vec![
        choice(ICLOUD, "iCloud", None, Some("ada@icloud.test")),
        choice(INBOX, "Inbox", Some("iCloud"), None),
        choice(JUNK, "Junk", Some("iCloud"), None),
        choice("account:abc00002", "Google", None, Some("ada@gmail.test")),
        choice(GOOGLE_INBOX, "Inbox", Some("Google"), None),
        choice("account:local", "On My Mac", None, None),
        choice("local:///Junk", "Junk", Some("On My Mac"), None),
    ]
}

#[tokio::test]
async fn mail_c17_a_batch_cannot_list_or_save_and_withdrawal_stays_open() {
    use crate::ability_grants::GuardRefusal;
    use std::{num::NonZeroU64, sync::atomic::Ordering};

    for limited in [false, true] {
        let f = Fixture::on(Platform::MacOs, listing());
        let mut items = Vec::new();
        for ability in [ABILITY, MAIL] {
            let offer = call(
                &f.planes,
                CHOICES,
                json!({"agent_id":AGENT, "ability":ability}),
            )
            .await;
            let section = &offer["result"]["sections"][0];
            items.push(
                json!({"ability":ability, "reach_digest":offer["result"]["reach_digest"],
                "picks": {section["key"].as_str().unwrap(): [section["options"][0]["id"]]}}),
            );
        }
        let expected = if limited {
            f.store()
                .observe_mail_limit(AGENT, NonZeroU64::MIN)
                .unwrap();
            GuardRefusal::MailLimited
        } else {
            GuardRefusal::MailLimitUnknown { retryable: true }
        };
        let before = f.source_calls.load(Ordering::SeqCst);
        let (_, reply) = exchange_whole(
            &f.planes,
            request(json!({"method":GRANT,
            "params":{"agent_id":AGENT,"items":items}})),
        )
        .await;
        assert_eq!(reply["outcome"], expected.code());
        assert_eq!(reply["detail"]["ability"], MAIL);
        assert!(reply.get("causes").is_none());
        assert_eq!(f.source_calls.load(Ordering::SeqCst), before);
        assert!(f.store().snapshot(AGENT, ABILITY).unwrap().row.is_none());
        assert!(f.store().snapshot(AGENT, MAIL).unwrap().row.is_none());

        let mut calendar = items[0].clone();
        calendar["agent_id"] = json!(AGENT);
        let (writer, mut outgoing) = mpsc::channel(8);
        crate::handle_frame(
            request(json!({"method":GRANT,"params":calendar})),
            &writer,
            &f.planes,
        )
        .await
        .unwrap();
        let check = grant::recv(&mut outgoing).await;
        assert_eq!(check.header.channel, 0, "Calendar still asks the operator");
        grant::allow(&f, check.header.corr);
        assert_eq!(
            grant::whole_reply(&mut outgoing, 7).await["result"]["state"],
            "granted"
        );
        assert!(f.store().snapshot(AGENT, ABILITY).unwrap().row.is_some());

        f.set_earlier_macos_grant(Token::Mail, &[INBOX]);
        let reply = call(&f.planes, REVOKE, json!({"agent_id":AGENT,"ability":MAIL})).await;
        assert!(reply.get("outcome").is_none(), "{reply}");
        assert!(f.store().snapshot(AGENT, MAIL).unwrap().row.is_none());
    }
}

#[tokio::test]
async fn mail_c17_a_limit_after_confirmation_wins_the_locked_save() {
    let mut f = Fixture::on(Platform::MacOs, listing());
    f.store().enable_unrestricted_mail_fixture(AGENT);
    let management = Arc::get_mut(&mut f.planes.management).unwrap();
    let store = management
        .abilities
        .ability_grants
        .as_ref()
        .unwrap()
        .clone();
    cerebellum_ability_service::for_tests::ability::set_before_grant_commit(
        &mut management.abilities,
        Some(Arc::new(move || {
            let store = store.clone();
            Box::pin(async move {
                store
                    .observe_mail_limit(AGENT, std::num::NonZeroU64::MIN)
                    .unwrap();
            })
        })),
    );
    let offer = call(
        &f.planes,
        CHOICES,
        json!({"agent_id":AGENT, "ability":MAIL}),
    )
    .await;
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame(
        request(json!({"method":GRANT,"params":{
            "agent_id":AGENT,"ability":MAIL,"reach_digest":offer["result"]["reach_digest"],
            "picks":{"mailbox":[option(&offer["result"], "iCloud · Inbox")]}
        }})),
        &writer,
        &f.planes,
    )
    .await
    .unwrap();
    let check = grant::confirmation(
        &mut outgoing,
        "Turn on Mail for this Fonso: “iCloud · Inbox”",
    )
    .await;
    grant::allow(&f, check);
    let reply = grant::whole_reply(&mut outgoing, 7).await;
    assert_eq!(
        reply,
        json!({"outcome": crate::ability_grants::GuardRefusal::MailLimited.code(),
        "detail":{"ability":MAIL}})
    );
    assert!(f.store().snapshot(AGENT, MAIL).unwrap().row.is_none());
}

#[tokio::test]
async fn mail_c17_a_waiting_operator_does_not_hold_the_limit_drain() {
    let f = Fixture::on(Platform::MacOs, listing());
    f.store().enable_unrestricted_mail_fixture(AGENT);
    f.store().mail_call_records_opened(true).unwrap();
    let offer = call(
        &f.planes,
        CHOICES,
        json!({"agent_id":AGENT, "ability":MAIL}),
    )
    .await;
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame(
        request(json!({"method":GRANT,"params":{
            "agent_id":AGENT,"ability":MAIL,"reach_digest":offer["result"]["reach_digest"],
            "picks":{"mailbox":[option(&offer["result"], "iCloud · Inbox")]}
        }})),
        &writer,
        &f.planes,
    )
    .await
    .unwrap();
    let check = grant::confirmation(
        &mut outgoing,
        "Turn on Mail for this Fonso: “iCloud · Inbox”",
    )
    .await;
    let revision = std::num::NonZeroU64::MIN;
    f.store().observe_mail_limit(AGENT, revision).unwrap();
    assert!(f.store().mail_limit_drained_for_test(AGENT, revision));
    grant::allow(&f, check);
    let reply = grant::whole_reply(&mut outgoing, 7).await;
    assert_eq!(
        reply,
        json!({"outcome": crate::ability_grants::GuardRefusal::MailLimited.code(),
        "detail":{"ability":MAIL}})
    );
    assert!(f.store().snapshot(AGENT, MAIL).unwrap().row.is_none());
}

fn record(case: &str, phase: &str, bytes: &[u8]) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/ability-access-layers-v1");
    let path = dir.join(format!("{case}.{phase}.json"));
    let mut body = bytes.to_vec();
    body.push(b'\n');
    if std::env::var(WRITE).is_ok_and(|value| value == "1") {
        fs::write(path, body).unwrap();
    } else {
        let expected =
            fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        assert_eq!(
            String::from_utf8(body).unwrap(),
            String::from_utf8(expected).unwrap(),
            "{case}.{phase}"
        );
    }
}

async fn capture(f: &Fixture, case: &str, body: Value, summary: Option<&str>) -> Value {
    let frame = request(body);
    record(case, "request", &frame.body);
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame(frame, &writer, &f.planes)
        .await
        .unwrap();
    if let Some(summary) = summary {
        let corr = grant::confirmation(&mut outgoing, summary).await;
        grant::allow(f, corr);
    }
    let reply = grant::recv(&mut outgoing).await;
    assert_eq!(
        (reply.header.ty, reply.header.corr),
        (FrameType::Response, 7)
    );
    assert!(reply.body.len() < subc_protocol::MAX_FRAME_BODY_LEN as usize);
    assert!(outgoing.try_recv().is_err());
    record(case, "reply", &reply.body);
    serde_json::from_slice(&reply.body).unwrap()
}

async fn choices(f: &Fixture, case: &str) -> Value {
    capture(
        f,
        case,
        json!({"method": CHOICES, "params":{"agent_id":AGENT, "ability":MAIL}}),
        None,
    )
    .await["result"]
        .clone()
}

fn option<'a>(offer: &'a Value, label: &str) -> &'a str {
    offer["sections"][0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["label"] == label)
        .unwrap()["id"]
        .as_str()
        .unwrap()
}

#[tokio::test]
async fn mail_layers_settings_grants_match_the_wire_samples() {
    let f = Fixture::on(Platform::MacOs, listing());
    let offer = choices(&f, "choices").await;
    assert!(!offer.to_string().contains("abc0000"));
    let icloud = option(&offer, "iCloud · all mailboxes except Junk, Spam and Trash");
    let inbox = option(&offer, "iCloud · Inbox");
    let junk = option(&offer, "iCloud · Junk");
    let google = option(&offer, "Google · Inbox");
    for (case, picked, summary, stored) in [
        (
            "grant-account",
            vec![icloud],
            Some("Turn on Mail for this Fonso: “iCloud (all mailboxes)”"),
            vec![ICLOUD],
        ),
        (
            "grant-account-and-junk",
            vec![icloud, junk],
            Some("Turn on Mail for this Fonso: “iCloud (all mailboxes)” and “Junk”"),
            vec![ICLOUD, JUNK],
        ),
        (
            "grant-one-box",
            vec![google],
            Some("Turn on Mail for this Fonso: “Google · Inbox”"),
            vec![GOOGLE_INBOX],
        ),
        (
            "grant-covered-box",
            vec![inbox, icloud],
            Some("Turn on Mail for this Fonso: “iCloud (all mailboxes)”"),
            vec![ICLOUD],
        ),
        ("grant-unknown", vec![icloud, "s-unknown"], None, vec![]),
    ] {
        let f = Fixture::on(Platform::MacOs, listing());
        f.store().enable_unrestricted_mail_fixture(AGENT);
        let reply = capture(&f, case, json!({"method":GRANT,"params":{
            "agent_id":AGENT, "ability":MAIL, "reach_digest":offer["reach_digest"], "picks":{"mailbox":picked}
        }}), summary).await;
        let row = f.store().snapshot(AGENT, MAIL).unwrap().row;
        if stored.is_empty() {
            assert!(row.is_none());
            assert!(reply.to_string().contains("not_offered"));
        } else {
            assert_eq!(reply, json!({"result":{"state":"granted"}}));
            assert_eq!(row.unwrap().picks.stores[Token::Mail.as_str()], stored);
            let history = f.planes.consent_drain.history.pending_for_test();
            let [given] = history.as_slice() else {
                panic!("expected one on report")
            };
            let label = match case {
                "grant-account-and-junk" => "Mail: 1 mail account and 1 mailbox",
                "grant-one-box" => "Mail: 1 mailbox",
                _ => "Mail: 1 mail account",
            };
            assert_eq!(given["pressed"], "ability_on");
            assert_eq!(given["rows"][0]["scope_label"], label);
        }
    }
    f.set_earlier_macos_grant(Token::Mail, &[INBOX, GOOGLE_INBOX]);
    let before = fs::read(f.journal().join(STORE_FILE)).unwrap();
    let old = choices(&f, "choices-earlier-grant").await;
    assert_eq!(old["picks"]["mailbox"], json!([google, inbox]));
    assert_eq!(fs::read(f.journal().join(STORE_FILE)).unwrap(), before);
}

#[tokio::test]
async fn history_uses_account_units_and_treats_an_excluded_mailbox_as_separate() {
    for (before, removed) in [(&[INBOX][..], false), (&[INBOX, JUNK][..], true)] {
        let f = Fixture::on(Platform::MacOs, listing());
        f.store().enable_unrestricted_mail_fixture(AGENT);
        let offer = choices(&f, "choices").await;
        f.set_earlier_macos_grant(Token::Mail, before);
        let account = option(&offer, "iCloud · all mailboxes except Junk, Spam and Trash");
        let picks = json!({"ability":MAIL,"reach_digest":offer["reach_digest"], "picks":{"mailbox":[account]}});
        assert_eq!(
            super::history_reports::grant(&f, 20, picks).await["result"]["state"],
            "granted"
        );
        let history = f.planes.consent_drain.history.pending_for_test();
        assert_eq!(history.len(), if removed { 2 } else { 1 });
        assert_eq!(history[0]["rows"][0]["scope_label"], "Mail: 1 mail account");
        if removed {
            assert_eq!(history[0]["pressed"], "ability_changed");
            assert_eq!(history[1]["pressed"], "ability_changed");
            assert_eq!(history[1]["rows"][0]["scope_label"], "Mail: 1 mailbox");
        } else {
            assert_eq!(history[0]["pressed"], "ability_widened");
        }
        let bytes =
            fs::read_to_string(f.home.path().join("removal-reports/save-presses.json")).unwrap();
        for secret in [
            INBOX,
            JUNK,
            ICLOUD,
            account,
            "Junk",
            "iCloud",
            "ada@icloud.test",
        ] {
            assert!(!bytes.contains(secret));
            assert!(!history.iter().any(|half| half.to_string().contains(secret)));
        }
    }
}

fn large_listing() -> Vec<ScopeChoice> {
    std::iter::once(choice(ICLOUD, "iCloud", None, Some("ada@icloud.test")))
        .chain((0..521).map(|i| {
            choice(
                &format!("imap://abc00001/Box {i:03}"),
                &format!("Box {i:03}"),
                Some("iCloud"),
                None,
            )
        }))
        .collect()
}

#[tokio::test]
async fn mail_layers_settings_cuts_match_the_wire_samples() {
    let f = Fixture::on(Platform::MacOs, large_listing());
    f.set_earlier_macos_grant(Token::Mail, &["imap://abc00001/Box 520"]);
    let cut = choices(&f, "choices-cut").await;
    let section = &cut["sections"][0];
    let options = section["options"].as_array().unwrap();
    assert_eq!(
        (options.len(), section["max"].as_u64().unwrap()),
        (500, 500)
    );
    assert_eq!(options[0]["more"], 22);
    assert_eq!(
        cut["picks"]["mailbox"],
        json!([option(&cut, "iCloud · Box 520")])
    );

    let many_accounts = (0..500)
        .flat_map(|i| {
            let name = format!("Account {i:03}");
            [
                choice(&format!("account:acc{i}"), &name, None, None),
                choice(&format!("imap://acc{i}/Junk"), "Junk", Some(&name), None),
            ]
        })
        .collect();
    let f = Fixture::on(Platform::MacOs, many_accounts);
    let cut = choices(&f, "choices-no-visible-children").await;
    let options = cut["sections"][0]["options"].as_array().unwrap();
    assert_eq!(options.len(), 500);
    assert!(options
        .iter()
        .all(|row| row["more"] == 1 && row.get("in").is_none()));
}

#[tokio::test]
async fn mail_layers_settings_frame_keeps_all_five_hundred_existing_leaf_picks() {
    let f = Fixture::on(Platform::MacOs, large_listing());
    let ids: Vec<_> = (0..500)
        .map(|i| format!("imap://abc00001/Box {i:03}"))
        .collect();
    f.set_earlier_macos_grant(
        Token::Mail,
        &ids.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let reply = call(
        &f.planes,
        CHOICES,
        json!({"agent_id":AGENT, "ability":MAIL}),
    )
    .await;
    let result = &reply["result"];
    assert_eq!(
        result["sections"][0]["options"].as_array().unwrap().len(),
        501
    );
    assert_eq!(result["picks"]["mailbox"].as_array().unwrap().len(), 500);
    assert_eq!(result["sections"][0]["options"][0]["more"], 21);
    assert!(serde_json::to_vec(&reply).unwrap().len() < subc_protocol::MAX_FRAME_BODY_LEN as usize);
}
