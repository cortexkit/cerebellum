//! A lasting choice of a website card as a permission for all of the person's
//! computers: what the card carries, and what each way of answering it does. The
//! browser calls go through the real dispatcher.

mod settling;
pub(super) mod stand_in;

use std::collections::BTreeSet;
use std::net::IpAddr;

use cingulate_grant::Decision;

use super::*;
use crate::agent_grants::{GrantSubject, RefusedAddress};
use crate::call_mode_tests::held_reply_tests::held_browser_tests::{fixture_service, Page};
use crate::call_mode_tests::held_reply_tests::{assert_held, decode, exchange, late_key};
use crate::call_mode_tests::{detach, detached};
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
use crate::cingulate_client::features::CingulateFeatures;
use crate::cingulate_client::{wire, Reply};
use crate::fleet_permissions::tests::action;
use crate::fleet_permissions::tests::cards::{
    choice, domain, option, permission, CARD, FONSO, SITE,
};
use crate::fleet_permissions::tests::choice::{
    bytes, enclosed, read, removal_by_row, rows_of, signed_by_the_phone, signed_with,
};
use crate::test_support::HANG_GUARD;
use crate::tests::ScriptedConsent;
use crate::website_access::WebsiteAccessOffer::{Browse, Edit};
use crate::Planes;

const PORTAL: &str = "https://portal.example.com";

const ALWAYS: &str = "allow_origin_always";

const PUBLIC: &str = "allow_all_sites_always";

const HERE_ONLY: &str = ", on this computer only";

/// The route of the Fonso itself, and that of a program whose calls can be suspended.
const HEAD: u16 = 8;

const PROGRAM: u16 = 9;

const PROGRAM_CALL: &str = "program-call";

fn approvals() -> CingulateFeatures {
    CingulateFeatures {
        option_group: true,
        answer_uptime: true,
        card_check_setting: true,
        option_grant: true,
        own_cards: false,
        card_words: false,
        ..Default::default()
    }
}

/// The running module on a desk, with a page that a real address answers for.
struct Module {
    consent: ScriptedConsent,
    planes: Planes,
    page: Arc<Page>,
}

async fn module(desk: &Desk) -> Module {
    module_with(desk, ScriptedConsent::new(), approvals()).await
}

async fn module_with(desk: &Desk, consent: ScriptedConsent, features: CingulateFeatures) -> Module {
    consent.script.report_features(Some(features));
    let config = Planes::short_test_browser_config();
    let grants = Some(Arc::clone(&desk.grants));
    let (planes, page, _) = fixture_service(&consent, config, grants).await;
    *page.peer.lock().unwrap() = Some(IpAddr::from([93, 184, 216, 34]));
    Module {
        consent,
        planes,
        page,
    }
}

fn open_page(url: &str) -> Value {
    json!({"name": "browser_use", "arguments": {
        "action": "navigate", "url": url, "wait": "none", "read_page": true,
        "severity": {"tier": 3, "credential": false, "financial": false},
        "intent": "read the page",
    }})
}

impl Module {
    fn navigations(&self) -> usize {
        self.page.navigations.load(Ordering::SeqCst)
    }

    async fn call(&self, request: Value) -> Value {
        decode(exchange(&self.planes, HEAD, 3, request).await)
    }

    /// Ask ahead of any action, so that nothing waits, and return the filed card.
    async fn card_for(&self, origins: &[&str], tier: u8) -> Value {
        self.card_for_as(CARD, origins, tier).await
    }

    async fn card_for_as(&self, id: &str, origins: &[&str], tier: u8) -> Value {
        detach(&self.consent, id);
        let request = json!({"name": "browser_use", "arguments": {
            "action": "open_grant", "origins": origins, "hazards": [], "severity_tier": tier,
        }});
        let reply = self.call(request).await;
        assert_eq!(reply["outcome"], "consent_pending", "{reply}");
        self.consent.cards().pop().unwrap()
    }

