//! One card of every kind and choice, built by the functions that production calls,
//! with made-up names.
//!
//! `tests/fixtures/consent-card-samples-v1.json` holds what each card said when it
//! was recorded. A person decides by these texts, so none may change by accident.
//! After a deliberate change, a run with `CEREBELLUM_WRITE_CARD_SAMPLES` set to the
//! path of a copy of that file replaces the cards that this build can make.

use std::sync::Arc;

use cerebellum_ability::label::{app_name_or_identity, clean_publisher};
use cerebellum_core::artifact_bytes::sha256_hex;
use serde_json::{json, Map, Value};

use crate::cingulate_client::card::CardKind;
use crate::computer_grants::{
    self, AppCode, AppIdentity, AppIdentityUnreadable, AppProvenance, GrantNeed,
    ProcessApprovalReason,
};
use crate::launch_recovery::{ClearPreview, ProcessReading, ProfileEvidence, SingletonLockReading};

mod abilities;
mod websites;

const RECORDED: &str = include_str!("../../tests/fixtures/consent-card-samples-v1.json");

/// The id under which a macOS terminal is known. The samples show it on every
/// system, so that one recording serves all.
const TERMINAL: &str = "com.mitchellh.ghostty";
const CHAT_APP: &str = "com.tinyspeck.slackmacgap";

/// The same record on every system: each one identifies these two apps in its own way.
fn with_mac_identities(card: &str) -> String {
    card.replace(computer_grants::terminal_apps::FIXTURE, TERMINAL)
        .replace(computer_grants::CHAT_APP_FIXTURE, CHAT_APP)
}

pub(super) struct Sample {
    pub name: &'static str,
    /// `None` for a card that isn't made from a body: an email or an ability.
    pub kind: Option<CardKind>,
    pub body: Value,
}

/// A program with a publisher and a reason to approve only its running process.
struct Program {
    publisher: Option<String>,
    reason: ProcessApprovalReason,
}

impl AppCode for Program {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Err(AppIdentityUnreadable::NoReader)
    }
    fn satisfies(&self, _: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(false)
    }
    fn provenance(&self) -> AppProvenance {
        AppProvenance {
            publisher: self.publisher.clone(),
            identifier: None,
        }
    }
    fn process_approval_reason(&self) -> ProcessApprovalReason {
        self.reason
    }
}

fn app(name: &str, identity: &str) -> GrantNeed {
    published(
        name,
        identity,
        Some("Example Publisher"),
        ProcessApprovalReason::FilesCanChange,
    )
}

fn published(
    name: &str,
    identity: &str,
    publisher: Option<&str>,
    reason: ProcessApprovalReason,
) -> GrantNeed {
    GrantNeed::App {
        bundle_identity: identity.into(),
        display_name: app_name_or_identity(name, identity),
        code: Arc::new(Program {
            publisher: publisher.and_then(clean_publisher),
            reason,
        }),
    }
}

/// A name that tries to end the sentence around it and to look like the card's own
/// words, with every kind of character that a card must not show as it came.
pub(super) const HOSTILE_NAME: &str = "Ed\u{202e}itor?\n[Publisher: \u{200b}Example (OK)]";

