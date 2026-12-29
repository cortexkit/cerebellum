//! Shared permissions and "Don't allow" of Apple Mail on the Permissions page: how
//! they are listed, what a signature is made from, and how they are removed.

use cingulate_grant::DenyHolder;
use subc_protocol::FrameType;

use super::operations::{call, planes, route};
use super::signed_mail::*;
use super::*;
use crate::cingulate_client::{desk::ConsentDesk, features::CingulateFeatures, ScriptedCingulate};
use crate::email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount};
use crate::permissions::{LIST, RECORD, REVOKE};
use crate::Planes;

const ADA: &str = "ada@work.example";
const ACME: &str = "domain:acme.com";
const MARBLE: &str = "agent-marble";

/// The page, for an Approvals that can lift a "Don't allow" or not.
pub(super) fn page(desk: &Desk, can_lift: bool) -> Planes {
    let mut planes = planes(desk);
    let approvals = ScriptedCingulate::new();
    approvals.report_features(Some(CingulateFeatures {
        permissions_sign: can_lift,
        ..Default::default()
    }));
    planes.consent = Arc::new(ConsentDesk::new(Arc::new(approvals)));
    planes
}

pub(super) async fn ask(planes: &Planes, method: &str, params: Value) -> (FrameType, Value) {
    call(planes, route("cingulate"), method, params).await
}

pub(super) async fn list(planes: &Planes, params: Value) -> Vec<Value> {
    let (ty, reply) = ask(planes, LIST, params).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply["grants"].as_array().unwrap().clone()
}

pub(super) fn row_id(record: u64, index: usize) -> String {
    format!("fleet:{}:{index}", id(record))
}

fn found<'a>(rows: &'a [Value], id: &str) -> &'a Value {
    let mut rows = rows.iter();
    rows.find(|row| row["id"] == id)
        .unwrap_or_else(|| panic!("{id} isn't listed"))
}

fn no(number: u64, holder: DenyHolder, to: Option<&str>) -> No {
    No::new(number, vec![no_email(holder, to)])
}

#[tokio::test]
async fn shared_mail_rows_say_which_record_they_are_and_what_they_mean_by_themselves() {
    let desk = Desk::ready().await;
    let permission = Permission::new(1, vec![sending(CEDAR, ADA, ACME)]);
    desk.deliver(&permission.sign()).await.unwrap();
    let mut boss = no(9, one(CEDAR), Some("exact:boss@acme.com"));
    boss.computers = Some(vec![HERE.into(), ELSEWHERE.into()]);
    desk.deliver(&boss.sign()).await.unwrap();
    let every = no(10, DenyHolder::EveryAgent, None);
    desk.deliver(&every.sign()).await.unwrap();
    let project = DenyHolder::Project {
        project_root: "/work/app".into(),
    };
    let project = no(11, project, Some("anyone"));
    desk.deliver(&project.sign()).await.unwrap();
    let planes = page(&desk, true);

    let rows = list(&planes, json!({})).await;
    assert_eq!(rows.len(), 4);
    let allow = found(&rows, &row_id(1, 0));
    let digest = &desk.rules.shared_rules().allows().await[0]
        .record
        .record_digest;
    assert_eq!(
        *allow,
        json!({
            "id": row_id(1, 0), "agent_id": CEDAR,
            "holder": {"kind": "agent", "agent_id": CEDAR},
            "module": "cerebellum", "subject_label": "Apple Mail (ada@work.example)",
            "scope": "email_send",
            "scope_label": "Send email from ada@work.example to anyone at acme.com",
            "words": {
                "subject_label":"as_written",
                "scope_label":{"code":"send_email_from_to_domain","values":{"from":ADA,"domain":"acme.com"}},
            },
            "granted_at_ms": permission.issued_at_ms,
            // No call says in which project Cedar works, so the third one stops it, too,
            // and it says the most exactly whom it means.
            "stopped_by": row_id(11, 0),
            "fleet": {
                "grant_id": id(1), "record_digest": digest,
                "row_key": format!("agent:{CEDAR}|connection:apple-mail:{ADA}|email:{ACME}"),
                "computers": [HERE, ELSEWHERE],
            },
        })
    );
    assert_eq!(
        *found(&rows, &row_id(9, 0)),
        json!({
            "id": row_id(9, 0), "effect": "deny", "agent_id": CEDAR,
            "holder": {"kind": "agent", "agent_id": CEDAR},
            "module": "cerebellum", "subject_label": "Block email",
            "scope": "email_send",
            "scope_label": "Block email to boss@acme.com with Apple Mail, from any account",
            "words": {
                "subject_label":{"code":"block_email"},
                "scope_label":{"code":"block_email_anywhere_to","values":{"to":"boss@acme.com"}},
            },
            "granted_at_ms": boss.issued_at_ms,
            "fleet": {
                "deny_id": id(9), "record_digest": boss.digest(),
                "row_key": format!("agent:{CEDAR}|ability:apple-mail|email:exact:boss@acme.com"),
                "computers": [HERE, ELSEWHERE],
            },
        })
    );
    let every_row = found(&rows, &row_id(10, 0));
    assert_eq!(every_row["holder"], json!({"kind": "every_agent"}));
    assert_eq!(every_row.get("agent_id"), None);
    assert_eq!(every_row["fleet"]["computers"], "fleet");
    assert_eq!(
        every_row["scope_label"],
        "Block email with Apple Mail, from any account"
    );
    let project_row = found(&rows, &row_id(11, 0));
    assert_eq!(
        project_row["holder"],
        json!({"kind": "project", "project_root": "/work/app"})
    );
    assert_eq!(project_row.get("agent_id"), None);

    // One Fonso's list has only its own rows.
    let mine = list(&planes, json!({"agent_id": CEDAR})).await;
    let ids: Vec<_> = mine.iter().map(|row| row["id"].clone()).collect();
    assert_eq!(ids, [json!(row_id(1, 0)), json!(row_id(9, 0))]);
    assert_eq!(
        mine[0]["stopped_by"],
        row_id(11, 0),
        "also when that row isn't in this list"
    );
    assert!(list(&planes, json!({"agent_id": MARBLE})).await.is_empty());
}