    /// Open the page. The person answers while the call waits, and `answer` makes the
    /// answer from the card.
    async fn open_page(
        &self,
        desk: &Desk,
        url: &str,
        answer: impl AsyncFnOnce(&Value) -> Value,
    ) -> Value {
        let (called, asked) = tokio::sync::oneshot::channel();
        let (send, reply) = tokio::sync::oneshot::channel();
        self.consent
            .raises(CARD)
            .script
            .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
        let answered = async {
            tokio::time::timeout(HANG_GUARD, asked)
                .await
                .expect("the call asks the person")
                .unwrap();
            desk.pass(2);
            send.send(answer(&self.consent.cards().pop().unwrap()).await)
                .unwrap();
        };
        tokio::join!(self.call(open_page(url)), answered).0
    }

    /// Open the page without anybody to ask: a card would fail the script.
    async fn opens_without_a_card(&self, url: &str) {
        let before = (self.navigations(), self.consent.cards().len());
        let reply = self.call(open_page(url)).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        let after = (self.navigations(), self.consent.cards().len());
        assert_eq!(after, (before.0 + 1, before.1));
    }

    /// Open the page. The Fonso asks, and nobody answers while the call waits.
    async fn asks_again(&self, url: &str) {
        let before = (self.navigations(), self.consent.cards().len());
        self.consent.raises("another").unanswered("another");
        let reply = self.call(open_page(url)).await;
        assert_eq!(reply["outcome"], "consent_pending", "{reply}");
        let after = (self.navigations(), self.consent.cards().len());
        assert_eq!(after, (before.0, before.1 + 1));
    }
}

/// Take away what a choice for all computers has more than today's.
fn without_the_offer(card: &Value) -> Value {
    let mut card = card.clone();
    for option in card["options"].as_array_mut().unwrap() {
        let option = option.as_object_mut().unwrap();
        option.remove("grant");
        option.remove("local_label");
    }
    card
}

/// The same card where a lasting choice says that it counts on this computer only.
fn said_to_stay_here(card: &Value) -> Value {
    let mut card = card.clone();
    for option in card["options"].as_array_mut().unwrap() {
        if [ALWAYS, PUBLIC].contains(&option["id"].as_str().unwrap()) {
            let label = option["label"].as_str().unwrap();
            let local = if option["id"] == ALWAYS && !label.contains("sites named below") {
                label
                    .replacen(
                        "Always allow on ",
                        "Always allow, on this computer only: ",
                        1,
                    )
                    .replace(", and on ", ", and ")
            } else {
                format!("{label}{HERE_ONLY}")
            };
            option["label"] = json!(local);
        }
    }
    card
}

async fn alone() -> Desk {
    let desk = Desk::new();
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    desk
}

#[tokio::test]
async fn without_a_group_the_card_is_todays() {
    let desk = alone().await;
    let module = module(&desk).await;
    let mut card = module.card_for(&[SITE], 3).await;
    // Each call has a number of its own.
    card.as_object_mut().unwrap().remove("requester_ref");
    let edit = "Browse, type and change form fields.";
    let limits = "The Fonso needs separate approval for actions the browser recognizes as saving, sending, posting or submitting forms.";
    let ends = "Ends early if Browser and Computer Use restarts.";
    let expected = json!({
        "kind": "consent",
        "title": "Allow browser access",
        "prompt": "Fonso's own browser: allow Edit access on the sites named on this card, or Edit on all public websites?",
        "target": {"kind": "site", "label": "www.example.com"},
        "facts": [
            {"label": "Edit on the sites named on this card", "value": edit},
            {"label": "Edit on all public websites", "value": format!("{edit} {limits}")},
            {"label": "Warning", "value": "A site can save changes when the Fonso clicks or types. These limits apply to the Fonso's actions, not to how the site responds."},
        ],
        "options": [
            {"id": "allow_30m", "label": "Allow on www.example.com for up to 30 minutes, without subdomains", "effect": "grant", "detail": format!("Edit: {edit} {ends}")},
            {"id": ALWAYS, "label": "Always allow on example.com and its subdomains", "effect": "grant", "detail": format!("Edit: {edit} Only over HTTPS on the standard port (443).")},
            {"id": "allow_all_sites_30m", "label": "Allow on all public websites for up to 30 minutes", "effect": "grant", "detail": format!("Edit: {edit} {limits} {ends}"), "group": "danger"},
            {"id": PUBLIC, "label": "Always allow on all public websites", "effect": "grant", "detail": format!("Edit: {edit} {limits}"), "group": "danger"},
            {"id": "deny", "label": "Don't allow", "effect": "decline"},
        ],
        "default": "deny",
        "on_expiry": "deny",
        "urgency": "normal",
        "scope": {"origins": [SITE], "tier": 3},
        "expires_in_ms": 1_800_000,
        "material_damage": true,
        "late_execution": "execute",
        "everyday": true,
    });
    assert_eq!(card.to_string(), expected.to_string());
    assert!(desk.devices.calls_of("callosum.computers_read").is_empty());
}

