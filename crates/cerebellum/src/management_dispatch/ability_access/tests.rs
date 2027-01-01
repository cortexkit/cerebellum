use super::*;

mod apple_mail_access;

#[tokio::test]
async fn retired_ability_is_not_listed_for_automation() {
    let f = Fixture::on(Platform::MacOs, vec![]);
    f.planes
        .routes
        .insert(19, 1, facts(principal("prefrontal")));
    let grants = json!({"format":3,"rows":[{"ability":cerebellum_ability::package::MAIL_ADDRESS}]});
    f.set_bytes(&serde_json::to_vec(&grants).unwrap());
    assert_eq!(
        call(&f.planes, AUTOMATIONS, json!({})).await,
        json!({"result":{"complete":true,"items":[]}})
    );
    f.set_bytes(b"not a grant store");
    assert_eq!(
        call(&f.planes, AUTOMATIONS, json!({})).await,
        json!({"result":{"complete":false,"items":[]}})
    );
}
mod causes;
mod grant;
mod grant_items;
mod grant_items_vectors;
mod history_reports;
mod mail_layers_vectors;
mod organizer_changes;
mod organizer_commits;
mod organizer_rules;
mod organizer_samples;
mod organizer_saves;
mod paired_devices;
mod samples;
mod withdrawals;

use std::{
    fs,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
    time::Duration,
};

use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin},
    page::ScopeChoice,
    Platform, Token,
};
use cortexkit_test_support::ScratchDir;
use subc_protocol::{
    peer::{encode_route_bind, OperatorApp, RouteBindPeer},
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    session::ModuleControlRequest,
    BindIdentity, FrameType,
};

use crate::{
    ability_grants::{AbilityGrants, Picks, STORE_FILE},
    test_support::cause_samples::without_causes,
    HealthState,
};

const AGENT: &str = "settings-agent";
const ABILITY: &str = "@cortexkit/ability-calendar";
const UNKNOWN: &str = "@example/ability-missing";
const METHODS: [&str; 5] = [CHOICES, GRANT, REVOKE, GET, LIST];

fn principal(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

fn target() -> RouteTarget {
    RouteTarget::ManagementSurface {
        module_id: "cerebellum".into(),
    }
}

fn facts(principal: Principal) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "settings"),
        Some(principal),
        None,
        None,
        &target(),
    )
}

fn desktop() -> AcceptedBindFacts {
    let mut facts = facts(Principal::Direct);
    facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    facts
}

/// Synthetic paired-device harnesses in the shape Callosum stamps.
const PHONE_HARNESS: &str = "fed-phone:0123456789abcdef0123456789abcdef";
const APP_HARNESS: &str = "fed-app:fedcba9876543210fedcba9876543210";

fn callosum() -> Principal {
    principal(cerebellum_core::identity::PAIRED_DEVICE_CARRIER)
}

/// Facts as a Callosum bind classified as `device` retains them.
fn paired(device: PairedDevice) -> AcceptedBindFacts {
    let mut facts = facts(callosum());
    facts.paired_device = Some(device);
    if device == PairedDevice::ProductionPhone {
        facts.peer_build = Some("production".into());
    }
    facts
}

fn params(method: &str) -> Value {
    match method {
        LIST => json!({"agent_id": AGENT}),
        GRANT => {
            json!({"agent_id": AGENT, "ability": ABILITY, "reach_digest": "sha256:test", "picks": {"calendar": ["test"]}})
        }
        _ => json!({"agent_id": AGENT, "ability": ABILITY}),
    }
}

