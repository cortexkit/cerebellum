//! What signed records allow and refuse for Apple Mail, up to the checks that
//! every email goes through. Real emails go out in the tests of the `send` command.

use std::future::ready;
use std::time::Duration;

use cingulate_grant::{DenyAction, DenyHolder};
use tokio::time::Instant;

use super::super::mail::SENDING;
use super::signed_mail::*;
use super::*;
use crate::authorization::COMPOSE;
use crate::email_rules::matching::{Path as Way, Refusal as SendRefusal, SendScope};
use crate::email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount};
use crate::grant_revokes::FirstDrain;

pub(super) const ADA: &str = "ada@work.example";
const BOSS: &str = "boss@acme.com";
pub(super) const ACME: &str = "domain:acme.com";
const MARBLE: &str = "agent-marble";

pub(super) fn here() -> ComputerId {
    ComputerId::from_connected_devices_self(HERE.into()).unwrap()
}

pub(super) fn cutoff() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn strings(to: &[&str]) -> Vec<String> {
    to.iter().map(|to| (*to).to_owned()).collect()
}

pub(super) fn scope<'a>(agent: &'a str, sender: &'a str, to: &'a [String]) -> SendScope<'a> {
    SendScope {
        agent_id: agent,
        mail_account_id: "account",
        sender,
        recipients: to,
    }
}

/// What becomes of an email before anything is made in Mail.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Goes,
    Asks,
    Refused,
    /// Nobody can tell what the person doesn't allow.
    Unavailable(&'static str),
}
use Verdict::*;

#[tokio::test(start_paused = true)]
async fn only_matching_mail_waits_for_the_first_book_and_is_checked_again() {
    let mut desk = Desk::ready().await;
    let to = strings(&[BOSS]);
    let send = scope(CEDAR, ADA, &to);
    let allows = Permission::new(1, vec![sending(CEDAR, ADA, "anyone")]);
    desk.deliver(&allows.sign()).await.unwrap();
    assert_eq!(verdict(&desk, send, true).await, Goes);
    desk.restart();
    let started = Instant::now();
    desk.grants
        .fleet
        .wait_for_shared_mail(scope(MARBLE, ADA, &to))
        .await;
    assert_eq!(started.elapsed(), Duration::ZERO);
    tokio::join!(desk.grants.fleet.wait_for_shared_mail(send), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        desk.devices.say(|book| book["hold"] = json!("in-recovery"));
        desk.hear().await;
    });
    assert_eq!(started.elapsed(), Duration::from_secs(1));
    assert_eq!(verdict(&desk, send, true).await, Asks);
}

async fn verdict(desk: &Desk, scope: SendScope<'_>, allows_count: bool) -> Verdict {
    let drain = FirstDrain::default();
    let computer = || ready(Some(here()));
    let evaluated = desk
        .rules
        .evaluate_with(scope, computer, &drain, cutoff(), allows_count);
    match evaluated.await {
        Err(SendRefusal::SharedUnavailable(why)) => Unavailable(why),
        Err(refusal) => panic!("{refusal:?}"),
        Ok(evaluation) => match evaluation.path {
            Way::Blocked => Refused,
            Way::Covered(_) => Goes,
            Way::Review(review) => {
                desk.rules.remove_review(&review).await;
                Asks
            }
        },
    }
}

/// A new email from Ada's account.
pub(super) async fn email_to(desk: &Desk, agent: &str, to: &[&str]) -> Verdict {
    verdict(desk, scope(agent, ADA, &strings(to)), true).await
}

/// A rule that the person saved on this computer alone.
pub(super) async fn local(desk: &Desk, agent: &str, to: RecipientScope, effect: Effect) -> String {
    let accounts = [ReviewedAccount {
        mail_account_id: "account".into(),
        addresses: vec![ADA.into()],
    }];
    let add = Add {
        agent_id: agent,
        computer: &here(),
        accounts: &accounts,
        recipients: &to,
        effect,
    };
    let created = desk.rules.add(add, || true).await.unwrap();
    created[0].rule_id.clone()
}

async fn with(records: &[Vec<u8>]) -> Desk {
    let desk = Desk::ready().await;
    for record in records {
        desk.deliver(record).await.unwrap();
    }
    desk
}

fn allow(number: u64, to: &str) -> Vec<u8> {
    Permission::new(number, vec![sending(CEDAR, ADA, to)]).sign()
}

fn no(number: u64, holder: DenyHolder, to: &str) -> No {
    No::new(number, vec![no_email(holder, Some(to))])
}

/// Where the person said no must make no difference to which spellings of an address
/// it covers.
#[tokio::test]
async fn a_no_of_this_computer_and_a_shared_one_cover_the_same_spellings() {
    let mut asked = 0;
    for &(first, second, same) in crate::email_rules::SPELLINGS {
        for (refused, to) in [(first, second), (second, first)] {
            let Some(scope) = RecipientScope::parse("exact", Some(refused)) else {
                // Mail can list such a sender, but no email can go there.
                assert!(refused.contains('&'), "{refused}");
                continue;
            };
            let expected = if same { Refused } else { Asks };
            // A record has the domain in lower case.
            let (name, domain) = refused.rsplit_once('@').unwrap();
            let key = format!("exact:{name}@{}", domain.to_ascii_lowercase());
            let shared = no(1, DenyHolder::EveryAgent, &key);
            let desk = with(&[shared.sign()]).await;
            assert_eq!(email_to(&desk, CEDAR, &[to]).await, expected, "{key} {to}");
            desk.deliver(&shared.lift(2)).await.unwrap();
            assert_eq!(email_to(&desk, CEDAR, &[to]).await, Asks, "{key} {to}");
            local(&desk, CEDAR, scope, Effect::Block).await;
            assert_eq!(
                email_to(&desk, CEDAR, &[to]).await,
                expected,
                "{refused} {to}"
            );
            asked += 1;
        }
    }
    assert!(asked > 60, "{asked}");
}