#[tokio::test]
async fn a_no_is_listed_only_where_approvals_can_lift_it() {
    let desk = Desk::ready().await;
    for record in [
        Permission::new(1, vec![sending(CEDAR, ADA, ACME)]).sign(),
        no(9, one(CEDAR), None).sign(),
    ] {
        desk.deliver(&record).await.unwrap();
    }
    // Otherwise the permission says that it's stopped, and the list that a row is missing.
    let (_, listed) = ask(&page(&desk, false), LIST, json!({})).await;
    let rows = listed["grants"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], row_id(1, 0));
    assert_eq!(rows[0]["stopped_by"], row_id(9, 0));
    assert_eq!(listed["incomplete"], true);
    let (_, listed) = ask(&page(&desk, true), LIST, json!({})).await;
    assert_eq!(listed["grants"].as_array().unwrap().len(), 2);
    assert_eq!(listed.get("incomplete"), None);
}

/// A row must be true on this computer. `ck health` names what isn't applied here.
#[tokio::test]
async fn a_no_that_nothing_here_applies_is_neither_listed_nor_known() {
    let desk = Desk::ready().await;
    let mut browser = no_email(one(CEDAR), None);
    browser.subject.id = "browser".into();
    let mail = no_email(one(CEDAR), Some(ACME));
    desk.deliver(&No::new(9, vec![browser.clone()]).sign())
        .await
        .unwrap();
    desk.deliver(&No::new(10, vec![browser, mail]).sign())
        .await
        .unwrap();
    let planes = page(&desk, true);
    let rows = list(&planes, json!({})).await;
    let ids: Vec<_> = rows.iter().map(|row| row["id"].clone()).collect();
    // The rows of a record stand in the order of their keys, so Mail's is the first.
    assert_eq!(ids, [json!(row_id(10, 0))]);
    for unknown in [row_id(9, 0), row_id(10, 1)] {
        let (_, reply) = ask(&planes, RECORD, json!({"id": unknown})).await;
        assert_eq!(reply["code"], "not_found");
        let (_, reply) = ask(&planes, REVOKE, json!({"id": unknown})).await;
        assert_eq!(reply, json!({"outcome": "not_found"}));
    }
}

