use super::*;
use crate::image_resolve_v2::{answer_scope_describe, live_scope, scope_of};
use cerebellum::browser::fill::{
    Approval, LoginMaterial, LoginVaultFeatures, LoginVaultFeaturesFuture, SecretUseAnswer,
    SecretUseRefusalReason, VaultCard,
};
use cerebellum::login_capture::secret_use::encode_params;
use cerebellum::vault_transport::production_login_material_source;
use std::sync::atomic::{AtomicUsize, Ordering};
use subc_control::{CatalogEntry, ClientControlRequest, ClientControlResponse};
use subc_protocol::manifest::CapabilityDeclarations;
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeStamp};
use subc_transport::connection_file::{self, ConnectionInfo, Endpoint, SCHEMA_VERSION};
use subc_transport::{authenticate_server, read_frame, write_frame};
use tokio::net::TcpListener;

const WORKERS: &str = "secret-workers-choice/v1";
const EDIT: &str = "secret-edit/v1";
const ANNOUNCES: &str = "consent-detach-vault/v1";
const OLD_REMEDY: &str = "This saved login is for another site. Check that you're on the right one. If you are, ask the person to save this login for this site too, under another name.";
const EDIT_REMEDY: &str = "This saved login is for another site. Check that you're on the right one. If you are, ask the person to add this site to the saved login.";

struct ObservingVault {
    catalog: Arc<dyn LoginMaterialSource>,
    reads: AtomicUsize,
    calls: Mutex<Vec<Value>>,
    replies: Mutex<VecDeque<SecretUseAnswer>>,
}

impl LoginMaterialSource for ObservingVault {
    fn features(&self) -> LoginVaultFeaturesFuture<'_> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.catalog.features()
    }

    fn secret_use(&self, request: &SecretUseRequest) -> SourceFuture<'_> {
        let received = serde_json::from_slice(&encode_params(request)).unwrap();
        self.calls.lock().unwrap().push(received);
        let answer = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("vault answer");
        Box::pin(async move { Ok(answer) })
    }
}

async fn setup(
    catalog: Arc<dyn LoginMaterialSource>,
    replies: impl IntoIterator<Item = SecretUseAnswer>,
) -> (Fixture, Arc<ObservingVault>) {
    let vault = Arc::new(ObservingVault {
        catalog,
        reads: AtomicUsize::new(0),
        calls: Mutex::default(),
        replies: Mutex::new(replies.into_iter().collect()),
    });
    let fixture = fixture_with_source(
        Page::default(),
        VaultState::default(),
        Duration::from_secs(600),
        Some(vault.clone()),
    )
    .await;
    assert_eq!(vault.reads.load(Ordering::Relaxed), 0);
    (fixture, vault)
}

fn released() -> SecretUseAnswer {
    SecretUseAnswer::Released(LoginMaterial {
        username: USERNAME.to_owned().into(),
        password: PASSWORD.to_owned().into(),
        totp: None,
        sign_in: false,
    })
}

fn wrong_site() -> SecretUseAnswer {
    SecretUseAnswer::Refused {
        reason: Some(SecretUseRefusalReason::OtherDestination),
    }
}

fn catalog_entry(module: &str, provides: &[&str]) -> CatalogEntry {
    CatalogEntry::new(module, vec![], vec![]).with_capabilities(Some(CapabilityDeclarations {
        provides: provides.iter().map(|name| (*name).to_owned()).collect(),
        requires: vec![],
        must_never_reach: vec![],
    }))
}

/// Answer one real catalog request. With no declaration to send, leave the
/// connection open until the caller stops waiting.
async fn answer_catalog(listener: TcpListener, info: ConnectionInfo, provides: Option<&[&str]>) {
    answer_catalog_of("claustrum", listener, info, provides).await;
}

async fn answer_catalog_of(
    module: &str,
    listener: TcpListener,
    info: ConnectionInfo,
    provides: Option<&[&str]>,
) {
    let (mut stream, _) = listener.accept().await.unwrap();
    authenticate_server(
        &mut stream,
        &info.key,
        &info.daemon_id,
        &info.daemon_ver,
        HANG_GUARD,
    )
    .await
    .unwrap();
    let request = read_frame(&mut stream).await.unwrap().unwrap();
    assert_eq!(
        serde_json::from_slice::<ClientControlRequest>(&request.body).unwrap(),
        ClientControlRequest::CatalogList {
            module_id: Some(module.into())
        }
    );
    if let Some(provides) = provides {
        // Declarations from another module must not count.
        let reply = ClientControlResponse::CatalogList {
            generation: 1,
            modules: vec![
                catalog_entry(module, provides),
                catalog_entry("another-module", &[WORKERS, EDIT, ANNOUNCES]),
            ],
            subc_ops: vec![],
        };
        let frame = Frame::build_with_version(
            request.header.ver,
            FrameType::Response,
            request.header.flags,
            0,
            0,
            request.header.corr,
            serde_json::to_vec(&reply).unwrap(),
        )
        .unwrap();
        write_frame(&mut stream, &frame).await.unwrap();
    }
    assert!(read_frame(&mut stream).await.unwrap().is_none());
}

