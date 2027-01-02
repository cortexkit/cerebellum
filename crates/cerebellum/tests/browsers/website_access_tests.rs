//! Both browser adapters are fakes, but requests, approval answers and input
//! go through the production checks.

use crate::agent_grants::{
    AgentGrant, AgentGrantStoreError, AgentGrantStoreState, AgentGrants, BrowserTarget,
    GrantDemand, GrantHolder, GrantSubject, InMemoryAgentGrantStorage, LegacyGrantSource,
    TestWebsiteClock,
};
use crate::authorization::{HazardClass, Severity};
use crate::browser_standing_grants::{ManualWallClock, WallClock};
use crate::cingulate_client::desk::RaisedCard;
use crate::cingulate_client::double::Reply;
use crate::cingulate_client::features::CingulateFeatures;
use crate::cingulate_client::wire;
use crate::held_browser::{
    assert_held, decode, exchange, fixture_service, late_key, press_key, Page,
};
use crate::person as chrome;
use crate::settings::{approval_settings, config_declaration, config_review, ApprovalSettings};
use crate::tests::ScriptedConsent;
use crate::website_access::WebsiteAccessMode::{ByLevel, FullSite};
use crate::{BrowserTestPlanes, Planes};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use subc_client_rs::config::{
    ConfigLayer, ConfigLayerSnapshot, ConfigReviewRequest, ConfigStatus, ConfigView,
};
use subc_config::{Layer, LayerValue, Schema, ValidationContext};

mod removed;

const ORIGIN: &str = "https://app.example.com:8443";
const PUBLIC: &str = "https://app.example.com";
const SIBLING: &str = "https://shop.example.com";
const OTHER: &str = "https://example.net";
const MACHINE: &str = "test-machine";
const SITE: &str = "allow_30m";
const ALWAYS: &str = "allow_origin_always";
const ALL_PUBLIC: &str = "allow_all_sites_30m";
const DENY: &str = "deny";
const MINUTE: u64 = 60_000;
const START: u64 = 120 * MINUTE;
const TARGETS: [BrowserTarget; 2] = [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser];

struct Time {
    storage: Arc<InMemoryAgentGrantStorage>,
    clock: Arc<ManualWallClock>,
    uptime: Arc<TestWebsiteClock>,
}

impl Time {
    fn new() -> Self {
        Self {
            storage: Arc::new(InMemoryAgentGrantStorage::default()),
            clock: Arc::new(ManualWallClock::at(START)),
            uptime: TestWebsiteClock::new(),
        }
    }

    fn open(&self) -> Arc<AgentGrants> {
        self.open_on(MACHINE)
    }

    fn open_on(&self, machine: &str) -> Arc<AgentGrants> {
        struct NoLegacy;
        impl LegacyGrantSource for NoLegacy {
            fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
                Ok(AgentGrantStoreState::default())
            }
        }
        Arc::new(
            AgentGrants::open(self.storage.clone(), &NoLegacy, Some(machine.into()))
                .with_clock(self.clock.clone())
                .with_fixture_clock(self.uptime.clone()),
        )
    }

    fn advance(&self, ms: u64) {
        self.clock.advance_ms(ms);
        self.uptime.advance_ms(ms);
    }
}

enum Driver {
    Agent {
        planes: Box<Planes>,
        consent: Arc<ScriptedConsent>,
        page: Arc<Page>,
    },
    Chrome {
        fixture: chrome::Fixture,
        tab: String,
        scripted: Option<Arc<ScriptedConsent>>,
    },
}

struct Rig {
    driver: Driver,
    origin: &'static str,
    clock: Arc<ManualWallClock>,
    uptime: Arc<TestWebsiteClock>,
    calls: u64,
}

impl Rig {
    async fn fresh(target: BrowserTarget, origin: &'static str, time: &Time) -> Self {
        Self::open(
            target,
            origin,
            time,
            Arc::new(ScriptedConsent::new()),
            &[],
            false,
        )
        .await
    }

    async fn open(
        target: BrowserTarget,
        origin: &'static str,
        time: &Time,
        consent: Arc<ScriptedConsent>,
        saved_cards: &[RaisedCard],
        scripted_chrome: bool,
    ) -> Self {
        let store = time.open();
        let driver = match target {
            BrowserTarget::AgentProfile => {
                consent.script.report_features(Some(approval_features()));
                let (planes, page, _) =
                    fixture_service(&consent, crate::short_test_browser_config(), Some(store))
                        .await;
                page.set_url(origin);
                Driver::Agent {
                    planes: Box::new(planes),
                    consent,
                    page,
                }
            }
            BrowserTarget::UserBrowser => {
                let opener = scripted_chrome.then(|| {
                    consent.script.report_features(Some(approval_features()));
                    Arc::new(consent.script.clone())
                        as Arc<dyn crate::cingulate_client::route::CingulateOpener>
                });
                let fixture =
                    chrome::Fixture::with_saved_cards(opener, Some(store), true, saved_cards);
                *fixture.site.clock.lock().unwrap() = Some(time.clock.clone());
                *fixture.site.elapsed.lock().unwrap() = Some(time.uptime.clone());
                *fixture.site.features.lock().unwrap() = approval_features();
                {
                    let mut state = fixture.state.lock().unwrap();
                    state.top_level_only = true;
                    state.main_peer = Some("8.8.8.8");
                    state.tabs.get_mut("handed").unwrap().url = origin.into();
                }
                let tab = if saved_cards.is_empty() {
                    fixture.claim(1).await
                } else {
                    String::new()
                };
                Driver::Chrome {
                    fixture,
                    tab,
                    scripted: scripted_chrome.then_some(consent),
                }
            }
        };
        Self {
            driver,
            origin,
            clock: time.clock.clone(),
            uptime: time.uptime.clone(),
            calls: 0,
        }
    }

    fn planes(&self) -> &Planes {
        match &self.driver {
            Driver::Agent { planes, .. } => planes,
            Driver::Chrome { fixture, .. } => &fixture.planes,
        }
    }

    fn answer(&self, id: &str, choice: &str) -> Value {
        json!({"elicitation_id":id,"state":"answered","answered_choice_id":choice,
            "answered_at_ms":self.clock.now_ms(),"answered_uptime_ms":self.uptime.now_ms()})
    }

    fn store(&self) -> &Arc<AgentGrants> {
        self.planes().test_grants()
    }

    fn rows(&self) -> Vec<AgentGrant> {
        self.store().live_rows(None, self.store().now_ms()).unwrap()
    }

    fn holder(&self) -> GrantHolder {
        let (channel, epoch) = match &self.driver {
            Driver::Agent { .. } => (8, 3),
            Driver::Chrome { .. } => (1, 1),
        };
        crate::permission_scope::authorizing_holder(
            &self.planes().test_routes().get(channel, epoch).unwrap(),
        )
        .unwrap()
    }

