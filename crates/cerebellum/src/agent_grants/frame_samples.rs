//! Historical browser grants for tests that distinguish reading from acting.

use super::{AgentGrant, AgentGrants, BrowserTarget, GrantHolder, GrantSubject};
use crate::authorization::{COMPOSE, OBSERVE};
use crate::browser_standing_grants::ManualWallClock;
use std::sync::Arc;

const MACHINE: &str = "test-machine";

pub(crate) enum Example {
    ChildOrigin,
    MainDomain,
    PublicSites,
    MainOriginAndPublicSites,
    MainOriginAndPublicSitesWithChild,
    ClickableMainOriginAndPublicSites,
    ClickableMainOriginAndPublicSitesWithLanding,
    MainAndApprovedChildOrigins,
}

impl Example {
    pub(crate) fn open(self) -> (Arc<AgentGrants>, Arc<ManualWallClock>) {
        let wall = Arc::new(ManualWallClock::at(crate::wall_clock_ms()));
        let store = AgentGrants::in_memory(Some(MACHINE.into()))
            .with_clock(wall.clone())
            .with_test_website_clock();
        // The row's expiry label is not enough: a timed website grant needs
        // an issuance that counts on the store's elapsed clock.
        let time = store.observe_website_time();
        let now = time.wall_ms;
        let deadline = time
            .deadline(&time, time.arrival_ns(), now, time.accepted_ms())
            .unwrap();
        let expires_at_ms = Some(deadline.wall_ms());
        assert_eq!(expires_at_ms, Some(now + 1_800_000));

        let permissions = self.permissions();
        let rows = permissions
            .iter()
            .map(|(subject, max_level)| AgentGrant {
                id: String::new(),
                holder: GrantHolder::Head {
                    agent_id: "test-project".into(),
                },
                subject: subject.clone(),
                browser_target: Some(BrowserTarget::UserBrowser),
                machine_uuid: MACHINE.into(),
                granted_at_ms: now,
                expires_at_ms,
                card_ref: Some("card".into()),
                max_level: *max_level,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            })
            .collect();
        let ids = store.upsert_rows(rows, now, Some(&deadline)).unwrap();
        let live = store.live_rows(Some("test-project"), now).unwrap();
        assert_eq!(ids.len(), permissions.len());
        assert_eq!(live.len(), permissions.len());
        for (id, (subject, max_level)) in ids.into_iter().zip(permissions) {
            let row = live.iter().find(|row| row.id == id).unwrap();
            assert_eq!(row.subject, subject);
            assert_eq!(row.max_level, max_level);
            assert_eq!(row.expires_at_ms, expires_at_ms);
        }
        (Arc::new(store), wall)
    }

    fn permissions(self) -> Vec<(GrantSubject, u8)> {
        use Example::*;
        let origin = |url: &str| GrantSubject::Origin(url.into());
        let main = origin("https://example.com");
        let public = (GrantSubject::AllSites, OBSERVE);
        match self {
            ChildOrigin => vec![(origin("https://ungranted.example"), OBSERVE)],
            MainDomain => vec![(GrantSubject::Domain("example.com".into()), OBSERVE)],
            PublicSites => vec![public],
            MainOriginAndPublicSites => vec![(main, OBSERVE), public],
            MainOriginAndPublicSitesWithChild => {
                vec![
                    (main, OBSERVE),
                    public,
                    (origin("https://example.org"), OBSERVE),
                ]
            }
            ClickableMainOriginAndPublicSites => vec![(main, COMPOSE), public],
            ClickableMainOriginAndPublicSitesWithLanding => {
                vec![
                    (main, COMPOSE),
                    public,
                    (origin("https://example.net"), OBSERVE),
                ]
            }
            MainAndApprovedChildOrigins => {
                vec![
                    (main, OBSERVE),
                    (origin("https://approved.example"), OBSERVE),
                ]
            }
        }
    }
}
