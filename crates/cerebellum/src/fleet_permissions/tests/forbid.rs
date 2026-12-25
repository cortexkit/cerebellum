//! "Don't allow emails to …" said on the Permissions page: when it counts on all of the
//! person's computers, how it gets there, and that it's never lost on the way. The page's
//! calls go through the real dispatcher.

use std::slice;

use cingulate_grant::DenyHolder;
use subc_protocol::FrameType;

use super::super::carrier::Failed;
use super::super::outbox::Rest;
use super::durable::block;
use super::mail_page::{ask, list, page};
use super::signed_mail::{by_computer, no_email, one, No};
use super::*;
use crate::email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount, Rule};
use crate::management_dispatch::email::tests::{Setup, AGENT};
use crate::permissions::RECORD;

const WORK: (&str, bool, &[&str]) = ("work", true, &["Ada@work.example", "team@work.example"]);
const HOME: (&str, bool, &[&str]) = ("home", true, &["ada@home.example"]);
const PRESS: &str = "press@example.com";

/// The page of this computer, where Mail has two accounts.
fn page_of(desk: &Desk) -> Setup {
    page_with(desk, true)
}

fn page_with(desk: &Desk, can_lift: bool) -> Setup {
    let page = Setup::on(page(desk, can_lift), Some(true), true);
    page.has_accounts(&[WORK, HOME]);
    page
}

/// "Don't allow", for these accounts.
fn no_to(recipients: Value, accounts: &[(&str, bool, &[&str])]) -> Value {
    let accounts = accounts
        .iter()
        .map(|(id, _, addresses)| json!({"mail_account_id": id, "addresses": addresses}));
    json!({
        "agent_id": AGENT, "effect": "block", "recipients": recipients,
        "accounts": accounts.collect::<Vec<_>>(),
    })
}

fn no_to_press() -> Value {
    no_to(json!({"kind": "exact", "value": PRESS}), &[WORK, HOME])
}

fn one_row(reply: &Value) -> Value {
    let rows = reply["result"]["rules"].as_array();
    let rows = rows.unwrap_or_else(|| panic!("no rules: {reply}"));
    assert_eq!(rows.len(), 1, "{reply}");
    rows[0].clone()
}

impl Desk {
    /// Whether an email to this recipient is refused, whatever else is allowed.
    async fn refuses(&self, to: &str) -> bool {
        let listed = self.rules.shared_rules().listed().await;
        let recipient = RecipientScope::parse("exact", Some(to)).unwrap();
        listed.stopped_by(AGENT, &recipient).is_some()
    }

    async fn rules_here(&self) -> Vec<Rule> {
        self.rules.list(None).await.unwrap()
    }

    /// A rule that was saved before, for one account.
    async fn rule_here(&self, effect: Effect) -> Rule {
        let accounts = [ReviewedAccount {
            mail_account_id: "work".into(),
            addresses: vec!["Ada@work.example".into()],
        }];
        let add = Add {
            agent_id: AGENT,
            computer: &ComputerId::from_connected_devices_self(HERE.into()).unwrap(),
            accounts: &accounts,
            recipients: &RecipientScope::parse("exact", Some(PRESS)).unwrap(),
            effect,
            replaces: None,
        };
        self.rules.add(add, || true).await.unwrap().remove(0)
    }

    /// What Connected Devices was asked to sign, and the container that it makes of it.
    async fn signed_no(&self) -> Vec<u8> {
        self.outbox(false).await;
        let asked = self.devices.calls_of(carrier::SIGN_DENY);
        let [asked] = &asked[..] else {
            panic!("one call: {asked:?}");
        };
        assert_eq!(asked.as_object().unwrap().len(), 2, "{asked}");
        let record = cingulate_grant::canonicalize(asked["record"].to_string().as_bytes());
        let record = Record::decode(&record.unwrap()).unwrap();
        let payload = URL_SAFE_NO_PAD.decode(asked["payload_b64url"].as_str().unwrap());
        by_computer(&record, Some(&payload.unwrap()))
    }
}

