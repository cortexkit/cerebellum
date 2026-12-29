//! A row for 30 minutes and the signed permission that it stands for are removed together,
//! whichever is removed and wherever.

use super::*;
use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::agent_grants::{BrowserTarget, GrantUse};
use crate::browser_standing_grants::RevokeTarget;
use crate::management::retained_browser_ops::revoke_rows;
use crate::permission_revoke::{RevokeOutcome, StoreError};
use crate::permissions;

const TIER: u8 = 3;

pub(super) fn fonso() -> GrantHolder {
    GrantHolder::Head {
        agent_id: FONSO.into(),
    }
}

/// Removes this row of every permission given before now, on all computers.
pub(in super::super) fn removal_by_row(number: u64, row_key: &str, issued_at_ms: u64) -> Vec<u8> {
    let subject = rules::subject_of(row_key).unwrap();
    let record = Record::Revoke(Revoke {
        id: id(number),
        fleet_id: FLEET.into(),
        issuer: "cerebellum".into(),
        computers: Computers::Fleet,
        cancels: vec![Cancel::Subject {
            subject,
            row_key: Some(row_key.to_owned()),
            action_id: None,
        }],
        issued_at_ms,
    });
    by_device(&record, &phone(), None)
}

/// "Always allow", allowed with a mere tap.
pub(super) fn tapped(desk: &Desk, card: &Value) -> (Value, Vec<u8>) {
    let container = signed_with(&option(card, ALWAYS)["grant"], &tap_key());
    let answer = desk.chosen(ALWAYS, Some(json!([enclosed(&container)])));
    (answer, container)
}

pub(super) fn id_of(container: &[u8]) -> String {
    let read: Value = serde_json::from_slice(container).unwrap();
    read["record"]["id"].as_str().unwrap().to_owned()
}

/// The person allowed the site for good with a tap, and this computer wants to know who it
/// was. So the page opened with a row for 30 minutes. Returns the signed permission.
async fn waiting_for_the_check(desk: &Desk, module: &Module) -> Vec<u8> {
    desk.setting.say("tap_and_check");
    let mut signed = Vec::new();
    let answer = async |card: &Value| {
        let (answer, container) = tapped(desk, card);
        signed = container;
        answer
    };
    let reply = module.open_page(desk, SITE, answer).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(desk.rows_of_this_computer().len(), 1);
    assert_eq!(desk.grants.waiting_rows().len(), 1);
    signed
}

async fn remove_on_the_page(
    module: &Module,
    row: &str,
) -> Result<(RevokeOutcome, bool), StoreError> {
    permissions::revoke_without_device_check(&module.planes, row, None).await
}

/// The signed permission comes again, and now a tap would be enough.
async fn comes_again(desk: &Desk, signed: &[u8]) {
    desk.devices.say(|_| {});
    desk.setting.say("tap");
    desk.deliver(signed).await.unwrap();
    desk.caught_up().await;
}

fn running(desk: &Desk) -> GrantUse {
    let used = desk.grants.authorize(&fonso(), browse(SITE, TIER)).unwrap();
    assert!(!used.row().is_shared());
    used
}

