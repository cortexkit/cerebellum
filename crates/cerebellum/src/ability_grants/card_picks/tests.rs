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
            {"key":"apps", "kind":"ability.apps", "label":"Apps it may use", "min":0, "max":2, "options":[
                {"id":"1", "label":"com.example.editor"},
                {"id":"2", "label":"The Installed Editor · com.example.editor (REALTEAM)"}
            ]},
            {"key":"sites", "kind":"ability.sites", "label":"Sites it may open", "min":0, "max":2, "options":[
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
async fn store_sections_have_scope_keys_and_unmodified_choice_ids() {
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
            }]))
        },
    )
    .await
    .unwrap();
    for ((section, token), (key, label)) in offer.card_picks.sections.iter().zip(tokens).zip([
        ("calendar", "Calendars it may read"),
        ("group", "Contact groups it may read"),
        ("mailbox", "Mailboxes it may read"),
        ("conversation", "Chats it may read"),
        ("list", "Reminder lists it may read"),
    ]) {
        let id = format!("{key}_id");
        assert_eq!(
            (section.key, section.label, section.min, section.max),
            (key, label, 0, 1)
        );
        assert_eq!(section.kind, format!("ability.store.{key}"));
        assert_eq!(
            section.options,
            [PickOption {
                id: id.clone(),
                label: "Work".into()
            }]
        );
        assert_eq!(
            offer.target(key, &id),
            Some(&Target::Store {
                token,
                id: id.clone()
            })
        );
    }
}
