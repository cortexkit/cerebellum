//! "Always allow emails to …" on the Permissions page: what the person can sign for all of
//! their computers, and what becomes of the signed permission. The page's calls go through
//! the real dispatcher.

mod recordings;
mod replaced;

use super::cards::{read, rows_of, signed_by_the_phone, signed_with};
use super::durable::block;
use super::mail::{email_to, Verdict};
use super::mail_page::{list, page};
use super::signed_mail::{no_email, one, sending, No};
use super::*;
use crate::email_rules::{Effect, Rule};
use crate::management_dispatch::email::tests::Setup;
use crate::management_dispatch::email::{RULES_ADD, RULES_PREPARE};

const ADA: &str = "ada@work.example";
const BOSS: &str = "boss@acme.com";
const TO_BOSS: &str = "exact:boss@acme.com";
const WORK: (&str, bool, &[&str]) = ("account", true, &[ADA, "Team@Work.example"]);
const HOME: (&str, bool, &[&str]) = ("home", true, &["ada@home.example"]);
/// One account and one address.
const JUST_ADA: (&str, bool, &[&str]) = ("account", true, &[ADA]);

/// The page of this computer, where Mail has two accounts.
fn page_of(desk: &Desk) -> Setup {
    page_with(desk, true)
}

fn page_with(desk: &Desk, can_sign: bool) -> Setup {
    let page = Setup::on(page(desk, can_sign), Some(true), true);
    page.is_computer(HERE);
    page.has_accounts(&[WORK, HOME]);
    page
}

/// "Always allow", for these accounts.
fn yes_to(recipients: Value, accounts: &[(&str, bool, &[&str])]) -> Value {
    let accounts = accounts
        .iter()
        .map(|(id, _, addresses)| json!({"mail_account_id": id, "addresses": addresses}));
    json!({
        "agent_id": CEDAR, "effect": "allow", "recipients": recipients,
        "accounts": accounts.collect::<Vec<_>>(),
    })
}

/// "Always allow emails to boss@acme.com", from Ada's address.
fn yes_to_boss() -> Value {
    yes_to(json!({"kind": "exact", "value": BOSS}), &[JUST_ADA])
}

async fn prepared(page: &Setup, request: &Value) -> Value {
    let reply = page.call(RULES_PREPARE, request.clone()).await;
    let records = reply["result"]["records"].as_array();
    let records = records.unwrap_or_else(|| panic!("no records: {reply}"));
    assert_eq!(records.len(), 1, "{reply}");
    reply["result"].clone()
}

/// The request with this container.
fn with(request: &Value, container: &[u8]) -> Value {
    let mut request = request.clone();
    request["container_b64url"] = json!(URL_SAFE_NO_PAD.encode(container));
    request
}

/// What the person's phone makes of the request.
async fn signed(page: &Setup, request: &Value) -> Vec<u8> {
    signed_by_the_phone(&prepared(page, request).await["records"][0])
}

fn rules_in(reply: &Value) -> Vec<Value> {
    let rules = reply["result"]["rules"].as_array();
    rules.unwrap_or_else(|| panic!("no rules: {reply}")).clone()
}

fn grant_changed() -> Value {
    json!({
        "outcome": "grant_changed",
        "message": "This isn't what you signed any more. Read it again and confirm it once more.",
    })
}

fn invalid() -> Value {
    json!({
        "outcome": "invalid_request",
        "detail": {"field": "/container_b64url", "reason": "invalid_value"},
    })
}

impl Desk {
    /// Both files that a permission can stand in.
    fn files(&self) -> [Option<Vec<u8>>; 2] {
        [self.file(), self.rules_file()].map(|file| std::fs::read(file).ok())
    }

    async fn rules_of_this_computer(&self) -> Vec<Rule> {
        self.rules.list(None).await.unwrap()
    }

    async fn some_shared_one_counts(&self) -> bool {
        let allows = self.rules.shared_rules().allows().await;
        allows.iter().any(|allow| !allow.paused)
    }
}

