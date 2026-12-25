//! The samples for the people who write the apps, from the real handlers.

use super::*;
use crate::ability_grants::card_text::FleetIdentity;
use crate::login_capture::vault::{BoxFuture, CookieVault, VaultReachError, VaultRoute};
use crate::test_support::mail_vectors;

const MAIL: (&str, bool, &[&str]) = ("account-mail", true, &["Me@example.com"]);
const POST: (&str, bool, &[&str]) = ("account-post", true, &["work@example.com"]);

/// Agents and Projects, which knows what the person calls the Fonso.
#[derive(Clone)]
struct Named;

impl CookieVault for Named {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
        Box::pin(async { Ok(Box::new(Named) as Box<dyn VaultRoute>) })
    }
}

impl VaultRoute for Named {
    fn call<'a>(&'a mut self, _: &'a [u8]) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
        Box::pin(async {
            let agents = json!([{"agentId": CEDAR, "displayName": "Cedar"}]);
            let reply = json!({"result": {"token": "fleet", "agents": agents}});
            Ok(reply.to_string().into_bytes())
        })
    }
}

fn page_for_samples(desk: &Desk, can_sign: bool) -> Setup {
    *desk.devices.computers.lock().unwrap() = Some(json!({
        "self": {"machine_id": HERE, "fingerprint": "f1", "name": "Studio"},
        "computers": [{"machine_id": ELSEWHERE, "fingerprint": "f2", "name": "Laptop"}],
    }));
    let page = page_with(desk, can_sign);
    page.has_accounts(&[MAIL, POST]);
    let management = &page.planes.management;
    management.set_ability_fleet_identity(FleetIdentity::for_test(Named));
    page
}

async fn record(page: &Setup, file: &str, method: &str, params: Value) -> Value {
    let reply = page.call(method, params.clone()).await;
    save(file, method, params, reply)
}

fn save(file: &str, method: &str, params: Value, reply: Value) -> Value {
    let exchange = json!({"request": {"method": method, "params": params}, "reply": reply});
    mail_vectors::recording_of(mail_vectors::RULES_PREPARE, file, &exchange);
    reply
}

#[tokio::test]
async fn the_samples_for_the_apps_are_what_the_handlers_answer() {
    number_the_ids();
    let anna = || {
        yes_to(
            json!({"kind": "exact", "value": "anna@example.com"}),
            &[MAIL],
        )
    };
    let example = json!({"kind": "domain", "value": "example.org"});
    let everyone = yes_to(example, &[POST, MAIL]);
    let desk = Desk::ready().await;
    let page = page_for_samples(&desk, true);

    let offer = record(&page, "prepare-email.json", RULES_PREPARE, anna()).await;
    let for_anna = &offer["result"]["records"][0];
    let file = "prepare-email-two-accounts.json";
    let offer = record(&page, file, RULES_PREPARE, everyone.clone()).await;
    let container = signed_by_the_phone(&offer["result"]["records"][0]);

    // A phone that was paired a moment ago has signed it.
    let new_phone = SigningKey::from_slice(&[5; 32]).unwrap();
    let unknown = with(
        &everyone,
        &signed_with(&offer["result"]["records"][0], &new_phone),
    );
    let reply = record(&page, "add-signer-unknown.json", RULES_ADD, unknown).await;
    assert_eq!(reply["retryable"], true);
    // The person has added an account to the rule after the reading.
    let mut both = anna();
    both["accounts"] = everyone["accounts"].clone();
    let changed = with(&both, &signed_by_the_phone(for_anna));
    let reply = record(&page, "add-grant-changed.json", RULES_ADD, changed).await;
    assert_eq!(reply["outcome"], "grant_changed");

    let request = with(&everyone, &container);
    let first = record(&page, "add-email.json", RULES_ADD, request.clone()).await;
    let again = record(&page, "add-email-again.json", RULES_ADD, request).await;
    assert_eq!(rules_in(&first).len(), 2);
    assert_eq!(again, first);
    let method = crate::permissions::LIST;
    let (_, listed) = super::super::mail_page::ask(&page.planes, method, json!({})).await;
    save("permissions-list.json", method, json!({}), listed);

    let page = page_for_samples(&desk, false);
    record(&page, "prepare-stays-here.json", RULES_PREPARE, anna()).await;
    let alone = Desk::new();
    alone.devices.say(|book| book["fleet_id"] = Value::Null);
    alone.hear().await;
    let page = page_for_samples(&alone, true);
    let file = "prepare-only-this-computer.json";
    record(&page, file, RULES_PREPARE, anna()).await;
}
