use super::*;
use crate::ability_grants::card_text::FleetIdentity;

/// The card without the offer, byte for byte, apart from the id and lifetime
/// that every card gets anew.
pub(super) fn two_buttons(preview: &str) -> String {
    json!({
        "kind": "consent",
        "title": "Send email with Apple Mail",
        "prompt": "Send this email with Apple Mail?",
        "target": {"kind": "app", "label": "Apple Mail"},
        "scope": {"operation": "mail.send"},
        "options": [
            {"id": "approve", "label": "Send", "effect": "grant", "once": true},
            {"id": "deny", "label": "Don't send", "effect": "decline"},
        ],
        "default": "deny", "on_expiry": "deny", "urgency": "high",
        "material_damage": true, "late_execution": "notify_only",
        "requester_ref": "", "expires_in_ms": 0,
        "transient_preview": {"label": "Email", "complete": true, "text": preview},
    })
    .to_string()
}

pub(super) fn fixed(card: &Value) -> String {
    let mut card = card.clone();
    card["requester_ref"] = json!("");
    card["expires_in_ms"] = json!(0);
    card.to_string()
}

pub(super) fn preview(to: &str) -> String {
    format!(
        "From: From@example.net\nTo: {to}\nSubject: private-message-marker\n\nprivate-body-marker"
    )
}

#[tokio::test]
async fn the_offer_adds_exactly_the_recorded_choice() {
    let f = rig_with(&Fake::sole_owner());
    let asked = ask(&f, TO_ZOE).await;
    let mut recorded = vector(OPTION_PRESENCE, "local-desktop.json")["file"]["params"].clone();
    // Approvals' recording keeps the label it received when it was made.
    recorded["options"][1]["label"] =
        json!("Send, and always allow this Fonso to email zoe@example.com");
    assert_eq!(
        asked.card["options"].to_string(),
        recorded["options"].to_string()
    );
    assert_eq!(
        asked.card["options"][1],
        json!({"id": ALWAYS, "label": "Send, and always allow this Fonso to email zoe@example.com",
            "effect": "grant", "require_presence": true})
    );
    let mut without = asked.card.clone();
    without["options"].as_array_mut().unwrap().remove(1);
    assert_eq!(fixed(&without), two_buttons(&preview("zoe@example.com")));
    // The address is in the label and the preview, and nowhere else.
    without["transient_preview"]["text"] = json!("");
    assert!(!without.to_string().contains("example.com"));
}

/// The person reads who may send from then on, in the English and in what an app makes
/// its own sentence from. A long name and a long address together must not cost the choice.
#[tokio::test]
async fn the_choice_names_the_fonso_if_there_is_room() {
    let long = "N".repeat(100);
    let far = format!("zoe@{}.example.com", "d".repeat(60));
    for (name, to, said) in [
        ("Cedar", "zoe@example.com", "Cedar"),
        (long.as_str(), "zoe@example.com", long.as_str()),
        (long.as_str(), far.as_str(), "this Fonso"),
    ] {
        let f = rig_with(&Fake::sole_owner());
        f.service.report_features(Some(CingulateFeatures {
            card_words: true,
            transient_preview_once: true,
            option_presence: true,
            ..Default::default()
        }));
        f.planes
            .management
            .abilities
            .set_ability_fleet_identity(FleetIdentity::naming(AGENT, name));
        let input = json!({"from": "From@example.net", "to": [to],
            "subject": "private-message-marker", "body": "private-body-marker"});
        let asked = ask(&f, &input.to_string()).await;
        let card = &asked.card;
        let label = format!("Send, and always allow {said} to email {to}");
        assert_eq!(card["options"][1]["label"], label);
        let facts = card["words"].to_string();
        assert_eq!(facts.contains(AGENT), name == said, "{card}");
        assert_eq!(facts.contains(name), name == said, "{card}");
        let decline = json!({
            "elicitation_id":"el_1", "state":"answered", "answered_choice_id":"deny",
            "requester_ref":card["requester_ref"],
        });
        let (_writer, mut outgoing) = asked.answer(decline);
        assert_eq!(receive(&mut outgoing).await.1["outcome"], "declined");
    }
}

type Setup = fn(&mut Fixture, &Disk, Vec<u8>);

/// Run `change` after the rules were evaluated and before the card is filed.
fn before_filing(f: &Fixture, change: impl FnOnce(&ManagementPlane) + std::marker::Send + 'static) {
    let management = Arc::clone(&f.planes.management);
    f.service.on_next_open(move || change(&management));
}

