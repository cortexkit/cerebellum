use super::*;

mod app_commands;
mod hidden_builtins;

use crate::ability_grants::{
    card_text::FleetIdentity,
    turn_on::{CallAnswer, TurnOnSettlement},
};
use crate::cingulate_client::{
    desk::ConsentDesk, features::CingulateFeatures, wire, Reply, ScriptedCingulate,
};
use crate::login_capture::vault::{BoxFuture, CookieVault, VaultReachError, VaultRoute};
use crate::test_support::{live_call::inbound_call, HANG_GUARD};

#[tokio::test]
async fn catalog_settings_fence_refuses_a_reinstall_and_fresh_turn_on_clears_the_marker() {
    use crate::ability_catalog::reconcile::tests::{
        grant_store, install_card_version, mark_withdrawn, reports_queued, ROOT,
    };
    use crate::ability_tests::catalog::service_fixture::Home;

    let home = Home::new();
    let catalog = home.load();
    install_card_version(&catalog, 1, "1.0.0", "first", false).await;
    let mut f = Fixture::new();
    f.planes.catalog = Some(crate::ability_tests::catalog::service_fixture::consumer(
        &catalog,
    ));
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(grant_store(&catalog).clone());
    if !cfg!(ability_package_host_reviewed) {
        let named = json!({"agent_id": AGENT, "ability": ROOT});
        let answer = call(&f.planes, CHOICES, named).await;
        assert_eq!(answer["outcome"], "ability_host_unavailable");
        assert_no_effect(&f, ROOT);
        assert_eq!(reports_queued(&catalog), 0);
        return;
    }
    let (writer, mut outgoing) = mpsc::channel(8);
    let offer = choices(&f, ROOT).await;
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_OF_PACKAGE).await;
    install_card_version(&catalog, 2, "1.0.0", "second", false).await;
    allow(&f, check);
    assert_eq!(reply(&mut outgoing, 7).await["outcome"], "ability_changed");
    assert_no_effect(&f, ROOT);
    assert_eq!(reports_queued(&catalog), 0);

    mark_withdrawn(&catalog, AGENT);
    let offer = choices(&f, ROOT).await;
    start(&f, &writer, 8, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_OF_PACKAGE).await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 8).await,
        json!({"result":{"state":"granted"}})
    );
    assert!(f.store().snapshot(AGENT, ROOT).unwrap().row.is_some());
    assert!(!catalog.withdrawn(AGENT, ROOT).unwrap());
    assert_eq!(reports_queued(&catalog), 1);
}

#[tokio::test]
async fn a_grant_whose_marker_write_fails_still_succeeds_and_publishes() {
    use crate::ability_catalog::reconcile::tests::{
        fail_marker_writes, grant_store, install_card_version, mark_withdrawn, ROOT,
    };
    use crate::ability_tests::catalog::service_fixture::Home;

    let home = Home::new();
    let catalog = home.load();
    install_card_version(&catalog, 1, "1.0.0", "first", false).await;
    let mut f = Fixture::new();
    f.planes.catalog = Some(crate::ability_tests::catalog::service_fixture::consumer(
        &catalog,
    ));
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(grant_store(&catalog).clone());
    mark_withdrawn(&catalog, AGENT);
    fail_marker_writes(&catalog);
    if !cfg!(ability_package_host_reviewed) {
        let named = json!({"agent_id": AGENT, "ability": ROOT});
        let answer = call(&f.planes, CHOICES, named).await;
        assert_eq!(answer["outcome"], "ability_host_unavailable");
        assert_no_effect(&f, ROOT);
        assert!(catalog.withdrawn(AGENT, ROOT).unwrap());
        return;
    }
    let (writer, mut outgoing) = mpsc::channel(8);
    let offer = choices(&f, ROOT).await;
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_OF_PACKAGE).await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"result":{"state":"granted"}})
    );
    assert!(f.store().snapshot(AGENT, ROOT).unwrap().row.is_some());
    assert_eq!(
        notices(&f),
        [json!({"agent_id":AGENT,"ability":ROOT,"state":"granted"})]
    );
    // The write really failed: the marker is still there.
    assert!(catalog.withdrawn(AGENT, ROOT).unwrap());
}