#[tokio::test]
async fn a_permission_for_emails_in_any_other_form_is_refused_for_good() {
    let row = || sending(CEDAR, ADA, ACME);
    let changed = |change: fn(&mut RowInput)| {
        let mut row = row();
        change(&mut row);
        Permission::new(1, vec![row])
    };
    let from = |sender: &str| Permission::new(1, vec![sending(CEDAR, sender, ACME)]);
    let to = |key: &str| Permission::new(1, vec![sending(CEDAR, ADA, key)]);
    let mut expiring = Permission::new(1, vec![row()]);
    expiring.expires_at_ms = Some((NOW + DAY) as i64);
    let mut keeping = Permission::new(1, vec![row()]);
    keeping.decision = Decision::KeepExisting;
    let seventeen = (0..17)
        .map(|n| sending(CEDAR, &format!("ada{n}@work.example"), ACME))
        .collect();
    for (case, permission, reason) in [
        (
            "no recipients",
            changed(|row| row.resource = None),
            "subject_unsupported",
        ),
        (
            "a website",
            changed(|row| row.resource = site(CEDAR, EXAMPLE, "browse").resource),
            "subject_unsupported",
        ),
        (
            "another connection",
            changed(|row| row.subject.id = "gmail:ada@work.example".into()),
            "subject_unsupported",
        ),
        (
            "the ability",
            changed(|row| {
                row.subject.kind = SubjectKind::Ability;
                row.subject.id = APPLE_MAIL.into();
            }),
            "subject_unsupported",
        ),
        (
            "a capital letter",
            from("Ada@work.example"),
            "subject_unsupported",
        ),
        ("no address", from("ada"), "subject_unsupported"),
        ("no account", from(""), "subject_unsupported"),
        (
            "a project",
            changed(|row| {
                row.holder = Holder::Project {
                    project_root: "/work".into(),
                }
            }),
            "holder_unsupported",
        ),
        (
            "another action",
            changed(|row| row.actions[0].id = "draft".into()),
            "action_unknown",
        ),
        (
            "another meaning",
            changed(|row| row.actions[0].definition_digest = "ab".repeat(32)),
            "action_unknown",
        ),
        (
            "other words",
            changed(|row| row.actions[0].label = "Write emails".into()),
            "action_unknown",
        ),
        (
            "another effect",
            changed(|row| row.actions[0].effect = cingulate_grant::Effect::Read),
            "action_unknown",
        ),
        (
            "two actions",
            changed(|row| {
                let mut second = row.actions[0].clone();
                second.id = "reply".into();
                row.actions.push(second);
            }),
            "terms_unsupported",
        ),
        ("an end date", expiring, "terms_unsupported"),
        ("another decision", keeping, "terms_unsupported"),
        (
            "seventeen addresses",
            Permission::new(1, seventeen),
            "terms_unsupported",
        ),
        (
            "two Fonsos",
            Permission::new(1, vec![row(), sending(MARBLE, ADA, ACME)]),
            "terms_unsupported",
        ),
        (
            "two recipients",
            Permission::new(1, vec![row(), sending(CEDAR, "bo@work.example", "anyone")]),
            "terms_unsupported",
        ),
        (
            "a website beside it",
            Permission::new(1, vec![row(), site(CEDAR, EXAMPLE, "browse")]),
            "terms_unsupported",
        ),
        (
            "everybody at a mail provider",
            to("domain:gmail.com"),
            "terms_unsupported",
        ),
        (
            "everybody below a mail provider",
            to("domain:mail.gmx.co.uk"),
            "terms_unsupported",
        ),
        (
            "a deleted Fonso",
            Permission::new(1, vec![sending("agent-gone", ADA, ACME)]),
            "agent_deleted",
        ),
    ] {
        let desk = Desk::ready().await;
        desk.ended.insert("agent-gone");
        desk.deliver(&permission.sign()).await.unwrap();
        assert_eq!(
            desk.answer(1),
            Some(("refused".into(), Some(reason.into()))),
            "{case}"
        );
        let shared = desk.rules.shared_rules().allows().await;
        assert!(shared.is_empty(), "{case}: {shared:?}");
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks, "{case}");
    }
}

/// If this fails, "Always send email" now means something else than the records say that
/// the person signed. Add a second definition and keep this one.
#[test]
fn the_digest_says_what_a_permission_for_emails_allows() {
    assert_eq!(SENDING.computed_digest(), SENDING.digest);
    assert_eq!(SENDING.label, "Always send email");
}

#[tokio::test]
async fn a_shared_permission_lets_exactly_its_emails_go() {
    let longest = format!("{}@{}.example", "a".repeat(64), "b".repeat(63));
    for (key, to, goes) in [
        ("exact:Boss@acme.com", &["Boss@acme.com"][..], true),
        ("exact:Boss@acme.com", &["Boss@ACME.com"], true),
        // An allow names one address as the person saw it.
        ("exact:Boss@acme.com", &["boss@acme.com"], false),
        ("exact:boss@acme.com", &["boss+x@acme.com"], false),
        (ACME, &["anna@acme.com", "bo@Acme.com"], true),
        (ACME, &["anna@mail.acme.com"], false),
        (ACME, &["anna@acme.com", "bo@example.org"], false),
        ("anyone", &["anna@acme.com", "bo@example.org"], true),
        ("anyone", &[longest.as_str()], true),
    ] {
        let desk = with(&[allow(1, key)]).await;
        let expected = if goes { Goes } else { Asks };
        assert_eq!(email_to(&desk, CEDAR, to).await, expected, "{key} {to:?}");
        assert_eq!(email_to(&desk, MARBLE, to).await, Asks, "another Fonso");
        for (sender, same) in [("ADA@Work.Example", true), ("bo@work.example", false)] {
            let to = strings(to);
            let expected = if goes && same { Goes } else { Asks };
            let from = verdict(&desk, scope(CEDAR, sender, &to), true).await;
            assert_eq!(from, expected, "{sender} {key} {to:?}");
        }
    }
}