#[tokio::test]
async fn a_card_offers_each_lasting_choice_for_every_computer() {
    let today = module(&alone().await).await.card_for(&[SITE], 3).await;
    let desk = Desk::ready().await;
    let card = module(&desk).await.card_for(&[SITE], 3).await;

    let plain = |card: &Value| {
        let mut card = without_the_offer(card);
        card.as_object_mut().unwrap().remove("requester_ref");
        card
    };
    assert_eq!(plain(&card), plain(&today));
    for once in ["allow_30m", "allow_all_sites_30m", "deny"] {
        let once = option(&card, once).as_object().unwrap();
        assert!(!once.contains_key("grant") && !once.contains_key("local_label"));
    }
    let key = |key: &str| row_key(FONSO, key);
    for (choice, row) in [(ALWAYS, key(EXAMPLE)), (PUBLIC, key("public"))] {
        let option = option(&card, choice);
        let label = option["label"].as_str().unwrap();
        let local = if choice == ALWAYS {
            label.replacen(
                "Always allow on ",
                "Always allow, on this computer only: ",
                1,
            )
        } else {
            format!("{label}{HERE_ONLY}")
        };
        assert_eq!(option["local_label"], local);
        let grant = &option["grant"];
        let names = json!({"browser": "the Fonso's own browser"});
        assert_eq!(grant["subject_names"], names);
        assert_eq!(grant.as_object().unwrap().len(), 3);
        let (record, payload) = read(grant);
        assert_eq!(rows_of(&payload), [(row, "edit".to_owned())]);
        assert_eq!(payload.rows()[0].actions(), [action("edit")]);
        assert_eq!(payload.computers(), [HERE, ELSEWHERE]);
        assert_eq!(payload.decision(), Decision::Use);
        assert_eq!(payload.expires_at_ms(), None);
        assert!(payload.replaces().is_empty());
        assert_eq!((&*record.fleet_id, &*record.issuer), (FLEET, "cerebellum"));
        assert_eq!(record.deliver_until_ms - record.issued_at_ms, 7 * DAY);
    }
    // One question for the card, and nothing was saved for it.
    let asked = desk.devices.calls_of("callosum.computers_read");
    assert_eq!(asked, [json!({})]);
    assert!(desk.grants.shared_rows().is_empty());
}

/// Every site of the card stands in the record, with the card's level.
#[tokio::test]
async fn several_sites_of_one_choice_are_one_record() {
    let desk = Desk::ready().await;
    let sites = [
        SITE,
        PORTAL,
        "https://example.org",
        "http://plain.example.net",
    ];
    let card = module(&desk).await.card_for(&sites, 4).await;
    let (_, payload) = read(&option(&card, ALWAYS)["grant"]);
    let row = |key: &str| (row_key(FONSO, key), "full".to_owned());
    assert_eq!(
        rows_of(&payload),
        [
            row(EXAMPLE),
            row("domain:example.org"),
            row("site:http://plain.example.net"),
        ]
    );
}