fn request(body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        1,
        7,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

/// The reply without its causes. `causes.rs` and the recorded samples check those.
async fn exchange(planes: &Planes, frame: Frame) -> (FrameType, Value) {
    let (ty, reply) = exchange_whole(planes, frame).await;
    (ty, without_causes(reply))
}

/// Older list samples predate the Desktop summary; compare every other byte as recorded.
fn without_desktop_mail_summary(raw: &str, body: &Value, expected: &str) -> String {
    assert_eq!(body["result"]["apple_mail_access"], expected);
    raw.replacen(&format!(r#","apple_mail_access":"{expected}""#), "", 1)
}

async fn exchange_whole(planes: &Planes, frame: Frame) -> (FrameType, Value) {
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(5), outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(
        outgoing.try_recv().is_err(),
        "unexpected extra frame (e.g. a confirmation request)"
    );
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

async fn call(planes: &Planes, method: &str, params: Value) -> Value {
    let (ty, reply) = exchange(planes, request(json!({"method": method, "params": params}))).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply
}

struct Fixture {
    planes: Planes,
    home: ScratchDir,
    choices: Arc<Mutex<Vec<ScopeChoice>>>,
    source_calls: Arc<AtomicUsize>,
}

impl Fixture {
    fn new() -> Self {
        let choice = |id: &str| ScopeChoice {
            id: id.into(),
            label: "Work".into(),
            account: None,
            kind: None,
            detail: None,
        };
        Self::on(Platform::Linux, vec![choice("live"), choice("other")])
    }

    /// A settings fixture whose personal stores all list `choices`.
    fn on(platform: Platform, choices: Vec<ScopeChoice>) -> Self {
        let home = ScratchDir::new("ability-access-management");
        let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
        Arc::get_mut(&mut planes.consent_drain).unwrap().history =
            crate::removal_reports::Reports::at(home.path());
        let management = Arc::get_mut(&mut planes.management).unwrap();
        management.abilities.ability_grants = Some(Arc::new(AbilityGrants::at_data_home_on(
            home.path(),
            Some("machine".into()),
            platform,
        )));
        let choices = Arc::new(Mutex::new(choices));
        let source_calls = Arc::new(AtomicUsize::new(0));
        management.abilities.abilities = Arc::new(crate::ability::AbilityPlane::for_access_tests(
            platform,
            choices.clone(),
            source_calls.clone(),
        ));
        planes.routes.insert(19, 1, desktop());
        Self {
            planes,
            home,
            choices,
            source_calls,
        }
    }

    fn store(&self) -> &AbilityGrants {
        self.planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .unwrap()
    }

    /// Apply both catalog revisions before restoring a stale grant. Without a
    /// confirmed uninstall, a lookup must leave the saved permission alone.
    async fn after_uninstall(home: &crate::ability_tests::catalog::service_fixture::Home) -> Self {
        use crate::{
            ability_catalog::reconcile::tests::install_then_remove,
            ability_tests::catalog::service_fixture,
        };

        let mut f = Self::new();
        let grants = f
            .planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .unwrap();
        let catalog = home.load_for(Arc::clone(grants));
        install_then_remove(&catalog, UNKNOWN).await;
        f.planes.catalog = Some(service_fixture::consumer(&catalog));
        f.seed_named(UNKNOWN, true, &["live"]);
        assert!(f.store().snapshot(AGENT, UNKNOWN).unwrap().row.is_some());
        f
    }

    fn set_bytes(&self, bytes: &[u8]) {
        let dir = self.journal();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(STORE_FILE), bytes).unwrap();
    }

    fn journal(&self) -> std::path::PathBuf {
        self.home.path().join("cortexkit/cerebellum/journal")
    }

    fn seed(&self, covering: bool, picks: &[&str]) {
        self.seed_named(ABILITY, covering, picks);
    }

    /// Write the grant file as an earlier macOS build saved a grant of the
    /// built-in `token` ability: the same reach and digest, with `ids` saved
    /// under the public token in their earlier meaning.
    fn set_earlier_macos_grant(&self, token: Token, ids: &[&str]) {
        let version =
            AbilityVersion::from_package(&parse_builtin(builtin_manifest(token)).unwrap());
        let row = GrantRow {
            agent_id: AGENT.into(),
            ability: version.ability,
            reach: version.reach,
            acts_allowed: version.acts,
            reach_digest: version.reach_digest,
            picks: Picks {
                apps: vec![],
                sites: vec![],
                stores: [(
                    token.as_str().into(),
                    ids.iter().map(|id| (*id).into()).collect(),
                )]
                .into(),
            },
            granted_at_ms: 1,
            machine_uuid: Some("machine".into()),
        };
        self.set_bytes(&serde_json::to_vec_pretty(&json!({"format": 1, "rows": [row]})).unwrap());
    }

    /// The raw saved row for `ability`, exactly as the file holds it.
    fn saved_row(&self, ability: &str) -> Value {
        let path = self
            .home
            .path()
            .join("cortexkit/cerebellum/journal")
            .join(STORE_FILE);
        let document: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        document["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent_id"] == AGENT && row["ability"] == ability)
            .unwrap()
            .clone()
    }
}

/// The option id an offer made before Messages picks changed meaning on macOS
/// gave `source_id`: the token itself was hashed then.
fn earlier_option_id(token: Token, source_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{}\n{source_id}", token.as_str()))
    );
    format!("s{}", &digest[..24])
}

impl Fixture {
    fn seed_named(&self, ability: &str, covering: bool, picks: &[&str]) {
        let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
        let mut version = AbilityVersion::from_package(&package);
        if !covering {
            version.reach.stores.clear();
        }
        let row = GrantRow {
            agent_id: AGENT.into(),
            ability: ability.into(),
            reach: version.reach,
            acts_allowed: version.acts,
            reach_digest: version.reach_digest,
            picks: Picks {
                apps: vec![],
                sites: vec![],
                stores: [(
                    Token::Calendar.as_str().into(),
                    picks.iter().map(|id| (*id).into()).collect(),
                )]
                .into(),
            },
            granted_at_ms: 1,
            machine_uuid: None,
        };
        let stamp = self.store().snapshot(AGENT, ability).unwrap().stamp;
        self.store().compare_and_write(row, stamp).unwrap().unwrap();
    }
}

#[tokio::test]
async fn mail_settings_and_permissions_name_the_accounts_without_exposing_uuid() {
    use crate::test_support::contains_uuid;

    const MAIL: &str = "@cortexkit/ability-mail";
    let rows = [
        (
            "imap://83454453-AB44-448A-8C21-F23CCAA8883F/Archive",
            "Archive",
            "iCloud",
        ),
        (
            "imap://83454453-AB44-448A-8C21-F23CCAA8883F/Inbox",
            "Inbox",
            "iCloud",
        ),
        (
            "imap://83454453-AB44-448A-8C21-F23CCAA88840/Inbox",
            "Inbox",
            "Work Exchange",
        ),
        ("local:///Saved", "Saved", "On My Mac"),
    ];
    let choices = rows.map(|(id, title, account)| ScopeChoice {
        id: id.into(),
        label: title.into(),
        account: Some(account.into()),
        kind: None,
        detail: None,
    });
    let f = Fixture::on(Platform::MacOs, choices.to_vec());
    f.set_earlier_macos_grant(Token::Mail, &[rows[0].0]);
    let saved = f.saved_row(MAIL);
    assert!(
        contains_uuid(&saved.to_string()),
        "UUID search positive control"
    );
    for caller in [desktop(), paired(PairedDevice::ProductionPhone)] {
        f.planes.routes.insert(19, 1, caller);
        let reply = call(&f.planes, CHOICES, json!({"agent_id":AGENT,"ability":MAIL})).await;
        let options = reply["result"]["sections"][0]["options"]
            .as_array()
            .expect("mailbox options");
        assert_eq!(
            options
                .iter()
                .map(|option| option["label"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "iCloud · Archive",
                "iCloud · Inbox",
                "Work Exchange · Inbox",
                "On My Mac · Saved",
            ]
        );
        assert_eq!(
            reply["result"]["picks"]["mailbox"],
            json!([options[0]["id"]])
        );
        assert!(!contains_uuid(&reply.to_string()), "{reply}");
    }
    assert_eq!(f.saved_row(MAIL), saved);
}

#[tokio::test]
async fn admission_matrix_is_applied_before_params_or_store_reads() {
    let fixture = Fixture::new();
    fixture.set_bytes(b"not JSON");
    let production_phone = paired(PairedDevice::ProductionPhone);
    let mut development_phone = paired(PairedDevice::UnprovenPhone);
    development_phone.peer_build = Some("development".into());
    // The retired test-only principals, now refused at bind, admit nothing
    // even when facts carrying them reach the dispatcher.
    let mut legacy_phone = facts(principal("fed-phone:test"));
    legacy_phone.peer_build = Some("production".into());
    // A paired kind on a route Callosum did not open adds no access: the row
    // keeps exactly the principal's own reads and revoke.
    let mut foreign_device = facts(principal("prefrontal"));
    foreign_device.paired_device = Some(PairedDevice::App);
    let mut acting = desktop();
    acting.acts_as_agent = true;
    let mut attested = facts(principal("prefrontal"));
    attested.agent_project_id_attested = true;
    let mut codemode = production_phone.clone();
    codemode.call_mode = CallMode::Codemode;
    let mut core_codemode = facts(principal("prefrontal"));
    core_codemode.call_mode = CallMode::Codemode;
    let mut flow_id = desktop();
    flow_id.flow_id = Some("inherited-flow".into());
    let flow_scope = desktop().with_scope(Some(
        ScopeStamp::new(Principal::Direct, "test", 1, ScopeKind::Ephemeral)
            .with_attributes(ScopeAttributes::new().with_flow_id(Some("unadmitted-flow".into()))),
    ));
    assert!(flow_scope.flow_id.is_none());
    let mut borrowed = desktop();
    borrowed.codemode_head = Some(Box::new(facts(principal("prefrontal"))));

    for (facts, admitted) in [
        (desktop(), &METHODS[..]),
        (production_phone, &[CHOICES, GRANT, REVOKE, LIST][..]),
        (
            paired(PairedDevice::App),
            &[CHOICES, GRANT, REVOKE, LIST][..],
        ),
        (development_phone, &[LIST][..]),
        (paired(PairedDevice::UnprovenPhone), &[LIST][..]),
        (facts(principal("prefrontal")), &[REVOKE, GET, LIST][..]),
        (legacy_phone, &[][..]),
        (facts(principal("fed-phone:unstamped")), &[][..]),
        (facts(principal("fed-app:test")), &[][..]),
        (facts(principal("fed-computer:test")), &[][..]),
        (facts(callosum()), &[][..]),
        (foreign_device, &[REVOKE, GET, LIST][..]),
        (facts(Principal::Direct), &[][..]),
        (acting, &[][..]),
        (attested, &[][..]),
        (flow_id, &[][..]),
        (flow_scope, &[][..]),
        (codemode, &[][..]),
        (core_codemode, &[][..]),
        (borrowed, &[][..]),
    ] {
        fixture.planes.routes.insert(19, 1, facts.clone());
        for method in METHODS {
            let before = fixture.store().load_count();
            let reply = call(&fixture.planes, method, json!(null)).await;
            if admitted.contains(&method) {
                assert_eq!(reply, invalid("/params", "wrong_type"));
                assert_eq!(fixture.store().load_count(), before);
                assert_eq!(
                    call(&fixture.planes, method, params(method)).await,
                    refusal("ability_grants_unavailable")
                );
                assert_eq!(fixture.store().load_count(), before + 1);
            } else {
                assert_eq!(
                    reply,
                    refusal("operator_authority_required"),
                    "{facts:?}: {method}"
                );
                assert_eq!(fixture.store().load_count(), before);
            }
        }
    }
    assert!(fixture
        .planes
        .calls
        .events
        .drain_queued_access_changes()
        .is_empty());
}

#[tokio::test]
async fn invalid_params_name_the_member_without_loading_the_store() {
    let fixture = Fixture::new();
    fixture.set_bytes(b"not JSON");
    for (method, input, field, reason) in [
        (
            LIST,
            json!({"agent_id": AGENT, "extra/~": 1}),
            "/extra~1~0",
            "unknown_field",
        ),
        (LIST, json!({}), "/agent_id", "missing_field"),
        (LIST, json!({"agent_id": null}), "/agent_id", "wrong_type"),
        (
            LIST,
            json!({"agent_id": "with space"}),
            "/agent_id",
            "invalid_value",
        ),
        (LIST, json!({"agent_id": ""}), "/agent_id", "invalid_value"),
        (
            LIST,
            json!({"agent_id": "a".repeat(129)}),
            "/agent_id",
            "invalid_value",
        ),
        (LIST, json!({"agent_id": "ä"}), "/agent_id", "invalid_value"),
        (
            GET,
            json!({"agent_id": AGENT, "ability": "Calendar"}),
            "/ability",
            "invalid_value",
        ),
        (
            GRANT,
            json!({"agent_id":AGENT,"ability":ABILITY,"reach_digest":"digest","picks":true}),
            "/picks",
            "wrong_type",
        ),
        (
            GRANT,
            json!({"agent_id":AGENT,"ability":ABILITY,"reach_digest":"digest","picks":{"calendar":[1]}}),
            "/picks/calendar/0",
            "wrong_type",
        ),
    ] {
        assert_eq!(
            call(&fixture.planes, method, input).await,
            invalid(field, reason)
        );
    }
    assert_eq!(fixture.store().load_count(), 0);
}

#[tokio::test]
async fn list_reads_the_store_once_and_reports_only_resolving_builtins() {
    let fixture = Fixture::new();
    fixture.seed(false, &["live"]);
    let before = fixture.store().load_count();
    let reply = call(&fixture.planes, LIST, params(LIST)).await;
    assert_eq!(fixture.store().load_count(), before + 1);
    assert_eq!(
        reply,
        json!({"result":{"abilities":[
            {
                "ability":ABILITY, "acts":false, "durable":false,
                "namespace":"calendar",
                "operations":["calendars.list", "events.list", "events.get"],
                "state":"none", "title":"Calendar", "version":"1.0.0"
            },
            {
                "ability":"@cortexkit/ability-contacts", "acts":false, "durable":false,
                "namespace":"contacts",
                "operations":["groups.list", "contacts.list", "contacts.get"],
                "state":"none", "title":"Contacts", "version":"1.0.0"
            },
            {
                "ability":"@cortexkit/ability-reminders", "acts":false, "durable":false,
                "namespace":"reminders",
                "operations":["lists.list", "reminders.list", "reminders.get"],
                "state":"none", "title":"Reminders", "version":"1.0.0"
            },
        ], "apple_mail_access":"none", "grant_items":{"max":MAX_GRANT_ITEMS}}})
    );
    assert_eq!(
        call(&fixture.planes, GET, params(GET)).await,
        json!({"result":{"state":"none"}})
    );
    fixture.seed(true, &["live"]);
    let reply = call(&fixture.planes, LIST, params(LIST)).await;
    assert_eq!(
        reply["result"]["abilities"][0],
        json!({
            "ability":ABILITY, "acts":false, "durable":true,
            "namespace":"calendar",
            "operations":["calendars.list", "events.list", "events.get"],
            "state":"granted", "title":"Calendar", "version":"1.0.0"
        })
    );
    assert_eq!(
        call(&fixture.planes, GET, params(GET)).await,
        json!({"result":{"state":"granted"}})
    );
}

#[tokio::test]
async fn list_matches_choices_package_metadata_without_touching_a_source() {
    let fixture = Fixture::new();
    let list = call(&fixture.planes, LIST, params(LIST)).await;
    assert_eq!(fixture.source_calls.load(Ordering::SeqCst), 0);
    let row = list["result"]["abilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["ability"] == ABILITY)
        .unwrap();

    let choices = call(&fixture.planes, CHOICES, params(CHOICES)).await;
    assert!(fixture.source_calls.load(Ordering::SeqCst) > 0);
    let choices = &choices["result"];
    assert_eq!(choices["ability"], ABILITY);
    assert_eq!(row["version"], choices["version"].as_str().unwrap());
    assert_eq!(row["acts"], choices["acts"].as_bool().unwrap());
}

#[tokio::test]
async fn list_and_choices_titles_match_the_turn_on_card_target_label() {
    let fixture = Fixture::new();
    let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let offer = OfferedPicks::read(
        fixture.planes.ability_pick_source().for_call(
            &desktop(),
            Arc::new(TerminalArbiter::new(request(json!({})))),
        ),
        &AbilityVersion::from_package(&package).reach,
        PickRequest::DesktopChoices,
        None,
        |_| None,
    )
    .await
    .unwrap();
    let (_, card) = crate::cingulate_client::card::ability_turn_on(AGENT, None, &package, &offer);
    let label = card.params["target"]["label"].as_str().unwrap();

    let list = call(&fixture.planes, LIST, params(LIST)).await;
    let row = list["result"]["abilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["ability"] == ABILITY)
        .unwrap();
    assert_eq!(row["title"], label);

    let choices = call(&fixture.planes, CHOICES, params(CHOICES)).await;
    assert_eq!(choices["result"]["ability"], ABILITY);
    assert_eq!(choices["result"]["title"], label);
}

#[tokio::test]
async fn revoke_narrows_once_and_invalidates_even_an_absent_pairs_stamp() {
    let fixture = Fixture::new();
    fixture.seed(true, &["live"]);
    let none = json!({"result":{"state":"none"}});
    assert_eq!(call(&fixture.planes, REVOKE, params(REVOKE)).await, none);
    let after_revoke = fixture.store().snapshot(AGENT, ABILITY).unwrap();
    assert!(after_revoke.row.is_none());
    assert_eq!(
        fixture.planes.calls.events.drain_queued_access_changes(),
        vec![json!({"agent_id":AGENT,"ability":ABILITY,"state":"none"})]
    );
    assert_eq!(call(&fixture.planes, REVOKE, params(REVOKE)).await, none);
    assert_ne!(
        fixture.store().snapshot(AGENT, ABILITY).unwrap().stamp,
        after_revoke.stamp
    );
    assert_eq!(
        call(
            &fixture.planes,
            REVOKE,
            json!({"agent_id": AGENT,"ability": UNKNOWN})
        )
        .await,
        none
    );
    assert_eq!(
        call(
            &fixture.planes,
            GET,
            json!({"agent_id": AGENT,"ability": UNKNOWN})
        )
        .await,
        refusal("ability_unknown")
    );
    assert!(fixture
        .planes
        .calls
        .events
        .drain_queued_access_changes()
        .is_empty());
}

#[tokio::test]
async fn revoke_requires_durable_absence_even_after_reopening_the_store() {
    use crate::private_content::directory_faults;

    let mut fixture = Fixture::new();
    fixture.seed(true, &["live"]);
    let journal = fixture.journal();
    directory_faults::fail(&journal, std::io::ErrorKind::PermissionDenied);
    let unavailable = refusal("ability_grants_unavailable");
    assert_eq!(
        call(&fixture.planes, REVOKE, params(REVOKE)).await,
        unavailable
    );
    let store_file = journal.join(STORE_FILE);
    let visible: Value = serde_json::from_slice(&fs::read(&store_file).unwrap()).unwrap();
    assert_eq!(visible["rows"], json!([]));
    assert!(fixture
        .planes
        .calls
        .events
        .drain_queued_access_changes()
        .is_empty());

    let reopened = AbilityGrants::at_data_home(fixture.home.path(), Some("machine".into()));
    Arc::get_mut(&mut fixture.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::new(reopened));
    assert_eq!(
        call(&fixture.planes, REVOKE, params(REVOKE)).await,
        unavailable
    );
    assert!(fixture
        .planes
        .calls
        .events
        .drain_queued_access_changes()
        .is_empty());

    directory_faults::clear(&journal);
    let none = json!({"result":{"state":"none"}});
    assert_eq!(call(&fixture.planes, REVOKE, params(REVOKE)).await, none);
    assert!(fixture
        .store()
        .snapshot(AGENT, ABILITY)
        .unwrap()
        .row
        .is_none());
    assert!(fixture
        .planes
        .calls
        .events
        .drain_queued_access_changes()
        .is_empty());
}

#[tokio::test]
async fn revoke_before_rename_failure_keeps_the_grant_and_its_generation() {
    let mut fixture = Fixture::new();
    fixture.seed(true, &["live"]);
    let before = fixture.store().snapshot(AGENT, ABILITY).unwrap();
    let path = fixture.journal().join(STORE_FILE);
    let bytes = fs::read(&path).unwrap();
    let management = Arc::get_mut(&mut fixture.planes.management).unwrap();
    Arc::get_mut(management.abilities.ability_grants.as_mut().unwrap())
        .unwrap()
        .fail_saves();

    assert_eq!(
        call(&fixture.planes, REVOKE, params(REVOKE)).await,
        refusal("ability_grants_unavailable")
    );
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(fixture.store().snapshot(AGENT, ABILITY).unwrap(), before);
    assert!(fixture
        .planes
        .calls
        .events
        .drain_queued_access_changes()
        .is_empty());
}

#[tokio::test]
async fn choices_match_the_card_and_return_only_surviving_granted_ids() {
    use crate::cingulate_client::{
        desk::ConsentDesk, features::CingulateFeatures, ScriptedCingulate,
    };
    use crate::test_support::live_call::inbound_call;
    let fixture = Fixture::new();
    let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let version = AbilityVersion::from_package(&package);
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        card_picks: true,
        card_presence: true,
        ..Default::default()
    }));
    let stamp = ScopeStamp::new(principal("prefrontal"), "session", 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(AGENT.into())));
    let (live, _guard) = inbound_call(Some(&stamp));
    let desk = ConsentDesk::new(Arc::new(peer));
    let session = desk.session(&live).await.unwrap();
    let card = OfferedPicks::read_attended_miss(
        &session,
        fixture.planes.ability_pick_source().for_call(
            &facts(principal("prefrontal")),
            Arc::new(TerminalArbiter::new(request(json!({})))),
        ),
        &version.reach,
        |_| None,
    )
    .await
    .unwrap();
    let mut sections = json!(card.card_picks.sections);
    assert_eq!(sections[0]["item_noun"], json!("calendar"));
    // Only the settings pages get this word, because a card with it would be refused.
    assert!(sections[0].get("item_kind").is_none());
    sections[0]["item_kind"] = json!("calendar");
    let live_id = sections[0]["options"][0]["id"].clone();
    for (covers, ids, expected) in [
        (false, &["live"][..], None),
        (
            true,
            &["live", "gone"][..],
            Some(json!({"calendar":[live_id]})),
        ),
        (true, &["gone"][..], Some(json!({}))),
    ] {
        fixture.seed(covers, ids);
        let reply = call(&fixture.planes, CHOICES, params(CHOICES)).await;
        assert_eq!(reply["result"]["ability"], ABILITY, "{reply}");
        assert_eq!(reply["result"]["version"], package.manifest()["version"]);
        assert_eq!(reply["result"]["reach_digest"], version.reach_digest);
        assert_eq!(reply["result"]["acts"], version.acts);
        assert_eq!(reply["result"]["sections"], sections);
        assert_eq!(reply["result"].get("picks"), expected.as_ref());
    }
}

