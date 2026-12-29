use std::{fs, path::Path};

use cerebellum_ability::label::UNNAMED_APP;
use cingulate_grant::{
    resource_label, DenyComputers, DenyInput, DenyRowInput, DenySubject, Resource, ResourceKind,
    SubjectKind,
};
use sha2::{Digest, Sha256};

use super::*;
use crate::agent_grants::shared_rows::{self, SharedTerms};
use crate::authorization::{
    HazardClass, Severity, COMPOSE, MUTATE_DURABLE, MUTATE_REVERSIBLE, OBSERVE,
};

use crate::email_rules::{Account, ComputerId, Effect, Method, Rule};

const AGENT: &str = "agent-alf";
const COMPUTER: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SITE: &str = "github.com";
const APP: &str = "com.apple.TextEdit";
const FROM: &str = "me@example.com";
const TO: &str = "anna@example.com";
const DOMAIN: &str = "example.com";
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

fn record_of(number: u64, row_key: String) -> RecordOf {
    RecordOf {
        grant_id: format!("{number:032x}"),
        record_digest: format!("{number:064x}"),
        row_key,
        computers: vec![COMPUTER.into(), OTHER.into()],
    }
}

fn shared_sites() -> Vec<Value> {
    fn shared_site(number: u64, paused: bool) -> SharedRow {
        let record = record_of(
            number,
            format!("agent:{AGENT}|ability:browser|website:domain:{SITE}"),
        );
        SharedRow::new(
            MACHINE,
            SharedTerms {
                index: 0,
                agent_id: AGENT.into(),
                subject: GrantSubject::Domain(SITE.into()),
                severity: Severity::new(COMPOSE, false, false),
                hazards: &[],
                granted_at_ms: AT,
            },
            record,
            paused,
        )
        .unwrap()
    }
    vec![
        describe_shared(&shared_site(1, false)),
        describe_shared(&shared_site(2, true)),
        describe_waiting(&shared_site(3, false)),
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
    let exact = format!("exact:{TO}");
    let domain = format!("domain:{DOMAIN}");
    let keys = [exact.as_str(), domain.as_str(), "anyone"];
    let allows = keys.into_iter().zip([
        RecipientScope::Exact { value: TO.into() },
        RecipientScope::Domain {
            value: DOMAIN.into(),
        },
        RecipientScope::Anyone {},
    ]);
    let mut rows: Vec<_> = (10..)
        .zip(allows)
        .map(|(number, (key, recipients))| {
            let record = record_of(
                number,
                format!("agent:{AGENT}|connection:apple-mail:{FROM}|email:{key}"),
            );
            let allow = SharedAllow {
                id: shared_rows::row_id(&record.grant_id, 0),
                agent_id: AGENT.into(),
                sender: FROM.into(),
                recipients,
                granted_at_ms: AT,
                record,
                paused: number == 12,
            };
            let mut result = describe_shared_allow(&allow);
            note_paused(&mut result, allow.paused);
            result
        })
        .collect();
    for (number, key) in (20..).zip(keys.map(Some).into_iter().chain([None])) {
        let input = DenyInput {
            deny_id: format!("{number:032x}"),
            issuer: "cerebellum".into(),
            computers: DenyComputers::Fleet,
            rows: vec![DenyRowInput {
                holder: DenyHolder::Agent {
                    agent_id: AGENT.into(),
                },
                subject: DenySubject {
                    kind: SubjectKind::Ability,
                    id: shared::ABILITY.into(),
                },
                resource: key.map(|key| Resource {
                    kind: ResourceKind::Email,
                    key: key.into(),
                    label: resource_label(ResourceKind::Email, key).unwrap(),
                }),
                actions: None,
            }],
        };
        rows.push(describe_shared_deny(&SharedDeny::for_test(input, AT)).unwrap());
    }
    rows
}

#[test]
fn permission_word_samples_match_the_published_rows() {
    let rows = computer_rows()
        .into_iter()
        .chain(browser_rows())
        .chain(shared_sites())
        .chain(local_mail())
        .chain(shared_mail())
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
