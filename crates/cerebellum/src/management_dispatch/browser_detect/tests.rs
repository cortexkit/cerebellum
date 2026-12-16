use super::*;
use crate::{
    browser_choice::{
        detection::DetectionHooks,
        resolution::{ResolutionBudget, ResolutionFailure, ResolutionWorkers, TEST_LOCK},
        BrowserProduct, BrowserSettings, PlaneInputs,
    },
    HealthState, JournalPersistence,
};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering::SeqCst},
        Arc,
    },
    time::Duration,
};
use subc_client_rs::config::{LayerValue, Schema, ValidationContext};
use subc_protocol::{
    call_mode::CallMode,
    config::{ConfigStatus, ConfigView, Layer},
    peer::OperatorApp,
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, FrameType, Principal, RouteTarget,
};

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    all(windows, windows_agent_browser_reviewed)
))]
mod bounds;
mod vectors;

pub(crate) const CHANNEL: u16 = 19;
pub(crate) const METHOD: &str = "browser.detect";

pub(crate) fn target() -> RouteTarget {
    RouteTarget::ManagementSurface {
        module_id: "cerebellum".into(),
    }
}

fn reserved(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

fn facts(principal: Principal, target: &RouteTarget) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("", ""),
        Some(principal),
        None,
        None,
        target,
    )
}

pub(crate) fn desktop() -> AcceptedBindFacts {
    let mut facts = facts(Principal::Direct, &target());
    facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    facts
}

pub(crate) fn view(mode: Option<&str>, status: ConfigStatus, launch_ms: u64) -> ConfigView {
    let declaration =
        crate::settings::config_declaration(std::path::Path::new("/fixture/cerebellum.jsonc"))
            .unwrap();
    let mut values = json!({"browser": {"launch_handshake_deadline_ms": launch_ms}});
    let malformed = mode.filter(|mode| !matches!(*mode, "off" | "automatic"));
    if let Some(mode) = mode {
        values["browser"]["mode"] = json!(if malformed.is_none() { mode } else { "off" });
    }
    let mut tuple = Schema::new(declaration.schema)
        .unwrap()
        .review_tuple(
            &[LayerValue::new(Layer::User, values)],
            &ValidationContext::new("cerebellum", None),
        )
        .unwrap();
    // Test malformed delivered modes as well as schema-valid ones, preserving
    // the mode's User source and every default the daemon would deliver.
    if let Some(mode) = malformed {
        tuple.effective["browser"]["mode"] = json!(mode);
    }
    ConfigView::new(1, tuple.effective, tuple.sources, vec![], status)
}

pub(crate) fn planes(browser: BrowserSettings) -> Planes {
    let planes = Planes::with_browser_state_impl(
        Arc::new(HealthState::new()),
        JournalPersistence::Isolated,
        None,
        None,
        PlaneInputs::new(browser, true),
    );
    planes.routes.insert(CHANNEL, 1, desktop());
    planes
}

pub(crate) fn inject(
    planes: &mut Planes,
    supported: bool,
    resolve: impl Fn(BrowserProduct, ResolutionBudget) -> Result<(), ResolutionFailure>
        + Send
        + Sync
        + 'static,
) {
    planes.browser_detection_for_test = Some(TestDetector {
        hooks: DetectionHooks {
            supported,
            workers: ResolutionWorkers::shared(),
        },
        resolve: Arc::new(resolve),
    });
}