/// However many accounts were named, it's one row, and it's there before it's signed.
#[tokio::test]
async fn a_no_for_every_account_counts_and_is_listed_before_anybody_has_signed_it() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let row = one_row(&page.save(no_to_press()).await);
    let deny_id = row["fleet"]["deny_id"].clone();
    let digest = row["fleet"]["record_digest"].clone();
    assert_eq!(
        row,
        json!({
            "id": format!("fleet:{}:0", deny_id.as_str().unwrap()),
            "effect": "deny", "agent_id": AGENT,
            "holder": {"kind": "agent", "agent_id": AGENT},
            "module": "cerebellum", "subject_label": "Block email",
            "scope": "email_send",
            "scope_label": "Block email to press@example.com with Apple Mail, from any account",
            "granted_at_ms": NOW,
            "fleet": {
                "deny_id": deny_id, "record_digest": digest,
                "row_key": format!("agent:{AGENT}|ability:apple-mail|email:exact:{PRESS}"),
                "computers": "fleet",
            },
        })
    );
    assert!(desk.refuses(PRESS).await);
    assert!(desk.rules_here().await.is_empty());
    let (_, listed) = ask(&page.planes, crate::permissions::LIST, json!({})).await;
    assert_eq!(listed, json!({"grants": [row]}));
    let record = json!({"id": row["id"]});
    let (kind, reply) = ask(&page.planes, RECORD, record.clone()).await;
    assert_eq!(
        (kind, &reply["code"]),
        (FrameType::Error, &json!("not_found"))
    );

    // Signed, it's the same row, and the other computer refuses the email as well.
    let container = desk.signed_no().await;
    desk.deliver(&container).await.unwrap();
    assert_eq!(list(&page.planes, json!({})).await, slice::from_ref(&row));
    let (_, reply) = ask(&page.planes, RECORD, record).await;
    assert_eq!(
        reply["container_b64url"],
        URL_SAFE_NO_PAD.encode(&container)
    );
    let there = Desk::elsewhere().await;
    there.deliver(&container).await.unwrap();
    assert!(there.refuses(PRESS).await);
}

/// "Never from my work address", said with another account in the list, isn't "never".
#[tokio::test]
async fn a_no_for_some_of_the_senders_stays_a_rule_of_this_computer() {
    let press = || json!({"kind": "exact", "value": PRESS});
    let one_address: (&str, bool, &[&str]) = ("work", true, &["Ada@work.example"]);
    for named in [vec![WORK], vec![HOME], vec![one_address, HOME]] {
        let desk = Desk::ready().await;
        let page = page_of(&desk);
        let reply = page.save(no_to(press(), &named)).await;
        let rows = desk.rules_here().await;
        assert_eq!(reply, json!({"result": {"rules": rows}}));
        assert_eq!(rows.len(), named.len());
        assert!(!desk.refuses(PRESS).await, "it was said for {named:?} only");
        desk.outbox(false).await;
        assert!(desk.devices.calls_of(carrier::SIGN_DENY).is_empty());
    }
    // An account that is switched off can't be named, so it doesn't matter.
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let off: (&str, bool, &[&str]) = ("old", false, &["ada@old.example"]);
    page.has_accounts(&[WORK, off]);
    one_row(&page.save(no_to(press(), &[WORK])).await);
    assert!(desk.refuses(PRESS).await);
}

/// In each of these cases it's today's rule, with today's reply.
#[tokio::test]
async fn where_a_condition_is_missing_the_no_is_a_rule_of_this_computer() {
    enum Case {
        NoGroup,
        NobodyCanLift,
        NoKeys,
        Unreadable,
        NoSuchAddress,
        NotSaved,
    }
    use Case::*;
    for (case, name) in [
        (NoGroup, "no other computers"),
        (NobodyCanLift, "Approvals can't show or lift it"),
        (NoKeys, "Connected Devices is away"),
        (Unreadable, "the records can't be read"),
        (NoSuchAddress, "no record can have this address"),
        (NotSaved, "the record can't be saved"),
    ] {
        let mut desk = Desk::ready().await;
        let mut request = no_to_press();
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
            Unreadable => {
                std::fs::write(desk.file(), b"{").unwrap();
                desk.restart();
                desk.hear().await;
            }
            NoSuchAddress => request["recipients"]["value"] = json!("press@10.0.0.1"),
            NotSaved => drop(block(&desk.file())),
            NobodyCanLift => {}
        }
        let page = page_with(&desk, !matches!(case, NobodyCanLift));
        let reply = page.save(request).await;
        let rows = desk.rules_here().await;
        assert_eq!(rows.len(), 2, "{name}: {reply}");
        assert!(rows.iter().all(|row| row.effect == Effect::Block));
        assert_eq!(reply, json!({"result": {"rules": rows}}), "{name}");
        let denies = desk.rules.shared_rules().listed().await.denies;
        assert!(denies.is_empty(), "{name}");
        assert!(
            desk.devices.calls_of(carrier::SIGN_DENY).is_empty(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn nothing_is_written_about_a_deleted_fonso() {
    let desk = Desk::ready().await;
    desk.ended.insert(AGENT);
    let reply = page_of(&desk).save(no_to_press()).await;
    assert_eq!(reply, json!({"outcome": "rules_unavailable"}));
    assert!(!desk.refuses(PRESS).await);
    assert!(desk.rules_here().await.is_empty());
}

/// A "Don't allow" counts during a pause, which only stops permissions.
#[tokio::test]
async fn a_no_that_is_said_during_a_pause_is_shared_and_counts() {
    let mut desk = Desk::ready().await;
    desk.deliver(&Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]).sign())
        .await
        .unwrap();
    std::fs::remove_file(desk.mark()).unwrap();
    desk.restart();
    desk.hear().await;
    let row = one_row(&page_of(&desk).save(no_to_press()).await);
    assert_eq!(row["fleet"]["computers"], "fleet");
    assert!(desk.refuses(PRESS).await);
}

#[tokio::test]
async fn the_same_no_again_names_the_one_that_is_there_and_writes_nothing() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let first = one_row(&page.save(no_to_press()).await);
    let before = std::fs::read(desk.file()).unwrap();
    let mut capitals = no_to_press();
    capitals["recipients"]["value"] = json!("press@EXAMPLE.com");
    for again in [no_to_press(), capitals] {
        assert_eq!(one_row(&page.save(again).await), first);
    }
    assert_eq!(std::fs::read(desk.file()).unwrap(), before);

    // One for every Fonso covers it, but somebody can lift that one by itself.
    let desk = Desk::ready().await;
    let press = Some("exact:press@example.com");
    let mut here_only = No::new(10, vec![no_email(one(AGENT), press)]);
    here_only.computers = Some(vec![HERE.into()]);
    let every = No::new(9, vec![no_email(DenyHolder::EveryAgent, press)]);
    for other in [every, here_only] {
        desk.deliver(&other.sign()).await.unwrap();
    }
    let row = one_row(&page_of(&desk).save(no_to_press()).await);
    assert!(![id(9), id(10)]
        .map(Value::from)
        .contains(&row["fleet"]["deny_id"]));
    let there = No::new(11, vec![no_email(one(AGENT), Some("domain:acme.com"))]);
    desk.deliver(&there.sign()).await.unwrap();
    let acme = json!({"kind": "domain", "value": "Acme.com"});
    let row = one_row(&page_of(&desk).save(no_to(acme, &[WORK, HOME])).await);
    assert_eq!(row["fleet"]["deny_id"], id(11), "it came from elsewhere");
}