/// Three addresses are one signature, and every computer reads the same three rows.
#[tokio::test]
async fn several_addresses_are_one_record_and_count_everywhere_once_it_is_signed() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let request = yes_to(
        json!({"kind": "domain", "value": "Acme.com"}),
        &[HOME, WORK],
    );
    let before = desk.files();
    let offer = prepared(&page, &request).await;
    assert_eq!(desk.files(), before, "nothing is stored");
    let record = &offer["records"][0];
    assert_eq!(record["signing"], "check");
    let (_, payload) = read(record);
    let senders = ["ada@home.example", ADA, "team@work.example"];
    let expected = senders.map(|sender| {
        let key = format!("agent:{CEDAR}|connection:apple-mail:{sender}|email:domain:acme.com");
        (key, "send".to_owned())
    });
    assert_eq!(rows_of(&payload), expected);
    assert_eq!(payload.computers(), [HERE, ELSEWHERE]);
    assert_eq!(payload.expires_at_ms(), None);
    // The Fonso's name isn't known here, so the lines have the library's words for it.
    let lines = record["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 3);
    for (line, sender) in lines.iter().zip(senders) {
        let line = line.as_str().unwrap();
        let end = format!(" may send email with Apple Mail ({sender}) to anyone at acme.com.");
        assert!(line.ends_with(&end), "{line}");
    }
    assert_eq!(record["card"]["rows"].as_array().unwrap().len(), 3);
    let computers = json!({
        HERE: {"name": "Desk", "name_source": "paired"},
        ELSEWHERE: {"name": "Laptop", "name_source": "paired"},
    });
    assert_eq!(offer["computers"], computers);
    assert_eq!(offer["names"], json!({}));
    assert_eq!(
        offer["subject_names"][format!("apple-mail:{ADA}")],
        "Apple Mail (ada@work.example)"
    );

    let container = signed_by_the_phone(record);
    let rules = rules_in(&page.save(with(&request, &container)).await);
    let from: Vec<_> = rules
        .iter()
        .map(|row| row["subject_label"].clone())
        .collect();
    assert_eq!(
        from,
        senders.map(|sender| json!(format!("Apple Mail ({sender})"))),
        "in the order of the request"
    );
    // The same rows as on the page, which has them in another order.
    let mut listed = list(&page.planes, json!({})).await;
    let mut sorted = rules.clone();
    for rows in [&mut listed, &mut sorted] {
        rows.sort_by_key(|row| row["id"].to_string());
    }
    assert_eq!(listed, sorted);
    assert!(desk.rules_of_this_computer().await.is_empty());
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Verdict::Goes);
    let there = Desk::elsewhere().await;
    there.deliver(&container).await.unwrap();
    assert_eq!(email_to(&there, CEDAR, &[BOSS]).await, Verdict::Goes);
}

/// Whoever can't save a rule can't sign one either, and hears the same reason.
#[tokio::test]
async fn what_can_be_signed_is_refused_as_the_save_is_before_its_question() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let changed = |change: fn(&mut Value)| {
        let mut request = yes_to_boss();
        change(&mut request);
        request
    };
    let before = desk.files();
    for (request, outcome) in [
        (
            changed(|r| r["everywhere"] = json!(true)),
            "invalid_request",
        ),
        (changed(|r| r["agent_id"] = json!("")), "invalid_request"),
        (changed(|r| r["effect"] = json!("maybe")), "invalid_request"),
        (changed(|r| r["accounts"] = json!([])), "accounts_invalid"),
        (
            changed(|r| r["recipients"]["value"] = json!("boss")),
            "recipients_invalid",
        ),
        (
            changed(|r| r["recipients"] = json!({"kind": "domain", "value": "gmail.com"})),
            "domain_public",
        ),
        (
            changed(|r| r["accounts"][0]["addresses"] = json!(["bo@work.example"])),
            "email_scope_changed",
        ),
        (
            changed(|r| r["replaces"] = json!("email_rule_1")),
            "rule_unknown",
        ),
    ] {
        let refused = page.call(RULES_PREPARE, request.clone()).await;
        assert_eq!(refused["outcome"], outcome, "{refused}");
        assert_eq!(page.call(RULES_ADD, request).await, refused);
    }
    // Only a yes is signed, and only the save takes a signature.
    let no = changed(|r| r["effect"] = json!("block"));
    let refused = page.call(RULES_PREPARE, no.clone()).await;
    assert_eq!(refused["detail"]["field"], "/effect");
    let container = Permission::new(1, vec![sending(CEDAR, ADA, TO_BOSS)]).sign();
    for refused in [
        page.call(RULES_PREPARE, with(&yes_to_boss(), &container)),
        page.call(RULES_ADD, with(&no, &container)),
    ] {
        let expected = json!({"field": "/container_b64url", "reason": "unknown_field"});
        assert_eq!(refused.await["detail"], expected);
    }
    assert_eq!(desk.files(), before);
}