    fn cards(&self) -> Vec<Value> {
        if let Some(script) = self.script() {
            return script.cards();
        }
        match &self.driver {
            Driver::Chrome { fixture, .. } => fixture.site.cards.lock().unwrap().clone(),
            Driver::Agent { .. } => unreachable!(),
        }
    }

    fn script(&self) -> Option<&ScriptedConsent> {
        match &self.driver {
            Driver::Agent { consent, .. } => Some(consent),
            Driver::Chrome { scripted, .. } => scripted.as_deref(),
        }
    }

    fn inputs(&self) -> usize {
        match &self.driver {
            Driver::Agent { page, .. } => page.inputs(),
            Driver::Chrome { fixture, .. } => fixture.state.lock().unwrap().inputs.len(),
        }
    }

    fn navigations(&self) -> usize {
        match &self.driver {
            Driver::Agent { page, .. } => page.navigations(),
            Driver::Chrome { fixture, .. } => fixture
                .state
                .lock()
                .unwrap()
                .commands
                .iter()
                .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
                .filter(|command| command["method"] == "Page.navigate")
                .count(),
        }
    }

    fn settings(&self, settings: ApprovalSettings) {
        *self.planes().test_approvals().write().unwrap() = settings;
    }

    fn card_id(&self) -> String {
        match &self.driver {
            Driver::Agent { .. } => format!("agent-acceptance-{}", self.cards().len() + 1),
            Driver::Chrome { .. } => format!("el_site_{}", self.cards().len()),
        }
    }

    async fn call(&mut self, arguments: Value, choice: Option<&str>) -> Value {
        self.call_with_settings_change(arguments, choice, None)
            .await
    }

    async fn call_with_settings_change(
        &mut self,
        mut arguments: Value,
        choice: Option<&str>,
        change: Option<ApprovalSettings>,
    ) -> Value {
        self.calls += 1;
        let before = self.cards().len();
        let id = self.card_id();
        let reply = match &self.driver {
            Driver::Agent {
                planes, consent, ..
            } => {
                let key = format!("acceptance-{}", self.calls);
                if choice.is_some() {
                    consent.raises(&id);
                }
                let request = json!({"name":"browser_use","call_key":key,"arguments":arguments});
                let first = decode(exchange(planes, 9, 3, request).await);
                if let Some(choice) = choice {
                    assert_held(&first, "consent");
                    if let Some(settings) = change {
                        self.settings(settings);
                    }
                    self.clock.advance_ms(1);
                    self.uptime.advance_ms(1);
                    consent.feed(json!([self.answer(&id, choice)]));
                    let late = late_key(planes, 9, &key).await;
                    let entry = late["entries"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .find(|entry| entry["call_key"] == key)
                        .unwrap();
                    assert!(
                        entry["result"].is_object(),
                        "missing settled result: {entry}"
                    );
                    press_key::model_body(&entry["result"]).clone()
                } else {
                    press_key::model_body(&first).clone()
                }
            }
            Driver::Chrome {
                fixture,
                tab,
                scripted,
            } => {
                arguments["browser"] = json!("user");
                if arguments["action"] != "open_grant" {
                    arguments["tab"] = json!(tab);
                }
                if let (Some(script), Some(choice)) = (scripted, choice) {
                    self.clock.advance_ms(1);
                    self.uptime.advance_ms(1);
                    script
                        .raises(&id)
                        .script
                        .then(wire::CONSENT_AWAIT, Reply::Result(self.answer(&id, choice)));
                }
                if let Some(settings) = change {
                    fixture.state.lock().unwrap().consent_delay = Duration::from_secs(2);
                    let held = fixture.start(1, arguments, choice.unwrap());
                    chrome::until(|| {
                        fixture
                            .planes
                            .test_consent()
                            .raised(&format!("el_site_{}", before + 1))
                            .is_some()
                    })
                    .await;
                    self.settings(settings);
                    let reply = fixture.finish(held).await;
                    fixture.state.lock().unwrap().consent_delay = Duration::ZERO;
                    reply
                } else {
                    fixture.call(1, arguments, choice.unwrap_or(DENY)).await.0
                }
            }
        };
        assert_eq!(
            self.cards().len() - before,
            usize::from(choice.is_some()),
            "{reply}"
        );
        reply
    }

    fn seed(&self, row: AgentGrant) -> String {
        assert!(row.expires_at_ms.is_none());
        self.store().upsert(row, self.store().now_ms()).unwrap()
    }

    fn row(&self, target: BrowserTarget, subject: GrantSubject, tier: u8) -> AgentGrant {
        AgentGrant {
            id: String::new(),
            holder: self.holder(),
            subject,
            browser_target: Some(target),
            machine_uuid: MACHINE.into(),
            granted_at_ms: self.store().now_ms(),
            expires_at_ms: None,
            card_ref: Some("earlier-approval".into()),
            max_level: tier,
            hazards: vec![],
            team_id: None,
            designated_requirement: None,
        }
    }
}

fn approval_features() -> CingulateFeatures {
    CingulateFeatures {
        option_group: true,
        card_picks: true,
        answer_uptime: true,
        ..Default::default()
    }
}

fn exact(origin: &str) -> GrantSubject {
    GrantSubject::Origin(origin.into())
}

fn navigate(origin: &str, severity: Severity) -> Value {
    json!({"action":"navigate","url":format!("{origin}/next"),"intent":"open the test page",
        "wait":"none","read_page":true,"severity":severity})
}

fn ask(origins: &[&str], tier: u8) -> Value {
    json!({"action":"open_grant","origins":origins,"severity_tier":tier,"hazards":[]})
}

fn assert_ok(reply: &Value) {
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

#[derive(Clone, Copy)]
enum Refusal {
    Denied,
    BusUnavailable,
    PrivatePeer,
}

fn assert_refused(reply: &Value, target: BrowserTarget, refusal: Refusal) {
    let (outcome, reason_path, reason) = match (target, refusal) {
        (BrowserTarget::AgentProfile, Refusal::Denied) => ("denied", "/detail/consent", "denied"),
        (BrowserTarget::UserBrowser, Refusal::Denied) => ("refused", "/reason", "consent_declined"),
        (BrowserTarget::AgentProfile, Refusal::BusUnavailable) => {
            ("consent_unavailable", "/detail/reason", "not_a_carrier")
        }
        (BrowserTarget::UserBrowser, Refusal::BusUnavailable) => {
            ("refused", "/reason", "consent_unavailable")
        }
        (BrowserTarget::UserBrowser, Refusal::PrivatePeer) => {
            ("refused", "/reason", "landing_site_not_authorized")
        }
        (BrowserTarget::AgentProfile, Refusal::PrivatePeer) => {
            unreachable!("the agent browser asks for an exact site instead")
        }
    };
    assert_eq!(reply["outcome"], outcome, "{reply}");
    assert_eq!(
        reply.pointer(reason_path).and_then(Value::as_str),
        Some(reason),
        "{reply}"
    );
    match (target, refusal) {
        (BrowserTarget::AgentProfile, Refusal::Denied) => {
            assert!(
                reply["detail"]["ask_id"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty()),
                "{reply}"
            );
        }
        (BrowserTarget::UserBrowser, Refusal::Denied) => {
            assert_eq!(reply["detail"]["decision"], "deny", "{reply}");
        }
        (BrowserTarget::UserBrowser, Refusal::BusUnavailable) => {
            assert_eq!(reply["detail"]["reason"], "not_a_carrier", "{reply}");
        }
        _ => {}
    }
    if target == BrowserTarget::UserBrowser || reply.get("input_dispatched").is_some() {
        assert_eq!(reply["input_dispatched"], false, "{reply}");
    }
}

fn assert_denied(reply: &Value, target: BrowserTarget) {
    assert_refused(reply, target, Refusal::Denied);
}

fn assert_granted(reply: &Value, target: BrowserTarget) {
    let expected = match target {
        BrowserTarget::AgentProfile => "granted",
        BrowserTarget::UserBrowser => "ok",
    };
    assert_eq!(reply["outcome"], expected, "{reply}");
}

fn snapshot_ref<'a>(reply: &'a Value, name: &str) -> &'a str {
    reply["state_text"]
        .as_str()
        .unwrap()
        .lines()
        .find(|line| line.contains(name))
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or_else(|| panic!("no reference for {name} in {reply}"))
}