#[tokio::test]
async fn where_a_condition_is_missing_the_choices_stay_here_and_say_so() {
    enum Case {
        NoSignedChoices,
        NoSwitchOfItsOwn,
        NoWatch,
        Paused,
        Unreadable,
        ComputersUnknown,
        ThisComputerNotNamed,
        PrivateSite,
        TooManySites,
        Refused(RefusedAddress),
    }
    let refused_at = |desk: &Desk, address| {
        let holder = GrantHolder::Head {
            agent_id: FONSO.into(),
        };
        let conversation = (&holder, "head-conversation");
        desk.grants
            .address_refusals
            .note(conversation, SITE, address);
    };
    use Case::*;
    for (case, name) in [
        (NoSignedChoices, "Approvals can't have a choice signed"),
        (NoSwitchOfItsOwn, "Approvals has no switch for the check"),
        (NoWatch, "the watch of the key book has ended"),
        (Paused, "a restore paused the records"),
        (Unreadable, "the records can't be read"),
        (ComputersUnknown, "a computer has no id"),
        (ThisComputerNotNamed, "the names are for another computer"),
        (PrivateSite, "one of the sites isn't public"),
        (TooManySites, "more sites than one record holds"),
        (
            Refused(RefusedAddress::Page),
            "the site is at a private address here",
        ),
        (
            Refused(RefusedAddress::EmbeddedPage),
            "the page shows one of the own network",
        ),
        (
            Refused(RefusedAddress::NotKnown),
            "an address of the page isn't known",
        ),
    ] {
        let mut desk = Desk::ready().await;
        let mut features = approvals();
        let mut sites = vec![SITE.to_owned()];
        match case {
            NoSignedChoices => features.option_grant = false,
            NoSwitchOfItsOwn => features.card_check_setting = false,
            NoWatch => {
                desk.devices.go_silent();
                desk.hear().await;
            }
            Paused => {
                std::fs::remove_file(desk.mark()).unwrap();
                desk.restart();
                desk.hear().await;
            }
            Unreadable => {
                std::fs::write(desk.file(), b"{").unwrap();
                desk.restart();
                desk.hear().await;
            }
            ComputersUnknown => {
                let mut computers = desk.devices.computers.lock().unwrap();
                let computers = computers.as_mut().unwrap();
                computers["computers"][0]["machine_id"] = Value::Null;
            }
            ThisComputerNotNamed => {
                let mut computers = desk.devices.computers.lock().unwrap();
                computers.as_mut().unwrap()["self"]["machine_id"] = json!(id(12));
            }
            PrivateSite => sites.push("http://localhost:3000".into()),
            TooManySites => {
                sites = (0..17)
                    .map(|n| format!("http://site{n}.example.com"))
                    .collect();
            }
            Refused(address) => refused_at(&desk, address),
        }
        let sites: Vec<_> = sites.iter().map(String::as_str).collect();
        let consent = ScriptedConsent::new();
        let card = module_with(&desk, consent, features).await;
        let mut card = card.card_for(&sites, 3).await;
        let single = alone().await;
        if let Refused(address) = case {
            refused_at(&single, address);
        }
        let today = module_with(&single, ScriptedConsent::new(), features).await;
        let mut today = today.card_for(&sites, 3).await;
        for card in [&mut card, &mut today] {
            card.as_object_mut().unwrap().remove("requester_ref");
        }
        assert_eq!(
            card.to_string(),
            said_to_stay_here(&today).to_string(),
            "{name}"
        );
    }
}

/// A long list leaves the label of the signed choice and of the local one together.
#[tokio::test]
async fn both_labels_of_a_signed_choice_fit_where_only_one_would() {
    let desk = Desk::ready().await;
    let long = |fill: usize| format!("http://{}.example.com", "a".repeat(fill));
    let sites = [long(60), long(30), long(20)];
    let sites: Vec<_> = sites.iter().map(String::as_str).collect();
    let card = module(&desk).await.card_for(&sites, 3).await;
    let option = option(&card, ALWAYS);
    let label = "Always allow on the sites named below";
    assert_eq!(option["label"], label);
    assert_eq!(option["local_label"], format!("{label}{HERE_ONLY}"));
    let detail = option["detail"].as_str().unwrap();
    assert!(
        detail.contains("\nSites without their subdomains: http://aaa"),
        "{detail}"
    );
}

