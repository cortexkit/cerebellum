//! Switching an ability on: each kind of list, with one, several and too many rows.

use std::future::ready;

use cerebellum_ability::{
    app_command::AppCommand,
    package::{builtin_manifest, load_dir, parse_builtin, Package},
    page::ScopeChoice,
    Platform, Token,
};
use cortexkit_test_support::ScratchDir;
use serde_json::json;

use super::Sample;
use crate::ability_grants::{
    card_picks::{self, OfferedPicks, Surface},
    AppCommandReach, AppReach, LinuxIdentity, MacosIdentity, Reach,
};
use crate::cingulate_client::card;

fn nothing() -> Reach {
    Reach {
        mail_address: false,
        app_commands: vec![],
        apps: vec![],
        sites: vec![],
        stores: vec![],
    }
}

/// A third-party ability whose card says CortexKit has not audited it.
fn foreign() -> Package {
    let folder = ScratchDir::new("card-samples");
    let path = folder.path().join("@acme/ability-window");
    std::fs::create_dir_all(&path).unwrap();
    let manifest = include_bytes!("../../../tests/fixtures/test-ability-package.json");
    std::fs::write(path.join("ability.json"), manifest).unwrap();
    let module = include_bytes!(
        "../../../../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample/module.wasm"
    );
    std::fs::write(path.join("module.wasm"), module).unwrap();
    load_dir(path).unwrap()
}

fn choice(id: &str, label: &str, account: Option<&str>, detail: Option<&str>) -> ScopeChoice {
    ScopeChoice {
        id: id.into(),
        label: label.into(),
        account: account.map(str::to_owned),
        kind: None,
        detail: detail.map(str::to_owned),
    }
}

fn offer(
    reach: &Reach,
    platform: Platform,
    surface: Surface,
    listed: &[ScopeChoice],
) -> OfferedPicks {
    let name = |identity: crate::ability_grants::card_text::AppIdentity<'_>| {
        use crate::ability_grants::card_text::AppIdentity;
        matches!(identity, AppIdentity::MacOs(app) if app.team_id.is_some())
            .then(|| "Editor".to_owned())
    };
    let built = card_picks::build(reach, platform, surface, name, |_| {
        ready(Ok(listed.to_vec()))
    });
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(built)
        .unwrap()
}

fn mailboxes() -> Vec<ScopeChoice> {
    let ada = Some("ada@example.com");
    vec![
        choice("account:a1", "iCloud", None, ada),
        choice("imap://a1/Inbox", "Inbox", Some("iCloud"), ada),
        choice("imap://a1/Junk", "Junk", Some("iCloud"), ada),
        choice("account:a2", "iCloud", None, Some("cedar@example.com")),
        choice(
            "imap://a2/Inbox",
            "Inbox",
            Some("iCloud"),
            Some("cedar@example.com"),
        ),
        choice("account:a3", "Google", None, None),
        choice("imap://a3/Inbox", "Inbox", Some("Google"), None),
        choice("account:a4", "Google", None, None),
        choice("imap://a4/Inbox", "Inbox", Some("Google"), None),
        choice("account:a5", "Another account 1", None, None),
        choice("imap://a5/Inbox", "Inbox", Some("Another account 1"), None),
        choice("account:a6", "Another account 2", None, None),
        choice(
            "imap://a6/\u{202e}",
            "\u{202e}",
            Some("Another account 2"),
            None,
        ),
        // Its name is only the key of the account, which says nothing to the person.
        choice("account:a7", "a7", None, None),
        choice("imap://a7/Inbox", "Inbox", Some("a7"), None),
        choice("local://m/Drafts", "Drafts", Some("m"), None),
        choice("imap://a8/Alone", "Alone", None, None),
    ]
}

fn sample(
    name: &'static str,
    package: &Package,
    fonso: Option<&str>,
    offer: &OfferedPicks,
) -> Sample {
    let (_, request) = card::ability_turn_on("agent-cedar", fonso, package, offer);
    Sample {
        name,
        kind: None,
        body: json!({"params": request.params, "words": request.words()}),
    }
}

