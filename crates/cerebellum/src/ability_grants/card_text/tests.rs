use super::*;
use crate::login_capture::vault::{BoxFuture, VaultReachError, VaultRoute};

struct Entorhinal(Option<&'static [u8]>);

impl CookieVault for Entorhinal {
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
    let name = read_name(&Entorhinal(Some(response)), "b").await;
    assert_eq!(title("Calendar", name.as_deref()), "Let Lin use Calendar?");
    assert_eq!(
        summary("Calendar", name.as_deref()),
        "Turn on Calendar for Lin"
    );

    for (reply, agent) in [
        (None, "b"),
        (Some(response.as_slice()), "absent"),
        (Some(b"invalid".as_slice()), "b"),
    ] {
        let name = read_name(&Entorhinal(reply), agent).await;
        assert_eq!(title("Calendar", name.as_deref()), "Allow Calendar?");
        assert_eq!(
            summary("Calendar", name.as_deref()),
            "Turn on Calendar for this Fonso"
        );
    }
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
    assert_eq!((ALLOW, DECLINE), ("Allow", "Decline"));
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
        store_options(Token::Mail, &choices)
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

#[test]
fn a_standing_approval_is_named_by_its_action_place_and_account() {
    for (operation, action, scope) in [
        (
            StoredOperation::RemindersComplete,
            "Mark reminders as done",
            "Mark reminders as done in the list “Home” (iCloud)",
        ),
        (
            StoredOperation::EventsCreate,
            "Create events",
            "Create events in the calendar “Home” (iCloud)",
        ),
        (
            StoredOperation::ContactsEdit,
            "Edit contacts",
            "Edit contacts in “Home” (iCloud)",
        ),
    ] {
        let labels = standing_rule_labels(operation, "Home", "iCloud");
        assert_eq!(labels, (action, scope.to_owned()));
    }
    // Names from the person's data can't break the line, and may be missing.
    let labels = standing_rule_labels(StoredOperation::EventsEdit, " Two\nlines ", "\n");
    assert_eq!(labels.1, "Edit events in the calendar “Two lines”");
    let labels = standing_rule_labels(StoredOperation::EventsEdit, "", "iCloud");
    assert_eq!(labels.1, "Edit events in the calendar “Untitled” (iCloud)");
}