#[tokio::test]
async fn without_a_record_the_reason_says_whether_there_are_other_computers() {
    enum Case {
        NoGroup,
        OldApprovals,
        NoKeys,
        NoComputers,
        Paused,
        Unreadable,
        NoSuchAddress,
        NoSuchRecipient,
        TooMany,
        TwoSpellings,
        Deleted,
    }
    use Case::*;
    let seventeen: Vec<_> = (0..17).map(|n| format!("ada{n}@work.example")).collect();
    let seventeen: Vec<_> = seventeen.iter().map(String::as_str).collect();
    let long = format!(
        "{}@{}.example",
        "a".repeat(60),
        vec!["b".repeat(60); 3].join(".")
    );
    for (case, name, reason) in [
        (NoGroup, "no group", "this_computer_only"),
        (OldApprovals, "nobody could remove it", "stays_here"),
        (NoKeys, "Connected Devices is away", "stays_here"),
        (NoComputers, "the computers aren't known", "stays_here"),
        (Paused, "a removal may be missing", "stays_here"),
        (Unreadable, "the records can't be read", "stays_here"),
        (NoSuchAddress, "the address is too long", "stays_here"),
        (NoSuchRecipient, "no record has this address", "stays_here"),
        (TooMany, "seventeen addresses", "stays_here"),
        (TwoSpellings, "a record has one spelling", "stays_here"),
        (Deleted, "the Fonso is gone", "stays_here"),
    ] {
        let mut desk = Desk::ready().await;
        let mut request = yes_to_boss();
        let mut accounts = vec![WORK];
        let long = [long.as_str()];
        match case {
            NoGroup => {
                desk = Desk::new();
                desk.devices.say(|book| book["fleet_id"] = Value::Null);
                desk.hear().await;
            }
            NoKeys => {
                desk.devices.go_silent();
                desk.hear().await;
            }
            NoComputers => *desk.devices.computers.lock().unwrap() = Some(json!({})),
            Paused => pause(&mut desk).await,
            Unreadable => {
                std::fs::write(desk.file(), b"{").unwrap();
                desk.restart();
                desk.hear().await;
            }
            NoSuchAddress => accounts = vec![("account", true, &long)],
            NoSuchRecipient => request["recipients"]["value"] = json!("boss@10.0.0.1"),
            TooMany => accounts = vec![("account", true, &seventeen)],
            TwoSpellings => accounts = vec![("account", true, &[ADA, "Ada@work.example"])],
            Deleted => desk.ended.insert(CEDAR),
            OldApprovals => {}
        }
        let page = page_with(&desk, !matches!(case, OldApprovals));
        page.has_accounts(&accounts);
        if matches!(case, NoSuchAddress | TooMany | TwoSpellings) {
            let recipients = request["recipients"].take();
            request = yes_to(recipients, &accounts);
        }
        assert_eq!(
            page.call(RULES_PREPARE, request).await,
            json!({"result": {"records": [], "reason": reason}}),
            "{name}"
        );
    }
}

/// A removal may be missing, as after a restore.
async fn pause(desk: &mut Desk) {
    let other = Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]).sign();
    desk.deliver(&other).await.unwrap();
    std::fs::remove_file(desk.mark()).unwrap();
    desk.restart();
    desk.hear().await;
}

