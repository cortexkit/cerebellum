use std::future::ready;

use serde_json::json;

use super::*;
use crate::ability_grants::{AppReach, MacosIdentity};

fn reach() -> Reach {
    Reach {
        mail_address: false,
        app_commands: vec![],
        apps: vec![],
        sites: vec![],
        stores: vec![],
    }
}

#[test]
fn the_pick_digest_covers_every_layer_member() {
    let original = CardPicks {
        sections: vec![Section {
            key: "mailbox",
            kind: "ability.store.mailbox".into(),
            label: Phrase::MailItMayRead.into(),
            min: 0,
            max: 1,
            default: vec![],
            exclusive: vec![],
            searchable: false,
            empty: None,
            item_noun: Phrase::NounMailbox.into(),
            item_kind: "mailbox",
            options: vec![PickOption {
                id: "parent".into(),
                label: Said::as_written("Account"),
                detail: None,
                layers: PickLayers::default(),
            }],
        }],
    };
    let digest = picks_digest(&original);
    let changes: [fn(&mut PickOption); 5] = [
        |option| option.detail = Some(Said::as_written("ada@example.test")),
        |option| option.layers.name = Some(Said::as_written("Account")),
        |option| option.layers.parent = Some("another".into()),
        |option| option.layers.stays_out = true,
        |option| option.layers.more = Some(3),
    ];
    for edit in changes {
        let mut edited = original.clone();
        edit(&mut edited.sections[0].options[0]);
        assert_ne!(picks_digest(&edited), digest);
    }
}

#[tokio::test]
async fn ids_follow_reach_digest_order_and_preserve_full_array_positions() {
    let app = |title: &str, identity: Option<(&str, Option<&str>)>| AppReach {
        title: title.into(),
        macos: identity.map(|(bundle, team)| MacosIdentity {
            bundle_id: bundle.into(),
            team_id: team.map(str::to_owned),
        }),
        windows: None,
        linux: None,
    };
    let mut reach = Reach {
        mail_address: false,
        app_commands: vec![],
        apps: vec![
            app(
                "Z Manifest Title",
                Some(("com.example.editor", Some("REALTEAM"))),
            ),
            app("A Foreign Title", None),
            app("B Manifest Title", Some(("com.example.editor", None))),
        ],
        sites: vec!["https://z.test".into(), "https://a.test".into()],
        stores: vec![],
    };
    let name = |identity: card_text::AppIdentity<'_>| match identity {
        card_text::AppIdentity::MacOs(identity)
            if identity.bundle_id == "com.example.editor"
                && identity.team_id.as_deref() == Some("REALTEAM") =>
        {
            Some("The Installed Editor".into())
        }
        _ => None,
    };
    let first = build(&reach, Platform::MacOs, Surface::Settings, name, |_| {
        ready(Ok(vec![]))
    })
    .await
    .unwrap();
    reach.apps.reverse();
    reach.sites.reverse();
    let second = build(&reach, Platform::MacOs, Surface::Settings, name, |_| {
        ready(Ok(vec![]))
    })
    .await
    .unwrap();
    assert_eq!(first, second);
    assert_eq!(
        serde_json::to_value(&first.card_picks).unwrap(),
        json!({"sections":[
            {"key":"apps", "kind":"ability.apps", "label":"Apps it may use", "min":0, "max":2, "item_noun":"app", "options":[
                {"id":"1", "label":"com.example.editor"},
                {"id":"2", "label":"The Installed Editor · com.example.editor (REALTEAM)"}
            ]},
            {"key":"sites", "kind":"ability.sites", "label":"Sites it may open", "min":0, "max":2, "item_noun":"site", "options":[
                {"id":"0", "label":"https://a.test"}, {"id":"1", "label":"https://z.test"}
            ]}
        ]})
    );
    assert_eq!(first.target("apps", "0"), None);
    assert_eq!(
        first.target("apps", "1"),
        Some(&Target::App("B Manifest Title".into()))
    );
    assert_eq!(
        first.target("apps", "2"),
        Some(&Target::App("Z Manifest Title".into()))
    );
    assert_eq!(
        first.target("sites", "0"),
        Some(&Target::Site("https://a.test".into()))
    );
    assert_eq!(
        first.target("sites", "1"),
        Some(&Target::Site("https://z.test".into()))
    );

    let linux = build(
        &reach,
        Platform::Linux,
        Surface::Settings,
        |_| panic!("no applicable identity"),
        |_| ready(Ok(vec![])),
    )
    .await
    .unwrap();
    assert_eq!(
        linux
            .card_picks
            .sections
            .iter()
            .map(|s| s.key)
            .collect::<Vec<_>>(),
        ["sites"]
    );
    reach.sites.clear();
    reach.stores.push(Token::Calendar.as_str().into());
    assert_eq!(
        build(&reach, Platform::Linux, Surface::Settings, name, |_| ready(
            Ok(vec![])
        ))
        .await,
        Err(PickError::NothingToPick)
    );
}