fn option<'a>(card: &'a Value, choice: &str) -> &'a Value {
    card["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == choice)
        .unwrap_or_else(|| panic!("{choice} not in {card}"))
}

fn browser_context(target: BrowserTarget) -> &'static str {
    match target {
        BrowserTarget::AgentProfile => "In its own browser.",
        BrowserTarget::UserBrowser => "In your Chrome, signed in as you.",
    }
}

fn assert_site_card(card: &Value, target: BrowserTarget, level: u8, added: bool) {
    let (action, text) = match level {
        2 => ("browse", "It can read pages and use ordinary links and buttons. A click can already save something on some sites."),
        3 => ("type on", "It can read, click and fill in fields. It asks again before it sends a form, as far as the browser can tell. Clicks and typing can already save something on some sites."),
        4 => ("do everything on", "Everything you can do there, including signing in, paying, sending and posting."),
        _ => unreachable!(),
    };
    let context = browser_context(target);
    let text = if added && level == 3 {
        text.replacen(
            "It can read",
            "So far it can only browse there. If you allow it, it can read",
            1,
        )
    } else {
        text.to_owned()
    };
    assert_eq!(
        card["title"],
        format!("Let this Fonso {action} app.example.com:8443?")
    );
    assert_eq!(card["prompt"], format!("{context} {text}"), "{card}");
    assert_eq!(card["facts"], json!([]));
    let timed = option(card, SITE);
    assert_eq!(timed["label"], "Allow for 30 minutes");
    assert!(timed.get("detail").is_none());
    // An exact site on an unusual port does not include subdomains.
    if let Some(always) = card["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["id"] == ALWAYS)
    {
        assert_eq!(always["label"], "Always allow");
        assert!(always.get("detail").is_none());
    }
}

#[derive(Clone, Copy)]
enum Form {
    SignIn,
    Payment,
    Unchecked,
}

impl Form {
    async fn submit(self, rig: &mut Rig) -> Value {
        match &rig.driver {
            Driver::Agent { planes, page, .. } => {
                let url = page.url();
                let attrs: &[&str] = match self {
                    Self::SignIn => &["type", "password"],
                    Self::Payment => &["type", "text", "autocomplete", "cc-number"],
                    Self::Unchecked => &["type", "text"],
                };
                let read = press_key::read_control_at(planes, &url, "input", attrs, None).await;
                press_key::key(&read, snapshot_ref(&read, "button"), "enter", "unused")["arguments"]
                    .clone()
            }
            Driver::Chrome { fixture, tab, .. } => {
                let mut dom = chrome::dom(
                    false,
                    matches!(self, Self::SignIn),
                    matches!(self, Self::Payment),
                    false,
                );
                dom["nodes"][3]["parentId"] = json!(7);
                {
                    let mut state = fixture.state.lock().unwrap();
                    state.dom_override = Some(dom);
                    state.submit_button = true;
                }
                let tab = tab.clone();
                let read = rig.call(json!({"action":"snapshot"}), None).await;
                assert_ok(&read);
                chrome::click_regressions::click(&tab, &read, snapshot_ref(&read, "Go"))
            }
        }
    }
}

async fn assert_form_dispatched(rig: &mut Rig, request: Value, choice: Option<&str>) {
    let before = match &rig.driver {
        Driver::Agent { page, .. } => page.submits(),
        Driver::Chrome { fixture, .. } => fixture.state.lock().unwrap().commands.len(),
    };
    let inputs = rig.inputs();
    let reply = rig.call(request, choice).await;
    assert_ok(&reply);
    match &rig.driver {
        Driver::Agent { page, .. } => {
            assert_eq!(page.submits(), before + 1, "{reply}");
        }
        Driver::Chrome { fixture, .. } => {
            assert_eq!(reply["input_dispatched"], true, "{reply}");
            let state = fixture.state.lock().unwrap();
            assert_eq!(&state.inputs[inputs..], ["Input.dispatchMouseEvent"; 2]);
            let mouse: Vec<_> = state.commands[before..]
                .iter()
                .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
                .filter(|command| command["method"] == "Input.dispatchMouseEvent")
                .map(|command| &command["params"])
                .collect();
            let [press, release] = mouse.as_slice() else {
                panic!("expected one press and release: {mouse:?}");
            };
            assert_eq!(press["type"], "mousePressed");
            assert_eq!(release["type"], "mouseReleased");
            assert_eq!(
                press["clickTarget"]["backendNodeId"], 3,
                "press must target Go"
            );
            for event in [press, release] {
                assert_eq!(event["button"], "left");
                assert_eq!(event["clickCount"], 1);
            }
            for coordinate in ["x", "y"] {
                assert!(press[coordinate].is_number(), "{press}");
                assert_eq!(release[coordinate], press[coordinate]);
            }
        }
    }
}

#[tokio::test]
async fn full_site_first_read_covers_later_forms_and_lasting_changes_until_the_original_expiry() {
    for target in TARGETS {
        for form in [Form::SignIn, Form::Payment, Form::Unchecked] {
            let time = Time::new();
            let mut rig = Rig::fresh(target, ORIGIN, &time).await;
            rig.settings(ApprovalSettings {
                website_access: FullSite,
                ..Default::default()
            });
            let read = navigate(ORIGIN, Severity::new(1, false, false));
            assert_ok(&rig.call(read.clone(), Some(SITE)).await);
            assert_site_card(&rig.cards()[0], target, 4, false);
            let [row] = rig.rows().try_into().unwrap();
            assert_eq!(row.subject, exact(ORIGIN));
            assert_eq!(row.browser_target, Some(target));
            assert_eq!(row.max_level, 4);
            assert_eq!(row.hazards, HazardClass::ALL);
            assert_eq!(row.granted_at_ms, START + 1);
            assert_eq!(row.expires_at_ms, Some(START + 1 + 30 * MINUTE));

            time.advance(2 * MINUTE);
            let submit = form.submit(&mut rig).await;
            assert_form_dispatched(&mut rig, submit, None).await;
            let navigations = rig.navigations();
            assert_ok(
                &rig.call(navigate(ORIGIN, Severity::new(4, false, false)), None)
                    .await,
            );
            assert_eq!(rig.navigations(), navigations + 1);
            assert_eq!(rig.cards().len(), 1);
            assert_eq!(rig.rows(), [row]);

            time.advance(28 * MINUTE);
            let navigations = rig.navigations();
            assert_denied(&rig.call(read, Some(DENY)).await, target);
            assert_eq!(rig.navigations(), navigations);
            assert!(rig.rows().is_empty());
        }
    }
}

async fn edit_input(rig: &mut Rig) -> Value {
    match &rig.driver {
        Driver::Agent { planes, page, .. } => {
            let url = page.url();
            let read = press_key::read_control_at(planes, &url, "textarea", &[], None).await;
            press_key::key(&read, snapshot_ref(&read, "textbox"), "backspace", "unused")
                ["arguments"]
                .clone()
        }
        Driver::Chrome { .. } => {
            let read = rig.call(json!({"action":"snapshot"}), None).await;
            assert_ok(&read);
            json!({"action":"type","ref":snapshot_ref(&read,"Message"),"snapshot_id":read["snapshot_id"],"text":"synthetic text"})
        }
    }
}

#[tokio::test]
async fn by_level_dispatch_steps_through_browse_edit_full_or_skips_edit_when_needed() {
    for target in TARGETS {
        for edit_first in [true, false] {
            let time = Time::new();
            let mut rig = Rig::fresh(target, ORIGIN, &time).await;
            assert_ok(
                &rig.call(navigate(ORIGIN, Severity::new(1, false, false)), Some(SITE))
                    .await,
            );
            assert_site_card(&rig.cards()[0], target, 2, false);
            let browse = rig.rows().pop().unwrap();
            assert_eq!(browse.max_level, 2);
            assert!(browse.hazards.is_empty());
            let mut tab = edit_input(&mut rig).await;
            tab["action"] = json!("press_key");
            tab["key"] = json!("tab");
            tab.as_object_mut().unwrap().remove("text");
            assert_ok(&rig.call(tab, None).await);
            if edit_first {
                let edit = edit_input(&mut rig).await;
                let before = rig.inputs();
                assert_denied(&rig.call(edit.clone(), Some(DENY)).await, target);
                assert_eq!(rig.inputs(), before);
                assert_ok(&rig.call(edit, Some(SITE)).await);
                assert!(rig.inputs() > before);
                assert_site_card(&rig.cards()[2], target, 3, true);
                let [row] = rig.rows().try_into().unwrap();
                assert_eq!(
                    (row.id, row.max_level, row.hazards),
                    (browse.id.clone(), 3, vec![])
                );
            }
            let submit = Form::SignIn.submit(&mut rig).await;
            assert_form_dispatched(&mut rig, submit, Some(SITE)).await;
            let count = rig.cards().len();
            assert_eq!(count, if edit_first { 4 } else { 2 });
            assert_site_card(&rig.cards()[count - 1], target, 4, true);
            let [row] = rig.rows().try_into().unwrap();
            assert_eq!(
                (row.id, row.max_level, row.hazards),
                (browse.id, 4, HazardClass::ALL.to_vec())
            );
            let submit = Form::Payment.submit(&mut rig).await;
            assert_form_dispatched(&mut rig, submit, None).await;
            assert_eq!(rig.cards().len(), count);
        }
    }
}

#[tokio::test]
async fn exact_grant_scope_and_liveness_are_checked_before_navigation() {
    for target in TARGETS {
        for case in [
            "holder", "worker", "browser", "machine", "host", "port", "expired", "revoked",
            "matching",
        ] {
            let time = Time::new();
            let mut rig = Rig::fresh(target, ORIGIN, &time).await;
            let mut row = rig.row(target, exact(ORIGIN), 3);
            match case {
                "holder" => {
                    row.holder = GrantHolder::Head {
                        agent_id: "different-project".into(),
                    }
                }
                "worker" => {
                    row.holder = GrantHolder::Worker {
                        agent_id: rig.holder().agent_id().into(),
                        scope_ref: "different-worker".into(),
                    };
                }
                "browser" => {
                    row.browser_target = TARGETS.into_iter().find(|other| *other != target)
                }
                "machine" => row.machine_uuid = "different-machine".into(),
                "host" => row.subject = exact("https://other.example.com:8443"),
                "port" => row.subject = exact("https://app.example.com:4433"),
                _ => {}
            }
            let id = if case == "machine" {
                let consent = Arc::new(ScriptedConsent::new());
                drop(rig);
                let id = time
                    .open_on(&row.machine_uuid)
                    .upsert(row.clone(), START)
                    .unwrap();
                rig = Rig::open(target, ORIGIN, &time, consent, &[], false).await;
                id
            } else if matches!(case, "worker" | "expired") {
                let approved = crate::isolated_grants_tests::approve_site(
                    rig.store(),
                    &row.holder,
                    target,
                    ORIGIN,
                    3,
                )
                .await;
                assert_eq!(approved.expires_at_ms, Some(START + 30 * MINUTE));
                // Run the same last minute of a real 30-minute answer.
                time.uptime.advance_ms(29 * MINUTE);
                assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&approved));
                approved.id
            } else {
                rig.seed(row)
            };
            if case == "expired" {
                time.advance(MINUTE);
                assert!(rig.rows().is_empty());
            } else if case == "revoked" {
                assert!(rig.store().revoke(&id, START).unwrap());
            }
            let allowed = case == "matching";
            let reply = rig
                .call(
                    navigate(ORIGIN, Severity::new(3, false, false)),
                    (!allowed).then_some(DENY),
                )
                .await;
            if allowed {
                assert_ok(&reply);
            } else {
                assert_denied(&reply, target);
            }
            assert_eq!(rig.navigations(), usize::from(allowed), "{target:?} {case}");
            assert_eq!(rig.inputs(), 0);
        }
    }
}