const EXAMPLE: &str = "@example/ability-notes";
/// What the person confirms for each of the fixture's two calendars.
const FIRST_OF_PACKAGE: &str = "Turn on Package sample for this Fonso: “Work · 1”";
pub(super) const FIRST_CALENDAR: &str = "Turn on Calendar for this Fonso: “Work · 1”";
const SECOND_CALENDAR: &str = "Turn on Calendar for this Fonso: “Work · 2”";

fn frame(ty: FrameType, channel: u16, epoch: u32, corr: u64, body: Value) -> Frame {
    Frame::build(
        ty,
        crate::control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

fn body(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}

pub(super) async fn recv(outgoing: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn choices(f: &Fixture, ability: &str) -> Value {
    call(
        &f.planes,
        CHOICES,
        json!({"agent_id": AGENT, "ability": ability}),
    )
    .await["result"]
        .clone()
}

fn grant_params(choices: &Value, picks: Value) -> Value {
    json!({"agent_id": AGENT, "ability": choices["ability"], "reach_digest": choices["reach_digest"], "picks": picks})
}

fn first_pick(choices: &Value) -> Value {
    let section = &choices["sections"][0];
    json!({section["key"].as_str().unwrap(): [section["options"][0]["id"]]})
}

async fn start(f: &Fixture, writer: &mpsc::Sender<Frame>, corr: u64, params: Value) {
    crate::handle_frame(
        frame(
            FrameType::Request,
            19,
            1,
            corr,
            json!({"method": GRANT, "params": params}),
        ),
        writer,
        &f.planes,
    )
    .await
    .unwrap();
}

pub(super) async fn confirmation(outgoing: &mut mpsc::Receiver<Frame>, summary: &str) -> u64 {
    let request = recv(outgoing).await;
    assert_eq!(
        (
            request.header.ty,
            request.header.channel,
            request.header.epoch
        ),
        (FrameType::Request, 0, 0)
    );
    assert_eq!(
        body(&request),
        json!({"op":"operator.confirm", "summary":summary, "route_channel":19, "route_epoch":1})
    );
    request.header.corr
}

pub(super) fn check_reply(f: &Fixture, corr: u64, kind: FrameType, body: Value) {
    assert!(crate::deliver_control_reply(
        &frame(kind, 0, 0, corr, body),
        &f.planes
    ));
}

pub(super) fn allow(f: &Fixture, corr: u64) {
    check_reply(
        f,
        corr,
        FrameType::Response,
        json!({"op":"operator.confirm", "outcome":"confirmed"}),
    );
}

/// The reply without its causes, which the recorded samples check.
async fn reply(outgoing: &mut mpsc::Receiver<Frame>, corr: u64) -> Value {
    without_causes(whole_reply(outgoing, corr).await)
}

pub(super) async fn whole_reply(outgoing: &mut mpsc::Receiver<Frame>, corr: u64) -> Value {
    let reply = recv(outgoing).await;
    assert_eq!(
        (
            reply.header.ty,
            reply.header.channel,
            reply.header.epoch,
            reply.header.corr
        ),
        (FrameType::Response, 19, 1, corr),
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    body(&reply)
}

fn notices(f: &Fixture) -> Vec<Value> {
    f.planes.calls.events.drain_queued_access_changes()
}

pub(super) fn assert_no_effect(f: &Fixture, ability: &str) {
    assert!(f.store().snapshot(AGENT, ability).unwrap().row.is_none());
    assert!(notices(f).is_empty());
}

async fn audit(f: &Fixture) -> Vec<Value> {
    f.planes
        .activity_lines_for_test()
        .lines()
        .filter_map(|line| {
            let row: Value = serde_json::from_str(line).unwrap();
            if row["what"] != "operator.confirm" {
                return None;
            }
            Some(json!({"outcome":row["how"],"reason":row["with"]["reason"]}))
        })
        .collect()
}

/// Notes about turning an ability on, in order, without the wall time.
pub(super) async fn grant_lines(f: &Fixture) -> Vec<Value> {
    f.planes.activity_lines_for_test()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| matches!(row["what"].as_str(), Some("operator.confirm" | "ability_access.result")))
        .map(|row| json!({"what":row["what"], "agent":row["agent"], "where":row["where"], "how":row["how"], "reason":row["with"]["reason"]}))
        .collect()
}

/// The two journal lines of a confirmed request: the answer, then the result.
pub(super) fn confirmed_lines(abilities: &[&str], refused: Option<&str>) -> [Value; 2] {
    let place = match abilities {
        [name] => *name,
        _ => "other",
    };
    [
        json!({"what":"operator.confirm", "agent":AGENT, "where":place, "how":"confirmed", "reason":null}),
        json!({"what":"ability_access.result", "agent":AGENT, "where":place,
            "how":if refused.is_some() { "refused" } else { "saved" }, "reason":refused}),
    ]
}

fn example(f: &mut Fixture) -> Arc<Mutex<Option<Value>>> {
    let mut manifest: Value = serde_json::from_slice(builtin_manifest(Token::Calendar)).unwrap();
    manifest["name"] = json!(EXAMPLE);
    manifest["title"] = json!("Notes");
    manifest["reach"]["stores"] = json!([]);
    manifest["reach"]["apps"] = json!([
        {"title":"Editor", "linux":{"desktop_id":"org.example.editor.desktop"}},
        {"title":"Writer", "linux":{"desktop_id":"org.example.writer.desktop"}},
    ]);
    let manifest = Arc::new(Mutex::new(Some(manifest)));
    cerebellum_ability_service::for_tests::ability::set_resolve(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(Box::new({
            let manifest = manifest.clone();
            move |name| {
                assert_eq!(name, EXAMPLE);
                manifest
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|value| parse_builtin(&serde_json::to_vec(value).unwrap()).unwrap())
            }
        })),
    );
    manifest
}

#[tokio::test]
async fn validation_refuses_before_sending_a_check() {
    let f = Fixture::new();
    {
        let mut choices = f.choices.lock().unwrap();
        *choices = (0..501)
            .map(|id| ScopeChoice {
                id: format!("source-{id}"),
                label: format!("Calendar {id}"),
                account: None,
                kind: None,
                detail: None,
            })
            .collect();
    }
    let offered = choices(&f, ABILITY).await;
    let ids: Vec<_> = offered["sections"][0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| &option["id"])
        .collect();
    for (picks, reason) in [
        (json!({"unexpected": []}), "not_offered"),
        (json!({"calendar": ["not-listed"]}), "not_offered"),
        (json!({"calendar": []}), "no_picks"),
        (json!({"calendar": ids}), "too_many_picks"),
    ] {
        assert_eq!(
            call(&f.planes, GRANT, grant_params(&offered, picks)).await,
            invalid("picks", reason)
        );
    }
    let mut stale = grant_params(&offered, first_pick(&offered));
    stale["reach_digest"] = json!("sha256:stale");
    assert_eq!(
        call(&f.planes, GRANT, stale).await,
        refusal("ability_changed")
    );
    assert_no_effect(&f, ABILITY);
    assert!(audit(&f).await.is_empty());
}

#[derive(Clone)]
struct Fleet(String);

impl CookieVault for Fleet {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
        Box::pin(async { Ok(Box::new(self.clone()) as Box<dyn VaultRoute>) })
    }
}

impl VaultRoute for Fleet {
    fn call<'a>(
        &'a mut self,
        request: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
        Box::pin(async move {
            assert_eq!(request, br#"{"method":"agent.fleet_identity","params":{}}"#);
            Ok(serde_json::to_vec(&json!({"result":{"token":"fleet","agents":[{"agentId": AGENT,"displayName": self.0}]}})).unwrap())
        })
    }
}

#[tokio::test]
async fn invalid_summary_is_audited_without_sending_a_check() {
    let f = Fixture::new();
    f.planes
        .management
        .abilities
        .set_ability_fleet_identity(FleetIdentity::for_test(Fleet("x".repeat(200))));
    let offer = choices(&f, ABILITY).await;
    let refusal = json!({"outcome":"operator_confirmation_unavailable", "detail":{"reason":"summary_invalid"}});
    assert_eq!(
        call(&f.planes, GRANT, grant_params(&offer, first_pick(&offer))).await,
        refusal
    );
    assert_no_effect(&f, ABILITY);
    let audit = audit(&f).await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["reason"], "summary_invalid");
}