async fn bind(
    planes: &Planes,
    principal: Principal,
    target: RouteTarget,
    stamps: RouteBindPeer,
) -> (FrameType, Value) {
    let identity = BindIdentity::new("test", "settings");
    bind_as(planes, Some(principal), identity, target, stamps, None).await
}

/// A `route.bind` for channel 19, epoch 1 through the control path, encoded as
/// the daemon encodes one, with its peer stamps after the bind's own keys.
async fn bind_as(
    planes: &Planes,
    principal: Option<Principal>,
    identity: BindIdentity,
    target: RouteTarget,
    stamps: RouteBindPeer,
    scope: Option<ScopeStamp>,
) -> (FrameType, Value) {
    let bind = ModuleControlRequest::RouteBind {
        principal,
        target,
        route_channel: 19,
        epoch: 1,
        identity,
        admission_facts: None,
        consumer_capabilities: None,
        scope,
        role_versions: None,
        call_mode: None,
    };
    let bytes = encode_route_bind(&bind, &stamps).unwrap();
    exchange(
        planes,
        Frame::build(FrameType::Request, crate::control_flags(), 0, 0, 3, bytes).unwrap(),
    )
    .await
}

#[tokio::test]
async fn daemon_stamps_survive_bind_without_giving_phones_other_authority() {
    let fixture = Fixture::new();
    let planes = &fixture.planes;
    let phone = Some(callosum());
    let identity = BindIdentity::new(PHONE_HARNESS, "settings");
    let stamp = RouteBindPeer::new().with_peer_build(Some("production".into()));
    let (ty, reply) = bind_as(
        planes,
        phone.clone(),
        identity.clone(),
        RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        stamp.clone(),
        None,
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "principal_denied");

    let (ty, reply) = bind_as(planes, phone, identity, target(), stamp, None).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    let route = planes.routes.get(19, 1).unwrap();
    assert_eq!(route.peer_build.as_deref(), Some("production"));
    assert_eq!(route.paired_device, Some(PairedDevice::ProductionPhone));
    let reply = call(planes, CHOICES, params(CHOICES)).await;
    assert!(reply["result"]["sections"].is_array(), "{reply}");
    for tool in ["browser_use", "computer_use"] {
        let (_, reply) = exchange(planes, request(json!({"name": tool, "arguments": {}}))).await;
        assert_eq!(reply["outcome"], "invalid_request", "{tool}: {reply}");
    }
    let (ty, reply) = exchange(
        planes,
        request(json!({"method":crate::management::CLEAR_LAUNCH_RECOVERY,"params":{}})),
    )
    .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "principal_denied");

    let (ty, reply) = bind(planes, Principal::Direct, target(), RouteBindPeer::new()).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    let mut forged = params(GET);
    forged["operator_app"] = json!({"app":"alfonso-desktop","pid":42});
    assert_eq!(
        call(planes, GET, forged).await,
        refusal("operator_authority_required")
    );
    let (ty, reply) = bind(
        planes,
        Principal::Direct,
        target(),
        RouteBindPeer::new().with_operator_app(Some(OperatorApp::new("alfonso-desktop", 42))),
    )
    .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(
        call(planes, GET, params(GET)).await,
        json!({"result":{"state":"none"}})
    );
}