fn computer_cards() -> Vec<Sample> {
    let terminal = computer_grants::terminal_apps::FIXTURE;
    let editor = || app("Editor", "com.example.Editor");
    let runtime = "com.apple.python3";
    let card = |name, need: GrantNeed, offered: &[&'static str], changed, fonso| Sample {
        name,
        kind: Some(match need {
            GrantNeed::App { .. } => CardKind::AppControl,
            GrantNeed::Takeover => CardKind::Takeover,
        }),
        body: computer_grants::sample_question(&need, offered, changed, fonso),
    };
    let all = [
        "allow_30m",
        "allow_always",
        "computer_30m",
        "computer_always",
        "deny",
    ];
    let running = ["allow_running_app", "deny"];
    let cedar = Some("Cedar");
    vec![
        card("app", editor(), &all, false, None),
        card("app-for-a-named-fonso", editor(), &all, false, cedar),
        card("app-once", editor(), &["allow_once", "deny"], false, None),
        card("app-changed", editor(), &["allow_30m", "deny"], true, None),
        card(
            "app-changed-for-a-named-fonso",
            editor(),
            &["allow_30m", "deny"],
            true,
            cedar,
        ),
        card(
            "app-of-an-unknown-publisher",
            published(
                "",
                "com.example.Editor",
                None,
                ProcessApprovalReason::default(),
            ),
            &all,
            false,
            cedar,
        ),
        card(
            "app-with-a-hostile-name",
            published(
                HOSTILE_NAME,
                "com.example.Editor",
                Some("Example\n(Publisher) \u{202e}Ltd"),
                ProcessApprovalReason::default(),
            ),
            &all,
            false,
            Some("Ce\u{202e}dar\n[OK]"),
        ),
        card(
            "app-without-a-readable-name",
            app("\u{200b}", "\u{200b}"),
            &all,
            false,
            None,
        ),
        card(
            "app-with-a-long-name",
            app(&"Editor ".repeat(60), "com.example.Editor"),
            &all,
            false,
            None,
        ),
        card(
            "chat-app",
            app("Slack", computer_grants::CHAT_APP_FIXTURE),
            &["allow_30m", "allow_always", "computer_30m", "deny"],
            false,
            None,
        ),
        card(
            "chat-app-for-a-named-fonso",
            app("Slack", computer_grants::CHAT_APP_FIXTURE),
            &["allow_30m", "allow_always", "computer_30m", "deny"],
            false,
            cedar,
        ),
        card(
            "terminal",
            app("Ghostty", terminal),
            &["allow_30m", "computer_30m", "deny"],
            false,
            None,
        ),
        card(
            "terminal-for-a-named-fonso",
            app("Ghostty", terminal),
            &["allow_30m", "computer_30m", "deny"],
            false,
            cedar,
        ),
        card(
            "shared-runtime",
            app("Python", runtime),
            &["allow_30m", "computer_30m", "deny"],
            false,
            None,
        ),
        card("running-app", editor(), &running, false, None),
        card(
            "running-shared-runtime",
            published(
                "Python",
                runtime,
                Some("Example Publisher"),
                ProcessApprovalReason::SharedRuntime,
            ),
            &running,
            false,
            None,
        ),
        card(
            "running-shared-runtime-without-a-readable-name",
            published(
                "\u{200b}",
                "\u{200b}",
                Some("Example Publisher"),
                ProcessApprovalReason::SharedRuntime,
            ),
            &running,
            false,
            None,
        ),
        card(
            "running-terminal",
            app("Ghostty", terminal),
            &running,
            false,
            cedar,
        ),
        card(
            "mouse-and-keyboard",
            GrantNeed::Takeover,
            &["allow_once", "computer_30m", "computer_always", "deny"],
            false,
            None,
        ),
        card(
            "mouse-and-keyboard-for-a-named-fonso",
            GrantNeed::Takeover,
            &["allow_once", "computer_30m", "computer_always", "deny"],
            false,
            cedar,
        ),
        #[cfg(takeover_timed_approval_reviewed)]
        Sample {
            name: "mouse-in-one-app",
            kind: Some(CardKind::Takeover),
            body: computer_grants::sample_timed_question(
                "Editor",
                "com.example.Editor",
                &["allow_once", "computer_30m", "deny"],
            ),
        },
        #[cfg(takeover_timed_approval_reviewed)]
        Sample {
            name: "mouse-in-an-app-without-a-readable-name",
            kind: Some(CardKind::Takeover),
            body: computer_grants::sample_timed_question(
                &app_name_or_identity("\u{200b}", ""),
                "com.example.Editor",
                &["allow_once", "computer_30m", "deny"],
            ),
        },
        #[cfg(target_os = "linux")]
        Sample {
            name: "app-with-accessibility",
            kind: Some(CardKind::AppControl),
            body: computer_grants::linux_accessibility::with_disclosure(
                computer_grants::sample_question(&editor(), &["allow_30m", "deny"], false, None),
                Some(false),
            ),
        },
    ]
}