#[tokio::test]
async fn every_settings_section_has_a_noun_and_a_kind_for_its_items() {
    let reach = Reach {
        mail_address: false,
        app_commands: vec![],
        apps: vec![AppReach {
            title: "Editor".into(),
            macos: Some(MacosIdentity {
                bundle_id: "com.example.editor".into(),
                team_id: None,
            }),
            windows: None,
            linux: None,
        }],
        sites: vec!["https://example.com".into()],
        stores: Platform::MacOs
            .tokens()
            .iter()
            .map(|token| token.as_str().into())
            .collect(),
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |_| {
            ready(Ok(vec![ScopeChoice {
                id: "work".into(),
                label: "Work".into(),
                kind: None,
                account: None,
                detail: None,
            }]))
        },
    )
    .await
    .unwrap();
    let choices = json!(offer.settings_sections());
    let kinds_and_nouns: Vec<_> = choices
        .as_array()
        .unwrap()
        .iter()
        .map(|section| {
            let word = |member: &str| section[member].as_str().unwrap();
            (word("kind"), word("item_noun"), word("item_kind"))
        })
        .collect();
    assert_eq!(
        kinds_and_nouns,
        [
            ("ability.apps", "app", "app"),
            ("ability.sites", "site", "site"),
            ("ability.store.calendar", "calendar", "calendar"),
            ("ability.store.group", "contact group", "contact_group"),
            ("ability.store.mailbox", "mailbox", "mailbox"),
            ("ability.store.conversation", "chat", "chat"),
            ("ability.store.list", "reminder list", "reminder_list"),
        ]
    );
    // Approvals refuses a card with a member that it doesn't know.
    let filed = json!(offer.card_picks).to_string();
    assert!(filed.contains("item_noun") && !filed.contains("item_kind"));
}

#[tokio::test]
async fn digest_hashes_only_canonical_card_picks() {
    let reach = Reach {
        mail_address: false,
        sites: vec!["https://example.com".into()],
        ..reach()
    };
    let offer = build(
        &reach,
        Platform::Linux,
        Surface::Settings,
        |_| None,
        |_| ready(Ok(vec![])),
    )
    .await
    .unwrap();
    assert_eq!(
        offer.picks_digest,
        "sha256:805cb11e793ce316ee60c63b715560d79119bd276d4e82dea531c9f32d14ca93"
    );
}

#[tokio::test]
async fn store_sections_have_scope_keys_and_map_options_to_unmodified_source_ids() {
    let tokens = [
        Token::Calendar,
        Token::Contacts,
        Token::Mail,
        Token::Messages,
        Token::Reminders,
    ];
    let reach = Reach {
        mail_address: false,
        stores: tokens
            .iter()
            .rev()
            .map(|token| token.as_str().into())
            .collect(),
        ..reach()
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |token| {
            ready(Ok(vec![ScopeChoice {
                id: format!("{}_id", token.info().scope_key),
                label: "Work".into(),
                kind: None,
                account: Some("Account".into()),
                detail: None,
            }]))
        },
    )
    .await
    .unwrap();
    for ((section, token), (key, label)) in offer.card_picks.sections.iter().zip(tokens).zip([
        ("calendar", "Calendars it may read"),
        ("group", "Contact groups it may read"),
        ("mailbox", "Mail it may read"),
        ("conversation", "Chats it may read"),
        ("list", "Reminder lists it may read"),
    ]) {
        let source_id = format!("{key}_id");
        assert_eq!(
            (
                section.key,
                section.label.english(),
                section.min,
                section.max
            ),
            (key, label, 0, 1)
        );
        assert_eq!(section.kind, format!("ability.store.{key}"));
        let [option] = section.options.as_slice() else {
            panic!("expected one option")
        };
        assert_eq!(
            option.label.english(),
            if token == Token::Mail {
                "Account · Work"
            } else {
                "Work"
            }
        );
        assert_eq!(
            option.id,
            store_option_id(token, Platform::MacOs, &source_id)
        );
        assert_eq!(
            offer.target(key, &option.id),
            Some(&Target::Store {
                token,
                id: source_id
            })
        );
    }
}