#[tokio::test]
async fn an_edit_writes_the_no_first_and_then_removes_the_old_rule() {
    for old in [Effect::Allow, Effect::Block] {
        let desk = Desk::ready().await;
        let page = page_of(&desk);
        let mut request = no_to_press();
        request["replaces"] = json!(desk.rule_here(old).await.rule_id);
        let reply = match old {
            Effect::Allow => page.save(request).await,
            Effect::Block => page.save_over_a_no(request).await,
        };
        assert_eq!(one_row(&reply)["fleet"]["computers"], "fleet");
        assert!(desk.refuses(PRESS).await);
        assert!(desk.rules_here().await.is_empty());
    }
    // A shared one is no rule that can be edited.
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let mut again = no_to_press();
    again["replaces"] = one_row(&page.save(no_to_press()).await)["id"].clone();
    assert_eq!(page.save(again).await, json!({"outcome": "rule_unknown"}));
}

/// The new one is there already, so nobody may be told that nothing happened.
#[cfg(unix)]
#[tokio::test]
async fn a_no_stays_when_the_old_rule_cant_be_removed() {
    for old in [Effect::Allow, Effect::Block] {
        let mut desk = Desk::ready().await;
        let page = page_of(&desk);
        // The first one raises the version of the rules' file. Only the edit fails below.
        let other = json!({"kind": "exact", "value": "other@example.com"});
        one_row(&page.save(no_to(other, &[WORK, HOME])).await);
        let mut request = no_to_press();
        request["replaces"] = json!(desk.rule_here(old).await.rule_id);
        let mut pending = desk.rules_file().into_os_string();
        pending.push(".pending");
        crate::email_rules::fail_next_directory_sync(Path::new(&pending));
        let reply = match old {
            Effect::Allow => page.save(request.clone()).await,
            Effect::Block => page.save_over_a_no(request.clone()).await,
        };
        assert_eq!(reply["outcome"], "save_unconfirmed", "{old:?}: {reply}");
        assert!(desk.refuses(PRESS).await, "{old:?}");
        drop(page);
        // The program ends before anybody tries again.
        desk.restart();
        assert!(desk.refuses(PRESS).await, "{old:?}: after a restart");
        desk.outbox(false).await;
        assert_eq!(desk.devices.calls_of(carrier::SIGN_DENY).len(), 2);
        if old == Effect::Allow {
            // The rules drop an Allow whose removal isn't certain.
            assert!(desk.rules_here().await.is_empty());
            continue;
        }
        assert_eq!(desk.rules_here().await.len(), 1, "both stand");
        // The same request again finds the new one and finishes the edit.
        one_row(&page_of(&desk).save_over_a_no(request).await);
        assert!(desk.rules_here().await.is_empty());
        assert_eq!(desk.rules.shared_rules().listed().await.denies.len(), 2);
    }
}

