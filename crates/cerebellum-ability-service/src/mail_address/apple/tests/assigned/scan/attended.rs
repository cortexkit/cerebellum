use super::*;
use crate::mail_address::assigned::{
    attended::decide,
    open::{Body, Open, OpenResult},
};

const FIXTURE: Loopback = Loopback::AttendedFixture;

fn fixture_account() -> Account {
    Account {
        incoming_server: Property::Value(Some("127.0.0.1".into())),
        ..account("a", ADDRESS)
    }
}

fn fixture(letters: Vec<Letter>) -> Trial {
    let rig = rig(letters);
    rig.change(|mail| {
        mail.assigned_accounts = vec![fixture_account()];
        mail.assigned_places = Some(vec![Some("a")]);
    });
    Trial {
        raw: rig.raw,
        worker: MailWorker::start(rig.source.for_attended_process(1)).unwrap(),
        binding: Inventory::new(vec![fixture_account()], FIXTURE)
            .unwrap()
            .rows()[0]
            .select()
            .unwrap(),
    }
}

impl Trial {
    async fn attended_picker(&self) -> Result<Inventory> {
        self.worker.assigned_picker(FIXTURE, soon()).await.unwrap()
    }

    async fn attended_page(&self) -> ScanPage {
        self.worker
            .assigned_page(self.scan(None, decide), FIXTURE, soon())
            .await
            .unwrap()
            .unwrap()
    }

    async fn attended_open(&self, reference: Reference) -> OpenResult {
        let open = Open {
            binding: self.binding.clone(),
            revision: reference.revision.clone(),
            reference,
            decide: Box::new(decide),
        };
        self.worker
            .assigned_open(open, FIXTURE, soon())
            .await
            .unwrap()
    }
}

fn account_questions_only(events: Vec<Event>) {
    assert_eq!(events.first(), Some(&Event::AccountIds));
    assert_eq!(events.last(), Some(&Event::AccountIds));
    assert!(events
        .iter()
        .all(|event| matches!(event, Event::AccountIds | Event::AccountProperty(..))));
}