#[tokio::test]
async fn one_choice_for_several_addresses_counts_for_each_and_is_removed_one_by_one() {
    let senders = [ADA, "bo@work.example"];
    let rows = senders.map(|sender| sending(CEDAR, sender, ACME)).to_vec();
    let desk = with(&[Permission::new(1, rows).sign()]).await;
    let to = strings(&[BOSS]);
    for sender in senders {
        let from = verdict(&desk, scope(CEDAR, sender, &to), true).await;
        assert_eq!(from, Goes, "{sender}");
    }
    let shared = desk.rules.shared_rules().allows().await;
    let mut ids: Vec<_> = shared.iter().map(|allow| allow.id.clone()).collect();
    ids.sort();
    assert_eq!(ids, [0, 1].map(|n| format!("fleet:{}:{n}", id(1))));
    let ada = shared.iter().find(|allow| allow.sender == ADA).unwrap();
    let removed = desk.grants.remove_shared_row(&ada.id).await.unwrap();
    assert_eq!(removed.count, 1);
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    let from = verdict(&desk, scope(CEDAR, senders[1], &to), true).await;
    assert_eq!(from, Goes);
}

/// The library decides whom a "Don't allow" means. This is about asking it for
/// every recipient, and before everything that could let the email go.
#[tokio::test]
async fn a_shared_no_wins_over_every_kind_of_yes() {
    let everybody = || DenyHolder::EveryAgent;
    let project = || DenyHolder::Project {
        project_root: "/work/app".into(),
    };
    for (case, no, to, refused) in [
        (
            "the address",
            no(9, one(CEDAR), "exact:boss@acme.com"),
            &[BOSS][..],
            true,
        ),
        (
            "another spelling",
            no(9, one(CEDAR), "exact:boss@acme.com"),
            &["Boss+x@ACME.com"],
            true,
        ),
        (
            "somebody else there",
            no(9, one(CEDAR), "exact:boss@acme.com"),
            &["anna@acme.com"],
            false,
        ),
        // The people in To, Cc and Bcc stand in one list.
        (
            "the first",
            no(9, one(CEDAR), "exact:boss@acme.com"),
            &[BOSS, "anna@acme.com", "bo@acme.com"],
            true,
        ),
        (
            "the second",
            no(9, one(CEDAR), "exact:boss@acme.com"),
            &["anna@acme.com", BOSS, "bo@acme.com"],
            true,
        ),
        (
            "the last",
            no(9, one(CEDAR), "exact:boss@acme.com"),
            &["anna@acme.com", "bo@acme.com", BOSS],
            true,
        ),
        ("the domain", no(9, one(CEDAR), ACME), &[BOSS], true),
        ("everybody", no(9, one(CEDAR), "anyone"), &[BOSS], true),
        (
            "every email",
            No::new(9, vec![no_email(one(CEDAR), None)]),
            &[BOSS],
            true,
        ),
        ("another Fonso's", no(9, one(MARBLE), ACME), &[BOSS], false),
        ("every Fonso's", no(9, everybody(), ACME), &[BOSS], true),
        // No call says in which project its Fonso works.
        ("a project's", no(9, project(), ACME), &[BOSS], true),
        (
            "a project's, for others",
            no(9, project(), "exact:anna@acme.com"),
            &[BOSS],
            false,
        ),
    ] {
        for shared in [true, false] {
            let desk = Desk::ready().await;
            // Even for exactly the address that the "Don't allow" names.
            for (number, key) in [(1, ACME), (2, "exact:boss@acme.com")] {
                if shared {
                    desk.deliver(&allow(number, key)).await.unwrap();
                } else {
                    let (kind, value) = key.split_once(':').unwrap();
                    let to = RecipientScope::parse(kind, Some(value)).unwrap();
                    local(&desk, CEDAR, to, Effect::Allow).await;
                }
            }
            if !case.starts_with("another spelling") {
                assert_eq!(email_to(&desk, CEDAR, to).await, Goes, "{case}");
            }
            desk.deliver(&no.sign()).await.unwrap();
            let expected = if refused { Refused } else { Goes };
            assert_eq!(
                email_to(&desk, CEDAR, to).await,
                expected,
                "{case} {shared}"
            );
            // A reply always asks, but not when it's refused.
            let expected = if refused { Refused } else { Asks };
            let to = strings(to);
            let reply = verdict(&desk, scope(CEDAR, ADA, &to), false).await;
            assert_eq!(reply, expected, "a reply: {case} {shared}");
            // A permission that comes later doesn't lift it.
            let mut later = Permission::new(3, vec![sending(CEDAR, ADA, "anyone")]);
            later.issued_at_ms = NOW + 60_000;
            desk.deliver(&later.sign()).await.unwrap();
            let after = verdict(&desk, scope(CEDAR, ADA, &to), true).await;
            assert_eq!(
                after,
                if refused { Refused } else { Goes },
                "{case} {shared}"
            );
        }
    }
}

#[tokio::test]
async fn a_no_of_this_computer_also_wins_over_a_shared_permission() {
    let desk = with(&[allow(1, ACME)]).await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    let boss = RecipientScope::parse("exact", Some(BOSS)).unwrap();
    let rule = local(&desk, CEDAR, boss, Effect::Block).await;
    assert_eq!(email_to(&desk, CEDAR, &["boss+x@acme.com"]).await, Refused);
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
    assert!(desk.rules.revoke(&rule).await.unwrap());
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
}

#[tokio::test]
async fn a_shared_no_wins_over_an_email_that_the_person_has_just_approved() {
    for approved in [true, false] {
        let desk = Desk::ready().await;
        let to = strings(&["anna@acme.com", BOSS]);
        let scope = scope(CEDAR, ADA, &to);
        let drain = FirstDrain::default();
        let mut evaluation = desk
            .rules
            .evaluate(scope, || ready(Some(here())), &drain, cutoff())
            .await
            .unwrap();
        let Way::Review(review) = &mut evaluation.path else {
            panic!("the person must be asked");
        };
        if approved {
            desk.rules.approve(review, cutoff()).await.unwrap();
        }
        // About somebody else, so the card stays.
        desk.deliver(&no(8, one(CEDAR), "exact:eve@acme.com").sign())
            .await
            .unwrap();
        let rules = desk.rules.lock_commit_rules(cutoff()).await.unwrap();
        assert_eq!(
            rules.still_holds(scope, &evaluation, Some(&here()), &drain),
            Ok(())
        );
        drop(rules);

        desk.deliver(&no(9, one(CEDAR), "exact:boss@acme.com").sign())
            .await
            .unwrap();
        let rules = desk.rules.lock_commit_rules(cutoff()).await.unwrap();
        assert_eq!(
            rules.still_holds(scope, &evaluation, Some(&here()), &drain),
            Err(SendRefusal::Blocked)
        );
        assert!(matches!(
            rules.authorize(scope, &evaluation, Some(&here()), &drain),
            Err(SendRefusal::Blocked)
        ));
        drop(rules);
        let Way::Review(review) = &mut evaluation.path else {
            unreachable!();
        };
        if !approved {
            // The card that is still open closes.
            tokio::time::timeout(Duration::from_secs(1), review.withdrawn())
                .await
                .expect("the card stays open for an email that is refused");
        }
    }
}