async fn catalog_at(path: &std::path::Path) -> (TcpListener, ConnectionInfo) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = ConnectionInfo {
        schema: SCHEMA_VERSION,
        wire_version: None,
        endpoints: vec![Endpoint {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
        }],
        key: vec![0x42; 32],
        daemon_id: [0x21; 16],
        pid: std::process::id(),
        daemon_ver: "0.49.0".into(),
    };
    connection_file::write_atomic(path, &info).unwrap();
    (listener, info)
}

#[tokio::test]
async fn fill_login_uses_only_the_vaults_declared_features() {
    for (provides, coverage, remedy) in [
        (&[][..], "scope", OLD_REMEDY),
        (&[WORKERS][..], "agent_and_workers", OLD_REMEDY),
        (&[EDIT][..], "scope", EDIT_REMEDY),
        (&[WORKERS, EDIT][..], "agent_and_workers", EDIT_REMEDY),
    ] {
        let scratch = cortexkit_test_support::ScratchDir::new("login-vault-features");
        let path = scratch.path().join("connection.json");
        let (listener, info) = catalog_at(&path).await;
        let catalog = production_login_material_source(path, "cerebellum".into());
        let (fixture, vault) = setup(catalog, [wrong_site()]).await;
        let (reply, ()) = tokio::time::timeout(HANG_GUARD, async {
            tokio::join!(
                fixture.fill(false),
                answer_catalog(listener, info, Some(provides))
            )
        })
        .await
        .expect("fill and catalog finish");
        assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
        assert_eq!(reply["detail"]["reason_code"], "login_unavailable");
        assert_eq!(reply["detail"]["reason"], "other_destination");
        assert_eq!(reply["remedy"], remedy, "{provides:?}");
        assert_coverage(&vault, &[coverage]);
    }
}

#[tokio::test]
async fn fill_login_still_asks_with_scope_when_the_catalog_times_out() {
    let scratch = cortexkit_test_support::ScratchDir::new("login-vault-catalog-timeout");
    let path = scratch.path().join("connection.json");
    let (listener, info) = catalog_at(&path).await;
    let catalog = production_login_material_source(path, "cerebellum".into());
    let (fixture, vault) = setup(catalog, [released()]).await;
    let (reply, ()) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(fixture.fill(false), answer_catalog(listener, info, None))
    })
    .await
    .expect("a silent catalog must not block a login");
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_coverage(&vault, &["scope"]);
}

struct NewVault;

impl LoginMaterialSource for NewVault {
    fn features(&self) -> LoginVaultFeaturesFuture<'_> {
        Box::pin(std::future::ready(LoginVaultFeatures {
            workers_choice: true,
            edit: true,
        }))
    }

    fn secret_use(&self, _: &SecretUseRequest) -> SourceFuture<'_> {
        panic!("the observing vault supplies the reply")
    }
}

fn assert_coverage(vault: &ObservingVault, coverage: &[&str]) {
    let calls = vault.calls.lock().unwrap();
    let received: Vec<_> = calls
        .iter()
        .map(|call| call["coverage"].as_str().unwrap())
        .collect();
    assert_eq!(received, coverage);
    assert_eq!(vault.reads.load(Ordering::Relaxed), 1);
}

#[derive(Debug, Clone, Copy)]
enum Caller {
    Worker,
    Automation,
    WorkerProgram,
}

#[tokio::test]
async fn fill_login_keeps_workers_automations_and_worker_programs_on_scope() {
    for caller in [Caller::Worker, Caller::Automation, Caller::WorkerProgram] {
        let (fixture, vault) = setup(Arc::new(NewVault), [released()]).await;
        let arguments = fixture.fill_arguments(false).await;
        let mut facts = fixture
            .planes
            .routes
            .accepted_bind_for_test(CHANNEL, EPOCH)
            .unwrap();
        let head = facts.scope.clone().unwrap();
        let parent = scope_of(&head);
        match caller {
            Caller::Automation => facts.flow_id = Some("test-flow".into()),
            Caller::Worker | Caller::WorkerProgram => {
                facts.scope = Some(
                    ScopeStamp::new(head.owner.clone(), "test-worker", 1, ScopeKind::Worker)
                        .with_owner_authorized(true)
                        .with_attributes(
                            ScopeAttributes::new().with_on_behalf_of_agent(Some(AGENT.into())),
                        )
                        .with_parent(Some(parent.clone()))
                        .with_parent_state(Some(ParentState::Linked)),
                );
                if matches!(caller, Caller::WorkerProgram) {
                    facts.call_mode = subc_protocol::call_mode::CallMode::Codemode;
                    facts.scope.as_mut().unwrap().attributes.run_id =
                        Some("test-worker-run".into());
                }
            }
        }
        let stamp = serde_json::to_value(facts.scope.as_ref().unwrap()).unwrap();
        fixture.planes.routes.insert_for_test(CHANNEL, EPOCH, facts);
        let fill = fixture.call("browser.fill_login", arguments);
        let reply = if matches!(caller, Caller::Automation) {
            fill.await
        } else {
            let (writer, mut output) = mpsc::channel(8);
            assert!(fixture.planes.scopes.control.connect(&writer));
            let (reply, ()) = tokio::join!(
                fill,
                answer_scope_describe(
                    &fixture.planes,
                    &writer,
                    &mut output,
                    &parent,
                    live_scope(&head)
                )
            );
            reply
        };
        assert_eq!(reply["outcome"], "ok", "{caller:?}: {reply}");
        assert_coverage(&vault, &["scope"]);
        assert_eq!(vault.calls.lock().unwrap()[0]["stamp"], stamp, "{caller:?}");
    }
}