#[tokio::test]
async fn confirmed_grant_preserves_displayed_app_after_manifest_reorder() {
    let mut f = Fixture::new();
    let manifest = example(&mut f);
    let management = Arc::clone(&f.planes.management);
    management
        .abilities
        .set_ability_fleet_identity(FleetIdentity::for_test(Fleet("Lin".into())));
    let offer = choices(&f, EXAMPLE).await;
    assert_eq!(
        offer["sections"][0]["options"][0]["label"],
        "org.example.editor.desktop"
    );
    manifest.lock().unwrap().as_mut().unwrap()["reach"]["apps"]
        .as_array_mut()
        .unwrap()
        .reverse();

    let before = f.store().snapshot(AGENT, EXAMPLE).unwrap().stamp;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, "Turn on Notes for Lin").await;
    assert_no_effect(&f, EXAMPLE);
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"result":{"state":"granted"}})
    );
    let after = f.store().snapshot(AGENT, EXAMPLE).unwrap();
    let row = after.row.unwrap();
    assert_eq!(row.picks.apps, ["Editor"]);
    assert_eq!(row.reach_digest, offer["reach_digest"]);
    assert_eq!(after.stamp.generation, before.generation + 1);
    assert_eq!(after.stamp.removal_epoch, before.removal_epoch);
    assert_eq!(
        notices(&f),
        [json!({"agent_id":AGENT,"ability":EXAMPLE,"state":"granted"})]
    );
    assert_eq!(
        call(&f.planes, GET, json!({"agent_id":AGENT,"ability":EXAMPLE})).await,
        json!({"result":{"state":"granted"}})
    );
    let audit = audit(&f).await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["outcome"], "confirmed");
}

