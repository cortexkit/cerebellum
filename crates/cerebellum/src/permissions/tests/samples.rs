use std::{fs, path::Path};

use cerebellum_ability::label::UNNAMED_APP;
use sha2::{Digest, Sha256};

use super::*;
use crate::authorization::{HazardClass, COMPOSE, MUTATE_DURABLE, MUTATE_REVERSIBLE, OBSERVE};
use crate::fleet_permissions::display_samples;

use crate::email_rules::{Account, ComputerId, Effect, Method, Rule};

const AGENT: &str = "agent-alf";
const COMPUTER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SITE: &str = "github.com";
const APP: &str = "com.apple.TextEdit";
const FROM: &str = "me@example.com";
const TO: &str = "anna@example.com";
const AT: u64 = 1_000_000;
const LATER: u64 = AT + 30 * 60 * 1000;

fn computer_rows() -> Vec<Value> {
    let app = row(
        "grt_app",
        head(AGENT),
        GrantSubject::App(APP.into()),
        None,
        "el_app",
    );
    let known = BTreeMap::from([(stored_app(&app).unwrap(), "TextEdit".into())]);
    let mut unnamed = app.clone();
    unnamed.id = "grt_app_by_id".into();
    let whole = row(
        "grt_computer",
        head(AGENT),
        GrantSubject::WholeComputer,
        None,
        "el_computer",
    );
    vec![
        describe(&app, &known),
        describe(&unnamed, &BTreeMap::new()),
        describe(&whole, &BTreeMap::new()),
        describe_timed_takeover("takeover_1", &head(AGENT), "TextEdit", APP, AT, LATER),
        describe_timed_takeover(
            "takeover_2",
            &head(AGENT),
            UNNAMED_APP,
            "com.example.Editor",
            AT,
            LATER,
        ),
    ]
}

fn browser_rows() -> Vec<Value> {
    let exact = || GrantSubject::Origin(format!("https://{SITE}"));
    let subdomains = || GrantSubject::Domain(SITE.into());
    let forms = HazardClass::ALL.as_slice();
    let sign_in = &forms[..1];
    let payment = &forms[1..2];
    let unchecked = &forms[2..];
    // Cover each combination of where, forms, HTTPS and early ending, including
    // older access choices in the same `access` field as Browse, Edit and Full.
    [
        ("exact", exact(), COMPOSE, &[][..], false, false),
        ("exact_forms", exact(), MUTATE_DURABLE, forms, false, false),
        ("chrome", exact(), COMPOSE, &[], false, true),
        ("chrome_timed", exact(), OBSERVE, &[], true, true),
        ("chrome_forms_timed", exact(), OBSERVE, sign_in, true, true),
        (
            "subdomains",
            subdomains(),
            MUTATE_REVERSIBLE,
            &[],
            false,
            false,
        ),
        (
            "subdomains_forms",
            subdomains(),
            COMPOSE,
            payment,
            false,
            false,
        ),
        (
            "subdomains_timed",
            subdomains(),
            MUTATE_REVERSIBLE,
            &[],
            true,
            false,
        ),
        (
            "subdomains_forms_timed",
            subdomains(),
            MUTATE_REVERSIBLE,
            unchecked,
            true,
            false,
        ),
        ("public", GrantSubject::AllSites, COMPOSE, &[], false, false),
        (
            "public_timed",
            GrantSubject::AllSites,
            MUTATE_REVERSIBLE,
            &[],
            true,
            false,
        ),
        ("older_edit", exact(), MUTATE_DURABLE, &[], false, false),
    ]
    .into_iter()
    .map(|(id, subject, level, hazards, timed, chrome)| {
        let mut grant = row(
            &format!("grt_{id}"),
            head(AGENT),
            subject,
            timed.then_some(LATER),
            "el_site",
        );
        grant.max_level = level;
        grant.hazards = hazards.to_vec();
        if chrome {
            grant.browser_target = Some(BrowserTarget::UserBrowser);
        }
        describe(&grant, &BTreeMap::new())
    })
    .collect()
}

fn shared_sites() -> Vec<Value> {
    let [live, paused, waiting] = display_samples::sites();
    vec![
        describe_shared(&live),
        describe_shared(&paused),
        describe_waiting(&waiting),
    ]
}

fn local_mail() -> Vec<Value> {
    [
        (Effect::Allow, false),
        (Effect::Block, false),
        (Effect::Allow, true),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (effect, paused))| {
        let rule = Rule {
            rule_id: format!("email_rule_{index:032x}"),
            agent_id: AGENT.into(),
            computer: ComputerId::from_connected_devices_self(COMPUTER.into()).unwrap(),
            method: Method::AppleMail,
            account: Account {
                mail_account_id: "work".into(),
                address: FROM.into(),
            },
            from: vec![FROM.into()],
            recipients: RecipientScope::Exact { value: TO.into() },
            effect,
            created_at: AT,
        };
        let mut result = describe_email_rule(&rule);
        note_paused(&mut result, paused);
        result
    })
    .collect()
}

fn shared_mail() -> Vec<Value> {
    let (allows, denies) = display_samples::mail();
    allows
        .iter()
        .map(|allow| {
            let mut row = describe_shared_allow(allow);
            note_paused(&mut row, allow.paused);
            row
        })
        .chain(
            denies
                .iter()
                .map(|deny| describe_shared_deny(deny).unwrap()),
        )
        .collect()
}

fn organizer_rows() -> impl Iterator<Item = Value> {
    use cerebellum_ability::changes::Operation::*;

    [
        (RemindersComplete, "Groceries", "iCloud"),
        (RemindersReopen, "Groceries", "iCloud"),
        (RemindersCreate, "Groceries", "iCloud"),
        (RemindersEdit, "Groceries", "iCloud"),
        (RemindersDelete, "Groceries", "iCloud"),
        (EventsCreate, "Work", "iCloud"),
        (EventsEdit, "Work", ""),
        (EventsDelete, "", "iCloud"),
        (ContactsCreate, "Team", "Example"),
        (ContactsEdit, "Team", "Example"),
        (ContactsDelete, "Team", "Example"),
        (NotesCreate, "Recipes", "iCloud"),
        (NotesAppend, "Recipes", "iCloud"),
        (NotesEdit, "Recipes", "iCloud"),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (operation, place, account))| {
        crate::permissions::standing_rules::describe_values(
            &format!("change_rule_{index:032x}"),
            AGENT,
            operation,
            place,
            account,
            AT,
        )
    })
}

#[test]
fn permission_word_samples_match_the_published_rows() {
    let rows = computer_rows()
        .into_iter()
        .chain(browser_rows())
        .chain(shared_sites())
        .chain(local_mail())
        .chain(shared_mail())
        .chain(organizer_rows())
        .collect();
    let reply = list_reply(rows, false);
    let bytes = serde_json::to_string_pretty(&reply).unwrap() + "\n";
    if let Some(output) = std::env::var_os("CEREBELLUM_WRITE_PERMISSION_WORDS") {
        fs::write(output, bytes).unwrap();
        return;
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/vectors/cerebellum-permission-words-v1-pretag");
    assert_eq!(fs::read(dir.join("rows.json")).unwrap(), bytes.as_bytes());
    let manifest: String = ["README.md", "rows.json"]
        .into_iter()
        .map(|name| {
            let digest = Sha256::digest(fs::read(dir.join(name)).unwrap());
            format!("{digest:x}  {name}\n")
        })
        .collect();
    assert_eq!(
        fs::read_to_string(dir.join("SHA256SUMS")).unwrap(),
        manifest
    );
}
