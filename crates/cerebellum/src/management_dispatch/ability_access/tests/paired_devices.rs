//! Connected Devices routes as the daemon really binds them: principal
//! `reserved:callosum`, a `fed-phone:` or `fed-app:` harness with a 32-digit
//! lowercase hex fingerprint, and `peer_build: "production"` only for a phone
//! whose production build the daemon attested. Every id here is synthetic.

use super::grant::{
    allow, assert_no_effect, check_reply, confirmation, recv, FIRST_CALENDAR as SUMMARY,
};
use super::*;
use crate::test_support::HANG_GUARD;

pub(super) fn production() -> RouteBindPeer {
    RouteBindPeer::new().with_peer_build(Some("production".into()))
}

/// A fixture with no route bound yet, so a refused bind leaves none.
pub(super) fn unbound() -> Fixture {
    let fixture = Fixture::new();
    fixture.planes.routes.remove(19, 1).unwrap();
    fixture
}

pub(super) async fn bind_device(
    f: &Fixture,
    harness: &str,
    stamps: RouteBindPeer,
) -> (FrameType, Value) {
    let identity = BindIdentity::new(harness, "settings");
    bind_as(
        &f.planes,
        Some(callosum()),
        identity,
        target(),
        stamps,
        None,
    )
    .await
}

fn assert_bound(f: &Fixture, (ty, reply): (FrameType, Value), device: PairedDevice) {
    assert_eq!(ty, FrameType::Response, "{reply}");
    let route = f.planes.routes.get(19, 1).expect("bound route");
    assert_eq!(route.paired_device, Some(device));
}

fn assert_refused(f: &Fixture, (ty, reply): (FrameType, Value), case: &str) {
    assert_eq!(ty, FrameType::Error, "{case}: {reply}");
    assert_eq!(reply["code"], "principal_denied", "{case}");
    assert!(f.planes.routes.get(19, 1).is_none(), "{case}: route bound");
}

async fn send(f: &Fixture, writer: &mpsc::Sender<Frame>, body: Value) {
    crate::handle_frame(request(body), writer, &f.planes)
        .await
        .unwrap();
}

async fn route_reply(outgoing: &mut mpsc::Receiver<Frame>) -> Value {
    let reply = recv(outgoing).await;
    let header = &reply.header;
    assert_eq!(
        (header.ty, header.channel, header.epoch, header.corr),
        (FrameType::Response, 19, 1, 7),
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    serde_json::from_slice(&reply.body).unwrap()
}

/// Read choices over the route and start a grant of the first offered pick,
/// returning once the daemon has been asked to confirm on this same route.
async fn start_grant(f: &Fixture) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>, u64) {
    let offer = call(&f.planes, CHOICES, params(CHOICES)).await["result"].clone();
    let section = &offer["sections"][0];
    let picks = json!({section["key"].as_str().unwrap(): [section["options"][0]["id"]]});
    let (writer, mut outgoing) = mpsc::channel(8);
    let params = json!({
        "agent_id": AGENT, "ability": ABILITY,
        "reach_digest": offer["reach_digest"], "picks": picks,
    });
    send(f, &writer, json!({"method": GRANT, "params": params})).await;
    let check = confirmation(&mut outgoing, SUMMARY).await;
    (writer, outgoing, check)
}