#[tokio::test]
async fn mail_card_names_the_account_first_without_exposing_uuid() {
    use crate::test_support::contains_uuid;

    let rows = [
        (
            "imap://83454453-AB44-448A-8C21-F23CCAA8883F/Archive",
            "Archive",
            "iCloud",
            None,
        ),
        (
            "imap://83454453-AB44-448A-8C21-F23CCAA8883F/Inbox",
            "Inbox",
            "iCloud",
            None,
        ),
        (
            "ews://83454453-AB44-448A-8C21-F23CCAA88840/Inbox/Invoices",
            "Inbox/Invoices",
            "Work\nEx\u{202e}change",
            None,
        ),
        (
            "imap://83454453-AB44-448A-8C21-F23CCAA88841/Inbox",
            "Inbox",
            "Google",
            Some("ada@example.com"),
        ),
        (
            "imap://83454453-AB44-448A-8C21-F23CCAA88842/Inbox",
            "Inbox",
            "Google",
            Some("zoe@example.com"),
        ),
        (
            "imap://83454453-AB44-448A-8C21-F23CCAA88843/Junk",
            "Junk",
            "83454453-AB44-448A-8C21-F23CCAA88843",
            None,
        ),
        ("local:///Saved", "Saved", "On My Mac", None),
    ];
    let listed = rows.map(|(id, title, account, address)| ScopeChoice {
        id: id.into(),
        label: title.into(),
        account: Some(account.into()),
        kind: None,
        detail: address.map(str::to_owned),
    });
    let offer = build(
        &Reach {
            stores: vec![Token::Mail.as_str().into()],
            ..reach()
        },
        Platform::MacOs,
        Surface::Card,
        |_| None,
        |_| ready(Ok(listed.to_vec())),
    )
    .await
    .unwrap();
    let options = &offer.card_picks.sections[0].options;
    assert_eq!(
        options
            .iter()
            .map(|option| option.label.english())
            .collect::<Vec<_>>(),
        [
            "iCloud · Archive",
            "iCloud · Inbox",
            "Work Exchange · Inbox/Invoices",
            "Google (ada@example.com) · Inbox",
            "Google (zoe@example.com) · Inbox",
            "Another account · Junk",
            "On My Mac · Saved",
        ]
    );
    assert!(contains_uuid(rows[0].0), "UUID search positive control");
    let wire = serde_json::to_string(&offer.card_picks).unwrap();
    assert!(!contains_uuid(&wire), "{wire}");
    for (option, (id, _, _, _)) in options.iter().zip(rows) {
        assert_eq!(option.detail, None);
        assert_eq!(
            offer.target("mailbox", &option.id),
            Some(&Target::Store {
                token: Token::Mail,
                id: id.into()
            })
        );
    }
}