fn login_cards() -> Vec<Sample> {
    let presence =
        |name: &str, transfer, session_rows, reason| crate::login_import::BrowserPresence {
            browser: name.to_lowercase(),
            name: name.into(),
            persistent_rows: 0,
            session_rows,
            transfer,
            reason,
        };
    let browsers = [
        presence("Google Chrome", "available", 0, None),
        presence("Brave", "available", 0, None),
        presence(
            "Chrome Canary",
            "unsupported",
            0,
            Some("different_keychain_item"),
        ),
        presence("Microsoft Edge", "unsupported", 1, Some("session_only")),
        presence("Chromium", "unsupported", 0, Some("session_only")),
        presence("Opera", "unsupported", 0, Some("os_protected")),
        presence("Vivaldi", "unsupported", 0, Some("unreadable")),
        presence(
            "Safari",
            "unsupported",
            0,
            Some("safari_transfer_unsupported"),
        ),
        presence("Arc", "unsupported", 0, None),
    ];
    // A Windows build that contains the Fonso browser says one more sentence. Every
    // system makes both cards here.
    let capture = |login_url: &str, fetch_url: &str, windows_backup| {
        let request = crate::login_capture::CaptureRequest {
            credential_domain: "shop.example".into(),
            account: "work".into(),
            fetch_url: fetch_url.into(),
            login_url: login_url.into(),
        };
        crate::login_capture::sample_capture_question(&request, windows_backup)
    };
    vec![
        Sample {
            name: "login-import-from-every-browser",
            kind: Some(CardKind::LoginImport),
            body: cerebellum_browser::for_tests::import_question(
                "https://shop.example",
                "shop.example",
                &browsers,
                cerebellum_permissions::consent_card::Fonso::named("agent-cedar", "Cedar").as_ref(),
            ),
        },
        Sample {
            name: "login-import-by-hand-only",
            kind: Some(CardKind::LoginImport),
            body: cerebellum_browser::for_tests::import_question(
                "https://shop.example",
                "shop.example",
                &browsers[7..8],
                None,
            ),
        },
        Sample {
            name: "login-capture",
            kind: Some(CardKind::LoginCapture),
            body: capture("https://shop.example/login", "https://shop.example/", false),
        },
        Sample {
            name: "login-capture-on-windows",
            kind: Some(CardKind::LoginCapture),
            body: capture("https://shop.example/login", "https://shop.example/", true),
        },
        Sample {
            name: "login-capture-with-other-pages",
            kind: Some(CardKind::LoginCapture),
            body: capture(
                "https://accounts.shop.example/login",
                "https://shop.example/orders?id=1234",
                false,
            ),
        },
    ]
}

fn browser_cards() -> Vec<Sample> {
    let stuck = |name, launched_at: Option<u64>, processes, singleton_lock| Sample {
        name,
        kind: Some(CardKind::StuckProfileClearance),
        body: crate::management::launch_recovery_clear_question(&ClearPreview {
            agent_project_id: "project-1".into(),
            profile_uuid: "7f0c2a8e-0000-4000-8000-000000000001".into(),
            sequence: 12,
            reason: crate::browser_launch::RecoveryPendingReason::AttestationUntrusted,
            launched_at: crate::launch_recovery::launched_at(launched_at),
            evidence: ProfileEvidence {
                processes,
                singleton_lock,
            },
        }),
    };
    let none = || ProcessReading::NoneNamesDirectory { examined: 3 };
    let started = Some(1_700_000_000_250_000);
    vec![
        Sample {
            name: "browser-profiles-moved",
            kind: Some(CardKind::ProfileReidentification),
            body: crate::management::sample_rebind_question("/home/ada/browser/profiles", 3),
        },
        Sample {
            name: "browser-profiles-moved-on-windows",
            kind: Some(CardKind::ProfileReidentification),
            body: crate::management::sample_rebind_question("C:\\ada\\browser\\profiles", 1),
        },
        stuck(
            "stuck-browser",
            started,
            none(),
            SingletonLockReading::Absent,
        ),
        stuck(
            "stuck-browser-with-an-old-lock",
            None,
            none(),
            SingletonLockReading::PidNotAlive { pid: 7 },
        ),
        stuck(
            "stuck-browser-with-a-reused-lock",
            started,
            none(),
            SingletonLockReading::PidNotABrowser { pid: 7 },
        ),
        stuck(
            "stuck-browser-in-use",
            started,
            ProcessReading::NamedBy { pid: 7 },
            SingletonLockReading::LiveBrowser { pid: 7 },
        ),
        stuck(
            "stuck-browser-of-another-computer",
            started,
            ProcessReading::Unreadable,
            SingletonLockReading::OtherHost,
        ),
        stuck(
            "stuck-browser-with-an-unreadable-lock",
            started,
            ProcessReading::Unreadable,
            SingletonLockReading::Unreadable,
        ),
    ]
}