/// It isn't what this request asks for, whoever has signed it.
#[tokio::test]
async fn only_a_container_for_exactly_this_request_is_taken_in() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let new = |rows| {
        let mut permission = Permission::new(77, rows);
        permission.issued_at_ms = NOW;
        permission
    };
    let ada = || sending(CEDAR, ADA, TO_BOSS);
    let changed = |change: fn(&mut Permission)| {
        let mut permission = new(vec![ada()]);
        change(&mut permission);
        permission.sign()
    };
    let grant_changed = grant_changed();
    let team = || sending(CEDAR, "team@work.example", TO_BOSS);
    let both = yes_to(
        json!({"kind": "exact", "value": BOSS}),
        &[("account", true, &[ADA, "Team@Work.example"])],
    );
    let mut forged: Value = serde_json::from_slice(&new(vec![ada()]).sign()).unwrap();
    let other: Value = serde_json::from_slice(&new(vec![team()]).sign()).unwrap();
    forged["signature"] = other["signature"].clone();
    let before = desk.files();
    for (name, request, container, refusal) in [
        (
            "another Fonso",
            yes_to_boss(),
            new(vec![sending("agent-marble", ADA, TO_BOSS)]).sign(),
            &grant_changed,
        ),
        (
            "another recipient",
            yes_to_boss(),
            new(vec![sending(CEDAR, ADA, "exact:other@acme.com")]).sign(),
            &grant_changed,
        ),
        (
            "more recipients",
            yes_to_boss(),
            new(vec![sending(CEDAR, ADA, "domain:acme.com")]).sign(),
            &grant_changed,
        ),
        (
            "one address more",
            yes_to_boss(),
            new(vec![ada(), team()]).sign(),
            &grant_changed,
        ),
        (
            "one address less",
            both,
            new(vec![ada()]).sign(),
            &grant_changed,
        ),
        (
            "an end",
            yes_to_boss(),
            changed(|permission| permission.expires_at_ms = Some((NOW + DAY) as i64)),
            &grant_changed,
        ),
        (
            "a website",
            yes_to_boss(),
            new(vec![site(CEDAR, EXAMPLE, "browse")]).sign(),
            &grant_changed,
        ),
        (
            "signed too long ago",
            yes_to_boss(),
            changed(|permission| permission.issued_at_ms = NOW - 8 * DAY),
            &grant_changed,
        ),
        (
            "another computer",
            yes_to_boss(),
            changed(|permission| permission.computers = vec![ELSEWHERE.into()]),
            &invalid(),
        ),
        (
            "another group",
            yes_to_boss(),
            changed(|permission| permission.fleet_id = "fleet-two".into()),
            &invalid(),
        ),
        (
            "another module",
            yes_to_boss(),
            changed(|permission| permission.issuer = "plexus".into()),
            &invalid(),
        ),
        (
            "a \"Don't allow\"",
            yes_to_boss(),
            No::new(7, vec![no_email(one(CEDAR), Some(TO_BOSS))]).sign(),
            &invalid(),
        ),
        (
            "a false signature",
            yes_to_boss(),
            forged.to_string().into_bytes(),
            &invalid(),
        ),
        (
            "signed after a tap",
            yes_to_boss(),
            new(vec![ada()]).sign_with(&tap_key()),
            &invalid(),
        ),
        ("nothing", yes_to_boss(), Vec::new(), &invalid()),
    ] {
        let reply = page.save(with(&request, &container)).await;
        assert_eq!(reply, *refusal, "{name}");
        assert!(!desk.some_shared_one_counts().await, "{name}");
        assert_eq!(desk.files(), before, "{name}");
    }
    let mut unreadable = yes_to_boss();
    unreadable["container_b64url"] = json!("not base64!");
    assert_eq!(page.save(unreadable).await, invalid());
    // Mail's accounts have changed since the person has read it.
    let container = signed(&page, &yes_to_boss()).await;
    page.has_accounts(&[HOME]);
    let reply = page.save(with(&yes_to_boss(), &container)).await;
    assert_eq!(reply["outcome"], "email_scope_changed");
    let moved = yes_to(json!({"kind": "exact", "value": BOSS}), &[HOME]);
    let reply = page.save(with(&moved, &container)).await;
    assert_eq!(reply, grant_changed);
    assert_eq!(desk.files(), before);
}