#[tokio::test]
async fn either_flag_alone_needs_full_at_preflight_and_again_at_commit() {
    for target in TARGETS {
        for (credential, financial) in [(true, false), (false, true)] {
            let time = Time::new();
            let mut rig = Rig::fresh(target, ORIGIN, &time).await;
            let demand = Severity::new(4, credential, financial);
            let mut legacy = rig.row(target, exact(ORIGIN), 4);
            // The row has the right tier and the other flag, but not the one requested.
            legacy.hazards = vec![if credential {
                HazardClass::FinancialFormSubmit
            } else {
                HazardClass::CredentialFormSubmit
            }];
            let request = navigate(ORIGIN, demand);
            let id = rig.seed(legacy.clone());
            let denied = rig.call(request.clone(), Some(DENY)).await;
            assert_denied(&denied, target);
            assert_eq!(rig.navigations(), 0);
            assert_eq!(rig.rows()[0].id, id);
            assert_ok(&rig.call(request.clone(), Some(ALWAYS)).await);
            assert_ok(&rig.call(request.clone(), None).await);
            assert_eq!(rig.navigations(), 2);
            assert_eq!(rig.cards().len(), 2);

            let store = rig.store().clone();
            let holder = rig.holder();
            let selected = store
                .authorize_filtered(
                    &holder,
                    GrantDemand::Browser {
                        target,
                        origin: ORIGIN.into(),
                        severity: demand,
                        hazards: Default::default(),
                    },
                    |_| true,
                )
                .unwrap();
            assert!(selected.is_live());
            time.advance(1);
            legacy.granted_at_ms = time.clock.now_ms();
            assert_eq!(rig.seed(legacy), id);
            assert_eq!(rig.rows()[0].max_level, 4);
            assert!(
                !selected.is_live(),
                "the dispatch witness must check the requested flag again"
            );
            assert_denied(&rig.call(request, Some(DENY)).await, target);
            assert_eq!(rig.navigations(), 2);
        }
    }
}