async fn settle(f: &Fixture) {
    tokio::time::timeout(HANG_GUARD, async {
        while f.planes.health.oldest_in_flight_instant().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

fn assert_never_granted(outgoing: &mut mpsc::Receiver<Frame>) {
    while let Ok(frame) = outgoing.try_recv() {
        let body: Value = serde_json::from_slice(&frame.body).unwrap_or(Value::Null);
        assert!(body.get("result").is_none(), "{body}");
    }
}

#[tokio::test]
async fn a_callosum_bind_for_a_paired_phone_reaches_ability_settings() {
    let f = unbound();
    let (ty, reply) = bind_device(&f, PHONE_HARNESS, production()).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    let reply = call(&f.planes, CHOICES, params(CHOICES)).await;
    assert!(reply["result"]["sections"].is_array(), "{reply}");
    let reply = call(&f.planes, LIST, params(LIST)).await;
    assert!(reply["result"]["abilities"].is_array(), "{reply}");
}

#[tokio::test]
async fn paired_phone_and_app_grant_after_same_route_confirmation_and_revoke() {
    for (harness, stamps, device) in [
        (PHONE_HARNESS, production(), PairedDevice::ProductionPhone),
        (APP_HARNESS, RouteBindPeer::new(), PairedDevice::App),
    ] {
        let f = unbound();
        assert_bound(&f, bind_device(&f, harness, stamps).await, device);
        let (_writer, mut outgoing, check) = start_grant(&f).await;
        assert!(f.store().snapshot(AGENT, ABILITY).unwrap().row.is_none());
        allow(&f, check);
        assert_eq!(
            route_reply(&mut outgoing).await,
            json!({"result":{"state":"granted"}}),
            "{device:?}"
        );
        assert!(f.store().snapshot(AGENT, ABILITY).unwrap().row.is_some());
        let history = f.planes.consent_drain.history.pending_for_test();
        let [given] = history.as_slice() else {
            panic!("expected only a given report")
        };
        let place = if device == PairedDevice::ProductionPhone {
            "phone"
        } else {
            "paired_computer"
        };
        assert_eq!(
            given["by"],
            json!({
                "place":place, "device":harness.split_once(':').unwrap().1, "verified":true
            })
        );
        assert!(given.get("given_at_ms").is_some());
        assert_eq!(
            call(&f.planes, REVOKE, params(REVOKE)).await,
            json!({"result":{"state":"none"}})
        );
        assert_eq!(
            f.planes.calls.events.drain_queued_access_changes(),
            [
                json!({"agent_id":AGENT,"ability":ABILITY,"state":"granted"}),
                json!({"agent_id":AGENT,"ability":ABILITY,"state":"none"}),
            ],
            "{device:?}"
        );
    }
}

#[tokio::test]
async fn only_local_choices_that_may_ask_start_os_setup() {
    let mut replies = Vec::new();
    for (harness, stamps) in [
        (PHONE_HARNESS, production()),
        (APP_HARNESS, RouteBindPeer::new()),
    ] {
        let mut f = unbound();
        Arc::get_mut(&mut f.planes.management)
            .unwrap()
            .abilities
            .abilities =
            crate::ability_tests::readers::for_readers::for_access_setup_tests(false).into();
        let (ty, reply) = bind_device(&f, harness, stamps).await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        replies.push(call(&f.planes, CHOICES, params(CHOICES)).await);
        f.planes.routes.insert(19, 1, desktop());
        let local = call(&f.planes, CHOICES, params(CHOICES)).await;
        assert_eq!(local["outcome"], "ability_setup_declined", "{local}");
        for (ask, outcome) in [
            (json!(true), "ability_setup_declined"),
            (json!(false), "ability_store_unavailable"),
            (json!("no"), "invalid_request"),
        ] {
            let mut quiet = params(CHOICES);
            quiet["ask"] = ask;
            let reply = call(&f.planes, CHOICES, quiet).await;
            assert_eq!(reply["outcome"], outcome, "{reply}");
            if outcome == "ability_store_unavailable" {
                replies.push(reply);
            }
        }
    }
    assert_eq!(replies[0]["outcome"], "ability_store_unavailable");
    assert!(replies.iter().all(|reply| *reply == replies[0]));
    // Only reading the choices can raise the question.
    let f = unbound();
    f.planes.routes.insert(19, 1, desktop());
    for method in [LIST, GRANT, REVOKE] {
        let mut with_ask = params(method);
        with_ask["ask"] = json!(false);
        let reply = call(&f.planes, method, with_ask).await;
        assert_eq!(reply["detail"]["field"], "/ask", "{method}: {reply}");
    }
}

#[tokio::test]
async fn only_the_exact_fingerprint_grammar_binds() {
    let hex = "0123456789abcdef0123456789abcdef";
    for harness in [
        "fed-phone:00000000000000000000000000000000".to_owned(),
        "fed-phone:abcdefabcdefabcdefabcdefabcdefab".to_owned(),
        format!("fed-app:{hex}"),
    ] {
        let f = unbound();
        let stamps = if harness.starts_with("fed-app:") {
            RouteBindPeer::new()
        } else {
            production()
        };
        let (ty, reply) = bind_device(&f, &harness, stamps).await;
        assert_eq!(ty, FrameType::Response, "{harness}: {reply}");
    }
    let f = unbound();
    for kind in ["fed-phone", "fed-app"] {
        for harness in [
            format!("{kind}:{}", &hex[1..]),
            format!("{kind}:{hex}0"),
            format!("{kind}:{}", hex.to_uppercase()),
            format!("{kind}:{}g", &hex[1..]),
            format!("{kind}:{}-", &hex[1..]),
            format!("{kind}:"),
            kind.to_owned(),
            format!("{kind}:{hex} "),
            format!(" {kind}:{hex}"),
            format!("{}:{hex}", kind.to_uppercase()),
            format!("{kind}:{kind}:{hex}"),
            format!("{kind}-{hex}"),
        ] {
            for stamps in [production(), RouteBindPeer::new()] {
                assert_refused(&f, bind_device(&f, &harness, stamps).await, &harness);
            }
        }
    }
    for harness in [
        format!("fed-computer:{hex}"),
        format!("fed-sim:{hex}"),
        format!("fed-simulator:{hex}"),
        hex.to_owned(),
        "test".to_owned(),
        String::new(),
    ] {
        assert_refused(&f, bind_device(&f, &harness, production()).await, &harness);
    }
}

#[tokio::test]
async fn a_device_harness_from_any_other_principal_admits_no_device() {
    let f = unbound();
    for principal in [
        Some(principal(PHONE_HARNESS)),
        Some(principal(APP_HARNESS)),
        Some(principal("fed-phone:test")),
        Some(principal("callosum-x")),
        Some(principal("Callosum")),
        Some(principal("callosum ")),
        Some(principal("subc-mcp")),
        Some(Principal::Unverified),
        None,
    ] {
        for harness in [PHONE_HARNESS, APP_HARNESS] {
            let identity = BindIdentity::new(harness, "settings");
            let reply = bind_as(
                &f.planes,
                principal.clone(),
                identity,
                target(),
                production(),
                None,
            )
            .await;
            assert_refused(&f, reply, &format!("{principal:?} {harness}"));
        }
    }
    // First-party principals still bind as themselves; the harness lends them
    // no device standing, so they get no settings change and no confirmation.
    for principal in [Principal::Direct, principal("prefrontal")] {
        for harness in [PHONE_HARNESS, APP_HARNESS] {
            let identity = BindIdentity::new(harness, "settings");
            let (ty, reply) = bind_as(
                &f.planes,
                Some(principal.clone()),
                identity,
                target(),
                production(),
                None,
            )
            .await;
            assert_eq!(ty, FrameType::Response, "{reply}");
            assert_eq!(f.planes.routes.get(19, 1).unwrap().paired_device, None);
            for method in [CHOICES, GRANT] {
                assert_eq!(
                    call(&f.planes, method, params(method)).await,
                    refusal("operator_authority_required"),
                    "{principal:?} {harness} {method}"
                );
            }
        }
    }
    assert_no_effect(&f, ABILITY);
}

#[tokio::test]
async fn stamps_scope_and_surface_decide_what_a_device_bind_admits() {
    let f = unbound();
    for stamp in ["production", "development"] {
        let stamps = RouteBindPeer::new().with_peer_build(Some(stamp.into()));
        assert_refused(&f, bind_device(&f, APP_HARNESS, stamps).await, stamp);
    }
    let desktop_app = Some(OperatorApp::new("alfonso-desktop", 42));
    for harness in [PHONE_HARNESS, APP_HARNESS] {
        let stamps = RouteBindPeer::new().with_operator_app(desktop_app.clone());
        assert_refused(&f, bind_device(&f, harness, stamps).await, "operator app");
        // The stamps each device binds with when valid, so the scope or the
        // surface alone decides each refusal below.
        let valid = if harness == APP_HARNESS {
            RouteBindPeer::new()
        } else {
            production()
        };
        let scope = ScopeStamp::new(callosum(), "settings", 1, ScopeKind::Head);
        let identity = BindIdentity::new(harness, "settings");
        let reply = bind_as(
            &f.planes,
            Some(callosum()),
            identity,
            target(),
            valid.clone(),
            Some(scope),
        )
        .await;
        assert_refused(&f, reply, "scoped");
        let identity = BindIdentity::new(harness, "settings");
        let tools = RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        };
        let reply = bind_as(&f.planes, Some(callosum()), identity, tools, valid, None).await;
        assert_refused(&f, reply, "tool route");
    }
    // A phone without the daemon's production stamp may only read access.
    for stamps in [
        RouteBindPeer::new(),
        RouteBindPeer::new().with_peer_build(Some("development".into())),
    ] {
        let f = unbound();
        let reply = bind_device(&f, PHONE_HARNESS, stamps).await;
        assert_bound(&f, reply, PairedDevice::UnprovenPhone);
        let list = call(&f.planes, LIST, params(LIST)).await;
        assert!(list["result"]["abilities"].is_array(), "{list}");
        for method in [CHOICES, GRANT, REVOKE] {
            assert_eq!(
                call(&f.planes, method, params(method)).await,
                refusal("operator_authority_required"),
                "{method}"
            );
        }
        assert_no_effect(&f, ABILITY);
    }
}

#[tokio::test]
async fn a_paired_device_reaches_no_other_operation() {
    for (harness, stamps) in [
        (PHONE_HARNESS, production()),
        (APP_HARNESS, RouteBindPeer::new()),
    ] {
        let f = unbound();
        let (ty, reply) = bind_device(&f, harness, stamps).await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        for method in [GET, GUIDES] {
            assert_eq!(
                call(&f.planes, method, params(method)).await,
                refusal("operator_authority_required"),
                "{harness} {method}"
            );
        }
        for method in [
            crate::permissions::LIST,
            crate::permissions::REVOKE,
            crate::management::CLEAR_LAUNCH_RECOVERY,
            crate::management::DETECT_BROWSER,
            cortexkit_role_tool_display::DISPLAY_READ,
        ] {
            let (ty, reply) =
                exchange(&f.planes, request(json!({"method": method, "params": {}}))).await;
            assert_eq!(ty, FrameType::Error, "{harness} {method}: {reply}");
            assert_eq!(reply["code"], "principal_denied", "{harness} {method}");
        }
        for name in [
            "browser_use",
            "computer_use",
            cortexkit_role_tool_display::DISPLAY_READ,
        ] {
            let (_, reply) =
                exchange(&f.planes, request(json!({"name": name, "arguments": {}}))).await;
            assert_eq!(
                reply["outcome"], "invalid_request",
                "{harness} {name}: {reply}"
            );
        }
        assert_no_effect(&f, ABILITY);
    }
}

#[tokio::test]
async fn a_failed_confirmation_grants_nothing_and_publishes_no_notice() {
    for (harness, stamps) in [
        (PHONE_HARNESS, production()),
        (APP_HARNESS, RouteBindPeer::new()),
    ] {
        let f = unbound();
        let (ty, reply) = bind_device(&f, harness, stamps).await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        let (_writer, mut outgoing, check) = start_grant(&f).await;
        let declined = json!({"code":"operator_declined","message":"refused","detail":{}});
        check_reply(&f, check, FrameType::Error, declined);
        let reply = route_reply(&mut outgoing).await;
        assert!(reply.get("result").is_none(), "{harness}: {reply}");
        assert_no_effect(&f, ABILITY);
    }
}

#[tokio::test]
async fn a_stopped_or_closed_route_never_approves_a_pending_grant() {
    for close in [false, true] {
        for (harness, stamps) in [
            (PHONE_HARNESS, production()),
            (APP_HARNESS, RouteBindPeer::new()),
        ] {
            let f = unbound();
            let (ty, reply) = bind_device(&f, harness, stamps).await;
            assert_eq!(ty, FrameType::Response, "{reply}");
            let (writer, mut outgoing, check) = start_grant(&f).await;
            let ty = if close {
                FrameType::Goodbye
            } else {
                FrameType::Cancel
            };
            let stop = Frame::build(ty, crate::control_flags(), 19, 1, 7, Vec::new()).unwrap();
            crate::handle_frame(stop, &writer, &f.planes).await.unwrap();
            // A confirmation arriving after the stop must not commit anything.
            let confirmed = json!({"op":"operator.confirm", "outcome":"confirmed"});
            let late = Frame::build(
                FrameType::Response,
                crate::control_flags(),
                0,
                0,
                check,
                serde_json::to_vec(&confirmed).unwrap(),
            )
            .unwrap();
            crate::deliver_control_reply(&late, &f.planes);
            settle(&f).await;
            assert_never_granted(&mut outgoing);
            assert_no_effect(&f, ABILITY);
            assert_eq!(f.planes.routes.get(19, 1).is_none(), close, "{harness}");
        }
    }
}

/// A `route.bind` body for channel 19, epoch 1 on the management surface, as
/// the daemon encodes it, with `extra` JSON members appended as raw text so a
/// test can send a member twice or with a type the typed encoder cannot write.
fn raw_bind_body(
    principal: Principal,
    harness: &str,
    stamps: RouteBindPeer,
    extra: &str,
) -> Vec<u8> {
    let bind = ModuleControlRequest::RouteBind {
        principal: Some(principal),
        target: target(),
        route_channel: 19,
        epoch: 1,
        identity: BindIdentity::new(harness, "settings"),
        admission_facts: None,
        consumer_capabilities: None,
        scope: None,
        role_versions: None,
        call_mode: None,
    };
    let mut body = encode_route_bind(&bind, &stamps).unwrap();
    if !extra.is_empty() {
        assert_eq!(body.pop(), Some(b'}'));
        body.extend_from_slice(format!(",{extra}}}").as_bytes());
    }
    body
}

async fn bind_raw(f: &Fixture, body: Vec<u8>) -> (FrameType, Value) {
    let frame = Frame::build(FrameType::Request, crate::control_flags(), 0, 0, 3, body).unwrap();
    exchange(&f.planes, frame).await
}

#[tokio::test]
async fn null_mistyped_or_repeated_peer_stamps_refuse_both_paired_kinds() {
    // Controls: the same raw path binds each device when its stamps are well formed.
    for (harness, stamps, device) in [
        (PHONE_HARNESS, production(), PairedDevice::ProductionPhone),
        (
            PHONE_HARNESS,
            RouteBindPeer::new(),
            PairedDevice::UnprovenPhone,
        ),
        (APP_HARNESS, RouteBindPeer::new(), PairedDevice::App),
    ] {
        let f = unbound();
        let reply = bind_raw(&f, raw_bind_body(callosum(), harness, stamps, "")).await;
        assert_bound(&f, reply, device);
    }
    let f = unbound();
    for extra in [
        // Present as null: the daemon omits an unsent stamp and never sends null.
        r#""peer_build":null"#,
        r#""operator_app":null"#,
        r#""observed_peer":null"#,
        r#""caller":null"#,
        // The wrong type.
        r#""peer_build":5"#,
        r#""peer_build":true"#,
        r#""peer_build":["production"]"#,
        r#""peer_build":{}"#,
        r#""operator_app":"alfonso-desktop""#,
        r#""operator_app":5"#,
        // Repeated. The control request decoder accepts these envelopes, as
        // the `principal_denied` reply (not `unknown_control_op`) shows.
        r#""peer_build":"production","peer_build":"production""#,
        r#""peer_build":"development","peer_build":"production""#,
    ] {
        for harness in [PHONE_HARNESS, APP_HARNESS] {
            let body = raw_bind_body(callosum(), harness, RouteBindPeer::new(), extra);
            assert_refused(&f, bind_raw(&f, body).await, &format!("{harness} {extra}"));
        }
    }
    assert_no_effect(&f, ABILITY);
}

#[tokio::test]
async fn unreadable_peer_stamps_change_nothing_for_other_management_binds() {
    // On a direct route null leaves the operator stamp intact, but a type
    // error makes the entire set of peer facts unreadable.
    for (extra, expected) in [
        (r#""peer_build":null"#, json!({"result":{"state":"none"}})),
        (r#""peer_build":5"#, refusal("operator_authority_required")),
    ] {
        let f = unbound();
        let stamps =
            RouteBindPeer::new().with_operator_app(Some(OperatorApp::new("alfonso-desktop", 42)));
        let body = raw_bind_body(Principal::Direct, PHONE_HARNESS, stamps, extra);
        let (ty, reply) = bind_raw(&f, body).await;
        assert_eq!(ty, FrameType::Response, "{extra}: {reply}");
        let route = f.planes.routes.get(19, 1).unwrap();
        assert_eq!(route.paired_device, None);
        assert_eq!(route.peer_build, None, "{extra}");
        assert_eq!(call(&f.planes, GET, params(GET)).await, expected, "{extra}");
    }
}