#[tokio::test]
async fn revoke_invalidates_the_old_invocation_before_confirmation_and_regrant() {
    use crate::{
        ability_grants::{GuardRefusal, InvocationGuard},
        private_content::directory_faults,
    };

    let f = Fixture::new();
    f.seed(true, &["live"]);
    let package = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
    let before = f.store().snapshot(AGENT, ABILITY).unwrap();
    let guard = InvocationGuard::bind(
        f.planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .unwrap(),
        before.row.as_ref().unwrap(),
        before.stamp,
        AbilityVersion::from_package(&package),
        None,
        None,
    )
    .unwrap();
    guard.check().unwrap();

    let journal = f.journal();
    directory_faults::fail(&journal, std::io::ErrorKind::PermissionDenied);
    let unavailable = refusal("ability_grants_unavailable");
    assert_eq!(call(&f.planes, REVOKE, params(REVOKE)).await, unavailable);
    let unconfirmed = f.store().snapshot(AGENT, ABILITY).unwrap();
    assert_eq!(unconfirmed.stamp.generation, before.stamp.generation + 1);
    assert_eq!(unconfirmed.stamp.removal_epoch, before.stamp.removal_epoch);
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));
    #[cfg(any(mail_command_worker, any_app_commands_reviewed))]
    assert_eq!(
        guard.with_checked_grant::<()>(std::time::Duration::ZERO, |_| panic!(
            "a stale stamp cannot issue"
        )),
        Err(GuardRefusal::GrantChanged)
    );
    assert_eq!(call(&f.planes, REVOKE, params(REVOKE)).await, unavailable);
    assert!(notices(&f).is_empty());

    directory_faults::clear(&journal);
    assert_eq!(
        call(&f.planes, REVOKE, params(REVOKE)).await,
        json!({"result":{"state":"none"}})
    );
    assert_eq!(
        notices(&f),
        [json!({"agent_id":AGENT,"ability":ABILITY,"state":"none"})]
    );

    let offer = choices(&f, ABILITY).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_CALENDAR).await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"result":{"state":"granted"}})
    );
    let regranted = f.store().snapshot(AGENT, ABILITY).unwrap().row.unwrap();
    assert_eq!(regranted.picks, before.row.unwrap().picks);
    assert_eq!(guard.check(), Err(GuardRefusal::GrantChanged));
}