#[tokio::test]
async fn a_permission_that_a_no_covers_completely_names_it() {
    let every = || DenyHolder::EveryAgent;
    let project = DenyHolder::Project {
        project_root: "/work/app".into(),
    };
    for (allowed, denies, stopped_by) in [
        (ACME, vec![no(9, one(CEDAR), Some(ACME))], Some(9)),
        (
            ACME,
            vec![no(9, one(CEDAR), Some("exact:boss@acme.com"))],
            None,
        ),
        (ACME, vec![no(9, one(MARBLE), Some(ACME))], None),
        // It may mean the project that Cedar works in, so it refuses the email.
        (ACME, vec![no(9, project, Some(ACME))], Some(9)),
        (
            ACME,
            vec![no(9, every(), Some("domain:mail.acme.com"))],
            None,
        ),
        (
            "domain:mail.acme.com",
            vec![no(9, every(), Some(ACME))],
            Some(9),
        ),
        (
            "exact:boss+x@acme.com",
            vec![no(9, one(CEDAR), Some("exact:boss@acme.com"))],
            Some(9),
        ),
        ("anyone", vec![no(9, one(CEDAR), Some(ACME))], None),
        ("anyone", vec![no(9, every(), Some("anyone"))], Some(9)),
        ("anyone", vec![no(9, every(), None)], Some(9)),
        // Of several, the most exact one.
        (
            "exact:boss@acme.com",
            vec![
                no(7, one(CEDAR), None),
                no(8, one(CEDAR), Some("anyone")),
                no(9, every(), Some("exact:boss@acme.com")),
                no(10, one(CEDAR), Some(ACME)),
            ],
            Some(9),
        ),
        (
            ACME,
            vec![
                no(7, every(), Some(ACME)),
                no(8, one(CEDAR), Some(ACME)),
                no(9, one(CEDAR), Some("anyone")),
            ],
            Some(8),
        ),
    ] {
        let desk = Desk::ready().await;
        let permission = Permission::new(1, vec![sending(CEDAR, ADA, allowed)]);
        desk.deliver(&permission.sign()).await.unwrap();
        for deny in &denies {
            desk.deliver(&deny.sign()).await.unwrap();
        }
        // A rule of this computer alone for the same recipients.
        let (kind, value) = match allowed.split_once(':') {
            Some((kind, value)) => (kind, Some(value)),
            None => (allowed, None),
        };
        let accounts = [ReviewedAccount {
            mail_account_id: "account".into(),
            addresses: vec![ADA.into()],
        }];
        let add = Add {
            agent_id: CEDAR,
            computer: &ComputerId::from_connected_devices_self(HERE.into()).unwrap(),
            accounts: &accounts,
            recipients: &RecipientScope::parse(kind, value).unwrap(),
            effect: Effect::Allow,
        };
        let rule = desk.rules.add(add, || true).await.unwrap().remove(0);
        let rows = list(&page(&desk, true), json!({})).await;
        let expected = stopped_by.map(|number| json!(row_id(number, 0)));
        for id in [&row_id(1, 0), &rule.rule_id] {
            let row = found(&rows, id);
            assert_eq!(row.get("stopped_by"), expected.as_ref(), "{allowed}: {row}");
        }
    }
}

#[tokio::test]
async fn approvals_gets_the_signed_record_behind_each_row_and_the_names_in_it() {
    let desk = Desk::ready().await;
    let senders = [ADA, "bo@work.example"];
    let rows = senders.map(|sender| sending(CEDAR, sender, ACME)).to_vec();
    let mail = Permission::new(1, rows).sign();
    let deny = no(9, one(CEDAR), Some(ACME)).sign();
    let website = Permission::new(2, vec![site(CEDAR, EXAMPLE, "browse")]).sign();
    for record in [&mail, &deny, &website] {
        desk.deliver(record).await.unwrap();
    }
    let planes = page(&desk, true);
    let mail_names = json!({
        "apple-mail:ada@work.example": "Apple Mail (ada@work.example)",
        "apple-mail:bo@work.example": "Apple Mail (bo@work.example)",
    });
    for (row, record, names) in [
        (row_id(1, 0), &mail, mail_names.clone()),
        (row_id(1, 1), &mail, mail_names),
        (row_id(9, 0), &deny, json!({"apple-mail": "Apple Mail"})),
        (
            row_id(2, 0),
            &website,
            json!({"browser": "the Fonso's own browser"}),
        ),
    ] {
        let (ty, reply) = ask(&planes, RECORD, json!({"id": row})).await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        assert_eq!(
            reply,
            json!({
                "container_b64url": URL_SAFE_NO_PAD.encode(record),
                "subject_names": names,
            })
        );
    }
}