/// Nothing is written then, so nothing begins to count by itself later. The same request
/// again does it.
#[tokio::test]
async fn a_right_container_that_cant_count_yet_is_written_nowhere() {
    for (case, outcome) in [
        ("no keys", "signer_unknown"),
        ("an unknown phone", "signer_unknown"),
        ("paused", "resync_pending"),
        ("no room on the disk", "store_unavailable"),
    ] {
        let mut desk = Desk::ready().await;
        let request = yes_to_boss();
        let grant = prepared(&page_of(&desk), &request).await["records"][0].clone();
        let new_phone = SigningKey::from_slice(&[5; 32]).unwrap();
        let mut container = signed_by_the_phone(&grant);
        let mut undo: Box<dyn FnOnce()> = Box::new(|| {});
        match case {
            "no keys" => {
                desk.devices.go_silent();
                desk.hear().await;
            }
            "an unknown phone" => container = signed_with(&grant, &new_phone),
            "paused" => pause(&mut desk).await,
            _ => undo = Box::new(block(&desk.file())),
        }
        let page = page_of(&desk);
        let before = desk.files();
        let reply = page.save(with(&request, &container)).await;
        assert_eq!(reply["outcome"], outcome, "{case}: {reply}");
        assert_eq!(reply["retryable"], true, "{case}");
        // The person hears why, and that it's worth trying again.
        let message = reply["message"].as_str().unwrap();
        assert!(message.to_lowercase().contains("try again"), "{message}");
        assert_eq!(desk.files(), before, "{case}");
        let shared = desk.rules.shared_rules().allows().await;
        assert!(shared.is_empty(), "{case}: {shared:?}");

        undo();
        desk.devices.say(|book| {
            let key = public_key(&new_phone);
            let device = json!({
                "fingerprint": fingerprint(&key),
                "public_key_b64url": URL_SAFE_NO_PAD.encode(&key),
                "registered_at_ms": 1,
            });
            book["devices"].as_array_mut().unwrap().push(device);
        });
        desk.caught_up().await;
        assert!(!desk.some_shared_one_counts().await, "{case}: by itself");
        let reply = page.save(with(&request, &container)).await;
        assert_eq!(rules_in(&reply).len(), 1, "{case}");
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Verdict::Goes);
    }
    let full = super::super::NotTaken::from(Problem::from(Refusal::StateFull));
    let super::super::NotTaken::Full(message) = full else {
        panic!("{full:?}");
    };
    assert!(message.contains("no more room"), "{message}");
}

#[tokio::test]
async fn a_permission_that_was_taken_away_and_one_for_a_deleted_fonso_dont_come_back() {
    let unavailable = json!({"outcome": "rules_unavailable"});
    for (deleted, refusal) in [(true, unavailable), (false, grant_changed())] {
        let desk = Desk::ready().await;
        let page = page_of(&desk);
        let container = signed(&page, &yes_to_boss()).await;
        let request = with(&yes_to_boss(), &container);
        if deleted {
            desk.ended.insert(CEDAR);
        } else {
            let rules = rules_in(&page.save(request.clone()).await);
            let grant_id = rules[0]["fleet"]["grant_id"].as_str().unwrap();
            let removal = removal_of(20, grant_id, NOW);
            desk.deliver(&removal).await.unwrap();
        }
        let reply = page.save(request).await;
        assert_eq!(reply, refusal);
        assert!(!desk.some_shared_one_counts().await);
    }
}