#[tokio::test]
async fn a_card_about_an_address_closes_when_its_permission_goes() {
    let desk = with(&[allow(1, ACME)]).await;
    let to = strings(&["eve@example.org"]);
    let drain = FirstDrain::default();
    let mut paths = Vec::new();
    for sender in [ADA, "bo@work.example"] {
        let evaluated = desk.rules.evaluate(
            scope(CEDAR, sender, &to),
            || ready(Some(here())),
            &drain,
            cutoff(),
        );
        paths.push(evaluated.await.unwrap().path);
    }
    let [Way::Review(ada), Way::Review(bo)] = &mut paths[..] else {
        panic!("the permission doesn't cover this recipient");
    };
    desk.deliver(&removal(20, 1)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), ada.withdrawn())
        .await
        .expect("as after the removal of a rule of this computer");
    assert_eq!(desk.rules.approve(bo, cutoff()).await, Ok(()));
}

#[tokio::test]
async fn a_no_ends_only_with_a_lift_that_a_device_of_the_person_signed() {
    let mut desk = with(&[allow(1, ACME)]).await;
    let no = no(9, one(CEDAR), "exact:boss@acme.com");
    // Any computer of the person may say no.
    desk.deliver(&no.sign_here()).await.unwrap();
    assert_eq!(desk.answer(9), Some(("applied".into(), None)));
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    desk.deliver(&no.lift_by_computer(10)).await.unwrap();
    desk.deliver(&removal(11, 9)).await.unwrap();
    desk.restart();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    desk.deliver(&no.lift(12)).await.unwrap();
    assert_eq!(desk.answer(12), Some(("applied".into(), None)));
    assert_eq!(desk.answer(9), Some(("removed".into(), None)));
    // The permission was there all the time.
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    desk.deliver(&no.sign_here()).await.unwrap();
    desk.restart();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.hear().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
}

/// After a restore a removal or a "Don't allow" may be missing, so no permission
/// counts. A "Don't allow" from before can only be too strict.
#[tokio::test]
async fn while_the_records_pause_a_shared_no_counts_and_no_permission_does() {
    let mut desk = with(&[
        allow(1, "anyone"),
        no(9, one(CEDAR), "exact:boss@acme.com").sign(),
    ])
    .await;
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    std::fs::remove_file(desk.mark()).unwrap();
    desk.restart();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    // Another "Don't allow" may be missing, so a rule of this computer doesn't count.
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Asks);
    // One that comes during the pause counts at once, too.
    let eve = no(10, one(CEDAR), "exact:eve@acme.com");
    desk.deliver(&eve.sign()).await.unwrap();
    assert_eq!(email_to(&desk, CEDAR, &["eve@acme.com"]).await, Refused);
    desk.caught_up().await;
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
}

#[tokio::test]
async fn a_deleted_fonso_sends_nothing_under_a_shared_permission() {
    let mut desk = with(&[
        allow(1, ACME),
        Permission::new(2, vec![sending(MARBLE, ADA, ACME)]).sign(),
    ])
    .await;
    // From the moment on in which it's known, whatever becomes of the record.
    desk.ended.insert(CEDAR);
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    let mut counts = Counts::default();
    desk.grants.remove_agent(CEDAR, &mut counts).await.unwrap();
    let mut expected = Counts::default();
    expected.add("shared_permissions", 1);
    assert_eq!(counts, expected);
    assert_eq!(
        desk.answer(1),
        Some(("refused".into(), Some("agent_deleted".into())))
    );
    desk.restart();
    let shared = desk.rules.shared_rules().allows().await;
    let holders: Vec<_> = shared.iter().map(|allow| &*allow.agent_id).collect();
    assert_eq!(holders, [MARBLE]);
    assert_eq!(email_to(&desk, MARBLE, &[BOSS]).await, Asks);
    desk.hear().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    assert_eq!(email_to(&desk, MARBLE, &[BOSS]).await, Goes);
}

/// One save, two places: a website and Mail never say different things.
#[tokio::test]
async fn a_step_that_cant_be_saved_changes_neither_websites_nor_mail() {
    const SITE: &str = "https://www.example.com";
    let website = |number| Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")]).sign();
    let desk = with(&[website(1), allow(2, ACME)]).await;
    let unblock = super::durable::block(&desk.file());
    let boss = no(9, one(CEDAR), "exact:boss@acme.com").sign();
    for record in [&boss, &removal(20, 1), &removal(21, 2)] {
        let problem = desk.deliver(record).await.unwrap_err();
        assert_eq!(problem.code(), "shared_permissions_not_saved");
        assert!(desk.allows(SITE, COMPOSE));
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    }
    let id = format!("fleet:{}:0", id(2));
    assert!(desk.grants.remove_shared_row(&id).await.is_err());
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    unblock();
    desk.deliver(&boss).await.unwrap();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    assert!(desk.allows(SITE, COMPOSE));
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
}