#[tokio::test]
async fn reach_acts_and_removal_epoch_each_invalidate_a_waiting_grant() {
    use crate::{
        ability_catalog::reconcile::tests::install_then_remove,
        ability_tests::catalog::service_fixture,
    };

    for kind in ["reach", "acts", "removal"] {
        let home = (kind == "removal").then(service_fixture::Home::new);
        let mut f = Fixture::new();
        let manifest = example(&mut f);
        if let Some(home) = &home {
            let grants = f
                .planes
                .management
                .abilities
                .ability_grants
                .as_ref()
                .unwrap();
            let catalog = home.load_for(Arc::clone(grants));
            install_then_remove(&catalog, EXAMPLE).await;
            f.planes.catalog = Some(service_fixture::consumer(&catalog));
        }
        let offer = choices(&f, EXAMPLE).await;
        let (writer, mut outgoing) = mpsc::channel(8);
        start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
        let check = confirmation(&mut outgoing, "Turn on Notes for this Fonso").await;
        if kind == "removal" {
            let old = manifest.lock().unwrap().take();
            assert_eq!(
                call(&f.planes, GET, json!({"agent_id":AGENT,"ability":EXAMPLE})).await,
                refusal("ability_unknown")
            );
            *manifest.lock().unwrap() = old;
        } else {
            let mut manifest = manifest.lock().unwrap();
            let manifest = manifest.as_mut().unwrap();
            if kind == "reach" {
                manifest["reach"]["sites"] = json!(["https://example.com"]);
            } else {
                manifest["operations"][0]["acts"] = json!(true);
            }
        }
        allow(&f, check);
        assert_eq!(
            reply(&mut outgoing, 7).await,
            refusal("ability_changed"),
            "{kind}"
        );
        assert_no_effect(&f, EXAMPLE);
        assert_eq!(audit(&f).await.len(), 1, "{kind}");
    }
}

#[tokio::test]
async fn a_disappearing_picked_id_invalidates_a_waiting_grant() {
    let f = Fixture::new();
    let offer = choices(&f, ABILITY).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_CALENDAR).await;
    f.choices
        .lock()
        .unwrap()
        .retain(|choice| choice.id != "live");
    allow(&f, check);
    assert_eq!(reply(&mut outgoing, 7).await, refusal("ability_changed"));
    assert_no_effect(&f, ABILITY);
    assert_eq!(
        grant_lines(&f).await,
        confirmed_lines(&[ABILITY], Some("ability_changed"))
    );
}

/// The lines name the Fonso and the ability, and nothing that was picked:
/// `confirmed_lines` compares the whole detail.
#[tokio::test]
async fn a_saved_grant_journals_its_target_and_then_its_result() {
    let f = Fixture::new();
    let offer = choices(&f, ABILITY).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_CALENDAR).await;
    assert!(grant_lines(&f).await.is_empty());
    allow(&f, check);
    reply(&mut outgoing, 7).await;
    assert_eq!(grant_lines(&f).await, confirmed_lines(&[ABILITY], None));
}

#[tokio::test]
async fn an_unwritable_activity_log_does_not_hold_back_a_confirmed_grant() {
    let mut f = Fixture::new();
    struct Full;
    impl std::io::Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    f.planes.activity = cerebellum_core::activity::ActivityLog::with_test_writer(Full);
    let offer = choices(&f, ABILITY).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_CALENDAR).await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 7).await,
        json!({"result":{"state":"granted"}})
    );
    assert!(f.store().snapshot(AGENT, ABILITY).unwrap().row.is_some());
}

#[tokio::test]
async fn revoke_of_an_absent_row_invalidates_a_waiting_grant() {
    let f = Fixture::new();
    let offer = choices(&f, ABILITY).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_CALENDAR).await;
    assert_eq!(
        call(&f.planes, REVOKE, params(REVOKE)).await,
        json!({"result":{"state":"none"}})
    );
    allow(&f, check);
    assert_eq!(reply(&mut outgoing, 7).await, refusal("ability_changed"));
    assert_no_effect(&f, ABILITY);
}

#[tokio::test]
async fn only_the_first_confirmed_grant_commits() {
    let f = Fixture::new();
    let offer = choices(&f, ABILITY).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let older = confirmation(&mut outgoing, FIRST_CALENDAR).await;
    let second_pick = json!({"calendar":[offer["sections"][0]["options"][1]["id"]]});
    start(&f, &writer, 8, grant_params(&offer, second_pick)).await;
    let newer = confirmation(&mut outgoing, SECOND_CALENDAR).await;
    assert_ne!(older, newer);
    allow(&f, newer);
    assert_eq!(
        reply(&mut outgoing, 8).await,
        json!({"result":{"state":"granted"}})
    );
    let after = f.store().snapshot(AGENT, ABILITY).unwrap();
    allow(&f, older);
    assert_eq!(reply(&mut outgoing, 7).await, refusal("ability_changed"));
    assert_eq!(f.store().snapshot(AGENT, ABILITY).unwrap(), after);
    assert_eq!(
        after.row.unwrap().picks.stores[Token::Calendar.as_str()],
        ["other"]
    );
    assert_eq!(
        notices(&f),
        [json!({"agent_id":AGENT,"ability":ABILITY,"state":"granted"})]
    );
    assert_eq!(audit(&f).await.len(), 2);
}