pub(super) fn cards() -> Vec<Sample> {
    let mac = Platform::MacOs;
    let cedar = Some("Cedar");
    let built_in = |token| parse_builtin(builtin_manifest(token)).unwrap();
    let store = |token: Token| Reach {
        stores: vec![token.as_str().into()],
        ..nothing()
    };
    let several = [
        choice("one", "Work", None, None),
        choice("two", "Family", Some("iCloud"), None),
        choice("three", "Family", Some("Google"), None),
        choice(
            "four",
            "Ho[li]\u{202e}days\n(all)",
            None,
            Some("cedar@example.com"),
        ),
    ];
    let plain = |name, token, listed: &[ScopeChoice]| {
        let offered = offer(&store(token), mac, Surface::LayeredCard, listed);
        sample(name, &built_in(token), cedar, &offered)
    };
    let mail = |name, surface, platform, listed: &[ScopeChoice], fonso| {
        let offered = offer(&store(Token::Mail), platform, surface, listed);
        sample(name, &built_in(Token::Mail), fonso, &offered)
    };
    let many: Vec<_> = std::iter::once(choice("account:a1", "iCloud", None, None))
        .chain((0..600).map(|index| {
            let id = format!("imap://a1/Folder {index:03}");
            choice(&id, &format!("Folder {index:03}"), Some("iCloud"), None)
        }))
        .collect();
    let app = |title: &str, bundle: &str, team: Option<&str>| AppReach {
        title: title.into(),
        macos: Some(MacosIdentity {
            bundle_id: bundle.into(),
            team_id: team.map(str::to_owned),
        }),
        windows: None,
        linux: Some(LinuxIdentity {
            desktop_id: format!("{bundle}.desktop"),
        }),
    };
    let foreign = foreign();
    let reach = Reach {
        apps: vec![
            app("Editor", "com.example.Editor", Some("ABCDE12345")),
            app("Viewer", "com.example.Viewer", None),
        ],
        sites: vec!["https://example.com".into(), "https://example.org".into()],
        // An ability may only command one app.
        app_commands: [AppCommand::MailCreateDraft, AppCommand::MailSend]
            .into_iter()
            .map(|command| {
                let spec = command.spec();
                AppCommandReach {
                    platform: spec.platform.into(),
                    app: spec.app.into(),
                    command: spec.command.into(),
                    operation: "write".into(),
                    outside: spec.outside,
                }
            })
            .collect(),
        ..nothing()
    };
    let picks = offer(&reach, mac, Surface::LayeredCard, &[]);
    vec![
        plain("ability-one-calendar", Token::Calendar, &several[..1]),
        plain("ability-calendars", Token::Calendar, &several),
        plain("ability-one-reminder-list", Token::Reminders, &several[..1]),
        plain("ability-reminder-lists", Token::Reminders, &several),
        plain("ability-one-contact-group", Token::Contacts, &several[..1]),
        plain("ability-contact-groups", Token::Contacts, &several),
        plain("ability-chats", Token::Messages, &several),
        mail(
            "ability-one-mailbox",
            Surface::LayeredCard,
            mac,
            &mailboxes()[..2],
            None,
        ),
        mail(
            "ability-mailboxes",
            Surface::LayeredCard,
            mac,
            &mailboxes(),
            cedar,
        ),
        mail(
            "ability-mailboxes-in-a-flat-list",
            Surface::Card,
            mac,
            &mailboxes(),
            cedar,
        ),
        mail(
            "ability-mailboxes-on-linux",
            Surface::LayeredCard,
            Platform::Linux,
            &mailboxes()[1..3],
            cedar,
        ),
        mail(
            super::TOO_MANY_MAILBOXES,
            Surface::LayeredCard,
            mac,
            &many,
            cedar,
        ),
        sample("ability-of-another-publisher", &foreign, cedar, &picks),
        sample("ability-for-an-unnamed-fonso", &foreign, None, &picks),
    ]
}
