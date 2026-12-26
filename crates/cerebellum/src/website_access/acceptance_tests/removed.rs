//! The person changes their mind before an answer was used.

use super::*;

const ALL_PUBLIC_ALWAYS: &str = "allow_all_sites_always";

/// The Fonso has a permission for one site. In another conversation the person allows all
/// public sites, and nothing uses that answer yet. Then they remove the one permission they
/// see in Permissions. The answer must not give that site back.
#[tokio::test]
async fn an_answer_for_all_sites_from_before_a_site_was_removed_allows_nothing() {
    for target in TARGETS {
        for removed in [false, true] {
            let time = Time::new();
            let consent = Arc::new(ScriptedConsent::new());
            let rig = Rig::open(target, PUBLIC, &time, consent, &[], true).await;
            // Without it, a card for your Chrome doesn't offer all public sites.
            rig.settings(ApprovalSettings {
                browser_all_sites: true,
                user_browser_all_sites: true,
                ..Default::default()
            });
            raise_unanswered(&rig, "older").await;
            time.advance(1);
            let answer = rig.answer("older", ALL_PUBLIC_ALWAYS);
            time.advance(1);
            let site = GrantSubject::Domain("example.com".into());
            let id = rig.seed(rig.row(target, site, 3));
            time.advance(1);
            if removed {
                assert!(rig.store().revoke(&id, rig.store().now_ms()).unwrap());
                time.advance(1);
            }
            deliver(&rig, answer, false).await;
            let all_sites = rig
                .rows()
                .iter()
                .any(|row| row.subject == GrantSubject::AllSites);
            assert_eq!(all_sites, !removed, "{target:?}");
            assert_eq!(rig.rows().is_empty(), removed, "{target:?}");
        }
    }
}
