//! Fixed permission lists, with leases already in force on an isolated computer.
//!
//! Several examples describe states that today's cards do not issue, such as a
//! worker's temporary permission for a domain and all its subdomains. A restart
//! doesn't recreate a lease from the file. Build the whole example here instead
//! of allowing a caller to issue a lease in a store it supplies.

use super::{
    AgentGrant, AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, AgentGrants,
    BrowserTarget, GrantHolder, GrantSubject, InMemoryAgentGrantStorage, LegacyGrantSource,
    TestWebsiteClock,
};
use crate::authorization::HazardClass;
use crate::browser_standing_grants::{ManualWallClock, WallClock};
use std::sync::Arc;

const MACHINE: &str = "fixture-machine";
const START: u64 = 1_000_000;
const NOW: u64 = 1_060_000;
const END: u64 = 2_800_000;

pub(crate) enum Example {
    Corpus,
    Retained,
    OneTimedApp,
    RunningEditor,
    AnotherEditor,
    AnotherPreviewSigner,
    OtherHolders,
    SignIn,
    Payment,
    Unchecked,
    AllForms,
}

pub(crate) struct Clocks {
    wall: Arc<ManualWallClock>,
    uptime: Arc<TestWebsiteClock>,
}

impl Clocks {
    pub(crate) fn advance_to(&self, now: u64) {
        let by = now.checked_sub(self.wall.now_ms()).unwrap();
        self.wall.advance_ms(by);
        self.uptime.advance_ms(by);
    }
}

impl Example {
    pub(crate) fn open(self) -> (Arc<AgentGrants>, Clocks, Arc<InMemoryAgentGrantStorage>) {
        struct Empty;
        impl LegacyGrantSource for Empty {
            fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
                Ok(AgentGrantStoreState::default())
            }
        }
        let rows = self.rows();
        let backend = Arc::new(InMemoryAgentGrantStorage::default());
        backend
            .save(&AgentGrantStoreState {
                grants: rows.clone(),
                ..AgentGrantStoreState::default()
            })
            .unwrap();
        let wall = Arc::new(ManualWallClock::at(START));
        let uptime = TestWebsiteClock::new();
        let store = AgentGrants::open(backend.clone(), &Empty, Some(MACHINE.into()))
            .with_clock(wall.clone())
            .with_fixture_clock(uptime.clone());
        assert_eq!(store.store_error(), None);
        // All of these answers came at the same instant, one minute before
        // the first list request. Give them the store's actual elapsed deadline.
        let time = store.observe_website_time();
        let deadline = time
            .deadline(&time, time.arrival_ns(), START, time.accepted_ms())
            .unwrap();
        assert_eq!(deadline.wall_ms(), END);
        for row in rows.into_iter().filter(|row| row.expires_at_ms.is_some()) {
            assert_eq!((row.granted_at_ms, row.expires_at_ms), (START, Some(END)));
            let id = row.id.clone();
            assert_eq!(
                store
                    .upsert_rows(vec![row], START, Some(&deadline))
                    .unwrap(),
                [id]
            );
        }
        let clocks = Clocks { wall, uptime };
        clocks.advance_to(NOW);
        (Arc::new(store), clocks, backend)
    }

    fn rows(self) -> Vec<AgentGrant> {
        use Example::*;
        match self {
            Corpus => corpus_rows(),
            Retained => retained_rows(),
            OneTimedApp => vec![corpus_rows().remove(0)],
            RunningEditor => {
                let mut rows = corpus_rows();
                rows[0].designated_requirement =
                    Some("certificate leaf[subject.OU] = \"FIXTURE001\"".into());
                rows
            }
            AnotherEditor => {
                let mut rows = corpus_rows();
                rows.push(row(
                    "grt_06",
                    head("agent-other"),
                    GrantSubject::App("com.apple.TextEdit".into()),
                    None,
                    "el_6",
                ));
                rows
            }
            AnotherPreviewSigner => {
                let mut rows = corpus_rows();
                // The same identity, stored with the signature of the program that runs.
                let mut other = row(
                    "grt_06",
                    head("agent-other"),
                    GrantSubject::App("com.apple.Preview".into()),
                    None,
                    "el_6",
                );
                other.designated_requirement = Some("another signer".into());
                rows.push(other);
                rows
            }
            OtherHolders => {
                let mut rows = corpus_rows();
                rows.push(row(
                    "other",
                    head("other"),
                    GrantSubject::WholeComputer,
                    None,
                    "card",
                ));
                let mut foreign = row(
                    "foreign",
                    head("agent-alf"),
                    GrantSubject::WholeComputer,
                    None,
                    "card",
                );
                foreign.machine_uuid = "foreign-machine".into();
                rows.push(foreign);
                let mut user = row(
                    "user",
                    worker("scope:two"),
                    GrantSubject::Domain("github.com".into()),
                    Some(END),
                    "user-card",
                );
                user.browser_target = Some(BrowserTarget::UserBrowser);
                rows.push(user);
                rows
            }
            SignIn => form(vec![HazardClass::CredentialFormSubmit]),
            Payment => form(vec![HazardClass::FinancialFormSubmit]),
            Unchecked => form(vec![HazardClass::UnverifiedFormContents]),
            AllForms => form(HazardClass::ALL.to_vec()),
        }
    }
}