#[tokio::test(start_paused = true)]
async fn grant_wire_request_has_300_seconds_and_never_grants_without_a_check() {
    let mut fixture = Fixture::new();
    let seen = Arc::new(std::sync::Mutex::new(None));
    fixture.planes.route_test_handler = Some(Arc::new({
        let seen = seen.clone();
        move || {
            let seen = seen.clone();
            Box::pin(async move {
                *seen.lock().unwrap() = Some(
                    crate::call_context::CALL_DEADLINE
                        .with(|deadline| *deadline - tokio::time::Instant::now()),
                );
            })
        }
    }));
    assert_eq!(
        call(&fixture.planes, GRANT, params(GRANT)).await,
        refusal("ability_changed")
    );
    let remaining = seen.lock().unwrap().unwrap();
    assert!(remaining >= crate::agent_grants::app_use_approval::operator_confirm::CONFIRM_LIMIT);
    assert_eq!(remaining, Duration::from_secs(300));
    assert!(fixture
        .store()
        .snapshot(AGENT, ABILITY)
        .unwrap()
        .row
        .is_none());
    assert!(fixture
        .planes
        .calls
        .events
        .drain_queued_access_changes()
        .is_empty());
}

#[tokio::test]
async fn fixture_miss_before_first_refresh_keeps_both_agents_saved_grants() {
    use crate::ability_tests::catalog::service_fixture;

    const OTHER: &str = "other-agent";
    let home = service_fixture::Home::new();
    let mut f = Fixture::new();
    let abilities = &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities;
    let catalog = home.load_for(Arc::clone(abilities.ability_grants.as_ref().unwrap()));
    assert!(catalog.never_refreshed());
    let misses = Arc::new(AtomicUsize::new(0));
    cerebellum_ability_service::for_tests::ability::set_resolve(
        abilities,
        Some(Box::new({
            let misses = Arc::clone(&misses);
            move |name| {
                assert_eq!(name, UNKNOWN);
                misses.fetch_add(1, Ordering::Relaxed);
                None
            }
        })),
    );
    f.planes.catalog = Some(service_fixture::consumer(&catalog));

    f.seed_named(UNKNOWN, true, &["live"]);
    let first = f.store().snapshot(AGENT, UNKNOWN).unwrap().row.unwrap();
    let mut second = first.clone();
    second.agent_id = OTHER.into();
    let stamp = f.store().snapshot(OTHER, UNKNOWN).unwrap().stamp;
    f.store().compare_and_write(second, stamp).unwrap().unwrap();
    let second = f.store().snapshot(OTHER, UNKNOWN).unwrap().row.unwrap();

    assert_eq!(
        call(&f.planes, GET, json!({"agent_id":AGENT,"ability":UNKNOWN})).await,
        refusal("ability_unknown")
    );
    assert!(misses.load(Ordering::Relaxed) > 0);
    for (agent, saved) in [(AGENT, first), (OTHER, second)] {
        assert_eq!(
            f.store().snapshot(agent, UNKNOWN).unwrap().row,
            Some(saved),
            "the fixture miss must not remove the saved row for {agent}"
        );
    }
    assert!(f
        .planes
        .calls
        .events
        .drain_queued_access_changes()
        .is_empty());
}

