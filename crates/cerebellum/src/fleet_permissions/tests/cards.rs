//! A lasting choice of a website card as a permission for all of the person's
//! computers: which records it offers, and what taking in the answer does. How a card
//! carries it through a call is tested with the running service.

pub(crate) mod settling;
pub(crate) mod stand_in;

use std::slice;

use super::super::offer::Enclosed;
use super::super::rules::WebsiteChoice;
use super::choice::{enclosed, read, signed_by_the_phone};
use super::*;
use crate::agent_grants::{AgentGrant, GrantSubject};
use crate::website_access::WebsiteAccessOffer::{self, Browse, Edit, Full};

/// The Fonso whose calls the dispatcher serves.
pub(crate) const FONSO: &str = "test-project";

pub(crate) const SITE: &str = "https://www.example.com";

pub(crate) const CARD: &str = "card-one";

impl Desk {
    pub(crate) fn pass(&self, ms: u64) {
        self.clock.advance_ms(ms);
        self.uptime.advance_ms(ms);
    }

    /// The answer as Approvals serves it, accepted now.
    pub(crate) fn chosen(&self, choice: &str, containers: Option<Value>) -> Value {
        let mut record = json!({
            "elicitation_id": CARD,
            "state": "answered",
            "answered_choice_id": choice,
            "answered_at_ms": self.clock_now(),
            "answered_uptime_ms": self.grants.accepted_uptime_ms(),
        });
        if let Some(containers) = containers {
            record["grant_containers"] = containers;
        }
        record
    }

    /// The person took this choice, and their phone signed what the card has behind it.
    pub(crate) fn signed(&self, card: &Value, choice: &str) -> Value {
        let container = signed_by_the_phone(&option(card, choice)["grant"]);
        self.chosen(choice, Some(json!([enclosed(&container)])))
    }

    pub(crate) fn clock_now(&self) -> u64 {
        self.grants.now_ms()
    }

    /// What this computer's own answers allow now.
    pub(crate) fn rows_of_this_computer(&self) -> Vec<AgentGrant> {
        let mut rows = self.grants.live_rows(None, self.clock_now()).unwrap();
        rows.retain(|row| !row.is_shared());
        rows
    }

    /// The rows in the file of this computer's own answers.
    pub(crate) fn local_rows(&self) -> Vec<Value> {
        let Ok(text) = std::fs::read_to_string(self.local_file()) else {
            return Vec::new();
        };
        assert!(!text.contains("fleet:"), "{text}");
        let file: Value = serde_json::from_str(&text).unwrap();
        file["grants"].as_array().unwrap().clone()
    }

    /// What Connected Devices was told about records since the last look.
    pub(crate) async fn told(&self) -> Vec<(String, String)> {
        self.devices.calls.lock().unwrap().clear();
        self.outbox(false).await;
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        let reports = self.devices.calls_of(carrier::REPORT);
        let told = reports
            .iter()
            .map(|report| (text(&report["record_id"]), text(&report["state"])));
        told.collect()
    }

    pub(crate) fn shared_file(&self) -> Option<Vec<u8>> {
        std::fs::read(self.file()).ok()
    }
}

pub(crate) fn option<'a>(card: &'a Value, id: &str) -> &'a Value {
    let options = card["options"].as_array().unwrap();
    options.iter().find(|option| option["id"] == id).unwrap()
}

/// A permission that the phone signed for something of its own choosing.
pub(crate) fn permission(rows: Vec<RowInput>, now_ms: u64) -> Vec<u8> {
    let mut permission = Permission::new(77, rows);
    permission.issued_at_ms = now_ms;
    permission.sign()
}

#[tokio::test(start_paused = true)]
async fn a_card_waits_two_seconds_for_the_names_of_the_computers() {
    let desk = Desk::ready().await;
    *desk.devices.computers.lock().unwrap() = None;
    let before = tokio::time::Instant::now();
    assert_eq!(desk.grants.computers_to_offer().await, None);
    assert_eq!(before.elapsed(), std::time::Duration::from_secs(2));
}

pub(crate) fn choice(
    agent: &str,
    sites: &[GrantSubject],
    offer: WebsiteAccessOffer,
) -> WebsiteChoice {
    WebsiteChoice {
        agent_id: agent.into(),
        sites: sites.to_vec(),
        severity: offer.severity(),
        hazards: offer.hazards().iter().copied().collect(),
    }
}

pub(crate) fn domain(name: &str) -> GrantSubject {
    GrantSubject::Domain(name.into())
}