#[tokio::test]
async fn whatever_removes_the_signed_permission_ends_its_30_minutes() {
    #[derive(Clone, Copy, Debug)]
    enum Route {
        HereOnly,
        EverywhereFromHere,
        ByIdFromElsewhere,
        ByRowFromElsewhere,
        Replaced,
    }
    use Route::*;
    for route in [
        HereOnly,
        EverywhereFromHere,
        ByIdFromElsewhere,
        ByRowFromElsewhere,
        Replaced,
    ] {
        let desk = Desk::ready().await;
        let module = module(&desk).await;
        let signed = waiting_for_the_check(&desk, &module).await;
        let grant_id = id_of(&signed);
        let key = row_key(FONSO, EXAMPLE);
        let used = running(&desk);
        let mut ended = Box::pin(used.invalidated_if(|| used.is_live()));
        let moment = std::time::Duration::from_millis(50);
        assert!(tokio::time::timeout(moment, &mut ended).await.is_err());

        let now = desk.clock_now();
        match route {
            HereOnly => {
                let this = |holder: &GrantHolder, _: &GrantSubject| *holder == fonso();
                let removed = desk.grants.remove_shared_here(this, None).await.unwrap();
                assert_eq!(removed.count, 1);
            }
            EverywhereFromHere => {
                let request = EverywhereRequest {
                    revoke_id: "rvk_1",
                    grant_id: &grant_id,
                    row_key: &key,
                    row_id: "fleet:reviewed:0",
                };
                let done = desk.grants.remove_shared_everywhere(request).await;
                assert!(done.unwrap().0);
            }
            ByIdFromElsewhere => {
                let removal = removal_of(9, &grant_id, now);
                desk.deliver(&removal).await.unwrap();
            }
            ByRowFromElsewhere => {
                let removal = removal_by_row(9, &key, now);
                desk.deliver(&removal).await.unwrap();
            }
            Replaced => {
                let mut newer = Permission::new(9, vec![site(FONSO, EXAMPLE, "browse")]);
                newer.issued_at_ms = now;
                newer.replaces = vec![grant_id];
                desk.deliver(&newer.sign()).await.unwrap();
            }
        }
        assert!(desk.rows_of_this_computer().is_empty(), "{route:?}");
        assert!(!used.is_live(), "{route:?}");
        tokio::time::timeout(HANG_GUARD, ended)
            .await
            .expect("the running action is woken");
        module.asks_again(SITE).await;
    }
}

/// Removals from before the start are still to be looked at, so nothing is written on this
/// computer, not even for 30 minutes. The signed permission counts once that is done.
#[tokio::test]
async fn while_removals_wait_a_signed_answer_leaves_no_row_for_30_minutes() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    desk.grants.revoke_drain.begin();
    let mut given = Value::Null;
    let answer = async |card: &Value| {
        given = desk.signed(card, ALWAYS);
        given.clone()
    };
    let reply = module.open_page(&desk, SITE, answer).await;
    assert_eq!(reply["detail"]["decision"], "unavailable", "{reply}");
    assert_eq!(module.navigations(), 0);
    assert!(desk.rows_of_this_computer().is_empty());
    assert_eq!(desk.grants.shared_rows().len(), 1);
    assert!(!module.planes.consent.raised(CARD).unwrap().applied);

    crate::grant_revokes::tests::read_empty_queue(&desk.grants).await;
    module.consent.feed(json!([given]));
    module.opens_without_a_card(SITE).await;
    assert!(desk.rows_of_this_computer().is_empty());
    assert!(module.planes.consent.raised(CARD).unwrap().applied);
}