#[tokio::test]
async fn pending_card_keeps_the_level_scope_and_duration_shown_before_the_live_change() {
    for target in TARGETS {
        for (before, after, level) in [(ByLevel, FullSite, 2), (FullSite, ByLevel, 4)] {
            let time = Time::new();
            let mut rig = Rig::fresh(target, ORIGIN, &time).await;
            rig.settings(ApprovalSettings {
                website_access: before,
                ..Default::default()
            });
            let read = navigate(ORIGIN, Severity::new(1, false, false));
            assert_ok(
                &rig.call_with_settings_change(
                    read.clone(),
                    Some(SITE),
                    Some(ApprovalSettings {
                        website_access: after,
                        browser_all_sites: true,
                        user_browser_all_sites: true,
                        ..Default::default()
                    }),
                )
                .await,
            );
            assert_site_card(&rig.cards()[0], target, level, false);
            let [row] = rig.rows().try_into().unwrap();
            assert_eq!(row.subject, exact(ORIGIN));
            assert_eq!(row.max_level, level);
            assert_eq!(row.expires_at_ms, Some(row.granted_at_ms + 30 * MINUTE));
            let edit = edit_input(&mut rig).await;
            let inputs = rig.inputs();
            let full = level == 4;
            let edited = rig.call(edit, (!full).then_some(DENY)).await;
            if full {
                assert_ok(&edited);
            } else {
                assert_denied(&edited, target);
            }
            assert_eq!(rig.inputs() > inputs, full);
            let navigations = rig.navigations();
            assert_denied(
                &rig.call(
                    navigate(SIBLING, Severity::new(3, false, false)),
                    Some(DENY),
                )
                .await,
                target,
            );
            assert_eq!(rig.navigations(), navigations);
            assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&row));
            time.advance(row.expires_at_ms.unwrap() - time.clock.now_ms());
            assert_denied(&rig.call(read, Some(DENY)).await, target);
            assert!(rig.rows().is_empty());
        }
    }
}

async fn raise_unanswered(rig: &Rig, id: &str) {
    let consent = rig.script().unwrap();
    match &rig.driver {
        Driver::Agent { planes, .. } => {
            consent.raises(id);
            let wire =
                json!({"name":"browser_use","call_key":id,"arguments":ask(&[rig.origin], 3)});
            assert_held(&decode(exchange(planes, 9, 3, wire).await), "consent");
        }
        Driver::Chrome { fixture, tab, .. } => {
            consent.raises(id).unanswered(id);
            let reply = fixture
                .call(
                    1,
                    json!({"browser":"user","action":"snapshot","tab":tab}),
                    DENY,
                )
                .await
                .0;
            assert_eq!(reply["outcome"], "consent_pending", "{reply}");
            assert_eq!(reply["ask_id"], id);
        }
    }
    assert!(rig.planes().test_consent().raised(id).is_some());
    assert_eq!(rig.inputs(), 0);
    assert_eq!(rig.navigations(), 0);
}

async fn deliver(rig: &Rig, record: Value, restarted: bool) {
    let script = rig.script().unwrap();
    if restarted && matches!(&rig.driver, Driver::Agent { .. }) {
        script
            .script
            .then(wire::CONSENT_GET, Reply::Result(record.clone()));
    }
    script.feed(json!([record]));
    let (channel, epoch) = match &rig.driver {
        Driver::Agent { .. } => (8, 3),
        Driver::Chrome { .. } => (1, 1),
    };
    crate::computer_grants_wire_tests::drain_call(rig.planes(), channel, epoch).await;
}

#[tokio::test]
async fn answer_delivered_at_minute_29_in_the_same_service_has_only_one_minute_left() {
    for target in TARGETS {
        let time = Time::new();
        let mut rig = Rig::open(
            target,
            ORIGIN,
            &time,
            Arc::new(ScriptedConsent::new()),
            &[],
            true,
        )
        .await;
        rig.settings(ApprovalSettings {
            website_access: FullSite,
            ..Default::default()
        });
        raise_unanswered(&rig, "minute-29").await;
        assert!(rig.rows().is_empty());
        let answered_at = START + 1;
        time.advance(1);
        let record = rig.answer("minute-29", SITE);
        time.advance(29 * MINUTE);
        deliver(&rig, record, false).await;
        let [row] = rig.rows().try_into().unwrap();
        assert_eq!(row.granted_at_ms, answered_at + 29 * MINUTE);
        assert_eq!(row.expires_at_ms, Some(answered_at + 30 * MINUTE));
        let edit = edit_input(&mut rig).await;
        assert_ok(&rig.call(edit, None).await);
        assert!(rig.inputs() > 0);
        time.advance(MINUTE - 1);
        assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&row));
        time.advance(1);
        assert!(rig.rows().is_empty());
        assert_denied(
            &rig.call(navigate(ORIGIN, Severity::new(3, false, false)), Some(DENY))
                .await,
            target,
        );
        assert_eq!(rig.navigations(), 0);
    }
}