fn form(hazards: Vec<HazardClass>) -> Vec<AgentGrant> {
    let mut grant = row(
        "site",
        head("agent-alf"),
        GrantSubject::Origin("https://github.com".into()),
        Some(END),
        "card",
    );
    grant.max_level = 4;
    grant.hazards = hazards;
    vec![grant]
}

fn head(agent: &str) -> GrantHolder {
    GrantHolder::Head {
        agent_id: agent.into(),
    }
}
fn worker(scope: &str) -> GrantHolder {
    GrantHolder::Worker {
        agent_id: "agent-alf".into(),
        scope_ref: scope.into(),
    }
}
fn row(
    id: &str,
    holder: GrantHolder,
    subject: GrantSubject,
    expires: Option<u64>,
    card: &str,
) -> AgentGrant {
    let browser = matches!(
        subject,
        GrantSubject::Domain(_) | GrantSubject::Origin(_) | GrantSubject::AllSites
    );
    AgentGrant {
        id: id.into(),
        holder,
        subject,
        browser_target: browser.then_some(BrowserTarget::AgentProfile),
        machine_uuid: MACHINE.into(),
        granted_at_ms: START,
        expires_at_ms: expires,
        card_ref: Some(card.into()),
        max_level: 3,
        hazards: vec![],
        team_id: None,
        designated_requirement: Some("fixture signer".into()),
    }
}
pub(crate) fn corpus_rows() -> Vec<AgentGrant> {
    vec![
        row(
            "grt_01",
            head("agent-alf"),
            GrantSubject::App("com.apple.TextEdit".into()),
            Some(END),
            "el_1",
        ),
        row(
            "grt_02",
            head("agent-alf"),
            GrantSubject::WholeComputer,
            None,
            "el_2",
        ),
        row(
            "grt_03",
            head("agent-alf"),
            GrantSubject::Domain("github.com".into()),
            None,
            "el_3",
        ),
        row(
            "grt_04",
            head("agent-alf"),
            GrantSubject::AllSites,
            Some(END),
            "el_4",
        ),
        row(
            "grt_05",
            worker("scope:wkr-7f3a"),
            GrantSubject::App("com.apple.Preview".into()),
            Some(END),
            "el_5",
        ),
    ]
}

fn retained_rows() -> Vec<AgentGrant> {
    let mut rows = Vec::new();
    for (suffix, holder, expiry) in [
        ("head", head("agent-alf"), None),
        ("one", worker("worker-one"), Some(END)),
        ("two", worker("worker-two"), Some(END)),
    ] {
        rows.push(row(
            &format!("app-{suffix}"),
            holder.clone(),
            GrantSubject::App("editor".into()),
            expiry,
            &format!("app-{suffix}"),
        ));
        for (target, prefix) in [
            (BrowserTarget::AgentProfile, "profile"),
            (BrowserTarget::UserBrowser, "user"),
        ] {
            let mut site = row(
                &format!("{prefix}-{suffix}"),
                holder.clone(),
                GrantSubject::Domain("example.com".into()),
                expiry,
                &format!("{prefix}-{suffix}"),
            );
            site.browser_target = Some(target);
            rows.push(site);
        }
    }
    rows.push(row(
        "other-app",
        head("other"),
        GrantSubject::App("editor".into()),
        None,
        "other-card",
    ));
    rows.push(row(
        "temporary-app",
        head("agent-alf"),
        GrantSubject::App("temporary".into()),
        Some(END),
        "temporary-card",
    ));
    rows.push(row(
        "whole",
        head("agent-alf"),
        GrantSubject::WholeComputer,
        None,
        "whole-card",
    ));
    rows
}
