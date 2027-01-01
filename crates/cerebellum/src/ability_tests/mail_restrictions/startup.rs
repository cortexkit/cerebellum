use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
};

use cortexkit_bus_client::BucketItem;
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    session::{ModuleControlRequest, ModuleControlResponse},
    BindIdentity, Frame, FrameType, Principal, RouteTarget, PROTOCOL_VERSION,
};
use subc_transport::{
    connection_file,
    frame_io::{read_frame, write_frame},
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpListener, TcpStream},
    sync::mpsc,
    task::JoinHandle,
    time::timeout,
};

use crate::{
    ability::counting_mail_plane,
    ability_grants::{AbilityGrants, GuardRefusal},
    cingulate_client::{desk::ConsentDesk, ScriptedCingulate},
    mail_restrictions::{
        for_tests::{access, cutoff, inventory, Peer, Reply, A, HARD, ID, LIMITED, UNKNOWN},
        watch::for_tests::{self as fake_bus, Dial, Driver},
        ACCESS, ACK, RESTRICTIONS,
    },
    module_runtime::{self, RegistryInputs},
    test_support::HANG_GUARD,
    ModuleConfig, ModuleEnding,
};
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::{sync::Notify, time::sleep};

const B: &str = "fixture-alfonso";
const MAIL: &str = "@cortexkit/ability-mail";
const SECOND_MACHINE_ID: &str = "02020202020202020202020202020202";
const HARDWARE: &str = "03030303030303030303030303030303";

struct Module {
    daemon: TcpStream,
    run: JoinHandle<ModuleEnding>,
    dial: mpsc::UnboundedReceiver<Dial>,
    store: Arc<AbilityGrants>,
    read_mail: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// The panic names the line that waited, which an `async fn` can't.
#[track_caller]
fn bounded<T>(
    future: impl std::future::Future<Output = T>,
) -> impl std::future::Future<Output = T> {
    let waited = std::panic::Location::caller();
    async move {
        timeout(HANG_GUARD, future)
            .await
            .unwrap_or_else(|_| panic!("startup test timed out at {waited}"))
    }
}

fn limits_file(home: &Path) -> PathBuf {
    cerebellum_core::format_floor::module_directory(home).join("mail-restrictions/limits.json")
}

fn fixture_peer() -> Peer {
    let peer = Peer::default();
    peer.inventory(inventory(1, &[(A, 1, true)]));
    peer.access(A, access(1, 1, true, "here", 0));
    peer.access(B, access(1, 0, false, "here", 0));
    set_receipt(&peer, Reply::Body(ack(1)));
    peer
}

fn ack(revision: u64) -> Value {
    json!({"acked": true, "restriction_revision": revision.to_string()})
}

fn set_receipt(peer: &Peer, receipt: Reply) {
    peer.0.lock().unwrap().ack.insert(A.into(), receipt);
}

#[track_caller]
fn until(mut condition: impl FnMut() -> bool) -> impl std::future::Future<Output = ()> {
    bounded(async move {
        while !condition() {
            sleep(Duration::from_millis(5)).await;
        }
    })
}

impl Module {
    async fn start(home: &Path, peer: &Peer, field: Option<Value>) -> Self {
        let path = home.join("connection.json");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let conn = subc_transport::ConnectionInfo {
            schema: connection_file::SCHEMA_VERSION,
            wire_version: None,
            endpoints: vec![subc_transport::Endpoint {
                host: "127.0.0.1".into(),
                port,
            }],
            key: connection_file::generate_key().unwrap(),
            daemon_id: connection_file::generate_daemon_id().unwrap(),
            pid: std::process::id(),
            daemon_ver: "test".into(),
        };
        connection_file::write_atomic(&path, &conn).unwrap();
        let config = ModuleConfig {
            connection_file_path: path,
            module_id: "cerebellum".into(),
            health: Default::default(),
            agent_cursor: false,
            browser: Default::default(),
        };
        let (bus, dial) = fake_bus::shared();
        let registry = RegistryInputs::for_test(bus, Arc::new(peer.clone()));
        let store = Arc::new(AbilityGrants::at_data_home(home, Some(HARDWARE.into())));
        let (plane, read_mail) = counting_mail_plane();
        let read_mail = Arc::new(read_mail);
        let prepare = {
            let store = store.clone();
            move |planes: &mut crate::Planes| {
                store
                    .mail_call_records_opened(planes.calls.opened_without_error())
                    .unwrap();
                let mut management = crate::management::ManagementPlane::new(Arc::new(
                    crate::computer_capability::apps::PlatformResolver::new(),
                ));
                management.abilities.ability_grants = Some(store);
                management.abilities.abilities = Arc::new(plane);
                planes.management = Arc::new(management);
                let desk = ScriptedCingulate::new().accept_execution_reports();
                planes.consent = Arc::new(ConsentDesk::new(Arc::new(desk)));
            }
        };
        let run = tokio::spawn(module_runtime::run(
            config,
            prepare,
            None,
            None,
            Some(registry),
        ));
        let (mut daemon, _) = bounded(listener.accept()).await.unwrap();
        drop(listener);
        bounded(subc_transport::authenticate_server(
            &mut daemon,
            &conn.key,
            &conn.daemon_id,
            "test",
            HANG_GUARD,
        ))
        .await
        .unwrap();
        let hello = bounded(read_frame(&mut daemon)).await.unwrap().unwrap();
        assert_eq!(hello.header.ty, FrameType::Hello);
        assert_eq!(
            String::from_utf8_lossy(&hello.body).contains("mail-source/v1"),
            cfg!(mail_source_reviewed)
        );
        let mut hello_ack =
            json!({"negotiated_ver": PROTOCOL_VERSION, "subc_ops": [], "subc_capabilities": []});
        if let Some(value) = field {
            hello_ack["machine_id"] = value;
        }
        send(
            &mut daemon,
            FrameType::HelloAck,
            0,
            hello.header.corr,
            hello_ack,
        )
        .await;
        Self {
            daemon,
            run,
            dial,
            store,
            read_mail,
        }
    }