/// Approvals takes no key that it doesn't know, and it serves the answer in this form.
#[tokio::test]
async fn the_choice_and_its_answer_have_the_recorded_form() {
    let samples = include_str!("../../tests/vectors/option-grant-v1/option.json");
    let samples: Value = serde_json::from_str(samples).unwrap();
    let keys = |value: &Value| -> BTreeSet<String> {
        let keys = value.as_object().unwrap().keys();
        keys.cloned().collect()
    };
    let desk = Desk::ready().await;
    let card = module(&desk).await.card_for(&[SITE], 3).await;
    let recorded = option(&samples["file"]["params"], "always_exact");
    let mut ours = option(&card, ALWAYS).clone();
    ours.as_object_mut().unwrap().remove("detail");
    assert_eq!(keys(&ours), keys(recorded));
    assert_eq!(keys(&ours["grant"]), keys(&recorded["grant"]));
    // The library reads both.
    read(&ours["grant"]);
    read(&recorded["grant"]);

    let served = |name: &str| samples[name]["reply"]["result"].clone();
    let served = [
        served("requester_get"),
        served("requester_await"),
        served("requester_answers")["records"][0].clone(),
    ];
    for served in served {
        let record = wire::Record::parse(served).unwrap();
        let [container] = record.grant_containers().unwrap() else {
            panic!("one permission was signed");
        };
        let ours = enclosed(&signed_by_the_phone(&ours["grant"]));
        assert_eq!(keys(container), keys(&ours));
        let signed: Value = serde_json::from_slice(&bytes(&container["container_b64url"])).unwrap();
        assert_eq!(signed["record"]["id"], container["grant_id"]);
    }
}

#[tokio::test]
async fn a_signed_choice_lets_the_waiting_action_and_later_ones_go_ahead() {
    for choice in [ALWAYS, PUBLIC] {
        let desk = Desk::ready().await;
        let module = module(&desk).await;
        let mut grant_id = Value::Null;
        let reply = module.open_page(&desk, SITE, async |card: &Value| {
            grant_id = json!(read(&option(card, choice)["grant"]).0.id);
            desk.signed(card, choice)
        });
        let reply = reply.await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(module.navigations(), 1);
        module.opens_without_a_card(PORTAL).await;
        desk.pass(2 * THIRTY_MINUTES_MS);
        module.opens_without_a_card(PORTAL).await;
        assert!(desk.local_rows().is_empty());
        let grant_id = grant_id.as_str().unwrap().to_owned();
        assert_eq!(desk.told().await, [(grant_id, "applied".to_owned())]);
    }
}

#[tokio::test]
async fn the_same_choice_without_a_signature_counts_on_this_computer() {
    for containers in [None, Some(json!([]))] {
        let desk = Desk::ready().await;
        let before = desk.shared_file();
        let module = module(&desk).await;
        let answer = async |_: &Value| desk.chosen(ALWAYS, containers.clone());
        let reply = module.open_page(&desk, SITE, answer).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        module.opens_without_a_card(PORTAL).await;
        let [row] = &desk.local_rows()[..] else {
            panic!("one row for the one site");
        };
        assert!(row["expires_at_ms"].is_null(), "{row}");
        assert_eq!(row["card_ref"], CARD);
        assert!(desk.grants.shared_rows().is_empty());
        assert_eq!(desk.shared_file(), before);
    }
}