#[tokio::test]
async fn refused_confirmation_outcomes_are_audited_once_without_a_row_or_event() {
    let f = Fixture::new();
    let offer = choices(&f, ABILITY).await;
    for (index, (kind, answer, reason)) in [
        (FrameType::Error, json!({"code":"operator_declined","message":"refused"}), None),
        (FrameType::Error, json!({"code":"operator_declined","message":"refused","detail":{"reason":"backoff","retry_after_ms":1234}}), None),
        (FrameType::Error, json!({"code":"operator_presence_unavailable","message":"refused"}), Some("presence_unavailable")),
        (FrameType::Error, json!({"code":"unsupported_control_frame","message":"refused"}), Some("unsupported")),
        (FrameType::Error, json!({"code":"operator_request_not_permitted","message":"refused"}), Some("not_permitted")),
        (FrameType::Response, json!({"op":"operator.confirm","outcome":"other"}), Some("not_confirmed")),
        (FrameType::Error, json!({"code":"operator_summary_invalid","message":"refused"}), Some("summary_invalid")),
        (FrameType::Error, json!({"code":"operator_declined","message":"refused","detail":{"reason":"caller_cancelled"}}), Some("cancelled")),
    ].into_iter().enumerate() {
        let (writer, mut outgoing) = mpsc::channel(8);
        let corr = 7 + index as u64;
        start(&f, &writer, corr, grant_params(&offer, first_pick(&offer))).await;
        let check = confirmation(&mut outgoing, FIRST_CALENDAR).await;
        check_reply(&f, check, kind, answer);
        let expected = match reason {
            None => refusal("operator_confirmation_declined"),
            Some(reason) => json!({"outcome":"operator_confirmation_unavailable","detail":{"reason":reason}}),
        };
        assert_eq!(reply(&mut outgoing, corr).await, expected);
        assert_no_effect(&f, ABILITY);
        let entries = audit(&f).await;
        assert_eq!(entries.len(), index + 1);
        assert_eq!(entries[index]["outcome"], expected["outcome"]);
        assert_eq!(entries[index]["reason"].as_str(), reason);
    }
}

#[tokio::test]
async fn management_cancel_after_confirmation_cannot_commit() {
    let mut f = Fixture::new();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    cerebellum_ability_service::for_tests::ability::set_before_grant_commit(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(Arc::new({
            let (entered, release) = (entered.clone(), release.clone());
            move || {
                let (entered, release) = (entered.clone(), release.clone());
                Box::pin(async move {
                    entered.notify_one();
                    release.notified().await;
                })
            }
        })),
    );
    let offer = choices(&f, ABILITY).await;
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_CALENDAR).await;
    allow(&f, check);
    tokio::time::timeout(HANG_GUARD, entered.notified())
        .await
        .unwrap();
    crate::handle_frame(
        frame(FrameType::Cancel, 19, 1, 7, Value::Null),
        &writer,
        &f.planes,
    )
    .await
    .unwrap();
    release.notify_one();
    assert_eq!(reply(&mut outgoing, 7).await, refusal("cancelled"));
    assert!(f.planes.routes.get(19, 1).is_some());
    assert_no_effect(&f, ABILITY);
    let audit = audit(&f).await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["outcome"], "confirmed");
}