#[tokio::test]
async fn only_a_lift_ends_a_shared_no_and_every_removal_is_refused() {
    let desk = Desk::ready().await;
    let boss = no(9, one(CEDAR), Some(ACME));
    desk.deliver(&boss.sign()).await.unwrap();
    let planes = page(&desk, true);
    let before = std::fs::read(desk.file()).unwrap();
    let (ty, reply) = ask(&planes, REVOKE, json!({"id": row_id(9, 0)})).await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(reply["code"], "lift_required");
    let name = "permissions.revoke.lift_required";
    crate::test_support::cause_samples::sample(name, ty, &reply);
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("Allow again"), "{message}");

    let row_key = format!("agent:{CEDAR}|ability:apple-mail|email:{ACME}");
    let everywhere = json!({"scope": "all_computers", "grant_id": id(9), "row_key": row_key});
    for fleet in [None, Some(everywhere)] {
        let confirmed = crate::module_runtime::revokes::test_feed::confirmed(
            &planes,
            &row_id(9, 0),
            fleet.clone(),
        )
        .await;
        assert_eq!(confirmed["outcome"], "check_required", "{fleet:?}");
        assert_eq!(confirmed.get("fleet_revoke"), None);
    }
    assert_eq!(
        std::fs::read(desk.file()).unwrap(),
        before,
        "nothing changed"
    );
    assert_eq!(list(&planes, json!({})).await.len(), 1);
    desk.deliver(&boss.lift(12)).await.unwrap();
    assert!(list(&planes, json!({})).await.is_empty());
    let (_, reply) = ask(&planes, REVOKE, json!({"id": row_id(9, 0)})).await;
    assert_eq!(reply, json!({"outcome": "not_found"}));
}

/// The computer isn't in the group, so no list has it. It counts again after the return, and
/// only a signature ends it, whoever of the person's devices signed it.
#[tokio::test]
async fn a_no_of_another_group_needs_a_signature_as_well() {
    use crate::module_runtime::revokes::test_feed::confirmed;
    let boss = no(9, one(CEDAR), Some(ACME));
    let two = "fleet-two";
    for group in [Value::Null, json!(two)] {
        for (container, lifted) in [
            (boss.sign(), false),
            (boss.sign_here(), false),
            (boss.sign(), true),
        ] {
            let case = format!("to {group}, lifted {lifted}");
            let desk = Desk::ready().await;
            desk.deliver(&container).await.unwrap();
            if lifted {
                desk.deliver(&boss.lift(12)).await.unwrap();
            }
            desk.devices.say(|book| book["fleet_id"] = group.clone());
            desk.hear().await;
            if group == two {
                // The new group begins with a pause. During one, the removal of a lifted
                // "Don't allow" could be refused only because this computer is catching up.
                desk.grants.fleet.ask_for_all().await;
                desk.answered(two).await;
            }
            let planes = page(&desk, true);
            assert!(list(&planes, json!({})).await.is_empty(), "{case}");
            let row_key = format!("agent:{CEDAR}|ability:apple-mail|email:{ACME}");
            let everywhere = json!({
                "scope": "all_computers", "grant_id": id(9), "row_key": row_key,
            });
            let reply = ask(&planes, REVOKE, json!({"id": row_id(9, 0)})).await.1;
            let here = confirmed(&planes, &row_id(9, 0), None).await;
            if lifted {
                assert_eq!(reply, json!({"outcome": "not_found"}), "{case}");
                assert_eq!(here["outcome"], "not_found", "{case}");
                continue;
            }
            assert_eq!(reply["code"], "lift_required", "{case}");
            assert_eq!(here["outcome"], "check_required", "{case}");
            let everywhere = confirmed(&planes, &row_id(9, 0), Some(everywhere)).await;
            assert_eq!(everywhere["outcome"], "check_required", "{case}");
            desk.devices.say(|_| {});
            desk.hear().await;
            assert_eq!(list(&planes, json!({})).await.len(), 1, "{case}");
        }
    }
}