/// The files that the version before "Don't allow" saved: a permission for
/// example.com, and one for example.org with its removal.
#[tokio::test]
async fn the_files_of_the_version_before_this_one_open() {
    const FILE: &[u8] = include_bytes!("first-version/fleet-permissions.json");
    const MARK: &[u8] = include_bytes!("first-version/fleet-guard.mark");
    let mut desk = Desk::new();
    cerebellum_core::private_fs::create_dir_all(desk.mark().parent().unwrap()).unwrap();
    crate::agent_grants::save_private_atomic(&desk.file(), FILE).unwrap();
    crate::agent_grants::save_private_atomic(&desk.mark(), MARK).unwrap();
    desk.devices.go_silent();
    desk.restart();
    // That mark doesn't say where it was written, so everything pauses once.
    let [row] = &desk.grants.shared_rows()[..] else {
        panic!("one was removed, and the other one is there");
    };
    assert!(row.is_paused());
    assert!(!desk.allows("https://www.example.com", COMPOSE));
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    // It goes on from there, and reads what it saves itself.
    desk.devices.say(|_| {});
    desk.caught_up().await;
    assert!(desk.allows("https://www.example.com", COMPOSE));
    assert!(!desk.allows("https://example.org", COMPOSE));
    assert!(desk.health().is_empty());
    let boss = no(9, one(CEDAR), "exact:boss@acme.com").sign();
    desk.deliver(&boss).await.unwrap();
    desk.restart();
    assert!(!desk.allows("https://www.example.com", COMPOSE));
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    desk.hear().await;
    assert!(desk.allows("https://www.example.com", COMPOSE));
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
}

#[tokio::test]
async fn nothing_of_a_record_reaches_the_files_of_this_computers_own_answers() {
    let mut desk = with(&[
        allow(1, ACME),
        Permission::new(2, vec![site(CEDAR, EXAMPLE, "browse")]).sign(),
        no(9, one(CEDAR), "exact:boss@acme.com").sign(),
    ])
    .await;
    let clean = |desk: &Desk, step: &str| {
        for file in [desk.rules_file(), desk.local_file()] {
            let Ok(text) = std::fs::read_to_string(&file) else {
                continue;
            };
            for part in ["fleet:", CEDAR, "acme.com", &id(1), &id(9)] {
                assert!(!text.contains(part), "{step}: {part} in {text}");
            }
        }
    };
    let rule = local(&desk, MARBLE, RecipientScope::Anyone {}, Effect::Allow).await;
    assert!(desk.rules_file().exists());
    clean(&desk, "a new rule");
    local(&desk, MARBLE, RecipientScope::Anyone {}, Effect::Block).await;
    assert!(desk.rules.revoke(&rule).await.unwrap());
    clean(&desk, "a removed rule");
    desk.rules.remove_agent(MARBLE).await.unwrap();
    clean(&desk, "a deleted Fonso");
    desk.restart();
    clean(&desk, "a restart");
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Asks);
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    desk.hear().await;
    clean(&desk, "the first membership check");
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
}

/// A "Don't allow" may be in a file that can't be read. That must not let an email
/// go that the person has forbidden.
#[tokio::test]
async fn no_email_leaves_while_nobody_can_tell_what_the_person_forbade() {
    for (case, damage, advice) in [
        ("damaged", None, "restart Browser and Computer Use"),
        (
            "newer",
            Some(("version", 2)),
            "update Browser and Computer Use",
        ),
        (
            "newer records",
            Some(("format", 99)),
            "update Browser and Computer Use",
        ),
    ] {
        let mut desk = with(&[no(9, one(CEDAR), "exact:boss@acme.com").sign()]).await;
        local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
        assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
        let mut saved: Value =
            serde_json::from_slice(&std::fs::read(desk.file()).unwrap()).unwrap();
        let bytes = match damage {
            None => b"damaged".to_vec(),
            Some((member, number)) => {
                let at = if member == "version" {
                    &mut saved
                } else {
                    &mut saved["state"]
                };
                at[member] = json!(number);
                saved.to_string().into_bytes()
            }
        };
        std::fs::write(desk.file(), &bytes).unwrap();
        desk.restart();
        for to in [BOSS, "anna@acme.com"] {
            let Unavailable(why) = email_to(&desk, CEDAR, &[to]).await else {
                panic!("{case}: an email to {to} could go");
            };
            assert!(
                why.starts_with("No email was sent") && why.contains(advice),
                "{why}"
            );
        }
        let to = strings(&[BOSS]);
        let reply = verdict(&desk, scope(CEDAR, ADA, &to), false).await;
        assert!(matches!(reply, Unavailable(_)), "{case}: {reply:?}");
    }
}

#[tokio::test]
async fn an_email_waits_until_the_records_of_a_start_were_saved() {
    let mut desk = with(&[no(9, one(CEDAR), "exact:boss@acme.com").sign()]).await;
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    // Without the mark the first look at the records changes them.
    std::fs::remove_file(desk.mark()).unwrap();
    let bytes = std::fs::read(desk.file()).unwrap();
    desk.reopen(|file| {
        // The file was read, and saving it fails.
        let unblock = super::durable::block(file);
        Box::new(unblock)
    });
    let Unavailable(why) = email_to(&desk, CEDAR, &[BOSS]).await else {
        panic!("the email could go");
    };
    assert!(why.contains("couldn't save"), "{why}");
    assert_eq!(std::fs::read(desk.file()).unwrap(), bytes);
    // The outbox tries again.
    desk.outbox(true).await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Asks);
    desk.caught_up().await;
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
}

/// A computer that never shared anything has no file, and nothing changes there.
#[tokio::test]
async fn without_the_file_nothing_is_held_back() {
    let mut desk = Desk::new();
    desk.restart();
    assert!(!desk.file().exists());
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
}