#[tokio::test]
async fn service_restart_cannot_recover_temporary_answers_even_at_minute_one() {
    for target in TARGETS {
        let time = Time::new();
        let consent = Arc::new(ScriptedConsent::new());
        let old = Rig::open(target, ORIGIN, &time, consent.clone(), &[], true).await;
        let mut always = old.row(target, exact(OTHER), 3);
        always.card_ref = Some("earlier-always-answer".into());
        let always_id = old.seed(always);
        let timed = crate::isolated_grants_tests::approve_site(
            old.store(),
            &old.holder(),
            target,
            SIBLING,
            3,
        )
        .await;
        assert_eq!(timed.expires_at_ms, Some(START + 30 * MINUTE));
        let timed_id = timed.id;
        assert!(old.rows().iter().any(|row| row.id == timed_id));
        raise_unanswered(&old, "before-restart").await;
        time.advance(1);
        let record = old.answer("before-restart", SITE);
        let saved = match &old.driver {
            Driver::Chrome { fixture, .. } => chrome::website_reader::saved_registry(fixture),
            Driver::Agent { .. } => vec![],
        };
        drop(old);

        time.advance(MINUTE);
        let mut fresh = Rig::open(target, ORIGIN, &time, consent, &saved, true).await;
        assert!(fresh
            .planes()
            .test_consent()
            .raised("before-restart")
            .is_some());
        deliver(&fresh, record, true).await;
        if let Driver::Chrome { fixture, tab, .. } = &mut fresh.driver {
            *tab = fixture.claim(1).await;
        }
        let [survivor] = fresh.rows().try_into().unwrap();
        assert_eq!(survivor.id, always_id);
        assert!(survivor.expires_at_ms.is_none());
        let read = navigate(ORIGIN, Severity::new(3, false, false));
        assert_denied(&fresh.call(read.clone(), Some(DENY)).await, target);
        assert_eq!(fresh.inputs(), 0);
        assert_eq!(fresh.navigations(), 0);
        assert_ok(
            &fresh
                .call(navigate(OTHER, Severity::new(3, false, false)), None)
                .await,
        );
        assert_ok(&fresh.call(read, Some(SITE)).await);
        assert_eq!(fresh.navigations(), 2);
    }
}

#[tokio::test]
async fn timed_answer_uses_the_record_even_when_the_route_did_not_advertise_uptime() {
    let time = Time::new();
    let mut rig = Rig::fresh(BrowserTarget::UserBrowser, ORIGIN, &time).await;
    let Driver::Chrome { fixture, .. } = &rig.driver else {
        unreachable!()
    };
    // The reply still carries a clock reading.
    fixture.site.features.lock().unwrap().answer_uptime = false;

    let reply = rig
        .call(navigate(ORIGIN, Severity::new(1, false, false)), Some(SITE))
        .await;
    assert_ok(&reply);
    assert_eq!(rig.rows().len(), 1);
    assert_eq!(rig.navigations(), 1);
}

#[tokio::test]
async fn chrome_only_reconnect_does_not_end_the_service_lease() {
    let time = Time::new();
    let target = BrowserTarget::UserBrowser;
    let mut rig = Rig::fresh(target, ORIGIN, &time).await;
    assert_ok(
        &rig.call(navigate(ORIGIN, Severity::new(1, false, false)), Some(SITE))
            .await,
    );
    let [row] = rig.rows().try_into().unwrap();
    let holder = rig.holder();
    let expiry = row
        .expires_at_ms
        .expect("the site choice must be temporary");
    assert_eq!(expiry, row.granted_at_ms + 30 * MINUTE);
    assert_eq!(row.holder, holder);
    assert_eq!(row.browser_target, Some(target));
    assert_eq!(row.subject, exact(ORIGIN));
    let store = rig.store().clone();
    let authorize = || {
        store.authorize(
            &holder,
            GrantDemand::Browser {
                target,
                origin: ORIGIN.into(),
                severity: Severity::new(1, false, false),
                hazards: Default::default(),
            },
        )
    };
    let before = authorize().expect("site must be authorized before the reconnect");
    assert_eq!(before.row(), &row);
    assert!(before.is_live());
    let Driver::Chrome { fixture, .. } = &rig.driver else {
        unreachable!()
    };
    let bridge = &fixture.planes.user_browser;
    time.advance(MINUTE);
    bridge.disconnect_for_policy_test(fixture.epoch);
    let (new_epoch, _commands) = bridge.connect_for_policy_test();
    assert_ne!(new_epoch, fixture.epoch);
    assert!(Arc::ptr_eq(rig.store(), &store));
    assert_eq!(rig.rows().as_slice(), std::slice::from_ref(&row));
    let after = authorize().expect("site must remain authorized after the reconnect");
    assert_eq!(after.row(), &row);
    assert!(after.is_live());
    time.advance(expiry - time.clock.now_ms());
    assert!(authorize().is_none());
    assert!(!after.is_live());
    assert!(rig.rows().is_empty());
}

#[tokio::test]
async fn signed_out_public_browsing_does_not_depend_on_a_named_grant() {
    let time = Time::new();
    let mut rig = Rig::fresh(BrowserTarget::AgentProfile, PUBLIC, &time).await;
    assert_ok(&rig.call(json!({"action":"snapshot"}), None).await);
    let mut tab = edit_input(&mut rig).await;
    tab["key"] = json!("tab");
    assert_ok(&rig.call(tab.clone(), None).await);
    assert_eq!(rig.inputs(), 1);
    assert!(rig.rows().is_empty());

    let holder = rig.holder();
    let facts = rig.planes().test_routes().get(8, 3).unwrap();
    let profile = crate::browser_signed_in::SignedInDomains::profile_name(&facts.identity);
    let signed_in = rig.planes().test_signed_in();
    signed_in
        .initialize_profile(
            holder.agent_id(),
            &profile,
            "synthetic signed-in profile",
            true,
        )
        .unwrap();
    signed_in
        .record(holder.agent_id(), &profile, PUBLIC)
        .unwrap();
    assert_ok(&rig.call(tab, None).await);
    let edit = edit_input(&mut rig).await;
    assert_denied(
        &rig.call(edit, Some(DENY)).await,
        BrowserTarget::AgentProfile,
    );
    assert_eq!(rig.inputs(), 2);
    assert!(rig.rows().is_empty());
}

