//! Website approval cards no longer offer thirty-minute Domain access to workers.
//! Each case tests how the service handles those historical rows in a fresh
//! in-memory store.

use super::{AgentGrant, AgentGrants, BrowserTarget, GrantHolder, GrantSubject, TestWebsiteClock};
use crate::browser_standing_grants::ManualWallClock;
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
use std::sync::Arc;

pub(crate) enum Case {
    ReleasedWorkerSnapshot,
    WorkerUserRevoke,
    UserRevokeDomain,
    RetainedBrowserRevoke,
}

impl Case {
    pub(crate) fn isolated(self) -> Arc<AgentGrants> {
        self.build().0
    }

    fn build(self) -> (Arc<AgentGrants>, Arc<TestWebsiteClock>) {
        use BrowserTarget::{AgentProfile, UserBrowser};

        let (machine, rows) = match self {
            Self::ReleasedWorkerSnapshot => (
                "test-machine",
                vec![(
                    worker("agent-x", "sc_worker"),
                    UserBrowser,
                    "example.com",
                    "fixture-worker-grant",
                )],
            ),
            Self::WorkerUserRevoke => (
                "test-machine",
                [
                    (head("test-project"), "agent-head", "user-head"),
                    (
                        worker("test-project", "sc_worker"),
                        "agent-caller",
                        "user-caller",
                    ),
                    (
                        worker("test-project", "another-worker"),
                        "agent-sibling",
                        "user-sibling",
                    ),
                ]
                .into_iter()
                .flat_map(|(holder, agent_card, user_card)| {
                    [
                        (holder.clone(), AgentProfile, "example.com", agent_card),
                        (holder, UserBrowser, "example.com", user_card),
                    ]
                })
                .collect(),
            ),
            Self::UserRevokeDomain => (
                "test-machine",
                vec![
                    (worker("head", "one"), UserBrowser, "example.com", "card"),
                    (worker("head", "one"), AgentProfile, "example.com", "card"),
                    (worker("head", "one"), UserBrowser, "example.net", "card"),
                    (worker("head", "two"), UserBrowser, "example.com", "card"),
                    (head("head"), UserBrowser, "example.com", "card"),
                ],
            ),
            Self::RetainedBrowserRevoke => (
                "machine-test",
                vec![
                    (head("head"), AgentProfile, "example.com", "card"),
                    (worker("head", "one"), AgentProfile, "example.com", "card"),
                    (worker("head", "two"), AgentProfile, "example.com", "card"),
                    (head("head"), UserBrowser, "example.com", "card"),
                    (head("other"), AgentProfile, "example.com", "card"),
                ],
            ),
        };

        let wall = Arc::new(ManualWallClock::at(crate::wall_clock_ms()));
        let uptime = TestWebsiteClock::new();
        let store = Arc::new(
            AgentGrants::in_memory(Some(machine.into()))
                .with_clock(wall)
                .with_fixture_clock(uptime.clone()),
        );
        let time = store.observe_website_time();
        let now = time.moment().wall_ms;
        let deadline = time
            .deadline(&time, time.arrival_ns(), now, time.accepted_ms())
            .unwrap();
        assert_eq!(deadline.wall_ms(), now + THIRTY_MINUTES_MS);

        let mut rows: Vec<_> = rows
            .into_iter()
            .map(|(holder, target, domain, card)| AgentGrant {
                id: String::new(),
                holder,
                subject: GrantSubject::Domain(domain.into()),
                browser_target: Some(target),
                machine_uuid: machine.into(),
                granted_at_ms: now,
                expires_at_ms: Some(deadline.wall_ms()),
                card_ref: Some(card.into()),
                max_level: 3,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            })
            .collect();
        let ids = store
            .upsert_rows(rows.clone(), now, Some(&deadline))
            .unwrap();
        assert_eq!(ids.len(), rows.len());
        for (row, id) in rows.iter_mut().zip(ids) {
            row.id = id;
        }
        assert_eq!(store.live_rows(None, now).unwrap(), rows);
        (store, uptime)
    }
}

fn head(agent_id: &str) -> GrantHolder {
    GrantHolder::Head {
        agent_id: agent_id.into(),
    }
}

fn worker(agent_id: &str, scope_ref: &str) -> GrantHolder {
    GrantHolder::Worker {
        agent_id: agent_id.into(),
        scope_ref: scope_ref.into(),
    }
}

#[test]
fn historical_worker_domain_ends_after_thirty_elapsed_minutes() {
    let (store, uptime) = Case::ReleasedWorkerSnapshot.build();
    let wall = store.now_ms();
    uptime.advance_ms(30 * 60 * 1000 - 1);
    assert_eq!(store.live_rows(None, wall).unwrap().len(), 1);
    uptime.advance_ms(1);
    assert_eq!(store.now_ms(), wall);
    assert!(store.live_rows(None, wall).unwrap().is_empty());
}
