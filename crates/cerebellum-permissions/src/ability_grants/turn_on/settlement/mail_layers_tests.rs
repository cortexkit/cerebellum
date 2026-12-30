use super::*;
use crate::ability_grants::{
    card_picks::{self, Surface},
    Reach,
};
use crate::cingulate_client::{card, double::card_picks as approvals};
use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin},
    Platform,
};
use std::{future::ready, path::Path};

const SOURCES: &[(&str, &str, Option<&str>, Option<&str>)] = &[
    ("account:a1", "iCloud", None, Some("ada@example.com")),
    ("imap://a1/Inbox", "Inbox", Some("iCloud"), None),
    ("imap://a1/Archive", "Archive", Some("iCloud"), None),
    ("imap://a1/Junk", "Junk", Some("iCloud"), None),
    ("imap://a1/Trash", "Trash", Some("iCloud"), None),
    ("account:a2", "Google", None, Some("ada@example.org")),
    ("imap://a2/Receipts", "Receipts", Some("Google"), None),
];

fn sample(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cerebellum/tests/vectors/consent-card-picks-v3")
        .join(format!("{name}.json"));
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn source(id: &str, name: &str, account: Option<&str>, detail: Option<&str>) -> ScopeChoice {
    ScopeChoice {
        id: id.into(),
        label: name.into(),
        account: account.map(str::to_owned),
        detail: detail.map(str::to_owned),
        kind: None,
    }
}

#[tokio::test]
async fn mail_layers_offer_and_read_recorded_approvals_answers() {
    let package = parse_builtin(builtin_manifest(Token::Mail)).unwrap();
    let reach = AbilityVersion::from_package(&package).reach;
    let build = |surface| {
        card_picks::build(
            &reach,
            Platform::MacOs,
            surface,
            |_| None,
            |_| {
                ready(Ok(SOURCES
                    .iter()
                    .map(|&(id, name, account, detail)| source(id, name, account, detail))
                    .collect()))
            },
        )
    };
    let layered = build(Surface::LayeredCard).await.unwrap();
    let flat = build(Surface::Card).await.unwrap();
    let id_for = |source| {
        layered.card_picks.sections[0].options.iter().find(|option| {
            matches!(layered.target("mailbox", &option.id), Some(Target::Store { id, .. }) if id == source)
        }).unwrap().id.as_str()
    };
    let filed = card::ability_turn_on("agent-alf", Some("Cedar"), &package, &layered)
        .1
        .into_details();
    let filed_flat = card::ability_turn_on("agent-alf", Some("Cedar"), &package, &flat)
        .1
        .into_details();
    approvals::decode_with_layers(&filed.params["card_picks"], true).unwrap();
    approvals::decode(&filed_flat.params["card_picks"]).unwrap();
    assert_ne!(
        filed.params["picks_digest"],
        filed_flat.params["picks_digest"]
    );
    assert_eq!(layered.card_picks.sections[0].max, SOURCES.len());
    assert!(!filed.params.to_string().contains("imap://"));
    assert!(!filed.params.to_string().contains("account:a"));
    for (case, expected) in [
        ("account-and-junk", vec!["account:a1", "imap://a1/Junk"]),
        (
            "two-mailboxes",
            vec!["imap://a1/Archive", "imap://a2/Receipts"],
        ),
        ("flat-list", vec!["account:a1"]),
    ] {
        let filing = sample(&format!("{case}-filing-request"));
        let picks = &filing["params"]["card_picks"];
        approvals::decode_with_layers(picks, true).unwrap();
        assert!(approvals::decode(picks).is_err());
        let aliases: BTreeMap<_, _> = picks["sections"][0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .zip(SOURCES)
            .map(|(row, source)| {
                assert_eq!(row["name"], source.1);
                (row["id"].as_str().unwrap(), source.0)
            })
            .collect();
        let reply = sample(&format!("{case}-requester-get-reply"));
        let raw = &reply["result"];
        let record = Record::parse(raw.clone()).unwrap();
        assert_eq!(record.state, CardState::Answered);
        assert_eq!(answer_picks(&layered, &record), Err(Settlement::NotOffered));
        let phone = sample(&format!("{case}-phone-answer-request"));
        assert_eq!(phone["params"]["selections"], raw["selections"]);
        let selections: Vec<_> = raw["selections"]["mail"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| id_for(aliases[value.as_str().unwrap()]))
            .collect();
        for offer in [&layered, &flat] {
            // The samples use placeholder offer ids and a generic approval
            // with no device check. Bind the recorded choices to a real Mail
            // offer with the checks its own consent answer must carry.
            let mut answer = raw.clone();
            answer["picks_digest"] = json!(offer.picks_digest);
            answer["presence"] = json!("verified");
            answer["selections"] = json!({"mailbox": selections});
            let accepted = answer_picks(offer, &Record::parse(answer).unwrap()).unwrap();
            assert_eq!(accepted.stores[Token::Mail.as_str()], expected);
        }
    }
    for case in [
        "in-a-mailbox",
        "in-nobody",
        "more-of-a-mailbox",
        "not-directly-after",
        "stays-out-false",
        "stays-out-of-nothing",
    ] {
        let filing = sample(&format!("refused-{case}-request"));
        assert!(
            approvals::decode_with_layers(&filing["params"]["card_picks"], true).is_err(),
            "{case}"
        );
        assert!(sample(&format!("refused-{case}-reply"))["code"].is_string());
    }
}

#[tokio::test]
async fn mail_layers_card_counts_other_sections_and_cannot_cut_accounts() {
    let reach = Reach {
        apps: vec![],
        sites: vec![],
        app_commands: vec![],
        mail_address: false,
        stores: vec![Token::Mail.as_str().into(), Token::Calendar.as_str().into()],
    };
    let large: Vec<_> = (0..515)
        .map(|i| {
            source(
                &format!("imap://a1/Child{i:03}"),
                &format!("Child{i:03}"),
                Some("Big account"),
                None,
            )
        })
        .chain([
            source("account:a1", "Big account", None, None),
            source("account:a2", "Tiny account", None, None),
            source("imap://a2/Junk", "Junk", Some("Tiny account"), None),
        ])
        .collect();
    let build = |calendar_count| {
        let large = &large;
        card_picks::build(
            &reach,
            Platform::MacOs,
            Surface::LayeredCard,
            |_| None,
            move |token| {
                ready(Ok(if token == Token::Mail {
                    large.clone()
                } else {
                    (0..calendar_count)
                        .map(|i| source(&format!("cal{i}"), &format!("Calendar {i}"), None, None))
                        .collect()
                }))
            },
        )
    };
    let offer = build(7).await.unwrap();
    let sections = &offer.card_picks.sections;
    assert_eq!(
        sections
            .iter()
            .map(|section| section.options.len())
            .sum::<usize>(),
        500
    );
    assert!(sections
        .iter()
        .all(|section| section.options.len() == section.max));
    let mail = sections
        .iter()
        .find(|section| section.key == "mailbox")
        .unwrap();
    assert_eq!(mail.options[0].layers.more, Some(25));
    assert_eq!(
        mail.options[491]
            .layers
            .name
            .as_ref()
            .map(|name| name.english()),
        Some("Tiny account")
    );
    assert_eq!(
        mail.options[492].layers.parent.as_deref(),
        Some(mail.options[491].id.as_str())
    );
    assert!(mail.options[492].layers.stays_out);
    assert!(matches!(build(499).await, Err(PickError::CardTooLarge)));
    assert!(PickError::CardTooLarge
        .remedy()
        .unwrap()
        .contains("Alfonso's settings"));
}