/// Between the look at the signed permission and the write, the call can wait for its turn.
#[tokio::test]
async fn a_removal_before_the_30_minutes_are_written_leaves_nothing() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    desk.setting.say("tap_and_check");
    let (called, asked) = tokio::sync::oneshot::channel();
    let (send, reply) = tokio::sync::oneshot::channel();
    module
        .consent
        .raises(CARD)
        .script
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let removed_meanwhile = async {
        tokio::time::timeout(HANG_GUARD, asked)
            .await
            .expect("the call asks the person")
            .unwrap();
        let consent = &module.planes.consent;
        let turn = consent.settlement_lock(&consent.raised(CARD).unwrap().session);
        let turn = turn.lock().await;
        desk.pass(2);
        let card = module.consent.cards().pop().unwrap();
        let (answer, signed) = tapped(&desk, &card);
        send.send(answer).unwrap();
        tokio::time::timeout(HANG_GUARD, async {
            while desk.grants.waiting_rows().is_empty() {
                tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("the permission is taken in");
        let removal = removal_of(9, &id_of(&signed), desk.clock_now());
        desk.deliver(&removal).await.unwrap();
        drop(turn);
    };
    let (reply, ()) = tokio::join!(module.call(open_page(SITE)), removed_meanwhile);
    assert_eq!(
        reply["detail"]["decision"], "removed_since_asked",
        "{reply}"
    );
    assert_eq!(module.navigations(), 0);
    assert!(desk.rows_of_this_computer().is_empty());
    let effect = module.planes.consent.raised(CARD).unwrap().lifecycle;
    assert_eq!(
        serde_json::to_value(effect).unwrap()["website_effect"],
        json!({"outcome": "not_applied"})
    );
}

/// The page shows one thing for the row and the signed permission, so it removes both, also
/// a permission that no list shows and one that never came.
#[tokio::test]
async fn removing_the_30_minutes_on_the_page_removes_the_signed_permission_here() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        NeedsCheck,
        ApprovalsSilent,
        NoKeys,
        NotSaved,
        TimeIsOver,
    }
    use Case::*;
    for case in [NeedsCheck, ApprovalsSilent, NoKeys, NotSaved, TimeIsOver] {
        let desk = Desk::ready().await;
        let module = module(&desk).await;
        let mut signed = Vec::new();
        let mut undo: Option<Box<dyn FnOnce()>> = None;
        let answer = async |card: &Value| {
            let (answer, container) = tapped(&desk, card);
            signed = container;
            match case {
                NeedsCheck => desk.setting.say("tap_and_check"),
                ApprovalsSilent | TimeIsOver => {}
                NoKeys => desk.devices.go_silent(),
                NotSaved => undo = Some(Box::new(block(&desk.file()))),
            }
            desk.hear().await;
            answer
        };
        let reply = module.open_page(&desk, SITE, answer).await;
        assert_eq!(reply["outcome"], "ok", "{case:?}: {reply}");
        let row = desk.rows_of_this_computer().pop().unwrap();
        let used = running(&desk);
        if let Some(undo) = undo {
            // Both or neither.
            let refused = remove_on_the_page(&module, &row.id).await;
            assert!(
                matches!(refused, Err(StoreError::Shared(Problem::NotSaved))),
                "{refused:?}"
            );
            assert!(used.is_live());
            undo();
        }
        if matches!(case, TimeIsOver) {
            // The page was opened before that.
            desk.pass(THIRTY_MINUTES_MS + 1);
        }
        let removed = remove_on_the_page(&module, &row.id).await.unwrap();
        assert_eq!(removed.0, RevokeOutcome::Revoked, "{case:?}");
        assert!(!used.is_live(), "{case:?}");
        assert!(desk.rows_of_this_computer().is_empty(), "{case:?}");
        let again = remove_on_the_page(&module, &row.id).await.unwrap();
        assert_eq!(again.0, RevokeOutcome::NotFound, "{case:?}");

        comes_again(&desk, &signed).await;
        assert!(desk.grants.shared_rows().is_empty(), "{case:?}");
        module.asks_again(SITE).await;
        // Only here. The other computers keep it.
        desk.outbox(false).await;
        let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
        let [asked] = &asked[..] else {
            panic!("one removal: {asked:?}");
        };
        assert_eq!(asked["record"]["computers"], json!([HERE]));
        assert_eq!(
            asked["record"]["cancels"],
            json!([{"grant_id": id_of(&signed), "row_key": row_key(FONSO, EXAMPLE)}])
        );
    }
}

#[tokio::test]
async fn a_fonso_that_gives_up_the_30_minutes_gives_up_the_signed_permission_here() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    let signed = waiting_for_the_check(&desk, &module).await;
    let reply = revoke_rows(
        &desk.grants,
        BrowserTarget::AgentProfile,
        &RevokeTarget::Origin(SITE.into()),
        |holder| *holder == fonso(),
    )
    .await;
    assert_eq!(
        (&reply["outcome"], &reply["revoked"]),
        (&json!("revoked"), &json!(1)),
        "{reply}"
    );
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(remedy.contains("on this computer only"), "{remedy}");
    assert!(desk.rows_of_this_computer().is_empty());
    comes_again(&desk, &signed).await;
    assert!(desk.grants.shared_rows().is_empty());
}

/// This permission was signed for a group that the computer had just left, so it never came
/// here, and no removal made here can reach it. What counts now has to be removable all the
/// same.
#[tokio::test]
async fn in_another_group_or_in_none_the_30_minutes_can_be_removed_alone() {
    for group in [json!("fleet-two"), Value::Null] {
        let desk = Desk::ready().await;
        let module = module(&desk).await;
        let answer = async |card: &Value| {
            desk.devices.say(|book| book["fleet_id"] = group.clone());
            desk.hear().await;
            desk.signed(card, ALWAYS)
        };
        let reply = module.open_page(&desk, SITE, answer).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        let row = desk.rows_of_this_computer().pop().unwrap();
        let removed = remove_on_the_page(&module, &row.id).await.unwrap();
        assert_eq!(removed.0, RevokeOutcome::Revoked);
        assert!(desk.rows_of_this_computer().is_empty());
        desk.outbox(false).await;
        assert!(desk.devices.calls_of(carrier::SIGN_REMOVAL).is_empty());
    }
}