#[tokio::test]
async fn a_choice_detail_rides_on_its_option_and_is_absent_otherwise() {
    let reach = Reach {
        mail_address: false,
        stores: vec![
            Token::Calendar.as_str().into(),
            Token::Messages.as_str().into(),
        ],
        ..reach()
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |token| {
            ready(Ok(vec![ScopeChoice {
                detail: (token == Token::Messages).then(|| "ada@example.com".into()),
                id: "work".into(),
                label: "Work".into(),
                kind: None,
                account: None,
            }]))
        },
    )
    .await
    .unwrap();
    let sections = serde_json::to_value(&offer.card_picks).unwrap();
    let options: Vec<_> = sections["sections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|section| (section["key"].clone(), section["options"][0].clone()))
        .collect();
    assert_eq!(
        options,
        [
            (
                json!("calendar"),
                json!({"id": store_option_id(Token::Calendar, Platform::MacOs, "work"), "label": "Work"})
            ),
            (
                json!("conversation"),
                json!({"id": store_option_id(Token::Messages, Platform::MacOs, "work"), "label": "Work",
                    "detail": "ada@example.com"})
            ),
        ]
    );
}

#[test]
fn store_option_ids_fit_cingulates_grammar_and_are_pinned_to_source_bytes() {
    let outlook = "QXV0b0FyY2hpdmVkTWFpbGJveElk.QWxwaGFCZXRhR2FtbWFFbnRyeUlk";
    let eds = "EDS-Calendar-UID";
    assert_eq!(
        store_option_id(Token::Calendar, Platform::Windows, outlook),
        "sae89c683434f3328e241a1fd"
    );
    assert_eq!(
        store_option_id(Token::Calendar, Platform::Windows, eds),
        "s898b9c42b6ecab7008ef9553"
    );
    assert_ne!(
        store_option_id(Token::Calendar, Platform::Windows, eds),
        store_option_id(Token::Reminders, Platform::Windows, eds)
    );
}

#[tokio::test]
async fn duplicate_store_options_refuse_the_whole_offer() {
    let reach = Reach {
        mail_address: false,
        stores: vec![Token::Calendar.as_str().into()],
        ..reach()
    };
    let choice = |label: &str| ScopeChoice {
        id: "same-id".into(),
        label: label.into(),
        account: None,
        kind: None,
        detail: None,
    };
    let error = build(
        &reach,
        Platform::Linux,
        Surface::Settings,
        |_| None,
        |_| ready(Ok(vec![choice("First"), choice("Second")])),
    )
    .await
    .unwrap_err();
    assert_eq!(error.code(), Some("ability_store_unavailable"));
    assert_eq!(
        error,
        PickError::StoreUnavailable {
            token: Token::Calendar.as_str().into(),
            reason: "choice_id_collision",
        }
    );
}

#[tokio::test]
async fn digest_ignores_the_display_only_item_noun() {
    use cerebellum_ability::canonical::canonical_json_bytes;
    use sha2::{Digest, Sha256};

    let reach = Reach {
        mail_address: false,
        app_commands: vec![],
        apps: vec![AppReach {
            title: "Editor".into(),
            macos: Some(MacosIdentity {
                bundle_id: "com.example.editor".into(),
                team_id: None,
            }),
            windows: None,
            linux: None,
        }],
        sites: vec!["https://example.com".into()],
        stores: vec![Token::Calendar.as_str().into()],
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |_| {
            ready(Ok(vec![ScopeChoice {
                id: "work".into(),
                label: "Work".into(),
                kind: None,
                account: None,
                detail: None,
            }]))
        },
    )
    .await
    .unwrap();
    let full = serde_json::to_value(&offer.card_picks).unwrap();
    let sections = full["sections"].as_array().unwrap();
    assert!(!sections.is_empty());
    for section in sections {
        assert!(
            section
                .get("item_noun")
                .is_some_and(|noun| noun.is_string()),
            "every card section carries a noun: {section}",
        );
    }
    let mut stripped = full.clone();
    for section in stripped["sections"].as_array_mut().unwrap() {
        section.as_object_mut().unwrap().remove("item_noun");
    }
    let without_noun = format!(
        "sha256:{:x}",
        Sha256::digest(canonical_json_bytes(&stripped))
    );
    assert_eq!(offer.picks_digest, without_noun);
}

#[tokio::test]
async fn every_item_noun_matches_cingulates_grammar() {
    let reach = Reach {
        mail_address: false,
        app_commands: vec![],
        apps: vec![AppReach {
            title: "Editor".into(),
            macos: Some(MacosIdentity {
                bundle_id: "com.example.editor".into(),
                team_id: None,
            }),
            windows: None,
            linux: None,
        }],
        sites: vec!["https://example.com".into()],
        stores: Platform::MacOs
            .tokens()
            .iter()
            .map(|token| token.as_str().into())
            .collect(),
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |_| {
            ready(Ok(vec![ScopeChoice {
                id: "work".into(),
                label: "Work".into(),
                kind: None,
                account: None,
                detail: None,
            }]))
        },
    )
    .await
    .unwrap();
    let sections = serde_json::to_value(&offer.card_picks).unwrap();
    let sections = sections["sections"].as_array().unwrap();
    assert!(!sections.is_empty());
    for section in sections {
        let noun = section["item_noun"].as_str().unwrap();
        assert!(
            (1..=40).contains(&noun.len()),
            "noun {noun:?} is 1 to 40 characters",
        );
        assert!(
            noun.bytes()
                .all(|byte| byte == b' ' || byte.is_ascii_lowercase()),
            "noun {noun:?} is lowercase letters with single spaces",
        );
        assert!(
            !noun.starts_with(' ') && !noun.ends_with(' ') && !noun.contains("  "),
            "noun {noun:?} has no leading, trailing or doubled spaces",
        );
    }
}

#[tokio::test]
async fn a_covering_store_section_offers_all_first_preselected_exclusive_and_searchable() {
    let reach = Reach {
        mail_address: false,
        stores: vec![
            Token::Messages.as_str().into(),
            Token::Calendar.as_str().into(),
        ],
        ..reach()
    };
    let choice = |id: &str, label: &str, detail: Option<&str>| ScopeChoice {
        id: id.into(),
        label: label.into(),
        kind: None,
        account: None,
        detail: detail.map(str::to_owned),
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |token| {
            ready(Ok(match token {
                Token::Messages => vec![
                    choice("h:+15550000001", "zed", Some("+15550000001")),
                    choice("h:+15550000002", "+15550000002", None),
                    choice("all", "All chats", None),
                    choice("h:ada@example.com", "Ada", Some("ada@example.com")),
                    choice("h:+15551234567", "Ada", Some("+15551234567")),
                ],
                _ => vec![choice("work", "Work", None)],
            }))
        },
    )
    .await
    .unwrap();
    let id = |source: &str| store_option_id(Token::Messages, Platform::MacOs, source);
    let section = |key: &str| {
        json!(offer
            .card_picks
            .sections
            .iter()
            .find(|section| section.key == key)
            .unwrap())
    };
    assert_eq!(
        section("conversation"),
        json!({
            "key":"conversation", "kind":"ability.store.conversation",
            "label":"Chats it may read", "min":0, "max":5, "item_noun":"chat",
            "default":[id("all")], "exclusive":[id("all")], "searchable":true,
            "empty":"No chats yet.",
            "options":[
                {"id":id("all"), "label":"All chats"},
                {"id":id("h:+15550000002"), "label":"+15550000002", "detail":"No matching contact"},
                {"id":id("h:+15551234567"), "label":"Ada", "detail":"+15551234567"},
                {"id":id("h:ada@example.com"), "label":"Ada", "detail":"ada@example.com"},
                {"id":id("h:+15550000001"), "label":"zed", "detail":"+15550000001"}
            ]
        })
    );
    // A container section carries none of the optional members.
    let calendar = section("calendar");
    for member in ["default", "exclusive", "searchable", "empty"] {
        assert!(calendar.get(member).is_none(), "{member}");
    }
    assert!(calendar["options"][0].get("detail").is_none());
}

#[tokio::test]
async fn a_covering_store_section_never_offers_more_than_a_thousand_options() {
    let reach = Reach {
        mail_address: false,
        stores: vec![Token::Messages.as_str().into()],
        ..reach()
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |_| {
            ready(Ok((0..1_500)
                .map(|n| ScopeChoice {
                    id: format!("h:{n:04}"),
                    label: format!("{n:04}"),
                    kind: None,
                    account: None,
                    detail: None,
                })
                .chain([ScopeChoice {
                    id: "all".into(),
                    label: "All chats".into(),
                    kind: None,
                    account: None,
                    detail: None,
                }])
                .collect()))
        },
    )
    .await
    .unwrap();
    let section = &offer.card_picks.sections[0];
    assert_eq!(section.options.len(), MAX_SECTION_OPTIONS);
    // Every option is listed, but a grant binds at most `MAX_BOUND_IDS` of them.
    assert_eq!(section.max, MAX_BOUND_IDS);
    assert_eq!(section.options[0].label.english(), "All chats");
    assert_eq!(
        section.options[MAX_SECTION_OPTIONS - 1].label.english(),
        "0998"
    );
}

#[test]
fn the_changed_macos_scope_hashes_its_saved_name_and_every_other_id_is_unchanged() {
    // An earlier offer hashed the token itself; these pins are those ids.
    let earlier = |token: Token, id: &str| {
        let digest = format!("{:x}", Sha256::digest(format!("{}\n{id}", token.as_str())));
        format!("s{}", &digest[..24])
    };
    assert_eq!(earlier(Token::Messages, "all"), "scec888f7770abf4b837a4722");
    assert_eq!(earlier(Token::Mail, "work"), "s16d2369ca16ef0ce5c5d4cc0");
    // On macOS, Messages picks changed meaning: the same source id, even `all`,
    // gets a different option id from the private saved name.
    assert_eq!(
        store_option_id(Token::Messages, Platform::MacOs, "all"),
        "sfa7622bc7dca556607092fc1"
    );
    // Every other scope keeps its ids, Mail's mailboxes included.
    for platform in [Platform::MacOs, Platform::Windows, Platform::Linux] {
        for token in [
            Token::Calendar,
            Token::Reminders,
            Token::Contacts,
            Token::Mail,
        ] {
            assert_eq!(
                store_option_id(token, platform, "work"),
                earlier(token, "work"),
                "{platform:?} {token:?}"
            );
        }
    }
}

fn numbered(count: usize, with_all: bool) -> Vec<ScopeChoice> {
    let choice = |id: String, label: String| ScopeChoice {
        id,
        label,
        kind: None,
        account: None,
        detail: None,
    };
    let mut choices: Vec<_> = (0..count)
        .map(|n| choice(format!("h:{n:03}"), format!("{n:03}")))
        .collect();
    if with_all {
        choices.push(choice("all".into(), "All chats".into()));
    }
    choices
}

#[tokio::test]
async fn a_store_section_lists_every_option_but_asks_for_at_most_the_bound_limit() {
    let app = |title: &str| AppReach {
        title: title.into(),
        macos: Some(MacosIdentity {
            bundle_id: format!("com.example.{title}"),
            team_id: None,
        }),
        windows: None,
        linux: None,
    };
    let reach = Reach {
        mail_address: false,
        app_commands: vec![],
        apps: (0..70).map(|n| app(&format!("app{n:02}"))).collect(),
        sites: (0..70)
            .map(|n| format!("https://site{n:02}.example"))
            .collect(),
        stores: vec![
            Token::Messages.as_str().into(),
            Token::Calendar.as_str().into(),
        ],
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |token| {
            ready(Ok(match token {
                Token::Messages => numbered(80, true),
                _ => numbered(MAX_BOUND_IDS + 1, false),
            }))
        },
    )
    .await
    .unwrap();
    let section = |key: &str| {
        offer
            .card_picks
            .sections
            .iter()
            .find(|section| section.key == key)
            .unwrap()
    };
    // Apps and sites still ask for up to every option.
    for key in ["apps", "sites"] {
        assert_eq!((section(key).options.len(), section(key).max), (70, 70));
    }
    for (key, listed) in [("conversation", 81), ("calendar", MAX_BOUND_IDS + 1)] {
        assert_eq!(
            (section(key).options.len(), section(key).max),
            (listed, listed.min(MAX_BOUND_IDS)),
            "{key}"
        );
    }

    // The limit was already enforced: the most a grant binds still maps, and
    // one more is still refused as too many picks rather than not offered.
    for key in ["conversation", "calendar"] {
        let people: Vec<_> = section(key)
            .options
            .iter()
            .filter(|option| option.label.english() != "All chats")
            .map(|option| option.id.clone())
            .collect();
        let picks = |count: usize| [(key.to_owned(), people[..count].to_vec())].into();
        let max = people.len().min(MAX_BOUND_IDS);
        let mapped = crate::ability_grants::turn_on::map_picks(&offer, &picks(max)).unwrap();
        assert_eq!(mapped.stores.values().next().unwrap().len(), max);
        if people.len() > max {
            assert_eq!(
                crate::ability_grants::turn_on::map_picks(&offer, &picks(max + 1)),
                Err(crate::ability_grants::turn_on::Settlement::TooManyPicks),
                "{key}"
            );
        }
    }
}

#[tokio::test]
async fn without_defaults_clears_only_the_named_sections_and_rehashes_the_offer() {
    let reach = Reach {
        mail_address: false,
        stores: vec![
            Token::Messages.as_str().into(),
            Token::Calendar.as_str().into(),
        ],
        ..reach()
    };
    let fresh = build(
        &reach,
        Platform::MacOs,
        Surface::Settings,
        |_| None,
        |token| ready(Ok(numbered(2, token == Token::Messages))),
    )
    .await
    .unwrap();
    let mut offer = fresh.clone();
    offer.without_defaults(&[Token::Calendar]);
    assert_eq!(offer, fresh, "a section without a default is unchanged");

    offer.without_defaults(&[Token::Messages]);
    let conversation = &offer.card_picks.sections[1];
    assert_eq!(conversation.key, "conversation");
    assert!(conversation.default.is_empty());
    assert_eq!(
        conversation.exclusive,
        fresh.card_picks.sections[1].exclusive
    );
    assert_ne!(offer.picks_digest, fresh.picks_digest);
    assert_eq!(offer.picks_digest, picks_digest(&offer.card_picks));
}

const FAMILY: &str = "👩\u{200d}👩\u{200d}👧 Family";

/// Names a store can hold that no label may carry, and how each is shown.
/// `None` means nothing readable is left.
const NAMES: [(&str, Option<&str>); 8] = [
    ("Ada\nLovelace", Some("Ada Lovelace")),
    ("Bea\tBaker", Some("Bea Baker")),
    ("Cy\u{2028}Carter", Some("Cy Carter")),
    (" Dee ", Some("Dee")),
    ("   ", None),
    ("\u{200f}\u{200e}", None),
    ("\u{200f}דנה", Some("\u{200f}דנה")),
    (FAMILY, Some(FAMILY)),
];

fn named(token: Token) -> Vec<ScopeChoice> {
    NAMES
        .iter()
        .enumerate()
        .map(|(n, (name, _))| ScopeChoice {
            id: match token {
                Token::Messages => format!("h:+1555000000{n}"),
                _ => format!("source-{n}"),
            },
            label: (*name).into(),
            kind: None,
            account: None,
            detail: (token == Token::Messages).then(|| format!("+1555000000{n}")),
        })
        .chain((token == Token::Messages).then(|| card_text::covering_choice("all")))
        .collect()
}

/// Every built-in ability's turn-on card, built from a source full of
/// unshowable names, passes the Approvals decoder's rules. The Messages card
/// passes because it holds "All chats" and nothing the source listed; the
/// settings offer of the same listing is refused by those rules.
#[tokio::test]
async fn every_built_in_turn_on_card_passes_the_approvals_decoder() {
    use crate::cingulate_client::{card, double::card_picks::decode};
    use cerebellum_ability::package::{builtin_manifest, parse_builtin};

    for token in [
        Token::Calendar,
        Token::Reminders,
        Token::Contacts,
        Token::Messages,
        Token::Mail,
    ] {
        let package = parse_builtin(builtin_manifest(token)).unwrap();
        let reach = Reach {
            mail_address: false,
            stores: vec![token.as_str().into()],
            ..reach()
        };
        let offer = async |surface| {
            build(
                &reach,
                Platform::MacOs,
                surface,
                |_| None,
                |token| ready(Ok(named(token))),
            )
            .await
            .unwrap()
        };
        let on_card = offer(Surface::Card).await;
        let (_, request) = card::ability_turn_on("agent", None, &package, &on_card);
        decode(&request.params["card_picks"]).unwrap_or_else(|error| panic!("{token:?}: {error}"));

        let settings = offer(Surface::Settings).await;
        let prompt = request.params["prompt"].as_str().unwrap();
        let specific = "\nTo choose specific people instead, turn Messages on in Abilities.";
        if token == Token::Messages {
            assert_eq!(
                request.params["card_picks"],
                json!({"sections":[{
                    "key":"conversation", "kind":"ability.store.conversation",
                    "label":"Chats it may read", "item_noun":"chat", "min":1, "max":1,
                    "options":[{"id":store_option_id(token, Platform::MacOs, "all"),
                        "label":"All chats"}],
                }]})
            );
            assert!(prompt.ends_with(specific), "{prompt}");
            assert_eq!(
                decode(&json!(settings.card_picks)),
                Err("section has unknown member default".into())
            );
            assert_ne!(settings.picks_digest, on_card.picks_digest);
        } else {
            assert!(!prompt.contains(specific), "{prompt}");
            // A container store offers the same picks in both places.
            assert_eq!(settings, on_card);
        }
    }
}

#[tokio::test]
async fn every_settings_label_and_detail_can_be_shown_and_unshowable_addresses_are_left_out() {
    let settings = async |token: Token, listed: Vec<ScopeChoice>| {
        build(
            &Reach {
                mail_address: false,
                stores: vec![token.as_str().into()],
                ..reach()
            },
            Platform::MacOs,
            Surface::Settings,
            |_| None,
            |_| ready(Ok(listed.clone())),
        )
        .await
        .unwrap()
    };
    let shown = |offer: &OfferedPicks, token: Token, id: &str| {
        let id = store_option_id(token, Platform::MacOs, id);
        let option = offer.card_picks.sections[0]
            .options
            .iter()
            .find(|option| option.id == id)?;
        assert!(is_label(option.label.english()), "{:?}", option.label);
        assert!(option
            .detail
            .as_ref()
            .is_none_or(|detail| is_label(detail.english())));
        Some((
            option.label.english().to_owned(),
            option
                .detail
                .as_ref()
                .map(|detail| detail.english().to_owned()),
        ))
    };

    let mut listed = named(Token::Messages);
    let unshowable = |id: &str, label: &str, detail: Option<&str>| ScopeChoice {
        id: id.into(),
        label: label.into(),
        kind: None,
        account: None,
        detail: detail.map(str::to_owned),
    };
    // Cleaning an address would show one that is not the one granted.
    let long = "9".repeat(201);
    let refused = [
        unshowable("h:a", "Eve", Some("eve\n@example.com")),
        unshowable("h:b", "Eve", Some("eve\u{2028}@example.com")),
        unshowable("h:c", "Eve", Some(&long)),
        unshowable("h:d", "eve\t@example.com", None),
        // An invisible character makes it look like another address.
        unshowable("h:e", "Boss", Some("boss@example.com\u{200b}")),
        unshowable("h:f", "boss\u{202e}@example.com", None),
    ];
    listed.extend(refused.clone());
    let offer = settings(Token::Messages, listed).await;
    for (n, (name, label)) in NAMES.iter().enumerate() {
        let address = format!("+1555000000{n}");
        assert_eq!(
            shown(&offer, Token::Messages, &format!("h:{address}")),
            // A name with nothing left falls back to the address.
            Some((
                label.map_or_else(|| address.clone(), str::to_owned),
                Some(address)
            )),
            "{name:?}"
        );
    }
    for choice in refused {
        assert_eq!(shown(&offer, Token::Messages, &choice.id), None);
    }
    assert_eq!(offer.card_picks.sections[0].options.len(), NAMES.len() + 1);

    // A calendar has no address; its account, then its id, stand in.
    let mut listed = named(Token::Calendar);
    listed[4].account = Some("Work\naccount".into());
    let offer = settings(Token::Calendar, listed).await;
    for (n, (name, label)) in NAMES.iter().enumerate() {
        let expected = match (label, n) {
            (Some(label), _) => (*label).to_owned(),
            (None, 4) => "Work account".to_owned(),
            (None, _) => format!("source-{n}"),
        };
        assert_eq!(
            shown(&offer, Token::Calendar, &format!("source-{n}")),
            Some((expected, None)),
            "{name:?}"
        );
    }
}

#[tokio::test]
async fn an_address_in_no_contact_says_so_without_changing_any_label() {
    let listed = [
        ("all", "All chats", None),
        ("h:All chats", "All chats", None),
        ("h:Mom", "Mom", None),
        ("h:+15550000001", "Mom", Some("+15550000001")),
        // Contacts couldn't be read for this one: no line, not a false one.
        ("h:+15550000002", "+15550000002", Some("")),
    ]
    .map(|(id, label, detail): (_, _, Option<&str>)| ScopeChoice {
        id: id.into(),
        label: label.into(),
        kind: None,
        account: None,
        detail: detail.map(str::to_owned),
    });
    let offer = async |token: Token, surface| {
        let offer = build(
            &Reach {
                mail_address: false,
                stores: vec![token.as_str().into()],
                ..reach()
            },
            Platform::MacOs,
            surface,
            |_| None,
            |_| ready(Ok(listed.to_vec())),
        )
        .await
        .unwrap();
        let options = &offer.card_picks.sections[0].options;
        options
            .iter()
            .map(|option| {
                (
                    option.label.english().to_owned(),
                    option
                        .detail
                        .as_ref()
                        .map(|detail| detail.english().to_owned()),
                )
            })
            .collect::<Vec<_>>()
    };
    let shown = |rows: &[(&str, Option<&str>)]| -> Vec<_> {
        rows.iter()
            .map(|(label, detail)| ((*label).to_owned(), detail.map(str::to_owned)))
            .collect()
    };
    assert_eq!(
        offer(Token::Messages, Surface::Settings).await,
        shown(&[
            ("All chats · 1", None),
            ("+15550000002", None),
            ("All chats · 2", Some("No matching contact")),
            ("Mom", Some("+15550000001")),
            ("Mom", Some("No matching contact")),
        ])
    );
    assert_eq!(
        offer(Token::Messages, Surface::Card).await,
        shown(&[("All chats", None)])
    );
    // Only a store whose picks are addresses says it.
    assert!(offer(Token::Mail, Surface::Settings)
        .await
        .iter()
        .all(|(_, detail)| detail.as_deref() != Some("No matching contact")));
}

/// What tells two long names apart must survive the length limit.
#[tokio::test]
async fn long_repeated_names_stay_distinct_within_the_label_limit() {
    let long = "é".repeat(150);
    let listed: Vec<_> = (0..12)
        .map(|n| ScopeChoice {
            id: format!("source-{n:02}"),
            label: long.clone(),
            kind: None,
            account: (n % 2 == 0).then(|| "Work".into()),
            detail: None,
        })
        .collect();
    let offer = build(
        &Reach {
            mail_address: false,
            stores: vec![Token::Mail.as_str().into()],
            ..reach()
        },
        Platform::MacOs,
        Surface::Card,
        |_| None,
        |_| ready(Ok(listed.clone())),
    )
    .await
    .unwrap();
    let labels: std::collections::BTreeSet<_> = offer.card_picks.sections[0]
        .options
        .iter()
        .map(|option| option.label.english())
        .collect();
    assert_eq!(labels.len(), 12);
    assert!(labels.iter().all(|label| is_label(label)), "{labels:?}");
}

/// A person who switches on an ability on a new computer needs the next step,
/// whether or not the store's own data service is there.
#[test]
fn a_store_without_data_says_what_to_open_or_install() {
    for (token, app) in [
        (Token::Mail, "Apple Mail"),
        (Token::Messages, "Messages"),
        (Token::Calendar, "GNOME Calendar"),
        (Token::Reminders, "Evolution"),
        (Token::Contacts, "GNOME Contacts"),
    ] {
        for reason in ["source_missing", "data_service_missing"] {
            let remedy = PickError::unavailable(token.as_str(), reason)
                .remedy()
                .unwrap();
            assert!(remedy.contains(app), "{remedy}");
            assert!(remedy.ends_with("Then try again."), "{remedy}");
        }
    }
    assert_eq!(
        PickError::unavailable(Token::Mail.as_str(), "helper_timeout").remedy(),
        None
    );
}

/// What the built-in abilities that command an app show before they are on.
#[tokio::test]
async fn a_card_with_app_commands_names_its_own_app() {
    use crate::{ability_grants::turn_on::AbilityVersion, cingulate_client::card};
    use cerebellum_ability::package::{parse_builtin, MAIL_DRAFTS, PHOTOSHOP_EXPORT};

    for (name, title, more, heading, options) in [
        (
            MAIL_DRAFTS,
            "Writing in Apple Mail",
            "
It can read, and press, fill and type.",
            "Writing in Apple Mail",
            json!([
                {"id": "create_draft", "label": "Create draft emails in Mail"},
                {"id": "send", "label": "Send emails with Mail"},
            ]),
        ),
        (
            PHOTOSHOP_EXPORT,
            "Photoshop export",
            "\nSaves an open Photoshop document as a picture in Pictures › Alfonso.\nmacOS asks once whether Browser and Computer Use may control Photoshop.",
            "Photoshop commands",
            json!([
                {"id": "documents", "label": "See the names of documents open in Photoshop"},
                {"id": "export", "label": "Export an open Photoshop document to Pictures › Alfonso"},
            ]),
        ),
    ] {
        let builtin = cerebellum_ability::package::HOST_BUILTINS
            .iter()
            .find(|builtin| builtin.name == name)
            .unwrap();
        let package = parse_builtin(builtin.manifest).unwrap();
        let reach = AbilityVersion::from_package(&package).reach;
        for surface in [Surface::Card, Surface::Settings] {
            let no_stores = |_| ready(Ok(vec![]));
            let offer = build(&reach, Platform::MacOs, surface, |_| None, no_stores)
                .await
                .unwrap();
            assert_eq!(
                json!(offer.card_picks),
                json!({"sections": [{
                    "key": "app_commands", "kind": "ability.app_commands",
                    "label": heading, "item_noun": "command", "min": 2, "max": 2,
                    "options": options,
                }]}),
                "{name}, {surface:?}"
            );
            let (_, request) = card::ability_turn_on("agent", None, &package, &offer);
            assert_eq!(request.params["title"], format!("Allow {title}?"));
            assert_eq!(request.params["target"]["label"], title);
            assert_eq!(
                request.params["prompt"],
                format!(
                    "@cortexkit · version {}{more}",
                    package.manifest()["version"].as_str().unwrap()
                )
            );
        }
    }
}

/// The heading above the commands names one app, so commands of two can't stand
/// under it.
#[tokio::test]
async fn commands_of_two_apps_are_refused_in_any_order() {
    use crate::ability_grants::turn_on::AbilityVersion;
    use cerebellum_ability::package::{
        parse_builtin, HOST_BUILTINS, MAIL_DRAFTS, PHOTOSHOP_EXPORT,
    };

    let reach = |name| {
        let builtin = HOST_BUILTINS.iter().find(|builtin| builtin.name == name);
        AbilityVersion::from_package(&parse_builtin(builtin.unwrap().manifest).unwrap()).reach
    };
    let (mail, photoshop) = (reach(MAIL_DRAFTS), reach(PHOTOSHOP_EXPORT));
    for (mut first, second) in [(mail.clone(), photoshop.clone()), (photoshop, mail)] {
        first.app_commands.extend(second.app_commands);
        for surface in [Surface::Card, Surface::Settings] {
            let no_stores = |_| ready(Ok(vec![]));
            let offer = build(&first, Platform::MacOs, surface, |_| None, no_stores).await;
            assert!(matches!(offer, Err(PickError::NothingToPick)));
        }
    }
}