#[tokio::test]
async fn only_the_attended_pair_can_select_the_two_loopback_accounts() {
    let rig = rig(vec![sample("a", 1, 10)]);
    let orders = Account {
        incoming_server: Property::Value(Some("127.0.0.1".into())),
        ..account("b", "orders@example.com")
    };
    rig.change(|mail| mail.assigned_accounts = vec![fixture_account(), orders]);
    let production =
        MailWorker::start(AppleMail::new(Arc::clone(&rig.raw), Arc::default())).unwrap();
    let attended = MailWorker::start(rig.source.for_attended_pair(1)).unwrap();
    let home = subc_protocol::MachineId::parse("01010101010101010101010101010101").unwrap();
    let ordinary = production
        .source_inventory(Arc::new(|| true), soon())
        .await
        .unwrap();
    let fixture = attended
        .source_inventory(Arc::new(|| true), soon())
        .await
        .unwrap();
    assert_eq!(ordinary.rows().len(), 2);
    assert_eq!(fixture.rows().len(), 2);
    let production_picker = ordinary.picker_reply(&home).unwrap();
    assert!(production_picker["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["can_assign"].as_bool() == Some(false)));
    let picker = fixture.picker_reply(&home).unwrap();
    for row in picker["addresses"].as_array().unwrap() {
        let address = row["address"].as_str().unwrap();
        let id = row["address_id"].as_str().unwrap();
        assert_eq!(row["can_assign"], true);
        assert!(fixture.checked_address(&home, id, address).is_ok());
        assert!(ordinary.checked_address(&home, id, address).is_err());
    }
    rig.raw
        .mail
        .lock()
        .unwrap()
        .assigned_accounts
        .push(account("c", "private@example.org"));
    assert!(matches!(
        attended.source_inventory(Arc::new(|| true), soon()).await,
        Err(Failure::Inventory)
    ));
}

#[tokio::test]
async fn the_fixture_yields_a_checked_page_and_open_then_a_real_empty_listing() {
    let wrong_sender = Letter {
        headers: "From: ada@sub.example.com\r\nTo: billing@example.com\r\nSubject: Hello",
        ..sample("a", 2, 20)
    };
    let undated = Letter {
        date: None,
        ..sample("a", 3, 30)
    };
    let trial = fixture(vec![sample("a", 1, 10), wrong_sender, undated]);
    trial.change(|mail| {
        mail.fact_overrides.insert(
            (2, Fact::Sender),
            Value::Text(Some("ada@sub.example.com".into())),
        );
    });
    let inventory = trial.attended_picker().await.unwrap();
    assert!(inventory.rows()[0]
        .select()
        .is_ok_and(|binding| binding == trial.binding));
    account_questions_only(trial.events());

    let ScanPage::Complete(mut page) = trial.attended_page().await else {
        panic!("expected a complete page");
    };
    assert_eq!(page.inbox_count, 3);
    assert_eq!(row_numbers(&page.rows), [1]);
    let events = trial.events();
    assert_eq!(fact_numbers(&events, Fact::Junk), [1, 2, 1]);
    scan_reads_only_headers_and_inbox(&events);

    let OpenResult::Opened(opened) = trial.attended_open(page.rows.remove(0).reference).await
    else {
        panic!("expected a checked open");
    };
    assert!(matches!(opened.body, Body::Text(ref text) if text == "Text"));
    assert_eq!(fact_numbers(&trial.events(), Fact::Source), [1]);

    trial.change(|mail| mail.letters.clear());
    let ScanPage::Complete(page) = trial.attended_page().await else {
        panic!("the empty Inbox must be a complete listing");
    };
    assert_eq!(page.inbox_count, 0);
    assert!(page.rows.is_empty());
    let events = trial.events();
    assert!(events.contains(&Event::Inboxes));
    assert!(!events.iter().any(|event| matches!(event, Event::Fact(..))));
}

#[tokio::test]
async fn unexpected_inventory_refuses_before_inbox_and_is_rechecked_before_open() {
    let trial = fixture(vec![sample("a", 1, 10)]);
    let extra = Account {
        addresses: Property::Value(Vec::new()),
        ..account("b", "other@example.com")
    };
    for accounts in [
        vec![],
        vec![Account {
            enabled: Property::Value(false),
            ..fixture_account()
        }],
        vec![Account {
            incoming_server: Property::Value(Some("127.0.0.2".into())),
            ..fixture_account()
        }],
        vec![Account {
            addresses: Property::Value(vec![Some("other@example.com".into())]),
            ..fixture_account()
        }],
        vec![Account {
            name: Property::Unreadable,
            ..fixture_account()
        }],
        vec![fixture_account(), extra.clone()],
    ] {
        trial.change(|mail| mail.assigned_accounts = accounts);
        assert_eq!(
            trial.attended_picker().await.err(),
            Some(Failure::Inventory)
        );
        account_questions_only(trial.events());
        incomplete(trial.attended_page().await, Failure::Inventory);
        account_questions_only(trial.events());
    }

    trial.change(|mail| mail.assigned_accounts = vec![fixture_account()]);
    let reference = complete(trial.attended_page().await).remove(0).reference;
    trial.events();
    trial.change(|mail| mail.assigned_accounts.push(extra));
    assert!(matches!(
        trial.attended_open(reference).await,
        OpenResult::Incomplete(Failure::Inventory)
    ));
    account_questions_only(trial.events());
}

#[tokio::test]
async fn a_restart_after_the_preflight_is_refused_before_any_source_event() {
    let trial = fixture(vec![sample("a", 1, 10)]);
    let reference = complete(trial.attended_page().await).remove(0).reference;
    trial.events();
    trial.change(|mail| mail.process = 2);

    assert_eq!(
        trial.attended_picker().await.err(),
        Some(Failure::ProcessChanged)
    );
    incomplete(trial.attended_page().await, Failure::ProcessChanged);
    assert!(matches!(
        trial.attended_open(reference).await,
        OpenResult::Incomplete(Failure::ProcessChanged)
    ));
    assert!(trial.events().is_empty());
}
