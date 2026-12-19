use std::future::ready;

use serde_json::json;

use super::*;
use crate::ability_grants::{AppReach, MacosIdentity};

fn reach() -> Reach {
    Reach {
        apps: vec![],
        sites: vec![],
        stores: vec![],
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
    let first = build(&reach, Platform::MacOs, name, |_| ready(Ok(vec![])))
        .await
        .unwrap();
    reach.apps.reverse();
    reach.sites.reverse();
    let second = build(&reach, Platform::MacOs, name, |_| ready(Ok(vec![])))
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
        build(&reach, Platform::Linux, name, |_| ready(Ok(vec![]))).await,
        Err(PickError::NothingToPick)
    );
}

#[tokio::test]
async fn every_choice_section_serializes_its_singular_item_noun() {
    let reach = Reach {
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
    let choices = json!(offer.choice_sections());
    let kinds_and_nouns: Vec<_> = choices
        .as_array()
        .unwrap()
        .iter()
        .map(|section| (section["kind"].as_str(), section["item_noun"].as_str()))
        .collect();
    assert_eq!(
        kinds_and_nouns,
        [
            (Some("ability.apps"), Some("app")),
            (Some("ability.sites"), Some("site")),
            (Some("ability.store.calendar"), Some("calendar")),
            (Some("ability.store.group"), Some("contact group")),
            (Some("ability.store.mailbox"), Some("account")),
            (Some("ability.store.conversation"), Some("conversation")),
            (Some("ability.store.list"), Some("reminder list")),
        ]
    );
}

#[tokio::test]
async fn digest_hashes_only_canonical_card_picks() {
    let reach = Reach {
        sites: vec!["https://example.com".into()],
        ..reach()
    };
    let offer = build(&reach, Platform::Linux, |_| None, |_| ready(Ok(vec![])))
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
        ("mailbox", "Accounts it may read"),
        ("conversation", "Chats it may read"),
        ("list", "Reminder lists it may read"),
    ]) {
        let source_id = format!("{key}_id");
        assert_eq!(
            (section.key, section.label, section.min, section.max),
            (key, label, 0, 1)
        );
        assert_eq!(section.kind, format!("ability.store.{key}"));
        let [option] = section.options.as_slice() else {
            panic!("expected one option")
        };
        assert_eq!(option.label, "Work");
        assert_eq!(option.id, store_option_id(token, &source_id));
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
async fn mail_offers_accounts_on_macos_and_outlook_folders_on_windows() {
    let reach = Reach {
        stores: vec![Token::Mail.as_str().into()],
        ..reach()
    };
    for (platform, label, noun) in [
        (Platform::MacOs, "Accounts it may read", "account"),
        (Platform::Windows, "Mailboxes it may read", "mailbox"),
    ] {
        let offer = build(
            &reach,
            platform,
            |_| None,
            |_| {
                ready(Ok(vec![ScopeChoice {
                    detail: None,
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
        assert_eq!(sections["sections"][0]["label"], label);
        assert_eq!(sections["sections"][0]["item_noun"], noun);
    }
}

#[tokio::test]
async fn a_choice_detail_rides_on_its_option_and_is_absent_otherwise() {
    let reach = Reach {
        stores: vec![Token::Calendar.as_str().into(), Token::Mail.as_str().into()],
        ..reach()
    };
    let offer = build(
        &reach,
        Platform::MacOs,
        |_| None,
        |token| {
            ready(Ok(vec![ScopeChoice {
                detail: (token == Token::Mail).then(|| "person@example.com".into()),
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
                json!({"id": store_option_id(Token::Calendar, "work"), "label": "Work"})
            ),
            (
                json!("mailbox"),
                json!({"id": store_option_id(Token::Mail, "work"), "label": "Work",
                    "detail": "person@example.com"})
            ),
        ]
    );
}

#[test]
fn store_option_ids_fit_cingulates_grammar_and_are_pinned_to_source_bytes() {
    let outlook = "QXV0b0FyY2hpdmVkTWFpbGJveElk.QWxwaGFCZXRhR2FtbWFFbnRyeUlk";
    let eds = "EDS-Calendar-UID";
    assert_eq!(
        store_option_id(Token::Calendar, outlook),
        "sae89c683434f3328e241a1fd"
    );
    assert_eq!(
        store_option_id(Token::Calendar, eds),
        "s898b9c42b6ecab7008ef9553"
    );
    assert_ne!(
        store_option_id(Token::Calendar, eds),
        store_option_id(Token::Reminders, eds)
    );
}

#[tokio::test]
async fn duplicate_store_options_refuse_the_whole_offer() {
    let reach = Reach {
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
        |_| None,
        |token| {
            ready(Ok(match token {
                Token::Messages => vec![
                    choice("p:zed", "zed", Some("+15550000001")),
                    choice("h:+15550000002", "+15550000002", None),
                    choice("all", "All chats", None),
                    choice("p:ada", "Ada", Some("ada@example.com, (555) 123-4567")),
                ],
                _ => vec![choice("work", "Work", None)],
            }))
        },
    )
    .await
    .unwrap();
    let id = |source: &str| store_option_id(Token::Messages, source);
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
            "label":"Chats it may read", "min":0, "max":4, "item_noun":"conversation",
            "default":[id("all")], "exclusive":[id("all")], "searchable":true,
            "empty":"No chats yet.",
            "options":[
                {"id":id("all"), "label":"All chats"},
                {"id":id("h:+15550000002"), "label":"+15550000002"},
                {"id":id("p:ada"), "label":"Ada", "detail":"ada@example.com, (555) 123-4567"},
                {"id":id("p:zed"), "label":"zed", "detail":"+15550000001"}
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
        stores: vec![Token::Messages.as_str().into()],
        ..reach()
    };
    let offer = build(
        &reach,
        Platform::MacOs,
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
    assert_eq!(section.max, MAX_SECTION_OPTIONS);
    assert_eq!(section.options[0].label, "All chats");
    assert_eq!(section.options[MAX_SECTION_OPTIONS - 1].label, "0998");
}