#[tokio::test]
async fn a_container_that_doesnt_fit_the_choice_allows_nothing_and_leaves_nothing() {
    let other = |agent: &str, key: &str, level: &str| vec![site(agent, key, level)];
    let cases = [
        ("another Fonso", other(CEDAR, EXAMPLE, "edit")),
        ("another site", other(FONSO, "domain:example.org", "edit")),
        ("a lower level", other(FONSO, EXAMPLE, "browse")),
        ("a higher level", other(FONSO, EXAMPLE, "full")),
        ("one site more", {
            let mut rows = other(FONSO, EXAMPLE, "edit");
            rows.push(site(FONSO, "domain:example.org", "edit"));
            rows
        }),
    ];
    type Answer = Box<dyn Fn(&Desk, &Value) -> Value>;
    let mut answers: Vec<(&str, Answer)> = Vec::new();
    for (name, rows) in cases {
        answers.push((
            name,
            Box::new(move |desk, _| {
                let container = permission(rows.clone(), desk.clock_now());
                desk.chosen(ALWAYS, Some(json!([enclosed(&container)])))
            }),
        ));
    }
    answers.push((
        "two of them",
        Box::new(|desk, card| {
            let one = enclosed(&signed_by_the_phone(&option(card, ALWAYS)["grant"]));
            desk.chosen(ALWAYS, Some(json!([one, one])))
        }),
    ));
    answers.push((
        "one behind a choice for 30 minutes",
        Box::new(|desk, card| {
            let one = enclosed(&signed_by_the_phone(&option(card, ALWAYS)["grant"]));
            desk.chosen("allow_30m", Some(json!([one])))
        }),
    ));
    answers.push((
        "the permission of the other lasting choice",
        Box::new(|desk, card| {
            let public = enclosed(&signed_by_the_phone(&option(card, PUBLIC)["grant"]));
            desk.chosen(ALWAYS, Some(json!([public])))
        }),
    ));
    answers.push((
        "another id beside it",
        Box::new(|desk, card| {
            let mut one = enclosed(&signed_by_the_phone(&option(card, ALWAYS)["grant"]));
            one["grant_id"] = json!(id(5));
            desk.chosen(ALWAYS, Some(json!([one])))
        }),
    ));
    answers.push((
        "no container at all in the list",
        Box::new(|desk, _| desk.chosen(ALWAYS, Some(json!(["nothing"])))),
    ));
    answers.push((
        "something else than a list",
        Box::new(|desk, _| desk.chosen(ALWAYS, Some(json!("nothing")))),
    ));
    answers.push((
        "half of a container",
        Box::new(|desk, card| {
            let mut one = enclosed(&signed_by_the_phone(&option(card, ALWAYS)["grant"]));
            let text = one["container_b64url"].as_str().unwrap();
            one["container_b64url"] = json!(text[..text.len() / 2]);
            desk.chosen(ALWAYS, Some(json!([one])))
        }),
    ));
    answers.push((
        "a signature that isn't the phone's",
        Box::new(|desk, card| {
            let grant = &option(card, ALWAYS)["grant"];
            let mut container: Value = serde_json::from_slice(&signed_by_the_phone(grant)).unwrap();
            let forged = signed_with(grant, &SigningKey::from_slice(&[5; 32]).unwrap());
            let forged: Value = serde_json::from_slice(&forged).unwrap();
            container["signature"] = forged["signature"].clone();
            let bytes = cingulate_grant::canonicalize(container.to_string().as_bytes()).unwrap();
            desk.chosen(ALWAYS, Some(json!([enclosed(&bytes)])))
        }),
    ));
    for (name, answer) in answers {
        let desk = Desk::ready().await;
        let before = desk.shared_file();
        let module = module(&desk).await;
        let answer = async |card: &Value| answer(&desk, card);
        let reply = module.open_page(&desk, SITE, answer).await;
        let decision = &reply["detail"]["decision"];
        assert_eq!(decision, "unrecognized_answer", "{name}: {reply}");
        assert_eq!(module.navigations(), 0, "{name}");
        assert!(desk.local_rows().is_empty(), "{name}");
        assert_eq!(desk.shared_file(), before, "{name}");
        module.asks_again(SITE).await;
    }
}