#[tokio::test]
async fn private_connected_peer_never_uses_public_coverage() {
    for target in TARGETS {
        let time = Time::new();
        let mut rig = Rig::fresh(target, PUBLIC, &time).await;
        match &rig.driver {
            Driver::Agent { page, .. } => page.set_peer(Some("10.0.0.4".parse().unwrap())),
            Driver::Chrome { fixture, .. } => {
                chrome::website_reader::require_connected_peers(fixture);
                fixture.state.lock().unwrap().main_peer = Some("10.0.0.4");
            }
        }
        let snapshot = json!({"action":"snapshot"});
        assert_denied(&rig.call(snapshot.clone(), Some(DENY)).await, target);
        let all_sites = rig.seed(rig.row(target, GrantSubject::AllSites, 3));
        // The Chrome adapter directs the caller to an explicit site request when an
        // all-public row would cover the name but not the connected peer.
        if target == BrowserTarget::AgentProfile {
            assert_denied(&rig.call(snapshot.clone(), Some(DENY)).await, target);
            assert!(rig
                .store()
                .revoke(&all_sites, rig.store().now_ms())
                .unwrap());
        } else {
            assert_refused(
                &rig.call(snapshot.clone(), None).await,
                target,
                Refusal::PrivatePeer,
            );
        }
        assert_granted(&rig.call(ask(&[PUBLIC], 2), Some(SITE)).await, target);
        assert_ok(&rig.call(snapshot, None).await);
        assert_eq!(rig.inputs(), 0);
        assert_eq!(rig.navigations(), 0);
    }
}

#[tokio::test]
async fn unreachable_consent_bus_and_a_denial_never_dispatch() {
    for target in TARGETS {
        let time = Time::new();
        let consent = Arc::new(ScriptedConsent::new());
        let mut rig = Rig::open(target, ORIGIN, &time, consent.clone(), &[], true).await;
        *consent.script.refuse_open.lock().unwrap() = Some("scope_not_carrier");
        let navigate = navigate(ORIGIN, Severity::new(3, false, false));
        assert_refused(
            &rig.call(navigate.clone(), None).await,
            target,
            Refusal::BusUnavailable,
        );
        assert!(consent.script.opens() > 0);
        assert!(rig.rows().is_empty());
        *consent.script.refuse_open.lock().unwrap() = None;
        assert_denied(&rig.call(navigate, Some(DENY)).await, target);
        assert!(rig.rows().is_empty());
        assert_eq!(rig.navigations(), 0);
        assert_eq!(rig.inputs(), 0);
    }
}