#[tokio::test]
async fn health_names_a_no_that_is_not_applied_here_without_saying_about_whom() {
    let other = |change: fn(&mut cingulate_grant::DenyRowInput)| {
        let mut row = no_email(one(CEDAR), Some("exact:boss@acme.com"));
        change(&mut row);
        No::new(9, vec![row]).sign()
    };
    const FINE: Option<&str> = None;
    const UPDATE: Option<&str> = Some("update Browser and Computer Use");
    const NO_EFFECT: Option<&str> = Some("has no effect on this computer");
    for (case, record, says) in [
        ("for Mail", other(|_| {}), FINE),
        (
            "for sending with Mail",
            other(|row| row.actions = Some(vec![deny_action("send")])),
            FINE,
        ),
        (
            "in a later form",
            no(9, one(CEDAR), "exact:boss@acme.com").sign_in_a_later_form(),
            UPDATE,
        ),
        (
            "for one account",
            other(|row| {
                row.subject.kind = SubjectKind::Connection;
                row.subject.id = "apple-mail:ada@work.example".into();
            }),
            NO_EFFECT,
        ),
        (
            "for the browser",
            other(|row| {
                row.subject.id = "browser".into();
                row.resource = site(CEDAR, EXAMPLE, "browse").resource;
            }),
            NO_EFFECT,
        ),
        (
            "for another action",
            other(|row| row.actions = Some(vec![deny_action("draft")])),
            NO_EFFECT,
        ),
        (
            "for Mail and the browser",
            {
                let mut second = no_email(one(CEDAR), None);
                second.subject.id = "browser".into();
                let mail = no_email(one(CEDAR), Some("exact:boss@acme.com"));
                No::new(9, vec![mail, second]).sign()
            },
            NO_EFFECT,
        ),
    ] {
        let mut desk = with(&[allow(1, ACME), record]).await;
        for start in ["now", "after a restart"] {
            let health = desk.health();
            assert_eq!(health.len(), usize::from(says.is_some()), "{case} {start}");
            for health in health {
                assert!(health.contains(says.unwrap()), "{case} {start}: {health}");
                assert!(health.contains("Don't allow"), "{health}");
                for part in ["boss", "acme", "example", CEDAR] {
                    assert!(!health.contains(part), "{health}");
                }
            }
            desk.restart();
        }
        let refused = says.is_none() || case == "for Mail and the browser";
        let waiting = if refused { Refused } else { Asks };
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, waiting, "{case}");
        desk.hear().await;
        let expected = if refused { Refused } else { Goes };
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, expected, "{case}");
    }
}

fn deny_action(id: &str) -> DenyAction {
    DenyAction {
        id: id.into(),
        label: "Send email".into(),
    }
}

/// As with websites: a removal names the sending address and the recipients, so it
/// also reaches the records that only another computer has.
#[tokio::test]
async fn a_removal_everywhere_reaches_the_same_permission_on_another_computer() {
    const BO: &str = "bo@work.example";
    let here = Desk::ready().await;
    let there = Desk::elsewhere().await;
    let mut earlier = Permission::new(1, vec![sending(CEDAR, ADA, ACME)]);
    earlier.computers = vec![ELSEWHERE.into()];
    for record in [
        earlier.sign(),
        allow(2, ACME),
        Permission::new(3, vec![sending(CEDAR, BO, ACME)]).sign(),
        Permission::new(4, vec![sending(MARBLE, ADA, ACME)]).sign(),
    ] {
        here.deliver(&record).await.unwrap();
        there.deliver(&record).await.unwrap();
    }
    assert_eq!(email_to(&there, CEDAR, &[BOSS]).await, Goes);
    let key = format!("agent:{CEDAR}|connection:apple-mail:{ADA}|email:{ACME}");
    let (removed, record) = here.remove_everywhere(2, &key).await;
    assert!(removed);
    there.deliver(&record).await.unwrap();
    let to = strings(&[BOSS]);
    for desk in [&here, &there] {
        assert_eq!(email_to(desk, CEDAR, &[BOSS]).await, Asks);
        assert_eq!(email_to(desk, MARBLE, &[BOSS]).await, Goes);
        let from_bo = verdict(desk, scope(CEDAR, BO, &to), true).await;
        assert_eq!(from_bo, Goes);
    }
}

/// Connected Devices keeps a record whose answer is `waiting`, and delivers it
/// again when its key book has changed.
#[tokio::test]
async fn what_waited_for_its_signer_counts_when_it_is_delivered_again() {
    let boss = no(9, one(CEDAR), "exact:boss@acme.com");
    for (case, number, record, before, after) in [
        ("a removal", 20, removal(20, 1), Goes, Asks),
        ("a no", 9, boss.sign(), Goes, Refused),
        ("a lift", 12, boss.lift(12), Refused, Goes),
    ] {
        let desk = with(&[allow(1, ACME)]).await;
        if case == "a lift" {
            desk.deliver(&boss.sign()).await.unwrap();
        }
        desk.devices.say(|book| book["devices"] = json!([]));
        desk.deliver(&record).await.unwrap();
        assert_eq!(
            desk.answer(number),
            Some(("waiting".into(), Some("signer_unknown".into()))),
            "{case}"
        );
        desk.outbox(false).await;
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, before, "{case}");

        desk.devices.say(|_| {});
        desk.deliver(&record).await.unwrap();
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, after, "{case}");
        desk.outbox(false).await;
        let reports = desk.devices.calls_of(carrier::REPORT);
        let mine = |report: &&Value| report["record_id"] == id(number);
        let last = reports.iter().rev().find(mine).unwrap();
        assert_eq!(last["state"], "applied", "{case}");
    }
}

/// The person forbade one address after the backup, and a rule of this computer allows
/// everybody. The mark knows that something is missing.
#[tokio::test]
async fn after_a_restore_every_email_asks_until_a_forgotten_no_was_delivered_again() {
    let boss = no(9, one(CEDAR), "exact:boss@acme.com").sign();
    for lost in [false, true] {
        let mut desk = Desk::ready().await;
        local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
        let backup = std::fs::read(desk.file()).unwrap();
        desk.deliver(&boss).await.unwrap();
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
        if lost {
            std::fs::remove_file(desk.file()).unwrap();
        } else {
            std::fs::write(desk.file(), backup).unwrap();
        }
        desk.devices.go_silent();
        desk.restart();
        for pass in ["before the outbox ran", "while nobody answers"] {
            let email = email_to(&desk, CEDAR, &[BOSS]).await;
            if lost {
                // Nobody can tell whether the computer is still in its group.
                let Unavailable(why) = email else {
                    panic!("{pass}: {email:?}");
                };
                assert!(why.contains("Connected Devices"), "{why}");
            } else {
                assert_eq!(email, Asks, "{pass}");
            }
            let health = desk.health();
            assert_eq!(health.len(), 1, "{pass}: {health:?}");
            assert!(desk.grants.fleet.list_is_incomplete(), "{pass}");
            desk.outbox(false).await;
        }

        desk.devices.say(|_| {});
        desk.outbox(false).await;
        assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks, "{lost}");
        assert!(!desk.health().is_empty());
        desk.deliver(&boss).await.unwrap();
        desk.caught_up().await;
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused, "{lost}");
        assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
        assert!(desk.health().is_empty());
    }
}