    async fn watch(&mut self) -> Driver {
        fake_bus::connect(bounded(self.dial.recv()).await.unwrap())
    }

    async fn bind(&mut self, channel: u16, owner: &str) {
        let principal = Principal::Reserved {
            module_id: "prefrontal".into(),
        };
        let scope = ScopeStamp::new(
            principal.clone(),
            format!("startup-head-{channel}"),
            1,
            ScopeKind::Head,
        )
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_delegates(true)
                .with_agent_id(Some(owner.into())),
        );
        let bind = ModuleControlRequest::RouteBind {
            role_versions: None,
            call_mode: None,
            route_channel: channel,
            epoch: 1,
            target: RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
            identity: BindIdentity::new("startup-fixture", "session"),
            principal: Some(principal),
            scope: Some(scope),
            consumer_capabilities: None,
            admission_facts: None,
        };
        send(
            &mut self.daemon,
            FrameType::Request,
            0,
            u64::from(channel),
            serde_json::to_value(bind).unwrap(),
        )
        .await;
        let reply = self.reply(0, u64::from(channel)).await;
        assert!(
            matches!(
                serde_json::from_slice::<ModuleControlResponse>(&reply.body),
                Ok(ModuleControlResponse::RouteBindAck {})
            ),
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
    }

    async fn request(&mut self, channel: u16, corr: u64) {
        send(
            &mut self.daemon,
            FrameType::Request,
            channel,
            corr,
            json!({
                "name": "ability_use",
                "arguments": {"ability": MAIL, "action": "messages.list", "input": {"mailbox": "first"}}
            }),
        )
        .await;
    }

    async fn call(&mut self, channel: u16, corr: u64) -> Value {
        self.request(channel, corr).await;
        let reply = self.reply(channel, corr).await;
        serde_json::from_slice(&reply.body).unwrap()
    }