/// If the signed permission came here before the computer left the group, its removal is
/// remembered until the computer is back. Until then nobody could write it.
#[tokio::test]
async fn outside_the_group_whatever_of_the_two_is_removed_takes_the_other_along() {
    for removed_is_the_signed_one in [false, true] {
        let desk = Desk::ready().await;
        let module = module(&desk).await;
        let signed = waiting_for_the_check(&desk, &module).await;
        let row = if removed_is_the_signed_one {
            desk.grants.waiting_rows()[0].id().to_owned()
        } else {
            desk.rows_of_this_computer()[0].id.clone()
        };
        desk.devices.say(|book| book["fleet_id"] = Value::Null);
        desk.hear().await;
        let used = running(&desk);
        let removed = remove_on_the_page(&module, &row).await.unwrap();
        assert_eq!(removed.0, RevokeOutcome::Revoked);
        assert!(!used.is_live(), "{removed_is_the_signed_one}");
        assert!(desk.rows_of_this_computer().is_empty());

        comes_again(&desk, &signed).await;
        assert!(desk.grants.shared_rows().is_empty());
        module.asks_again(SITE).await;
    }
}

#[tokio::test]
async fn direct_removal_retries_when_a_signed_stand_in_replaces_the_row() {
    let desk = Desk::ready().await;
    let planes = super::super::mail_page::page(&desk, true);
    let store = &desk.grants;
    let stamp = desk.clock_now();
    let original = AgentGrant {
        id: String::new(),
        holder: fonso(),
        subject: GrantSubject::Origin(SITE.into()),
        browser_target: Some(BrowserTarget::AgentProfile),
        machine_uuid: "machine".into(),
        granted_at_ms: stamp,
        expires_at_ms: None,
        card_ref: Some("previous-answer".into()),
        max_level: Edit.severity().tier,
        hazards: Vec::new(),
        team_id: None,
        designated_requirement: None,
    };
    let id = store.upsert(original, stamp).unwrap();
    let previous = desk.rows_of_this_computer().pop().unwrap();
    assert_eq!(previous.id, id);
    assert!(store.stand_ins().is_empty());

    desk.setting.say("tap_and_check");
    let mut signed = Permission::new(77, vec![site(FONSO, EXAMPLE, "edit")]);
    signed.issued_at_ms = stamp;
    let signed = signed.sign_with(&tap_key());
    let sites = [domain("example.com")];
    let choice = choice(FONSO, &sites, Edit);
    let taken = store
        .take_in_answer(&[enclosed(&signed)], Some(&choice), true)
        .await;
    let Enclosed::ThirtyMinutes(permission) = taken else {
        panic!("expected a stand-in permission: {taken:?}");
    };
    let before = store.observe_website_time();
    desk.pass(2);
    let settled = store.observe_website_time();
    let now = desk.clock_now();
    let deadline = before
        .deadline(
            &settled,
            store.arrival_uptime_ns(),
            now,
            store.accepted_uptime_ms(),
        )
        .unwrap()
        .standing_for(Some(&permission));
    let looked = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let request = super::super::mail_page::ask(&planes, permissions::REVOKE, json!({"id":id}));
    let revoke = crate::permission_revoke::AFTER_STAND_IN_LOOK.scope(
        std::cell::Cell::new(Some(crate::permission_revoke::StandInPause {
            looked: looked.clone(),
            resume: resume.clone(),
        })),
        request,
    );
    let write = async {
        looked.notified().await;
        let row = AgentGrant {
            expires_at_ms: Some(deadline.wall_ms()),
            card_ref: Some(CARD.into()),
            ..previous.clone()
        };
        let admission = BrowserAnswerAdmission::Replace {
            previous: &previous,
            previous_answer_not_after_ms: previous.granted_at_ms,
        };
        let written = store.while_it_can_count(&permission, || {
            store.apply_browser_answer(vec![(row, admission)], Some(now), now, Some(&deadline))
        });
        assert_eq!(
            written.unwrap().unwrap(),
            BrowserAnswerWrite::Applied(vec![id.clone()])
        );
        assert_eq!(store.stand_ins()[0].0.id, id);
        resume.notify_one();
    };
    let ((ty, reply), ()) = tokio::time::timeout(HANG_GUARD, async { tokio::join!(revoke, write) })
        .await
        .unwrap();
    assert_eq!(ty, subc_protocol::FrameType::Response);
    assert_eq!(reply, json!({"outcome":"revoked"}));
    assert!(store.stand_ins().is_empty());
    assert!(store.waiting_rows().is_empty());
}