#[tokio::test]
async fn retired_names_are_unknown() {
    let fixture = Fixture::new();
    for method in [
        "ability_access.request",
        "ability.grants.request",
        "ability.grants.grant",
        "ability.grants.revoke",
        "ability.grants.choices",
        "ability.grants.get",
        "ability.grants.list",
    ] {
        let (ty, reply) = exchange(
            &fixture.planes,
            request(json!({"method":method,"params":{}})),
        )
        .await;
        assert_eq!(ty, FrameType::Error, "{reply}");
        assert_eq!(reply["code"], "unknown_method", "{method}");
    }
    assert_eq!(fixture.store().load_count(), 0);
}

#[test]
fn manifest_declares_only_the_expected_ability_access_methods_and_kinds() {
    use subc_protocol::manifest::{
        ManagementOperationKind::{Mutate, Query},
        ProviderRole,
    };
    let manifest = crate::manifest::build("cerebellum");
    let operations = manifest
        .provides
        .iter()
        .find_map(|role| match role {
            ProviderRole::ManagementSurface { operations, .. } => Some(operations),
            _ => None,
        })
        .unwrap();
    let actual = operations
        .iter()
        .filter(|op| op.name.starts_with("ability_access."))
        .map(|op| {
            assert!(op.description.as_ref().is_some_and(|s| !s.is_empty()));
            assert!(!crate::is_operator_operation(&op.name));
            (op.name.as_str(), op.kind.clone())
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            (CHOICES, Query),
            (GRANT, Mutate),
            (REVOKE, Mutate),
            (GET, Query),
            (LIST, Query),
            (GUIDES, Query),
            (AUTOMATIONS, Query)
        ]
    );
    let provides = manifest.capabilities.unwrap().provides;
    assert!(provides.iter().any(|name| name == "operator-app/v1"));
    assert!(provides.iter().any(|name| name == "peer-build/v1"));
    assert!(!provides.iter().any(|name| name == "ability.use/v1"));
}