#[tokio::test]
async fn fill_login_reuses_one_catalog_read_after_approval() {
    let approval = SecretUseAnswer::ApprovalRequired(Approval {
        request_id: "req_vault_1".into(),
        statement_b64url: "eyJsb2dpbiI6IndvcmstbG9naW4ifQ".into(),
        expires_at_ms: 4_102_444_800_000,
    });
    let (fixture, vault) = setup(Arc::new(NewVault), [approval, wrong_site()]).await;
    fixture
        .carrier()
        .queue(vault_approval_answer("req_vault_1", "allow"));
    let reply = fixture.fill(false).await;
    assert_eq!(reply["remedy"], EDIT_REMEDY, "{reply}");
    assert_coverage(&vault, &["agent_and_workers", "agent_and_workers"]);
}

/// A vault that asks the person itself, with the production reading of whether
/// Approvals announces the answer.
struct AskingSource {
    approvals: Arc<dyn LoginMaterialSource>,
    reads: AtomicUsize,
    answered: bool,
}

impl LoginMaterialSource for AskingSource {
    fn secret_use(&self, _: &SecretUseRequest) -> SourceFuture<'_> {
        Box::pin(async {
            Ok(if self.answered {
                released()
            } else {
                SecretUseAnswer::VaultAsksPerson(Some(VaultCard {
                    request_id: "req_vault_1".into(),
                    expires_at_ms: 4_102_444_800_000,
                }))
            })
        })
    }

    fn announces_answers(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        self.approvals.announces_answers()
    }
}

async fn asking(path: std::path::PathBuf, answered: bool) -> (Fixture, Arc<AskingSource>) {
    let source = Arc::new(AskingSource {
        approvals: production_login_material_source(path, "cerebellum".into()),
        reads: AtomicUsize::new(0),
        answered,
    });
    let fixture = fixture_with_source(
        Page::default(),
        VaultState::default(),
        Duration::from_secs(600),
        Some(source.clone()),
    )
    .await;
    (fixture, source)
}

#[tokio::test]
async fn a_call_that_stops_waiting_promises_a_message_only_if_approvals_sends_one() {
    const UNANNOUNCED: &str = "The person has been asked to allow this saved login and hasn't answered yet. Call fill_login again after they've answered; no message tells you when.";
    const ANNOUNCED: &str = "The person has been asked to allow this saved login and hasn't answered yet. You'll get a message when they have. If they allow it, open the sign-in page again if it has closed, and call fill_login again.";
    for (provides, remedy) in [
        (Some(&["other/v1", ANNOUNCES][..]), ANNOUNCED),
        (Some(&["consent-detach-vault/v10"][..]), UNANNOUNCED),
        (None, UNANNOUNCED),
    ] {
        let scratch = cortexkit_test_support::ScratchDir::new("login-approvals-features");
        let path = scratch.path().join("connection.json");
        let (listener, info) = catalog_at(&path).await;
        let (fixture, source) = asking(path, false).await;
        let arguments = fixture.fill_arguments(false).await;
        let (frame, ()) = tokio::time::timeout(HANG_GUARD, async {
            tokio::join!(
                fixture.send(
                    json!({"name": "browser.fill_login", "arguments": arguments}),
                    Some(Duration::from_millis(200)),
                ),
                answer_catalog_of("cingulate", listener, info, provides)
            )
        })
        .await
        .expect("the call ends even if Approvals is silent");
        let reply = reply_body(&frame);
        assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
        assert_eq!(reply["detail"]["reason_code"], "login_approval_not_given");
        assert_eq!(reply["detail"]["decision"], "waiting", "{reply}");
        assert_eq!(reply["remedy"], remedy, "{provides:?}");
        assert_eq!(source.reads.load(Ordering::Relaxed), 1);
        assert!(fixture.planes.browser.result_schema_findings().is_empty());
    }
}

#[tokio::test]
async fn a_fill_that_doesnt_wait_never_asks_whether_answers_are_announced() {
    let scratch = cortexkit_test_support::ScratchDir::new("login-approvals-unread");
    let (fixture, source) = asking(scratch.path().join("connection.json"), true).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    assert_eq!(source.reads.load(Ordering::Relaxed), 0);
}