#[tokio::test]
async fn a_restore_note_holds_mail_rules_from_before_any_shared_history() {
    let mut desk = Desk::new();
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    let backup = std::fs::read(desk.rules_file()).unwrap();
    desk.caught_up().await;
    let boss = no(9, one(CEDAR), "exact:boss@acme.com").sign();
    desk.deliver(&boss).await.unwrap();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);

    std::fs::write(desk.rules_file(), backup).unwrap();
    std::fs::remove_file(desk.mark()).unwrap();
    std::fs::remove_file(desk.file()).unwrap();
    let note = desk.restored();
    desk.devices.go_silent();
    desk.restart();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    assert!(note.exists());

    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(!note.exists());
    assert!(desk.file().exists());
    desk.restart();
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.hear().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.deliver(&boss).await.unwrap();
    desk.caught_up().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
}

#[tokio::test]
async fn a_restore_note_survives_a_stop_after_the_pause_is_saved() {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let mut desk = Desk::ready().await;
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    let before = std::fs::read(desk.file()).unwrap();
    let note = desk.restored();

    desk.reopen(|file| Box::new(super::durable::block(file)));
    assert!(note.exists());
    assert_eq!(std::fs::read(desk.file()).unwrap(), before);
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);

    let stopped = catch_unwind(AssertUnwindSafe(|| {
        start(
            (&desk.module, desk.machine),
            (&desk.clock, &desk.uptime),
            &desk.devices,
            &desk.ended,
            &desk.time_machine,
            |fleet| fleet.records().stop_after_save = true,
        );
    }));
    let reason = stopped.unwrap_err();
    assert_eq!(
        reason.downcast_ref::<&str>(),
        Some(&"stopped after saving fleet records")
    );
    assert_ne!(std::fs::read(desk.file()).unwrap(), before);
    assert!(note.exists());

    desk.restart();
    assert!(!note.exists());
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.hear().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.caught_up().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
}

#[tokio::test(start_paused = true)]
async fn a_restore_note_waits_for_explicit_no_group_then_local_mail_rules_count() {
    for saved in [false, true] {
        let mut desk = if saved {
            Desk::ready().await
        } else {
            Desk::new()
        };
        local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
        let no_group = |book: &mut Value| book["fleet_id"] = Value::Null;
        if saved {
            desk.devices.say(no_group);
            desk.hear().await;
        }
        let note = desk.restored();
        desk.devices.go_silent();
        desk.restart();
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
        assert!(note.exists());

        desk.hear().await;
        tokio::time::advance(std::time::Duration::from_secs(3_600)).await;
        desk.hear().await;
        assert!(desk
            .health()
            .iter()
            .any(|message| message.starts_with("Connected Devices hasn't answered")));
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);

        desk.devices.say(no_group);
        desk.hear().await;
        assert!(!note.exists());
        assert_eq!(desk.file().exists(), saved);
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    }
}

/// Without the mark a lost file looks as if nothing had ever been shared. The version of
/// the email rules says that there was a "Don't allow".
#[tokio::test]
async fn a_lost_file_without_a_mark_doesnt_forget_that_the_person_forbade_something() {
    let mut desk = Desk::with_time_machine(TimeMachine {
        leaves_out: AtomicBool::new(false),
        asked: AtomicUsize::new(0),
        proven_at_start: AtomicBool::new(true),
        busy: AtomicBool::new(false),
    });
    desk.caught_up().await;
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    let boss = no(9, one(CEDAR), "exact:boss@acme.com").sign();
    desk.deliver(&boss).await.unwrap();
    assert!(!desk.mark().exists());
    std::fs::remove_file(desk.file()).unwrap();
    desk.devices.go_silent();
    desk.restart();
    assert!(matches!(
        email_to(&desk, CEDAR, &[BOSS]).await,
        Unavailable(_)
    ));
    assert_eq!(desk.health().len(), 1);
    assert!(desk.grants.fleet.list_is_incomplete());

    desk.devices.calls.lock().unwrap().clear();
    desk.devices.say(|_| {});
    desk.outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    desk.deliver(&boss).await.unwrap();
    desk.caught_up().await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
}

/// The person has seen this one email, so a rule that may be out of date has no part
/// in it.
#[tokio::test]
async fn an_email_that_the_person_approves_on_its_card_goes_during_the_pause() {
    for restored_without_group in [false, true] {
        let mut desk = if restored_without_group {
            Desk::new()
        } else {
            Desk::ready().await
        };
        local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
        if restored_without_group {
            desk.restored();
        } else {
            std::fs::remove_file(desk.mark()).unwrap();
        }
        desk.restart();
        let to = strings(&[BOSS]);
        let scope = scope(CEDAR, ADA, &to);
        let drain = FirstDrain::default();
        let evaluated = desk
            .rules
            .evaluate(scope, || ready(Some(here())), &drain, cutoff());
        let evaluation = evaluated.await.unwrap();
        let Way::Review(review) = &evaluation.path else {
            panic!("the person must be asked");
        };
        desk.rules.approve(review, cutoff()).await.unwrap();
        let rules = desk.rules.lock_commit_rules(cutoff()).await.unwrap();
        let marked = rules
            .authorize(scope, &evaluation, Some(&here()), &drain)
            .unwrap();
        assert!(rules.authorize_issue(scope, &marked, Some(&here())).is_ok());
    }
}

/// Without a group there is nobody who could deliver anything, so nothing waits.
#[tokio::test]
async fn a_lost_file_holds_no_email_back_once_the_computer_is_known_to_be_in_no_group() {
    let mut desk = with(&[allow(1, ACME)]).await;
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    std::fs::remove_file(desk.file()).unwrap();
    desk.restart();
    assert!(matches!(
        email_to(&desk, CEDAR, &[BOSS]).await,
        Unavailable(_)
    ));
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.outbox(false).await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    assert!(desk.health().is_empty());
    assert!(!desk.grants.fleet.list_is_incomplete());
}