#[tokio::test]
async fn chat_sites_need_named_edit_access_in_both_browsers() {
    use crate::authorization::{COMPOSE, MUTATE_REVERSIBLE, OBSERVE};
    const CHAT: &str = "https://workspace.slack.com";
    const DISCLOSURE: &str =
        "It can write to anybody there in your name, also to your other Fonsos.";
    for target in TARGETS {
        let time = Time::new();
        let mut rig = Rig::fresh(target, CHAT, &time).await;
        rig.settings(ApprovalSettings {
            website_access: FullSite,
            browser_all_sites: true,
            user_browser_all_sites: true,
            ..Default::default()
        });
        let all_sites = rig.row(target, GrantSubject::AllSites, MUTATE_REVERSIBLE);
        rig.seed(all_sites.clone());
        let demand = |tier| GrantDemand::Browser {
            target,
            origin: CHAT.into(),
            severity: Severity::new(tier, false, false),
            hazards: Default::default(),
        };
        assert!(demand(OBSERVE).covers(&all_sites));
        assert!(!demand(COMPOSE).covers(&all_sites));
        assert!(!demand(MUTATE_REVERSIBLE).covers(&all_sites));
        assert_ok(&rig.call(json!({"action":"snapshot"}), None).await);
        assert!(rig.cards().is_empty());
        if target == BrowserTarget::AgentProfile {
            let facts = rig.planes().test_routes().get(8, 3).unwrap();
            let profile = crate::browser_signed_in::SignedInDomains::profile_name(&facts.identity);
            let signed_in = rig.planes().test_signed_in();
            let holder = rig.holder();
            signed_in
                .initialize_profile(
                    holder.agent_id(),
                    &profile,
                    "synthetic signed-in profile",
                    true,
                )
                .unwrap();
            signed_in.record(holder.agent_id(), &profile, CHAT).unwrap();
            // Clicking stays free in the Fonso's own browser, independently of the row.
            let mut tab = edit_input(&mut rig).await;
            tab["key"] = json!("tab");
            assert_ok(&rig.call(tab, None).await);
            assert!(rig.cards().is_empty());
        }
        let edit = edit_input(&mut rig).await;
        assert_ok(&rig.call(edit, Some(ALWAYS)).await);
        let cards = rig.cards();
        let [card] = cards.as_slice() else {
            panic!("expected one chat site card, got {cards:?}")
        };
        let ids: Vec<_> = card["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, [SITE, ALWAYS, DENY]);
        let prompt = card["prompt"].as_str().unwrap();
        if target == BrowserTarget::UserBrowser {
            assert!(prompt.ends_with(DISCLOSURE), "{prompt}");
        } else {
            assert!(!prompt.contains(DISCLOSURE), "{prompt}");
        }
        let edit = edit_input(&mut rig).await;
        assert_ok(&rig.call(edit, None).await);
        assert_eq!(rig.cards().len(), 1);
    }
}

#[tokio::test]
async fn all_public_and_always_answers_grant_only_the_disclosed_scope() {
    for target in TARGETS {
        let time = Time::new();
        let mut rig = Rig::fresh(target, PUBLIC, &time).await;
        rig.settings(ApprovalSettings {
            website_access: FullSite,
            browser_all_sites: true,
            user_browser_all_sites: true,
            ..Default::default()
        });
        if target == BrowserTarget::AgentProfile {
            assert_granted(&rig.call(ask(&[PUBLIC], 2), Some(ALL_PUBLIC)).await, target);
        } else {
            assert_ok(
                &rig.call(json!({"action":"snapshot"}), Some(ALL_PUBLIC))
                    .await,
            );
        }
        let card = &rig.cards()[0];
        assert_eq!(
            card["title"],
            "Let this Fonso do everything on app.example.com?"
        );
        assert_eq!(
            card["prompt"],
            format!("{} Everything you can do there, including signing in, paying, sending and posting.", browser_context(target))
        );
        assert_eq!(
            option(card, ALL_PUBLIC)["label"],
            "Allow on all public websites for 30 minutes"
        );
        assert_eq!(
            option(card, ALL_PUBLIC)["detail"],
            "There it can type, but not send. In Slack, Discord and Telegram, it still asks you before it types."
        );
        assert_eq!(option(card, ALL_PUBLIC)["group"], "danger");
        assert_eq!(option(card, SITE)["label"], "Allow for 30 minutes");
        assert!(option(card, SITE).get("detail").is_none());
        assert_eq!(option(card, ALWAYS)["label"], "Always allow");
        assert_eq!(
            option(card, ALWAYS)["detail"],
            "Also on example.com and its subdomains."
        );
        assert_eq!(card["facts"], json!([]));
        let [public] = rig.rows().try_into().unwrap();
        assert_eq!(public.subject, GrantSubject::AllSites);
        assert_eq!(public.max_level, 3);
        assert!(public.hazards.is_empty());
        for form in [Form::SignIn, Form::Payment, Form::Unchecked] {
            let submit = form.submit(&mut rig).await;
            assert_denied(&rig.call(submit, Some(DENY)).await, target);
            assert_eq!(rig.inputs(), 0);
            let cards = rig.cards();
            let last = cards.last().unwrap();
            assert!(
                !last["options"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|option| option["id"] == ALL_PUBLIC),
                "{last}"
            );
            // A card that offers only Full site access has no Browse or
            // Edit choice, so it carries no warning about how sites respond.
            assert!(
                !last["prompt"].as_str().unwrap().contains("already save"),
                "{last}"
            );
        }
        for needed in [
            Severity::new(4, false, false),
            Severity::new(3, true, false),
            Severity::new(3, false, true),
        ] {
            let before = rig.navigations();
            assert_denied(
                &rig.call(navigate(SIBLING, needed), Some(DENY)).await,
                target,
            );
            assert_eq!(rig.navigations(), before);
        }
        let full = Severity::new(4, true, true);
        assert_ok(&rig.call(navigate(PUBLIC, full), Some(ALWAYS)).await);
        assert!(rig.rows().iter().any(|row| row.subject
            == GrantSubject::Domain("example.com".into())
            && row.hazards == HazardClass::ALL
            && row.expires_at_ms.is_none()));
        assert_ok(&rig.call(navigate(SIBLING, full), None).await);
        assert_denied(&rig.call(navigate(OTHER, full), Some(DENY)).await, target);
        assert_eq!(rig.inputs(), 0);
    }
}

fn settings_view(schema: &Schema, value: Option<&Value>) -> ConfigView {
    let layers: Vec<_> = value
        .into_iter()
        .map(|value| LayerValue::new(Layer::User, json!({"approvals":{"website_access":value}})))
        .collect();
    let tuple = schema
        .review_tuple(&layers, &ValidationContext::new("cerebellum", None))
        .unwrap();
    ConfigView::new(
        1,
        tuple.effective,
        tuple.sources,
        vec![],
        ConfigStatus::Active,
    )
}

#[tokio::test]
async fn four_preset_choices_and_the_unset_default_reach_both_approval_paths() {
    const PATH: &str = "/fixtures/cerebellum.jsonc";
    const SETTING: &str = "/approvals/website_access";
    let declaration = config_declaration(std::path::Path::new(PATH)).unwrap();
    let schema = Schema::new(declaration.schema).unwrap();
    let presets = &schema.normalized()["properties"]["approvals"]["properties"]["website_access"]
        ["x-ck-safety"];
    for (preset, expected) in [
        ("open", 4),
        ("balanced", 4),
        ("careful", 2),
        ("locked", 2),
        ("unset", 4),
    ] {
        let view = settings_view(
            &schema,
            (preset != "unset").then(|| &presets[preset]["value"]),
        );
        let settings = approval_settings(&view).unwrap();
        for target in TARGETS {
            let time = Time::new();
            let mut rig = Rig::fresh(target, ORIGIN, &time).await;
            rig.settings(settings);
            let read = navigate(ORIGIN, Severity::new(1, false, false));
            assert_denied(&rig.call(read.clone(), Some(DENY)).await, target);
            assert!(rig.rows().is_empty(), "{preset} must not grant on its own");
            if expected == 4 {
                let mut invalid = view.clone();
                invalid.effective["approvals"]["website_access"] = json!("unsupported");
                let review = config_review(
                    "cerebellum",
                    ConfigReviewRequest::new(
                        1,
                        vec![ConfigLayerSnapshot::file(
                            "cerebellum",
                            ConfigLayer::User,
                            PATH,
                            Some(br#"{"approvals":{"website_access":"unsupported"}}"#.to_vec()),
                        )],
                        Some(view.clone()),
                    ),
                );
                assert_eq!(review.refusals[0].paths, [SETTING]);
                assert!(review.fields.is_empty());
                assert_eq!(
                    approval_settings(&invalid).unwrap_err(),
                    format!("settings delivery has an invalid value for {SETTING}")
                );
                assert_eq!(crate::observed_approval_settings(rig.planes()), settings);
            }
            assert_ok(&rig.call(read, Some(SITE)).await);
            assert_site_card(&rig.cards()[1], target, expected, false);
            let [row] = rig.rows().try_into().unwrap();
            assert_eq!(row.subject, exact(ORIGIN));
            assert_eq!(row.max_level, expected, "{preset}, {target:?}");
            assert_eq!(
                row.hazards,
                if expected == 4 {
                    HazardClass::ALL.to_vec()
                } else {
                    vec![]
                }
            );
            assert_eq!(rig.navigations(), 1);
        }
    }
}

#[tokio::test]
async fn flag_remedy_keeps_a_same_tier_legacy_origin_in_the_uncovered_subset() {
    let target = BrowserTarget::AgentProfile;
    for required in [
        HazardClass::CredentialFormSubmit,
        HazardClass::FinancialFormSubmit,
    ] {
        let time = Time::new();
        let mut rig = Rig::fresh(target, ORIGIN, &time).await;
        let legacy = rig.row(target, exact(ORIGIN), 4);
        rig.seed(legacy);
        let mut full = rig.row(target, exact(OTHER), 4);
        full.hazards = HazardClass::ALL.to_vec();
        rig.seed(full);
        let mut request = ask(&[OTHER, ORIGIN], 4);
        request["hazards"] = json!([required]);
        assert_granted(&rig.call(request, Some(SITE)).await, target);
        assert_eq!(rig.cards()[0]["scope"]["origins"], json!([ORIGIN]));
        let rows = rig.rows();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows.iter()
                .find(|row| row.subject == exact(ORIGIN))
                .unwrap()
                .hazards,
            HazardClass::ALL
        );
        assert_eq!(
            rows.iter()
                .find(|row| row.subject == exact(OTHER))
                .unwrap()
                .card_ref
                .as_deref(),
            Some("earlier-approval")
        );
        let demand = Severity::new(
            4,
            required == HazardClass::CredentialFormSubmit,
            required == HazardClass::FinancialFormSubmit,
        );
        assert_ok(&rig.call(navigate(ORIGIN, demand), None).await);
        assert_eq!(rig.navigations(), 1);
    }
}