#[tokio::test]
async fn each_missing_condition_files_the_card_without_the_offer() {
    let cases: [(&str, Setup); 6] = [
        ("Approvals doesn't know the check", |f, _, _| {
            f.service.report_features(Some(CingulateFeatures {
                transient_preview_once: true,
                card_presence: true,
                ..Default::default()
            }));
        }),
        ("the rules can't be read", |f, disk, _| {
            let path = disk.rules.clone();
            before_filing(f, move |_| std::fs::write(path, "damaged").unwrap());
        }),
        (
            "an earlier save is unfinished and unreadable",
            |f, disk, _| {
                let path = disk.beside(".pending");
                before_filing(f, move |_| std::fs::create_dir(path).unwrap());
            },
        ),
        ("the rules can't be written", |f, disk, _| {
            // Reading the rules doesn't need this file, saving them does.
            let path = disk.floor();
            before_filing(f, move |_| std::fs::write(path, "damaged").unwrap());
        }),
        ("this computer's id is unknown", |f, _, _| {
            before_filing(f, |management| {
                *management
                    .abilities
                    .email_computer
                    .fixture
                    .self_now
                    .lock()
                    .unwrap() = Some(None);
            });
        }),
        ("a block matches", |f, disk, blocked| {
            let path = disk.rules.clone();
            before_filing(f, move |_| std::fs::write(path, blocked).unwrap());
        }),
    ];
    let blocked = {
        let fake = Fake::sole_owner();
        let mut f = rig_with(&fake);
        let disk = Disk::new();
        disk.install(&mut f);
        add(&f, Effect::Block).await;
        std::fs::read(&disk.rules).unwrap()
    };
    for (case, setup) in cases {
        let fake = Fake::sole_owner();
        let mut f = rig_with(&fake);
        let disk = Disk::new();
        disk.install(&mut f);
        // The store has a file of its own before the test changes it.
        let elsewhere = RecipientScope::parse("exact", Some("else@example.org")).unwrap();
        add_for(&f, Effect::Block, &elsewhere).await;
        setup(&mut f, &disk, blocked.clone());
        let asked = ask(&f, TO_ZOE).await;
        assert_eq!(
            fixed(&asked.card),
            two_buttons(&preview("zoe@example.com")),
            "{case}"
        );
    }
}

#[tokio::test]
async fn the_sender_and_recipients_decide_whether_the_offer_is_there() {
    let long = |length: usize| {
        let domain = format!("{}.{}.com", "d".repeat(60), "e".repeat(48));
        let local = "a".repeat(length - domain.len() - 1);
        format!("{local}@{domain}")
    };
    // "Send, and always allow this Fonso to email " leaves 157 of the 200 characters.
    let (fits, too_long) = (long(157), long(158));
    for (fake, to, offered) in [
        (Fake::sole_owner(), vec!["zoe@example.com"], true),
        (Fake::sole_owner(), vec![&fits], true),
        (Fake::sole_owner(), vec![&too_long], false),
        (
            Fake::sole_owner(),
            vec!["zoe@example.com", "ada@example.com"],
            false,
        ),
        // A disabled account has the sender's address too.
        (Fake::default(), vec!["zoe@example.com"], false),
    ] {
        let f = rig_with(&fake);
        let input = json!({"from": "From@example.net", "to": to,
            "subject": "private-message-marker", "body": "private-body-marker"});
        let asked = ask(&f, &input.to_string()).await;
        let to = to.join(", ");
        if offered {
            let label = asked.card["options"][1]["label"].as_str().unwrap();
            assert_eq!(
                label,
                format!("Send, and always allow this Fonso to email {to}")
            );
            assert!(label.len() <= 200);
        } else {
            assert_eq!(fixed(&asked.card), two_buttons(&preview(&to)));
        }
    }
}

#[tokio::test]
async fn the_offer_needs_time_for_one_more_read_of_the_accounts() {
    let spent =
        |seconds: f64| change_at_pass(Accounts, 1, Change::Spend(Duration::from_secs_f64(seconds)));
    // Between the two, a card can still be filed, but not with the offer.
    let f = rig_with(&spent(6.5));
    let with = ask(&f, TO_ZOE).await;
    assert_eq!(with.card["options"].as_array().unwrap().len(), 3);
    let f = rig_with(&spent(8.0));
    let without = ask(&f, TO_ZOE).await;
    assert_eq!(
        fixed(&without.card),
        two_buttons(&preview("zoe@example.com"))
    );
}

#[tokio::test(start_paused = true)]
async fn the_offer_ends_earlier_by_the_time_of_that_read() {
    let mut lifetimes = Vec::new();
    for fake in [Fake::sole_owner(), Fake::default()] {
        let mut f = rig_with(&fake);
        let driver = fake.driver_with(|context| {
            context.deadline = Some(Instant::now() + Duration::from_secs(60));
        });
        with_adapter(&mut f, driver);
        let asked = ask(&f, TO_ZOE).await;
        lifetimes.push(asked.card["expires_in_ms"].as_u64().unwrap());
    }
    let [with, without] = lifetimes[..] else {
        unreachable!("two cards");
    };
    assert_eq!(without - with, 2_000);
}

#[tokio::test]
async fn an_automation_gets_no_card_at_all() {
    let fake = Fake::sole_owner();
    let f = rig_with(&fake);
    f.bind(
        CHANNEL,
        "flow-send",
        true,
        Some(AGENT),
        true,
        ABILITY_USE_CAPABILITY,
    );
    assert_eq!(send(&f, TO_ZOE).await["outcome"], "review_unavailable");
    no_card_or_read(&f);
    assert!(rules(&f).await.is_empty());
}