/// What the person allowed for good counts for 30 minutes where the signed permission
/// can't count yet, and for good once it can.
#[tokio::test]
async fn a_permission_that_cant_count_yet_allows_30_minutes() {
    enum Case {
        NoKeys,
        AnotherGroup,
        NotSaved,
        ApprovalsSilent,
    }
    use Case::*;
    for case in [NoKeys, AnotherGroup, NotSaved, ApprovalsSilent] {
        let desk = Desk::ready().await;
        let module = module(&desk).await;
        let mut signed = Vec::new();
        let mut undo: Option<Box<dyn FnOnce()>> = None;
        let answer = async |card: &Value| {
            let grant = &option(card, ALWAYS)["grant"];
            signed = signed_by_the_phone(grant);
            match case {
                NoKeys => desk.devices.go_silent(),
                AnotherGroup => desk
                    .devices
                    .say(|book| book["fleet_id"] = json!("fleet-two")),
                NotSaved => undo = Some(Box::new(block(&desk.file()))),
                ApprovalsSilent => signed = signed_with(grant, &tap_key()),
            }
            desk.hear().await;
            desk.chosen(ALWAYS, Some(json!([enclosed(&signed)])))
        };
        let reply = module.open_page(&desk, SITE, answer).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        module.opens_without_a_card(SITE).await;
        let [row] = &desk.rows_of_this_computer()[..] else {
            panic!("one row for 30 minutes");
        };
        assert_eq!(
            row.expires_at_ms,
            Some(desk.clock_now() + THIRTY_MINUTES_MS)
        );
        assert_eq!(row.subject, GrantSubject::Origin(SITE.into()));
        assert_eq!(row.max_level, Edit.severity().tier);
        assert_eq!(row.card_ref.as_deref(), Some(CARD));
        // As with every such answer, it's in memory only.
        assert!(desk.local_rows().is_empty());
        assert!(desk.grants.shared_rows().is_empty());

        desk.pass(THIRTY_MINUTES_MS + 1);
        module.asks_again(SITE).await;

        if let Some(undo) = undo {
            undo();
        }
        desk.devices.say(|_| {});
        desk.setting.say("tap");
        desk.deliver(&signed).await.unwrap();
        // A computer that was away from its group pauses until it has heard everything.
        desk.caught_up().await;
        module.consent.feed(json!([]));
        module.opens_without_a_card(PORTAL).await;
        assert!(desk.local_rows().is_empty());
        assert!(desk.rows_of_this_computer().is_empty());
    }
}

#[tokio::test]
async fn an_answer_after_the_call_has_ended_counts_from_the_next_call_on() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    let card = module.card_for(&[SITE], 3).await;
    desk.pass(2);
    let answer = desk.signed(&card, ALWAYS);
    module.consent.feed(json!([answer]));
    module.opens_without_a_card(PORTAL).await;
    assert!(desk.local_rows().is_empty());
    let id = read(&option(&card, ALWAYS)["grant"]).0.id;
    assert_eq!(desk.told().await, [(id, "applied".to_owned())]);
    // The same permission comes over Connected Devices, too.
    let saved = desk.shared_file();
    let container = signed_by_the_phone(&option(&card, ALWAYS)["grant"]);
    desk.deliver(&container).await.unwrap();
    assert_eq!(desk.grants.shared_rows().len(), 1);
    assert_ne!(saved, None);
}

#[tokio::test]
async fn an_answer_that_nothing_waits_for_gives_no_30_minutes() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    let card = module.card_for(&[SITE], 3).await;
    desk.pass(2);
    desk.devices.go_silent();
    desk.hear().await;
    module
        .consent
        .feed(json!([desk.signed(&card, ALWAYS)]))
        .raises("another")
        .unanswered("another");
    let reply = module.call(open_page(SITE)).await;
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    assert_eq!(module.navigations(), 0);
    assert!(desk.local_rows().is_empty());
    // The keys are back, and what was taken in counts.
    desk.devices.say(|_| {});
    desk.hear().await;
    module.consent.feed(json!([]));
    module.opens_without_a_card(PORTAL).await;
}

#[tokio::test]
async fn an_answer_read_after_a_restart_counts_only_if_it_was_signed() {
    for signed in [true, false] {
        let mut desk = Desk::ready().await;
        let before = module(&desk).await;
        let card = before.card_for(&[SITE], 3).await;
        desk.pass(2);
        let answer = if signed {
            desk.signed(&card, ALWAYS)
        } else {
            desk.chosen(ALWAYS, None)
        };
        let consent = before.consent;
        drop(before.planes);
        desk.restart();
        desk.hear().await;
        consent
            .script
            .then(wire::CONSENT_GET, Reply::Result(answer.clone()));
        let after = module_with(&desk, consent, approvals()).await;
        after.consent.feed(json!([answer]));
        if signed {
            after.opens_without_a_card(PORTAL).await;
        } else {
            after.asks_again(PORTAL).await;
        }
        assert!(desk.local_rows().is_empty());
        assert_eq!(desk.grants.shared_rows().len(), usize::from(signed));
    }
}