pub(crate) fn request(corr: u64, body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        CHANNEL,
        1,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

pub(crate) fn query(corr: u64) -> Frame {
    request(corr, json!({"method": METHOD, "params": {}}))
}

async fn exchange(planes: &Planes, frame: Frame) -> Frame {
    let header = frame.header;
    let (writer, mut outgoing) = mpsc::channel(8);
    Box::pin(crate::handle_route_request(frame, &writer, planes))
        .await
        .unwrap();
    let reply = outgoing
        .try_recv()
        .expect("one terminal reply on the route");
    assert_eq!(reply.header.corr, header.corr);
    assert_eq!(reply.header.channel, header.channel);
    assert_eq!(reply.header.epoch, header.epoch);
    assert!(outgoing.try_recv().is_err());
    reply
}

pub(crate) fn body(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}

pub(crate) async fn query_reply(planes: &Planes) -> Frame {
    let reply = exchange(planes, query(7)).await;
    assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
    reply
}

pub(crate) fn status(status: &str) -> Value {
    if status == "detected" {
        json!({"result":{"status":"detected","product":"Google Chrome"}})
    } else {
        json!({"result":{"status":status}})
    }
}

#[tokio::test]
async fn off_and_explicit_take_precedence_over_a_missing_detector() {
    let _serial = TEST_LOCK.lock().await;
    for mode in [None, Some("off")] {
        let startup =
            crate::settings::StartupSettings::from_view(&view(mode, ConfigStatus::Unstamped, 700))
                .unwrap();
        let mut planes = planes(startup.browser);
        assert!(planes.launch_service.is_none());
        inject(&mut planes, false, |_, _| {
            panic!("Off must never inspect an installation")
        });
        assert_eq!(body(&query_reply(&planes).await), status("off"));
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "linux",
        all(windows, windows_agent_browser_reviewed)
    ))]
    {
        let explicit = crate::BrowserSurface::Available(Planes::short_test_browser_config());
        let mut planes = planes(BrowserSettings {
            choice: BrowserChoice::Explicit(explicit),
            ..Default::default()
        });
        inject(&mut planes, true, |_, _| {
            panic!("the Explicit fixture is not Automatic")
        });
        assert_eq!(body(&query_reply(&planes).await), status("off"));
    }
    ResolutionWorkers::shared().wait_until_idle().await;
}

