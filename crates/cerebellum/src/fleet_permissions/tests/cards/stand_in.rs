//! Rows for 30 minutes and the signed permission that they stand for are removed together,
//! each site by itself.

use super::*;
use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::agent_grants::BrowserTarget;

pub(crate) fn fonso() -> GrantHolder {
    GrantHolder::Head {
        agent_id: FONSO.into(),
    }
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