/// A program goes on by itself once the person has answered.
#[tokio::test]
async fn a_programs_suspended_call_goes_on_with_a_signed_choice() {
    enum Case {
        Counts,
        NotYet,
        DoesntFit,
    }
    use Case::*;
    for case in [Counts, NotYet, DoesntFit] {
        let desk = Desk::ready().await;
        let module = module(&desk).await;
        module.consent.raises(CARD);
        let mut request = open_page(SITE);
        request["call_key"] = json!(PROGRAM_CALL);
        let held = decode(exchange(&module.planes, PROGRAM, 3, request).await);
        assert_held(&held, "consent");
        desk.pass(2);
        let card = module.consent.cards().pop().unwrap();
        let answer = match case {
            DoesntFit => {
                let other = permission(vec![site(CEDAR, EXAMPLE, "edit")], desk.clock_now());
                desk.chosen(ALWAYS, Some(json!([enclosed(&other)])))
            }
            _ => desk.signed(&card, ALWAYS),
        };
        if matches!(case, NotYet) {
            desk.devices.go_silent();
            desk.hear().await;
        }
        module.consent.feed(json!([answer]));
        let late = late_key(&module.planes, PROGRAM, PROGRAM_CALL).await;
        let entry = &late["entries"][0];
        if matches!(case, DoesntFit) {
            assert_eq!(entry["detail"]["consent"], "denied", "{late}");
            assert_eq!(module.navigations(), 0);
        } else {
            let result = &entry["result"]["structuredContent"];
            assert_eq!(result["outcome"], "ok", "{late}");
            assert_eq!(module.navigations(), 1);
        }
        assert!(desk.local_rows().is_empty());
        let rows = desk.rows_of_this_computer();
        let ends: Vec<_> = rows.iter().map(|row| row.expires_at_ms.is_some()).collect();
        let expected: &[bool] = if matches!(case, NotYet) { &[true] } else { &[] };
        assert_eq!(ends, expected);
    }
}

/// A shared permission doesn't count at a private address. The next card is for this
/// computer, whose answer does.
#[tokio::test]
async fn a_site_at_a_private_address_here_is_asked_about_for_this_computer() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    *module.page.peer.lock().unwrap() = Some(IpAddr::from([10, 0, 0, 7]));
    let answer = async |card: &Value| desk.signed(card, ALWAYS);
    let reply = module.open_page(&desk, SITE, answer).await;
    let read = &reply["read_page"];
    assert_eq!(read["outcome"], "authorization_denied", "{reply}");
    let card = module.card_for_as("local-card", &[SITE], 3).await;
    let always = option(&card, ALWAYS);
    assert!(always.get("grant").is_none(), "{always}");
    assert!(always["label"]
        .as_str()
        .unwrap()
        .starts_with("Always allow, on this computer only: "));
    desk.pass(2);
    let mut answer = desk.chosen(ALWAYS, None);
    answer["elicitation_id"] = json!("local-card");
    module.consent.feed(json!([answer]));
    let reply = module.call(open_page(SITE)).await;
    assert_eq!(reply["read_page"]["outcome"], "ok", "{reply}");
    assert_eq!(desk.local_rows().len(), 1);
}

/// The card of a call that waits is detached, and the later answer is signed.
#[tokio::test]
async fn an_answer_after_a_call_stopped_waiting_counts_the_same() {
    let desk = Desk::ready().await;
    let module = module(&desk).await;
    module.consent.raises(CARD).script.then(
        wire::CONSENT_AWAIT,
        Reply::Result(json!({"elicitation_id": CARD, "state": "pending"})),
    );
    detached(&module.consent, CARD);
    let reply = module.call(open_page(SITE)).await;
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    desk.pass(2);
    let card = module.consent.cards().pop().unwrap();
    module.consent.feed(json!([desk.signed(&card, ALWAYS)]));
    module.opens_without_a_card(SITE).await;
    assert!(desk.local_rows().is_empty());
}