#[tokio::test]
async fn an_unsigned_no_is_handed_over_until_it_is_taken_and_counts_all_the_while() {
    let mut desk = Desk::ready().await;
    one_row(&page_of(&desk).save(no_to_press()).await);
    desk.devices.takes.store(false, Ordering::SeqCst);
    assert_eq!(desk.outbox(false).await, Rest::Retry);
    desk.restart();
    assert_eq!(desk.outbox(false).await, Rest::Retry);
    desk.devices.takes.store(true, Ordering::SeqCst);
    desk.outbox(false).await;
    desk.outbox(false).await;
    let asked = desk.devices.calls_of(carrier::SIGN_DENY);
    assert_eq!(asked.len(), 3);
    assert!(asked.iter().all(|call| *call == asked[0]));
    // Taken over isn't signed yet.
    let row = list(&page_of(&desk).planes, json!({})).await;
    assert_eq!(row[0]["granted_at_ms"], NOW);
    assert!(desk.refuses(PRESS).await);
}

#[tokio::test]
async fn a_no_that_is_never_signed_is_handed_over_once_and_goes_on_counting_here() {
    let mut desk = Desk::ready().await;
    one_row(&page_of(&desk).save(no_to_press()).await);
    desk.devices.never_signs.store(true, Ordering::SeqCst);
    assert_ne!(desk.outbox(false).await, Rest::Retry);
    desk.outbox(true).await;
    desk.restart();
    desk.outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::SIGN_DENY).len(), 1);
    assert!(desk.refuses(PRESS).await);
    assert_eq!(list(&page_of(&desk).planes, json!({})).await.len(), 1);
}

#[test]
fn only_the_vaults_last_word_ends_the_attempts() {
    // As Connected Devices has recorded them.
    for (refusal, ends) in [
        (
            r#"{"code":"fed_bad_request","detail":{"reason":"deny_not_requested"},"message":"the vault doesn't sign this record"}"#,
            true,
        ),
        (
            r#"{"code":"fed_bad_request","detail":{"reason":"deny_not_addressed"},"message":"the vault doesn't sign this record"}"#,
            true,
        ),
        (
            r#"{"code":"fed_bad_request","message":"payload_digest_mismatch"}"#,
            false,
        ),
        (r#"{"code":"fed_not_ready","message":"no fleet"}"#, false),
        (
            r#"{"code":"fed_bad_request","detail":{"reason":"machine_id_unavailable"},"message":"m"}"#,
            false,
        ),
        ("not a refusal", false),
    ] {
        let reason = crate::login_capture::vault_wire::error_frame_reason(refusal.as_bytes());
        let failed = Failed::because(reason.as_deref());
        assert_eq!(matches!(failed, Failed::NeverSigned), ends, "{refusal}");
    }
}

/// It no longer counts there, and the person hears that, as of one that was delivered.
#[tokio::test]
async fn health_names_a_no_of_this_computer_that_belongs_to_another_group() {
    let mut desk = Desk::ready().await;
    one_row(&page_of(&desk).save(no_to_press()).await);
    let before = desk.health();
    desk.devices
        .say(|book| book["fleet_id"] = json!("fleet-two"));
    desk.hear().await;
    assert!(!desk.refuses(PRESS).await);
    for time in ["at once", "after a restart"] {
        let said = desk.health();
        let more: Vec<_> = said.iter().filter(|one| !before.contains(one)).collect();
        assert!(
            more.iter().any(|one| one.contains("isn't in that group")),
            "{time}: {more:?}"
        );
        desk.restart();
        desk.hear().await;
    }
}

/// The page hears that it's done only when no such email can leave any more.
#[cfg(mail_reviewed)]
#[tokio::test(start_paused = true)]
async fn a_no_waits_for_an_email_that_is_just_being_handed_to_mail() {
    use crate::email_rules::matching::SendHandoff;
    use crate::mail_handoffs::Signal;

    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let mut rule = desk.rule_here(Effect::Allow).await;
    rule.agent_id = AGENT.into();
    // This email goes to right@example.net.
    let handoff = SendHandoff::for_test(&rule, &[]);
    let send = desk
        .rules
        .handoffs
        .register(AGENT, Signal::default(), Some(handoff));
    // It has nothing to do with another recipient.
    one_row(&page.save(no_to_press()).await);
    let right = json!({"kind": "exact", "value": "right@example.net"});
    let reply = page.save(no_to(right, &[WORK, HOME])).await;
    assert_eq!(reply, crate::mail_handoffs::unconfirmed_rule());
    assert!(desk.refuses("right@example.net").await);
    drop(send);
}