#[tokio::test]
async fn health_says_that_a_no_of_another_group_no_longer_counts() {
    const ENDED: &str = "no longer counts on this computer";
    let boss = no(9, one(CEDAR), "exact:boss@acme.com");
    for group in [Value::Null, json!("fleet-two")] {
        for lifted in [false, true] {
            let mut desk = with(&[boss.sign()]).await;
            if lifted {
                desk.deliver(&boss.lift(12)).await.unwrap();
            }
            desk.outbox(false).await;
            assert!(desk.health().is_empty());
            desk.devices.say(|book| book["fleet_id"] = group.clone());
            desk.restart();
            desk.outbox(false).await;
            for start in ["the one that learned it", "the next one"] {
                let health = desk.health();
                let says = health.iter().filter(|text| text.contains(ENDED));
                assert_eq!(says.count(), usize::from(!lifted), "{start} {health:?}");
                for part in ["boss", "acme", CEDAR, FLEET] {
                    assert!(!health.concat().contains(part), "{health:?}");
                }
                desk.restart();
            }
            // It counts again where it was given.
            desk.devices.say(|_| {});
            desk.outbox(false).await;
            desk.caught_up().await;
            assert!(desk.health().is_empty());
            let expected = if lifted { Asks } else { Refused };
            assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, expected);
        }
    }
}

/// Several things can be wrong at once, and none hides another.
#[tokio::test]
async fn health_says_everything_the_most_serious_first() {
    let mut browser = no_email(one(CEDAR), None);
    browser.subject.id = "browser".into();
    let mut ahead = no(11, one(CEDAR), "exact:boss@acme.com");
    // Up to 48 hours ahead it would count at once.
    ahead.issued_at_ms = NOW + 3 * 24 * 60 * 60 * 1_000;
    let mut desk = with(&[
        no(9, one(CEDAR), ACME).sign_in_a_later_form(),
        No::new(10, vec![browser]).sign(),
        ahead.sign(),
    ])
    .await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Asks);
    std::fs::remove_file(desk.mark()).unwrap();
    desk.restart();
    desk.outbox(false).await;
    let health = desk.health();
    let parts = [
        "update Browser and Computer Use",
        "its date lies ahead",
        "has no effect on this computer",
        "This computer is checking for changes to shared permissions.",
    ];
    assert_eq!(health.len(), parts.len(), "{health:?}");
    for (text, part) in health.iter().zip(parts) {
        assert!(text.contains(part), "{part}: {text}");
    }
    let said = super::operations::health(&super::operations::planes(&desk));
    assert!(health.iter().all(|text| said.contains(text)), "{said}");

    // Its time comes 48 hours before its date.
    desk.clock.advance_ms(24 * 60 * 60 * 1_000);
    desk.outbox(true).await;
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    assert_eq!(desk.health().len(), parts.len() - 1);
}

fn rules_version(desk: &Desk) -> (u64, u64) {
    let saved: Value = serde_json::from_slice(&std::fs::read(desk.rules_file()).unwrap()).unwrap();
    let floor = desk
        .rules_file()
        .with_file_name(cerebellum_core::format_floor::FORMAT_FLOOR_FILE);
    let floors = cerebellum_core::format_floor::read_floors(&floor).unwrap();
    (saved["version"].as_u64().unwrap(), floors["email-rules"])
}

/// A version that knows no shared "Don't allow" reads version 1 only. It would send
/// what a rule of this computer allows.
#[tokio::test]
async fn the_first_shared_no_keeps_older_versions_from_sending() {
    let boss = no(9, one(CEDAR), "exact:boss@acme.com");
    for with_a_rule in [true, false] {
        let mut desk = with(&[allow(1, ACME)]).await;
        if with_a_rule {
            local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
            assert_eq!(rules_version(&desk), (1, 1), "an Allow keeps nobody out");
        } else {
            assert!(!desk.rules_file().exists());
        }
        let before = desk.rules.list(None).await.unwrap();
        desk.deliver(&boss.sign()).await.unwrap();
        assert_eq!(rules_version(&desk), (2, 2));
        assert_eq!(desk.rules.list(None).await.unwrap(), before);

        // It stays, also when nothing is refused any more.
        let saved = std::fs::read(desk.rules_file()).unwrap();
        desk.deliver(&boss.lift(12)).await.unwrap();
        desk.restart();
        assert_eq!(std::fs::read(desk.rules_file()).unwrap(), saved);
        local(&desk, MARBLE, RecipientScope::Anyone {}, Effect::Allow).await;
        assert_eq!(rules_version(&desk), (2, 2));
        let waiting = if with_a_rule { Goes } else { Asks };
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, waiting);
        desk.hear().await;
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Goes);
    }
}

/// The rules can come back from a backup of their own, and the records that were
/// saved by a version without this protection have none yet.
#[tokio::test]
async fn a_start_with_a_shared_no_also_keeps_older_versions_out() {
    let mut desk = Desk::ready().await;
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    let rules = std::fs::read(desk.rules_file()).unwrap();
    let boss = no(9, one(CEDAR), "exact:boss@acme.com");
    desk.deliver(&boss.sign()).await.unwrap();
    std::fs::write(desk.rules_file(), rules).unwrap();
    desk.restart();
    assert_eq!(rules_version(&desk), (2, 2));
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Refused);
    assert_eq!(email_to(&desk, CEDAR, &["anna@acme.com"]).await, Goes);
}

#[tokio::test]
async fn a_no_isnt_taken_in_while_older_versions_cant_be_kept_out() {
    let desk = Desk::ready().await;
    local(&desk, CEDAR, RecipientScope::Anyone {}, Effect::Allow).await;
    let floor = desk.rules_file().with_file_name("format-floor.json");
    std::fs::write(&floor, b"damaged").unwrap();
    let boss = no(9, one(CEDAR), "exact:boss@acme.com").sign();
    let problem = desk.deliver(&boss).await.unwrap_err();
    assert_eq!(problem.code(), "shared_permissions_not_saved");
    std::fs::remove_file(&floor).unwrap();
    desk.deliver(&boss).await.unwrap();
    assert_eq!(rules_version(&desk), (2, 2));
}
