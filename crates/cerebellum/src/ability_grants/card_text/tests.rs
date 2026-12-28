use super::*;
use crate::login_capture::vault::{BoxFuture, VaultReachError, VaultRoute};

struct Entorhinal(Option<&'static [u8]>);

impl Opener for Entorhinal {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
        Box::pin(async { Ok(Box::new(Entorhinal(self.0)) as Box<dyn VaultRoute>) })
    }
}

impl VaultRoute for Entorhinal {
    fn call<'a>(
        &'a mut self,
        request: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
        Box::pin(async move {
            assert_eq!(request, br#"{"method":"agent.fleet_identity","params":{}}"#);
            self.0
                .map(<[u8]>::to_vec)
                .ok_or(VaultReachError::CallFailed { code: None })
        })
    }
}

#[tokio::test]
async fn title_and_summary_use_fleet_identity_or_the_same_fallback() {
    let response = br#"{"result":{"token":"fleet","agents":[{"agentId":"a","displayName":"Ada"},{"agentId":"b","displayName":"Lin"}]}}"#;
    let title = |name: Option<&str>| {
        let ability = Ability {
            id: "@cortexkit/ability-calendar".into(),
            title: "Calendar".into(),
        };
        let fonso = name.map(|name| Fonso {
            id: "b".into(),
            name: name.into(),
        });
        super::title(ability, fonso).english()
    };
    let name = FleetIdentity::for_test(Entorhinal(Some(response)))
        .name("b")
        .await;
    assert_eq!(title(name.as_deref()), "Let Lin use Calendar?");
    assert_eq!(
        summary("Calendar", name.as_deref()),
        "Turn on Calendar for Lin"
    );

    for (reply, agent) in [
        (None, "b"),
        (Some(response.as_slice()), "absent"),
        (Some(b"invalid".as_slice()), "b"),
    ] {
        let name = FleetIdentity::for_test(Entorhinal(reply)).name(agent).await;
        assert_eq!(title(name.as_deref()), "Allow Calendar?");
        assert_eq!(
            summary("Calendar", name.as_deref()),
            "Turn on Calendar for this Fonso"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn fleet_identity_opens_on_read_for_at_most_one_second() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    struct Unavailable(Arc<AtomicUsize>);
    impl Opener for Unavailable {
        fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
            match self.0.fetch_add(1, Ordering::SeqCst) {
                0 => Box::pin(std::future::pending()),
                _ => Box::pin(async { Err(VaultReachError::Unreachable) }),
            }
        }
    }

    let opened = Arc::new(AtomicUsize::new(0));
    let identity = FleetIdentity::new(Box::new(Unavailable(Arc::clone(&opened))));
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    let start = tokio::time::Instant::now();
    assert_eq!(identity.name("a").await, None);
    assert_eq!(opened.load(Ordering::SeqCst), 1);
    assert_eq!(start.elapsed(), Duration::from_secs(1));
    let start = tokio::time::Instant::now();
    assert_eq!(identity.name("a").await, None);
    assert_eq!(opened.load(Ordering::SeqCst), 2);
    assert!(start.elapsed().is_zero());
}

#[tokio::test]
async fn a_name_loses_characters_the_operator_confirmation_refuses() {
    let named = |name: &str| {
        let response = serde_json::to_vec(&serde_json::json!({
            "result": {"token": "fleet", "agents": [{"agentId": "a", "displayName": name}]}
        }));
        Vec::leak(response.unwrap())
    };
    for (name, shown) in [
        ("Lin\u{61c}\u{202e}a\u{180e}\u{206f}\u{fffb}", Some("Lina")),
        ("Ada\n Lovelace", Some("Ada · Lovelace")),
        ("\u{200f}\u{fff9}", None),
        ("لينا", Some("لينا")),
    ] {
        let name = read_name(&Entorhinal(Some(named(name))), "a").await;
        assert_eq!(name.as_deref(), shown);
    }
}

#[test]
fn publisher_and_authority_lines_have_exact_wording() {
    let prompt = |publisher, version, acts| {
        let lines = super::prompt(publisher, version, acts);
        lines.iter().map(Phrase::english).collect::<Vec<_>>()
    };
    assert_eq!(
        prompt("@cortexkit", "1.2.3", false),
        ["@cortexkit · version 1.2.3", "It can read."]
    );
    assert_eq!(
        prompt("@another", "2.0.0", true),
        [
            "@another · version 2.0.0",
            "Not audited by CortexKit.",
            "It can read, and press, fill and type."
        ]
    );
    assert_eq!(Phrase::Allow.english(), "Allow");
    assert_eq!(Phrase::Decline.english(), "Decline");
    assert_eq!(BUSY_REMEDY, "A turn-on card for this ability is already waiting. Answer it, or turn the ability on in this Fonso's settings.");
}

#[test]
fn app_labels_use_the_full_platform_identity() {
    let signed = MacosIdentity {
        bundle_id: "com.test.editor".into(),
        team_id: Some("EDITTEAM".into()),
    };
    let unsigned = MacosIdentity {
        team_id: None,
        ..signed.clone()
    };
    let windows = WindowsIdentity {
        publisher: "Example Publisher".into(),
        exe: "app.exe".into(),
    };
    let linux = LinuxIdentity {
        desktop_id: "org.example.Editor.desktop".into(),
    };
    assert_eq!(
        app_option(AppIdentity::MacOs(&signed), Some("Editor")),
        "Editor · com.test.editor (EDITTEAM)"
    );
    assert_eq!(
        app_option(AppIdentity::MacOs(&unsigned), None),
        "com.test.editor"
    );
    assert_eq!(
        app_option(AppIdentity::Windows(&windows), Some("Editor")),
        "Editor · Example Publisher app.exe"
    );
    assert_eq!(
        app_option(AppIdentity::Linux(&linux), None),
        "org.example.Editor.desktop"
    );
}

#[test]
fn store_labels_reserve_source_names_and_disambiguate_in_source_order() {
    fn labels(inputs: &[(&str, Option<&str>)]) -> Vec<String> {
        let choices = inputs
            .iter()
            .enumerate()
            .map(|(i, (label, account))| ScopeChoice {
                id: i.to_string(),
                label: (*label).into(),
                account: account.map(str::to_owned),
                kind: None,
                detail: None,
            })
            .collect::<Vec<_>>();
        store_options(Token::Calendar, &choices)
    }
    assert_eq!(
        labels(&[("Work", None), ("Work", Some("")), ("Work · 1", None)]),
        ["Work · 2", "Work · 3", "Work · 1"]
    );
    assert_eq!(
        labels(&[("Work", Some("Home")), ("Work", Some("Office"))]),
        ["Work · Home", "Work · Office"]
    );
    assert_eq!(
        labels(&[("Work", Some("iCloud")), ("Work", Some("iCloud"))]),
        ["Work · iCloud · 1", "Work · iCloud · 2"]
    );
    assert_eq!(
        labels(&[
            ("Work", Some("Home")),
            ("Work", Some("Office")),
            ("Work · Home", None)
        ]),
        ["Work · Home · 1", "Work · Office", "Work · Home · 2"]
    );
    assert_eq!(labels(&[("Work", Some("Home"))]), ["Work"]);
}

#[test]
fn mail_option_shortens_the_account_before_the_mailbox() {
    let name = "é".repeat(150);
    let title = format!("Inbox/{}", "Invoices/".repeat(12));
    let choice = |title: &str| ScopeChoice {
        id: "local:///mailbox".into(),
        label: title.into(),
        account: Some(name.clone()),
        kind: None,
        detail: None,
    };
    let label = &store_options(Token::Mail, &[choice(&title)])[0];
    let (shown_account, shown_title) = label.split_once(" · ").unwrap();
    assert_eq!(shown_title, title);
    assert!(shown_account.ends_with('…'));
    assert!(cerebellum_ability::label::is_label(label));

    let title = "入".repeat(100);
    let label = &store_options(Token::Mail, &[choice(&title)])[0];
    let (shown_account, shown_title) = label.split_once(" · ").unwrap();
    assert!(shown_account.starts_with(&"é".repeat(12)));
    assert!(shown_account.ends_with('…'));
    assert!(shown_title.ends_with('…'));
    assert!(cerebellum_ability::label::is_label(label));

    let mut shared_name = choice(&title);
    shared_name.detail = Some("ada@example.com".into());
    let label = &store_options(Token::Mail, &[shared_name])[0];
    let (shown_account, shown_title) = label.split_once(" · ").unwrap();
    assert!(shown_account.starts_with(&"é".repeat(12)));
    assert!(shown_account.ends_with(" (ada@example.com)"));
    assert!(shown_title.ends_with('…'));
    assert!(cerebellum_ability::label::is_label(label));
}

#[test]
fn messages_numbers_only_rows_with_the_same_name_and_address_line() {
    let choices: Vec<_> = [
        ("Ada", "ada@example.com"),
        ("Ada", "+15551234567"),
        ("Ada", "ada@example.com"),
        ("Ada · 1", "ada@example.com"),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, address))| ScopeChoice {
        id: i.to_string(),
        label: name.into(),
        detail: Some(address.into()),
        account: None,
        kind: None,
    })
    .collect();
    assert_eq!(
        store_options(Token::Messages, &choices),
        ["Ada · 2", "Ada", "Ada · 3", "Ada · 1"]
    );
}