#[tokio::test]
async fn a_shared_permission_for_emails_is_removed_here_or_on_every_computer() {
    let desk = Desk::ready().await;
    for number in [1, 2] {
        let permission = Permission::new(number, vec![sending(CEDAR, ADA, ACME)]);
        desk.deliver(&permission.sign()).await.unwrap();
    }
    let planes = page(&desk, true);
    let (_, reply) = ask(&planes, REVOKE, json!({"id": row_id(2, 0)})).await;
    assert_eq!(reply, json!({"outcome": "revoked"}));
    let (_, reply) = ask(&planes, REVOKE, json!({"id": row_id(2, 0)})).await;
    assert_eq!(reply, json!({"outcome": "not_found"}));
    desk.outbox(false).await;
    let row_key = format!("agent:{CEDAR}|connection:apple-mail:{ADA}|email:{ACME}");
    let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
    assert_eq!(asked[0]["record"]["computers"], json!([HERE]));
    assert_eq!(
        asked[0]["record"]["cancels"],
        json!([{"grant_id": id(2), "row_key": row_key}])
    );

    let everywhere = json!({"scope": "all_computers", "grant_id": id(1), "row_key": row_key});
    let confirmed = crate::module_runtime::revokes::test_feed::confirmed(
        &planes,
        &row_id(1, 0),
        Some(everywhere),
    )
    .await;
    assert_eq!(confirmed["outcome"], "revoked");
    assert!(list(&planes, json!({})).await.is_empty());
    desk.outbox(false).await;
    let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
    let record = &asked[1]["record"];
    assert_eq!(record["computers"], "fleet");
    assert_eq!(confirmed["fleet_revoke"]["id"], record["id"]);
}

#[cfg(app_commands_reviewed)]
#[tokio::test(start_paused = true)]
async fn replay_distinguishes_a_shared_mail_row_removed_during_send_from_one_never_seen() {
    use crate::email_rules::matching::{Path, SendScope};
    use crate::mail_handoffs::Signal;
    use crate::permission_revoke::{RevokeOutcome, StoreError};
    use crate::permissions::revoke_without_device_check;

    let desk = Desk::ready().await;
    desk.deliver(&Permission::new(1, vec![sending(CEDAR, ADA, ACME)]).sign())
        .await
        .unwrap();
    let planes = page(&desk, true);
    let rules = &planes.management.abilities.email_rules;
    let drain = &desk.grants.revoke_drain;
    let computer = ComputerId::from_connected_devices_self(HERE.into()).unwrap();
    let to = ["reader@acme.com".to_owned()];
    let scope = || SendScope {
        agent_id: CEDAR,
        mail_account_id: "account",
        sender: ADA,
        recipients: &to,
    };
    let row = row_id(1, 0);
    let cutoff = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let evaluation = rules
        .evaluate(
            scope(),
            || std::future::ready(Some(computer.clone())),
            drain,
            cutoff,
        )
        .await
        .unwrap();
    assert!(
        matches!(&evaluation.path, Path::Covered(allows) if allows == std::slice::from_ref(&row))
    );
    let handoff = rules
        .with_commit_rules(cutoff, |locked| {
            let marked = locked
                .authorize(scope(), &evaluation, Some(&computer), drain)
                .unwrap();
            locked
                .authorize_issue(scope(), &marked, Some(&computer))
                .unwrap()
        })
        .await
        .unwrap();
    let send = rules
        .handoffs
        .register(CEDAR, Signal::default(), Some(handoff));
    assert!(matches!(
        revoke_without_device_check(&planes, &row, None).await,
        Err(StoreError::HandoffOutstanding)
    ));
    drop(send);

    assert_eq!(
        revoke_without_device_check(&planes, &row, Some(desk.grants.now_ms()))
            .await
            .unwrap(),
        (RevokeOutcome::Revoked, false)
    );
    let (ty, reply) = ask(&planes, REVOKE, json!({"id":row})).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply, json!({"outcome":"not_found"}));
    assert!(list(&planes, json!({})).await.is_empty());

    let unknown = row_id(2, 0);
    assert_eq!(
        revoke_without_device_check(&planes, &unknown, Some(desk.grants.now_ms()))
            .await
            .unwrap(),
        (RevokeOutcome::NotFound, false)
    );
    let (ty, reply) = ask(&planes, REVOKE, json!({"id":unknown})).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply, json!({"outcome":"not_found"}));
}