    async fn reply(&mut self, channel: u16, corr: u64) -> Frame {
        bounded(async {
            loop {
                let reply = read_frame(&mut self.daemon)
                    .await
                    .unwrap()
                    .expect("module ended before the reply");
                if reply.header.channel == channel && reply.header.corr == corr {
                    assert_eq!(
                        reply.header.ty,
                        FrameType::Response,
                        "{}",
                        String::from_utf8_lossy(&reply.body)
                    );
                    return reply;
                }
            }
        })
        .await
    }

    async fn end(mut self) {
        self.daemon.shutdown().await.unwrap();
        assert!(matches!(
            bounded(self.run).await.unwrap(),
            ModuleEnding::Disconnected(Ok(()))
        ));
    }
}

async fn send(stream: &mut TcpStream, ty: FrameType, channel: u16, corr: u64, body: Value) {
    let frame = Frame::build(
        ty,
        crate::control_flags(),
        channel,
        u32::from(channel != 0),
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap();
    bounded(write_frame(stream, &frame)).await.unwrap();
}

fn seed(home: &Path) {
    use cerebellum_ability::{
        package::{builtin_manifest, parse_builtin},
        tokens::Token,
    };
    let version = crate::ability_grants::turn_on::AbilityVersion::from_package(
        &parse_builtin(builtin_manifest(Token::Mail)).unwrap(),
    );
    let grants = home.join("cortexkit/cerebellum/journal/ability-grants.json");
    std::fs::create_dir_all(grants.parent().unwrap()).unwrap();
    std::fs::write(grants, serde_json::to_vec(&json!({"format":1,"rows":[{
        "agent_id":B,"ability":MAIL,"reach":version.reach,"reach_digest":version.reach_digest,
        "acts_allowed":false,"picks":{"apps":[],"sites":[],"stores":{(Token::Mail.as_str()):["first"]}},
        "granted_at_ms":1,"machine_uuid":HARDWARE
    }]})).unwrap()).unwrap();
}

async fn open(
    driver: &mut Driver,
) -> mpsc::UnboundedSender<Result<BucketItem, cortexkit_bus_client::Error>> {
    fake_bus::open(bounded(driver.opens.recv()).await.unwrap())
}

fn assert_mail(reply: &Value) {
    assert!(reply["result"]["items"].is_array(), "{reply}");
}

fn assert_refusal(reply: &Value, refusal: GuardRefusal) {
    assert_eq!(reply["outcome"], refusal.code(), "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");
}

fn marker(items: &mpsc::UnboundedSender<Result<BucketItem, cortexkit_bus_client::Error>>) {
    items
        .send(Ok(BucketItem::Put {
            key: "mail".into(),
            revision: 1,
            value: b"synthetic-publisher-1".as_slice().into(),
        }))
        .unwrap();
}

#[tokio::test]
async fn i1_authenticated_hello_uses_service_identity_not_hardware() {
    let home = ScratchDir::new("mail-hello-valid");
    seed(home.path());
    let peer = fixture_peer();
    let mut module = Module::start(home.path(), &peer, Some(json!(ID))).await;
    let mut driver = module.watch().await;
    module.bind(1, B).await;
    assert_refusal(&module.call(1, 21).await, UNKNOWN);
    assert!(!(module.read_mail)());
    let _items = open(&mut driver).await;
    until(|| module.store.mail_ack_confirmed_for_test(A, 1)).await;
    assert_mail(&module.call(1, 22).await);
    assert!((module.read_mail)());
    assert_eq!(peer.count(ACK), 1);
    module.end().await;
}

#[tokio::test]
async fn i1_missing_null_and_malformed_identity_cannot_allow_lift_or_acknowledge() {
    for field in [None, Some(Value::Null), Some(json!("not-a-machine-id"))] {
        let home = ScratchDir::new("mail-hello-unidentified");
        seed(home.path());
        let peer = fixture_peer();
        let mut module = Module::start(home.path(), &peer, field).await;
        let mut driver = module.watch().await;
        let items = open(&mut driver).await;
        module.bind(1, B).await;
        module.bind(2, A).await;
        until(|| limits_file(home.path()).exists()).await;
        let limits = std::fs::read(limits_file(home.path())).unwrap();
        assert_refusal(&module.call(2, 20).await, LIMITED);
        let refused = module.call(1, 21).await;
        assert_refusal(&refused, HARD);
        assert!(refused.get("retryable").is_none(), "{refused}");
        assert!(!(module.read_mail)());

        peer.inventory(inventory(2, &[(A, 2, false)]));
        peer.access(A, access(2, 2, false, "here", 0));
        let before = peer.count(RESTRICTIONS);
        marker(&items);
        until(|| peer.count(RESTRICTIONS) > before).await;
        assert!(matches!(
            module.store.fresh_mail_answer(A, cutoff()).await,
            Err(LIMITED)
        ));
        assert_refusal(&module.call(2, 22).await, LIMITED);
        assert_eq!(std::fs::read(limits_file(home.path())).unwrap(), limits);
        assert_eq!(peer.count(ACK), 0);
        module.end().await;
    }
}

#[tokio::test]
async fn i1_wrong_hello_field_type_still_ends_the_handshake() {
    for field in [json!({"id": ID}), json!(1)] {
        let home = ScratchDir::new("mail-hello-invalid-type");
        let peer = fixture_peer();
        let mut module = Module::start(home.path(), &peer, Some(field)).await;
        let ending = bounded(module.run).await.unwrap();
        assert!(matches!(
            ending,
            ModuleEnding::Disconnected(Err(crate::ModuleError::Json(_)))
        ));
        assert!(module.dial.try_recv().is_err());
        assert_eq!(peer.count(RESTRICTIONS), 0);
        assert!(!limits_file(home.path()).exists());
    }
}

#[tokio::test]
async fn i2_eof_cancels_the_outstanding_release_and_receipt_then_new_hello_starts_closed() {
    let home = ScratchDir::new("mail-hello-eof");
    seed(home.path());
    let peer = fixture_peer();
    let ack_gate = Arc::new(Notify::new());
    set_receipt(&peer, Reply::Held(ack_gate.clone(), ack(1)));
    let mut module = Module::start(home.path(), &peer, Some(json!(ID))).await;
    let mut driver = module.watch().await;
    let _items = open(&mut driver).await;
    until(|| peer.count(ACK) == 1).await;
    let release_gate = Arc::new(Notify::new());
    let answer = access(1, 0, false, "here", 0);
    peer.0.lock().unwrap().next_access.insert(
        B.into(),
        VecDeque::from([
            Reply::Body(answer.clone()),
            Reply::Held(release_gate.clone(), answer),
        ]),
    );
    module.bind(1, B).await;
    module.request(1, 31).await;
    until(|| peer.0.lock().unwrap().next_access[B].is_empty()).await;
    assert!((module.read_mail)(), "the read reached its release check");
    let dropped = peer.0.lock().unwrap().dropped_routes;
    module.daemon.shutdown().await.unwrap();
    until(|| peer.0.lock().unwrap().dropped_routes >= dropped + 2).await;
    release_gate.notify_one();
    ack_gate.notify_one();
    bounded(async {
        while let Some(frame) = read_frame(&mut module.daemon).await.unwrap() {
            if frame.header.corr == 31 {
                let reply: Value = serde_json::from_slice(&frame.body).unwrap();
                assert_refusal(&reply, UNKNOWN);
            }
        }
    })
    .await;
    assert!(matches!(
        bounded(module.run).await.unwrap(),
        ModuleEnding::Disconnected(Ok(()))
    ));
    assert!(!module.store.mail_ack_settled_for_startup_test(A));
    // A store keeps the limits file open, and Windows can't replace it then.
    // The program that restarts is gone by now, so its store has to be, too.
    let ended = Arc::downgrade(&module.store);
    drop((module.store, module.read_mail, module.daemon, module.dial));
    until(|| ended.strong_count() == 0).await;

    let peer = fixture_peer();
    let mut restarted = Module::start(home.path(), &peer, Some(json!(SECOND_MACHINE_ID))).await;
    let mut next = restarted.watch().await;
    restarted.bind(1, B).await;
    assert_refusal(&restarted.call(1, 32).await, UNKNOWN);
    assert_eq!(peer.count(ACK), 0);
    let _items = open(&mut next).await;
    until(|| restarted.store.mail_ack_confirmed_for_test(A, 1)).await;
    assert_mail(&restarted.call(1, 33).await);
    assert_eq!(peer.count(ACK), 1);
    restarted.end().await;
}

#[tokio::test]
async fn o1_another_owner_reads_during_first_write_failure_and_lost_receipt() {
    let home = ScratchDir::new("mail-hello-first-writer");
    seed(home.path());
    let peer = fixture_peer();
    set_receipt(&peer, Reply::Lost);
    let mut module = Module::start(home.path(), &peer, Some(json!(ID))).await;
    let mut driver = module.watch().await;
    module.bind(1, B).await;
    module.bind(2, A).await;
    module.store.fail_first_mail_limits_write(true);
    let (here, paused) = tokio::sync::oneshot::channel();
    let (resume, wait) = std::sync::mpsc::channel();
    module.store.before_mail_limits_write_for_test(move || {
        here.send(()).unwrap();
        wait.recv_timeout(HANG_GUARD).unwrap();
    });
    let _items = open(&mut driver).await;
    bounded(paused).await.unwrap();
    assert!(limits_file(home.path())
        .with_file_name("format-floor.json")
        .exists());
    assert!(!limits_file(home.path()).exists());
    assert_refusal(&module.call(2, 41).await, LIMITED);
    assert_mail(&module.call(1, 42).await);
    resume.send(()).unwrap();
    until(|| module.store.mail_writer_idle_for_test()).await;
    assert!(!limits_file(home.path()).exists());
    assert_mail(&module.call(1, 43).await);
    assert_eq!(peer.count(ACK), 0);

    module.store.fail_first_mail_limits_write(false);
    until(|| peer.count(ACK) > 0).await;
    assert!(!module.store.mail_ack_settled_for_startup_test(A));
    assert_refusal(&module.call(2, 44).await, LIMITED);
    assert_mail(&module.call(1, 45).await);
    set_receipt(&peer, Reply::Body(ack(1)));
    until(|| module.store.mail_ack_confirmed_for_test(A, 1)).await;
    assert!(peer
        .0
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|(method, _)| *method == ACK)
        .all(|(_, params)| params["agent_id"] == A));
    assert!(peer.count(ACK) >= 2);
    assert_eq!(peer.count(RESTRICTIONS), 1);
    module.end().await;
}

#[tokio::test]
async fn u1_registry_without_current_read_methods_never_authorizes_at_startup() {
    for missing in [RESTRICTIONS, ACCESS] {
        let home = ScratchDir::new("mail-hello-old-registry");
        seed(home.path());
        let peer = Peer::default();
        if missing == RESTRICTIONS {
            peer.access(B, access(1, 0, false, "here", 0));
        } else {
            peer.inventory(inventory(1, &[]));
        }
        let mut module = Module::start(home.path(), &peer, Some(json!(ID))).await;
        let mut driver = module.watch().await;
        let _items = open(&mut driver).await;
        until(|| peer.count(RESTRICTIONS) > 0).await;
        module.bind(1, B).await;
        assert_refusal(&module.call(1, 21).await, UNKNOWN);
        assert!(peer.count(missing) > 0);
        assert_eq!(peer.count(ACK), 0);
        assert!(!(module.read_mail)());
        module.end().await;
    }
}

#[cfg(all(app_commands_reviewed, mail_reviewed))]
#[tokio::test]
async fn k5_bus_reconnect_keeps_the_native_drain_and_failed_settlement() {
    use crate::{
        ability_tests::ability::CommandHarness,
        ability_use::host_command::mail::tests::{Fake, Step},
        journal::call_records::CallRecords,
    };
    use cortexkit_bus_client::ConnectionState;
    use std::{
        num::NonZeroU64,
        sync::{atomic::Ordering, Mutex},
    };

    const OWNER: &str = CommandHarness::OWNER;
    assert_ne!(OWNER, A);
    let home = ScratchDir::new("mail-hello-bus-reconnect");
    CommandHarness::save_existing(
        &AbilityGrants::at_data_home(home.path(), Some(HARDWARE.into())),
        OWNER,
    );
    let peer = fixture_peer();
    peer.access(OWNER, access(1, 0, false, "here", 0));
    let mut module = Module::start(home.path(), &peer, Some(json!(ID))).await;
    let mut driver = module.watch().await;
    let _items = open(&mut driver).await;
    until(|| module.store.mail_ack_confirmed_for_test(A, 1)).await;

    let entered = Arc::new(Notify::new());
    let (resume, wait) = std::sync::mpsc::channel::<()>();
    let wait = Mutex::new(wait);
    let mut fake = Fake::default();
    let native_wait = entered.clone();
    fake.after_issue = Some(Arc::new(move |step| {
        if step == Step::Save {
            native_wait.notify_one();
            wait.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
        }
        None
    }));
    let mut command = CommandHarness::new(module.store.clone(), &fake, OWNER);
    let records = super::commands::TerminalFailure::default();
    command.use_records(CallRecords::open(
        Box::new(records.clone()),
        crate::wall_clock_ms(),
    ));
    let (writer, mut outgoing) = command
        .start("create_draft", Some("startup-reconnect-draft"))
        .await;
    bounded(entered.notified()).await;
    assert!(command.admitted().flights_for_test() > 0);

    let mut rows = [(A, 1, true), (OWNER, 1, true)];
    rows.sort_unstable_by_key(|row| row.0);
    peer.inventory(inventory(2, &rows));
    peer.access(A, access(2, 1, true, "here", 0));
    peer.access(OWNER, access(2, 1, true, "here", 0));
    peer.0
        .lock()
        .unwrap()
        .ack
        .insert(OWNER.into(), Reply::Body(ack(1)));
    driver
        .state
        .send_replace(ConnectionState::Reconnecting { since_unix_ms: 1 });
    until(|| !module.store.mail_ack_confirmed_for_test(A, 1)).await;
    driver.state.send_replace(ConnectionState::Connected);
    let _reopened = open(&mut driver).await;
    until(|| module.store.mail_ack_confirmed_for_test(A, 1)).await;
    assert_eq!(
        peer.count(ACK),
        2,
        "only the other owner confirmed across reconnect"
    );
    assert!(command.admitted().flights_for_test() > 0);
    // A's confirmation can come before this owner's access is read again. Until
    // then the owner is refused as unknown.
    until(|| module.store.mail_refusal(OWNER) == LIMITED).await;

    records.fail.store(true, Ordering::Release);
    command.cancel(&writer).await;
    let body = bounded(CommandHarness::receive(&mut outgoing)).await;
    assert_eq!(body["result"]["status"], "uncertain");
    assert!(records.rejected.load(Ordering::Acquire) > 0);
    resume.send(()).unwrap();
    until(|| command.admitted().flights_for_test() == 0).await;
    assert_eq!(command.admitted().command_write_for_test(), Some(false));
    assert!(!module
        .store
        .mail_limit_drained_for_test(OWNER, NonZeroU64::MIN));

    records.fail.store(false, Ordering::Release);
    driver
        .state
        .send_replace(ConnectionState::Reconnecting { since_unix_ms: 2 });
    until(|| !module.store.mail_ack_confirmed_for_test(A, 1)).await;
    driver.state.send_replace(ConnectionState::Connected);
    let _reopened = open(&mut driver).await;
    until(|| module.store.mail_ack_confirmed_for_test(A, 1)).await;
    assert_eq!(peer.count(ACK), 3);
    assert!(!module.store.mail_ack_settled_for_startup_test(OWNER));
    assert!(!module
        .store
        .mail_limit_drained_for_test(OWNER, NonZeroU64::MIN));
    assert!(
        module.dial.try_recv().is_err(),
        "ordinary bus recovery uses the same dial"
    );
    module.end().await;
}