/// The person was told that it's removed, but there is no room to write that. To the
/// library it's still in force.
#[tokio::test]
async fn a_permission_whose_removal_couldnt_be_written_doesnt_come_back_either() {
    let mut desk = Desk::ready().await;
    let page = page_of(&desk);
    let container = signed(&page, &yes_to_boss()).await;
    let request = with(&yes_to_boss(), &container);
    let rules = rules_in(&page.save(request.clone()).await);
    drop(page);
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    let id = rules[0]["id"].as_str().unwrap();
    let removed = desk.grants.remove_shared_row(id).await.unwrap();
    assert_eq!(removed.count, 1);
    super::removal::fill_the_room_for_removals(&desk);
    desk.restart();
    desk.devices.say(|_| {});
    desk.caught_up().await;
    let before = desk.files();
    assert_eq!(page_of(&desk).save(request).await, grant_changed());
    assert_eq!(desk.files(), before);
    assert!(!desk.some_shared_one_counts().await);
}

#[tokio::test]
async fn a_lost_answer_is_repeated_and_nothing_is_written() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let recipients = json!({"kind": "exact", "value": BOSS});
    let request = yes_to(recipients, &[WORK, HOME]);
    let container = signed(&page, &request).await;
    let first = page.save(with(&request, &container)).await;
    assert_eq!(rules_in(&first).len(), 3);
    let before = desk.files();
    // Also when the keys are away: what was proven once stays proven.
    desk.devices.go_silent();
    desk.hear().await;
    for _ in 0..2 {
        assert_eq!(page.save(with(&request, &container)).await, first);
    }
    assert_eq!(desk.files(), before);

    // Another one for the same takes the place of the first.
    desk.devices.say(|_| {});
    desk.hear().await;
    let offer = prepared(&page, &request).await;
    let grant_id = &rules_in(&first)[0]["fleet"]["grant_id"];
    assert_eq!(
        json!(read(&offer["records"][0]).1.replaces()),
        json!([grant_id])
    );
}

/// The person has closed the page, while the save waited for another one.
#[tokio::test]
async fn a_request_that_ended_right_before_the_save_writes_nothing() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let container = signed(&page, &yes_to_boss()).await;
    let before = desk.files();
    let read_before = page.times_read();
    let (writer, mut outgoing) = tokio::sync::mpsc::channel(8);
    let rules = desk.rules.shared_rules();
    let held = rules.lock().await;
    let request = with(&yes_to_boss(), &container);
    page.start(&writer, RULES_ADD, request.clone()).await;
    // The last look that isn't under the lock comes right after this reading.
    while page.times_read() == read_before {
        tokio::task::yield_now().await;
    }
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    page.cancel(&writer).await;
    drop(held);
    page.nothing_runs().await;
    let reply = outgoing.recv().await.unwrap();
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply, json!({"outcome": "cancelled"}));
    assert_eq!(desk.files(), before);
    assert!(!desk.some_shared_one_counts().await);
    // Nothing else was wrong with it.
    assert_eq!(rules_in(&page.save(request).await).len(), 1);
}

/// Wherever it was said. The new permission is listed, together with what stops it.
#[tokio::test]
async fn a_no_goes_on_winning() {
    for everywhere in [true, false] {
        let desk = Desk::ready().await;
        let page = page_of(&desk);
        let container = signed(&page, &yes_to_boss()).await;
        let mut no = yes_to_boss();
        no["effect"] = json!("block");
        if everywhere {
            no = yes_to(no["recipients"].take(), &[WORK, HOME]);
            no["effect"] = json!("block");
        }
        let said = rules_in(&page.save(no).await);
        let rules = rules_in(&page.save(with(&yes_to_boss(), &container)).await);
        let stopped_by = rules[0].get("stopped_by");
        assert_eq!(stopped_by, everywhere.then_some(&said[0]["id"]));
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Verdict::Refused);
        assert!(desk.some_shared_one_counts().await);
    }
}

/// An app that doesn't know any of this saves what it always did.
#[tokio::test]
async fn without_a_container_the_save_asks_and_writes_a_rule_of_this_computer() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let reply = page.save_after_the_question(yes_to_boss()).await;
    let rules = desk.rules_of_this_computer().await;
    assert_eq!(rules.len(), 1);
    assert_eq!(reply, json!({"result": {"rules": rules}}));
    assert_eq!(rules[0].effect, Effect::Allow);
    assert!(!desk.some_shared_one_counts().await);
}