#[tokio::test]
async fn a_permission_that_can_never_count_allows_nothing() {
    let container = |desk: &Desk| permission(vec![site(CEDAR, EXAMPLE, "edit")], desk.clock_now());
    let choice = choice(CEDAR, &[domain("example.com")], Edit);
    for (case, because) in [
        ("the Fonso was deleted", Enclosed::Refused),
        ("the person removed it", Enclosed::RemovedSince),
    ] {
        let desk = Desk::ready().await;
        if case == "the Fonso was deleted" {
            desk.ended.insert(CEDAR);
        } else {
            desk.deliver(&removal(9, 77)).await.unwrap();
        }
        let containers = [enclosed(&container(&desk))];
        let taken = desk
            .grants
            .take_in_answer(&containers, Some(&choice), true)
            .await;
        assert_eq!(taken, because, "{case}");
        assert!(desk.grants.shared_rows().is_empty(), "{case}");
    }
}

#[tokio::test]
async fn a_new_permission_names_exactly_those_that_it_makes_pointless() {
    let desk = Desk::ready().await;
    let org = "domain:example.org";
    let held = [
        (1, vec![site(CEDAR, EXAMPLE, "browse")]),
        (2, vec![site(CEDAR, EXAMPLE, "edit")]),
        (3, vec![site(CEDAR, EXAMPLE, "full")]),
        (4, vec![site(CEDAR, org, "edit")]),
        (
            5,
            vec![site(CEDAR, EXAMPLE, "edit"), site(CEDAR, org, "edit")],
        ),
        (6, vec![site("agent-marble", EXAMPLE, "browse")]),
        (7, vec![site(CEDAR, "public", "browse")]),
        (8, vec![site(CEDAR, "site:http://www.example.com", "edit")]),
        (
            9,
            vec![
                site(CEDAR, EXAMPLE, "browse"),
                site("agent-marble", EXAMPLE, "browse"),
            ],
        ),
    ];
    for (number, rows) in held {
        let permission = Permission::new(number, rows).sign();
        desk.deliver(&permission).await.unwrap();
    }
    // One that waits for the person's confirmation would be pointless as well.
    desk.setting.say("tap_and_check");
    let tapped = Permission::new(10, vec![site(CEDAR, EXAMPLE, "browse")]);
    desk.deliver(&tapped.sign_with(&tap_key())).await.unwrap();

    let computers = [HERE.to_owned(), ELSEWHERE.to_owned()];
    let replaces = |sites: &[GrantSubject], offer| {
        let offers = desk
            .grants
            .offers(&[choice(CEDAR, sites, offer)], &computers)
            .unwrap();
        read(&offers[0]).1.replaces().to_vec()
    };
    let ids = |numbers: &[u64]| numbers.iter().map(|one| id(*one)).collect::<Vec<_>>();
    let (com, org) = (domain("example.com"), domain("example.org"));
    assert_eq!(replaces(slice::from_ref(&com), Browse), ids(&[1, 10]));
    assert_eq!(replaces(slice::from_ref(&com), Edit), ids(&[1, 2, 10]));
    assert_eq!(replaces(slice::from_ref(&com), Full), ids(&[1, 2, 3, 10]));
    assert_eq!(replaces(&[com, org], Edit), ids(&[1, 2, 4, 5, 10]));
    assert_eq!(replaces(&[GrantSubject::AllSites], Edit), ids(&[7]));
}

#[tokio::test]
async fn a_permission_replaces_sixteen_others_at_most() {
    let desk = Desk::ready().await;
    for number in 1..=20 {
        let permission = Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")]);
        desk.deliver(&permission.sign()).await.unwrap();
    }
    let computers = [HERE.to_owned(), ELSEWHERE.to_owned()];
    let choice = choice(CEDAR, &[domain("example.com")], Edit);
    let offers = desk.grants.offers(&[choice], &computers).unwrap();
    assert_eq!(read(&offers[0]).1.replaces().len(), 16);
}

/// The record allows what today's local answer to the same choice allows.
#[tokio::test]
async fn each_level_allows_the_same_signed_or_not() {
    for offer in [Browse, Edit, Full] {
        let desk = Desk::ready().await;
        let computers = [HERE.to_owned(), ELSEWHERE.to_owned()];
        let choice = choice(CEDAR, &[domain("example.com")], offer);
        let offers = desk
            .grants
            .offers(slice::from_ref(&choice), &computers)
            .unwrap();
        let containers = [enclosed(&signed_by_the_phone(&offers[0]))];
        let taken = desk
            .grants
            .take_in_answer(&containers, Some(&choice), true)
            .await;
        let Enclosed::InForce(rows) = taken else {
            panic!("{offer:?}: {taken:?}");
        };
        let [AgentGrant {
            max_level, hazards, ..
        }] = &rows[..]
        else {
            panic!("one row for the one site");
        };
        assert_eq!(*max_level, offer.severity().tier);
        assert_eq!(hazards, offer.hazards());
    }
}