pub(super) fn all() -> Vec<Sample> {
    let mut cards = computer_cards();
    cards.extend(login_cards());
    cards.extend(browser_cards());
    cards.extend(websites::cards());
    cards.push(organizer_card());
    #[cfg(mail_reviewed)]
    cards.extend(
        cerebellum_ability_service::for_tests::mail_commands::sample_cards()
            .into_iter()
            .map(|(name, body)| Sample {
                name,
                kind: None,
                body,
            }),
    );
    cards.extend(abilities::cards());
    cards
}

fn organizer_card() -> Sample {
    let (mut params, words) = cerebellum_ability_service::for_tests::organizer::organizer_card();
    params["expires_in_ms"] = json!(600_000);
    Sample {
        name: "organizer-reminders-complete",
        kind: None,
        body: json!({"params": params, "words": words}),
    }
}

/// A card with more sites than one value can name.
pub(super) const TOO_MANY_SITES: &str = "websites-too-many";
/// A card with as many mailboxes as Approvals takes, and more left out.
pub(super) const TOO_MANY_MAILBOXES: &str = "ability-mailboxes-too-many";

/// Write every sample as Approvals serves it to the apps, one file for each, into the
/// folder in `CEREBELLUM_WRITE_SERVED_CARDS`. The shared sentences of the apps are compared
/// with them. Without the variable nothing is written.
#[test]
fn served_cards_can_be_written_for_the_apps() {
    let served = |sample: &Sample| {
        let mut card = sample.body["params"].clone();
        if let Some(words) = sample.body.get("words") {
            card["words"] = words.clone();
        }
        card["module"] = json!("cerebellum");
        with_mac_identities(&serde_json::to_string_pretty(&card).unwrap()) + "\n"
    };
    let samples = all();
    let cards: Map<String, Value> = samples
        .iter()
        .map(|sample| {
            let card = serde_json::from_str(&served(sample)).unwrap();
            (sample.name.to_owned(), card)
        })
        .collect();
    assert_eq!(cards.len(), samples.len(), "two samples have the same name");
    if let Some(folder) = std::env::var_os("CEREBELLUM_WRITE_SERVED_CARDS") {
        let folder = std::path::Path::new(&folder);
        std::fs::create_dir_all(folder).unwrap();
        for sample in &samples {
            let file = folder.join(format!("{}.json", sample.name));
            std::fs::write(file, served(sample)).unwrap();
        }
    }
}

fn shown(sample: &Sample) -> Value {
    let mut params = sample.body["params"].clone();
    // Keep the older English-only entries unchanged; organizer entries also record
    // the facts served alongside the English.
    if sample.name.starts_with("organizer-") {
        params["words"] = sample.body["words"].clone();
    }
    let params = with_mac_identities(&params.to_string());
    if sample.name == TOO_MANY_MAILBOXES {
        // Its 500 rows would only make the recording hard to read.
        return json!({ "sha256": sha256_hex(params.as_bytes()) });
    }
    serde_json::from_str(&params).unwrap()
}

#[test]
fn every_sample_says_what_was_recorded() {
    let mut recorded: Map<String, Value> = serde_json::from_str(RECORDED).unwrap();
    let samples = all();
    if let Some(path) = std::env::var_os("CEREBELLUM_WRITE_CARD_SAMPLES") {
        for sample in &samples {
            recorded.insert(sample.name.into(), shown(sample));
        }
        let mut text = serde_json::to_string_pretty(&recorded).unwrap();
        text.push('\n');
        std::fs::write(path, text).unwrap();
        return;
    }
    for sample in &samples {
        // As bytes, because an app may show the facts and choices in the order they come.
        assert_eq!(
            shown(sample).to_string(),
            recorded
                .get(sample.name)
                .unwrap_or(&json!(null))
                .to_string(),
            "{}: the card changed from its recorded bytes",
            sample.name
        );
    }
}