#[tokio::test]
async fn only_attested_unscoped_desktop_may_detect_before_session_resolution() {
    use crate::journal::call_records::{Begin, ScopeIdentity};

    let _serial = TEST_LOCK.lock().await;
    let startup = crate::settings::StartupSettings::from_view(&view(
        Some("automatic"),
        ConfigStatus::Unstamped,
        700,
    ))
    .unwrap();
    let mut planes = planes(startup.browser);
    let supported = crate::browser_build_admits();
    let starts = Arc::new(AtomicUsize::new(0));
    if supported {
        inject(&mut planes, supported, {
            let starts = starts.clone();
            move |product, _| {
                assert_eq!(product, BrowserProduct::ChromeStable);
                starts.fetch_add(1, SeqCst);
                Ok(())
            }
        });
    } else {
        assert!(planes.launch_service.is_none());
    }

    let stamp = |owner, kind| ScopeStamp::new(owner, "other-scope", 1, kind);
    let pending = ScopeIdentity::from_stamp(&stamp(reserved("prefrontal"), ScopeKind::Head));
    let now = crate::wall_clock_ms();
    assert!(matches!(
        planes.calls.begin_scoped(
            "reserved:prefrontal",
            "test-key",
            "other-conversation",
            Some(pending.clone()),
            now
        ),
        Begin::Execute(_)
    ));
    planes
        .calls
        .hold_consent("reserved:prefrontal", "test-key", "untouched-card", now)
        .unwrap();

    let mut agent = desktop();
    agent.acts_as_agent = true;
    let mut attested = desktop();
    attested.agent_project_id_attested = true;
    let mut flow = desktop();
    flow.flow_id = Some("flow".into());
    let mut codemode = desktop();
    codemode.codemode_head = Some(Box::new(desktop()));
    let mut program = desktop();
    program.call_mode = CallMode::Codemode;
    let mut other_app = desktop();
    other_app.operator_app = Some(OperatorApp::new("other-desktop", 42));
    let mut wrong_principal = desktop();
    wrong_principal.principal = Some(reserved("fed-app:test"));
    let scoped = desktop().with_scope(Some(stamp(Principal::Direct, ScopeKind::Head)));
    let flow_scoped = desktop().with_scope(Some(
        stamp(Principal::Direct, ScopeKind::Ephemeral)
            .with_attributes(ScopeAttributes::new().with_flow_id(Some("flow".into()))),
    ));
    let worker = facts(reserved("prefrontal"), &target())
        .with_scope(Some(stamp(reserved("prefrontal"), ScopeKind::Worker)));
    planes.routes.insert(CHANNEL, 1, scoped.clone());
    let unchanged = exchange(
        &planes,
        request(7, json!({"method":"ability_access.get","params":null})),
    )
    .await;
    assert_eq!(
        body(&unchanged),
        json!({"outcome":"invalid_request","detail":{"field":"/params","reason":"wrong_type"}})
    );
    for (name, caller) in [
        ("unstamped", facts(Principal::Direct, &target())),
        ("acts as agent", agent),
        ("agent project attested", attested),
        ("flow", flow),
        ("flow scope", flow_scoped),
        ("codemode head", codemode),
        ("program", program),
        ("worker", worker),
        ("phone", facts(reserved("fed-phone:test"), &target())),
        ("prefrontal", facts(reserved("prefrontal"), &target())),
        ("alternate principal", wrong_principal),
        ("other Direct app", other_app),
        ("non-flow scope", scoped),
    ] {
        planes.routes.insert(CHANNEL, 1, caller);
        for request in [
            query(7),
            request(7, json!({"method":METHOD, "params":null})),
        ] {
            let reply = exchange(&planes, request).await;
            assert_eq!(reply.header.ty, FrameType::Response, "{name}");
            assert_eq!(
                body(&reply),
                json!({"outcome":"operator_authority_required"}),
                "{name}"
            );
        }
    }
    planes
        .routes
        .insert(CHANNEL, 1, facts(Principal::Direct, &target()));
    let forged = exchange(
        &planes,
        request(
            7,
            json!({"method":METHOD,"params":{"operator_app":{"app":"alfonso-desktop","pid":42}}}),
        ),
    )
    .await;
    assert_eq!(forged.header.ty, FrameType::Response);
    assert_eq!(
        body(&forged),
        json!({"outcome":"operator_authority_required"})
    );

    for module in ["broca", "cingulate"] {
        planes
            .routes
            .insert(CHANNEL, 1, facts(reserved(module), &target()));
        let reply = exchange(&planes, query(7)).await;
        assert_eq!(reply.header.ty, FrameType::Error, "{module}");
        assert_eq!(body(&reply)["code"], "principal_denied", "{module}");
    }
    planes.routes.insert(
        CHANNEL,
        1,
        facts(
            reserved("broca"),
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        ),
    );
    let reply = exchange(&planes, query(7)).await;
    assert_eq!(reply.header.ty, FrameType::Error);
    assert_eq!(body(&reply)["code"], "principal_denied");
    let mut agent_data = facts(reserved("entorhinal"), &target());
    agent_data.surface = crate::RouteSurface::AgentData;
    planes.routes.insert(CHANNEL, 1, agent_data.clone());
    let reply = exchange(&planes, query(7)).await;
    let (tx, mut rx) = mpsc::channel(1);
    crate::agent_data::handle(&query(7), &tx, &agent_data, &planes)
        .await
        .unwrap();
    let agent_data_reply = rx.try_recv().unwrap();
    assert_eq!(reply.header.ty, FrameType::Error);
    assert_eq!(reply.body, agent_data_reply.body);
    let mut not_bound = query(7);
    not_bound.header.epoch += 1;
    let reply = exchange(&planes, not_bound).await;
    assert_eq!(reply.header.ty, FrameType::Error);
    assert_eq!(body(&reply)["code"], "route_not_bound");

    planes.routes.insert(CHANNEL, 1, desktop());
    for (request_body, field, reason) in [
        (json!({"method":METHOD}), "/params", "missing_field"),
        (
            json!({"method":METHOD,"params":null}),
            "/params",
            "wrong_type",
        ),
        (
            json!({"method":METHOD,"params":[]}),
            "/params",
            "wrong_type",
        ),
        (
            json!({"method":METHOD,"params":{"a~/":0,"z":1}}),
            "/a~0~1",
            "unknown_field",
        ),
    ] {
        let reply = exchange(&planes, request(7, request_body)).await;
        assert_eq!(reply.header.ty, FrameType::Response);
        assert_eq!(
            body(&reply),
            json!({"outcome":"invalid_request","detail":{"field":field,"reason":reason}})
        );
    }
    let reply = exchange(
        &planes,
        request(
            7,
            json!({"method":METHOD,"params":{},"operator_app":{"app":"alfonso-desktop"}}),
        ),
    )
    .await;
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(
        body(&reply),
        json!({"outcome":"invalid_request","context":null,"session":null,"detail":{"field":"operator_app","reason_code":"unknown_field"}})
    );
    assert_eq!(starts.load(SeqCst), 0);
    assert!(planes.calls.has_pending_scope(&pending));

    assert!(crate::dispatchable_management_operation(METHOD));
    assert!(!ability_access::is_operation(METHOD));
    assert!(desktop().identity.conversation_key.is_empty());
    assert_eq!(
        body(&query_reply(&planes).await),
        status(if supported { "detected" } else { "unsupported" })
    );
    assert_eq!(starts.load(SeqCst), usize::from(supported));
    assert!(planes.calls.has_pending_scope(&pending));
    tokio::time::timeout(
        Duration::from_secs(5),
        ResolutionWorkers::shared().wait_until_idle(),
    )
    .await
    .unwrap();
}