#[tokio::test]
async fn restart_drain_keeps_the_grant_in_flight_through_its_terminal_reply() {
    let f = Fixture::new();
    let offer = choices(&f, ABILITY).await;
    let (writer, mut outgoing) = mpsc::channel(1);
    start(&f, &writer, 7, grant_params(&offer, first_pick(&offer))).await;
    let check = confirmation(&mut outgoing, FIRST_CALENDAR).await;
    // Hold the writer full while the arbiter tries to forward the withdrawal and reply.
    writer
        .send(frame(FrameType::Pong, 0, 0, 123, Value::Null))
        .await
        .unwrap();
    crate::handle_frame(
        frame(
            FrameType::Push,
            0,
            0,
            0,
            json!({"op":"module.draining","reason":"restart","deadline_ms":123}),
        ),
        &writer,
        &f.planes,
    )
    .await
    .unwrap();
    assert!(f.planes.drain_notice.get().is_some());
    assert!(f.planes.health.oldest_in_flight_instant().is_some());
    assert_eq!(recv(&mut outgoing).await.header.ty, FrameType::Pong);
    let withdrawal = recv(&mut outgoing).await;
    assert_eq!(
        (withdrawal.header.ty, withdrawal.header.corr),
        (FrameType::Cancel, check)
    );
    assert_eq!(reply(&mut outgoing, 7).await, refusal("module_draining"));
    tokio::time::timeout(HANG_GUARD, async {
        while f.planes.health.oldest_in_flight_instant().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_no_effect(&f, ABILITY);
    let audit = audit(&f).await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["reason"], "cancelled");
}

#[tokio::test]
async fn settings_grant_and_an_open_turn_on_card_only_commit_once_in_either_order() {
    for settings_first in [true, false] {
        let f = Fixture::new();
        let service = ScriptedCingulate::new().accept_execution_reports();
        service.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_pick_layers: false,
            card_presence: true,
            no_expiry: true,
            answer_uptime: false,
            option_group: true,
            single_use: false,
            secret_use_approval: false,
            transient_preview_once: false,
            option_presence: false,
            deny_revoke_check: false,
            card_check_setting: false,
            permissions_sign: false,
            option_grant: false,
            own_cards: false,
            history_removals: None,
            history_given: None,
            card_words: false,
            withdraw_person_stopped: false,
        }));
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let scope = ScopeStamp::new(
            principal("prefrontal"),
            "turn-on-session",
            1,
            ScopeKind::Head,
        )
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(AGENT.into())))
        .with_owner_authorized(true);
        let (live, _guard) = inbound_call(Some(&scope));
        let mut session = desk.session(&live).await.unwrap();
        let pkg = parse_builtin(builtin_manifest(Token::Calendar)).unwrap();
        let version = AbilityVersion::from_package(&pkg);
        let facts = desktop();
        let source = f
            .planes
            .ability_pick_source()
            .for_call(&facts, Arc::new(TerminalArbiter::new(request(json!({})))));
        let offered =
            OfferedPicks::read_attended_miss(&session, source.clone(), &version.reach, |_| None)
                .await
                .unwrap();
        let ask = "el_ability";
        service.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": ask})),
        );
        let filed = f
            .store()
            .file_turn_on_with_identity(&mut session, &pkg, offered, None, None)
            .await
            .unwrap();
        let settlement = TurnOnSettlement {
            grants: f.store(),
            resolve: crate::ability_grants::turn_on::OfferLookup::Live(
                f.planes.management.abilities.read_offers(),
            ),
            choices: &source,
            publish: &|change| f.planes.calls.events.ability_access_changed(change),
            catalog: None,
        };
        let offer = choices(&f, ABILITY).await;
        let settings_pick = json!({"calendar":[offer["sections"][0]["options"][1]["id"]]});
        let (writer, mut outgoing) = mpsc::channel(8);
        start(&f, &writer, 7, grant_params(&offer, settings_pick)).await;
        let check = confirmation(&mut outgoing, SECOND_CALENDAR).await;
        if settings_first {
            allow(&f, check);
            assert_eq!(
                reply(&mut outgoing, 7).await,
                json!({"result":{"state":"granted"}})
            );
        }

        service.then(
            wire::CONSENT_AWAIT,
            Reply::Result(json!({
                "elicitation_id": ask, "state": "answered", "answered_choice_id": "allow",
                "presence": "verified", "picks_digest": filed.offered.picks_digest,
                "selections": first_pick(&offer),
            })),
        );
        let CallAnswer::Covered { row, stamp } = settlement
            .await_filed(
                &mut session,
                &filed,
                Duration::from_secs(60),
                std::future::pending(),
            )
            .await
        else {
            panic!("the parked call must proceed under the winning grant")
        };
        let expected = if settings_first { "other" } else { "live" };
        assert_eq!(row.picks.stores[Token::Calendar.as_str()], [expected]);
        assert_eq!(stamp.generation, 1);
        if !settings_first {
            allow(&f, check);
            assert_eq!(reply(&mut outgoing, 7).await, refusal("ability_changed"));
        }
        let after = f.store().snapshot(AGENT, ABILITY).unwrap();
        assert_eq!(after.row.as_ref(), Some(row.as_ref()));
        assert_eq!(after.stamp, stamp);
        assert_eq!(
            notices(&f),
            [json!({"agent_id":AGENT,"ability":ABILITY,"state":"granted"})]
        );
    }
}