/// A permission for two sites is two rows, and each can be removed by itself.
#[tokio::test]
async fn the_30_minutes_for_one_site_end_only_with_the_row_for_that_site() {
    for (case, keys) in [("the keys are there", true), ("the keys are gone", false)] {
        let desk = Desk::ready().await;
        let org = "https://www.example.org";
        let sites = [domain("example.com"), domain("example.org")];
        let choice = choice(FONSO, &sites, Edit);
        let mut signed = Permission::new(
            77,
            vec![
                site(FONSO, EXAMPLE, "edit"),
                site(FONSO, "domain:example.org", "edit"),
            ],
        );
        signed.issued_at_ms = desk.clock_now();
        let signed = signed.sign_with(&tap_key());
        if !keys {
            desk.devices.go_silent();
            desk.hear().await;
        }
        let taken = desk
            .grants
            .take_in_answer(&[enclosed(&signed)], Some(&choice), true)
            .await;
        let Enclosed::ThirtyMinutes(permission) = taken else {
            panic!("{case}: {taken:?}");
        };
        let before = desk.grants.observe_website_time();
        desk.pass(2);
        let settled = desk.grants.observe_website_time();
        let stamp = desk.clock_now();
        let arrived = desk.grants.arrival_uptime_ns();
        let accepted = desk.grants.accepted_uptime_ms();
        let deadline = before.deadline(&settled, arrived, stamp, accepted).unwrap();
        let deadline = deadline.standing_for(Some(&permission));
        let row = |origin: &str| AgentGrant {
            id: String::new(),
            holder: fonso(),
            subject: GrantSubject::Origin(origin.into()),
            browser_target: Some(BrowserTarget::AgentProfile),
            machine_uuid: "machine".into(),
            granted_at_ms: stamp,
            expires_at_ms: Some(deadline.wall_ms()),
            card_ref: Some(CARD.into()),
            max_level: Edit.severity().tier,
            hazards: Vec::new(),
            team_id: None,
            designated_requirement: None,
        };
        let rows = [SITE, org].map(|site| (row(site), BrowserAnswerAdmission::Insert));
        let written = desk.grants.while_it_can_count(&permission, || {
            desk.grants
                .apply_browser_answer(rows.into(), Some(stamp), stamp, Some(&deadline))
                .unwrap()
        });
        assert!(matches!(written, Some(BrowserAnswerWrite::Applied(_))));
        let left = || {
            let mut left: Vec<_> = desk.rows_of_this_computer().into_iter().collect();
            left.sort_by_key(|row| format!("{:?}", row.subject));
            left.into_iter().map(|row| row.subject).collect::<Vec<_>>()
        };
        assert_eq!(left().len(), 2, "{case}");

        // Any step shows whether each of them still stands.
        let only_com = |row: &AgentGrant| row.subject == GrantSubject::Origin(SITE.into());
        let removed = desk.grants.remove_stand_ins(only_com).await.unwrap();
        assert_eq!(removed.count, 1, "{case}");
        assert_eq!(left(), [GrantSubject::Origin(org.into())], "{case}");
        let key = row_key(FONSO, "domain:example.org");
        let request = EverywhereRequest {
            revoke_id: "rvk_1",
            grant_id: &id(77),
            row_key: &key,
            row_id: "fleet:reviewed:0",
        };
        desk.grants.remove_shared_everywhere(request).await.unwrap();
        assert!(left().is_empty(), "{case}");
        let written = desk.grants.while_it_can_count(&permission, || ());
        assert_eq!(written, None, "{case}");
    }
}
