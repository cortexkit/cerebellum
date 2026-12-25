//! The calls on their routes: who may make them, and what they answer.

use subc_protocol::{BindIdentity, Frame, FrameType, Principal, RouteTarget};
use tokio::sync::mpsc;

use super::super::operations::{CAUGHT_UP, DELIVER, HELD};
use super::*;
use crate::authorization::COMPOSE;
use crate::test_support::HANG_GUARD;
use crate::{AcceptedBindFacts, Planes};

const SITE: &str = "https://www.example.com";

/// As `control.rs` keeps a route after its bind.
pub(super) fn route(module: &str) -> AcceptedBindFacts {
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("callosum-fleet", "callosum-fleet-guard"),
        Some(Principal::Reserved {
            module_id: module.into(),
        }),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    );
    facts.record_carrier = module == "callosum";
    facts
}

pub(super) fn planes(desk: &Desk) -> Planes {
    let mut planes = Planes::new(Arc::new(crate::HealthState::default()));
    let resolver = Arc::new(crate::management::PlatformResolver::new());
    let mut management = crate::management::ManagementPlane::new(resolver);
    management.email_rules = desk.rules.same();
    planes.management = Arc::new(management.with_agent_grants(desk.grants.clone()));
    planes
}

pub(super) async fn call(
    planes: &Planes,
    facts: AcceptedBindFacts,
    method: &str,
    params: Value,
) -> (FrameType, Value) {
    planes.routes.insert(8, 1, facts);
    let request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        8,
        1,
        1,
        json!({"method": method, "params": params})
            .to_string()
            .into_bytes(),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    crate::handle_route_request(request, &tx, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

fn permission(number: u64) -> Vec<u8> {
    Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")]).sign()
}

fn delivery(container: &[u8]) -> Value {
    json!({"container_b64url": URL_SAFE_NO_PAD.encode(container)})
}

#[tokio::test]
async fn connected_devices_delivers_reads_back_and_ends_the_pause() {
    let desk = Desk::new();
    let planes = planes(&desk);
    let ok = |reply: Value| (FrameType::Response, json!({"result": reply}));
    let container = permission(1);
    let reply = call(&planes, route("callosum"), DELIVER, delivery(&container)).await;
    assert_eq!(reply, ok(json!({})));
    assert!(
        !desk.allows(SITE, COMPOSE),
        "a new guard has to catch up first"
    );
    let caught_up = json!({"through": 43, "fleet_id": FLEET});
    let reply = call(&planes, route("callosum"), CAUGHT_UP, caught_up).await;
    assert_eq!(reply, ok(json!({})));
    assert!(desk.allows(SITE, COMPOSE));
    let reply = call(&planes, route("callosum"), HELD, json!({})).await;
    let held = json!({"containers_b64url": [URL_SAFE_NO_PAD.encode(&container)]});
    assert_eq!(reply, ok(held), "byte for byte as it came");
    let (kind, reply) = call(&planes, route("callosum"), HELD, json!({"cursor": "x"})).await;
    assert_eq!(
        (kind, &reply["code"]),
        (FrameType::Error, &json!("cursor_invalid"))
    );
}

#[tokio::test]
async fn only_connected_devices_itself_may_call_and_it_may_call_nothing_else() {
    let desk = Desk::ready().await;
    let planes = planes(&desk);
    let mut unbound = route("callosum");
    unbound.record_carrier = false;
    let mut phone = route("callosum");
    phone.paired_device = Some(cerebellum_core::identity::PairedDevice::ProductionPhone);
    for caller in [
        route("cingulate"),
        route("prefrontal"),
        route("plexus"),
        phone,
        unbound,
    ] {
        for (method, params) in [
            (DELIVER, delivery(&permission(1))),
            (HELD, json!({})),
            (CAUGHT_UP, json!({"through": 1, "fleet_id": FLEET})),
        ] {
            let who = format!("{:?} {:?}", caller.principal, caller.paired_device);
            let (kind, reply) = call(&planes, caller.clone(), method, params).await;
            assert_eq!(kind, FrameType::Error, "{who} {method}: {reply}");
        }
    }
    assert!(desk.grants.shared_rows().is_empty());
    for method in [
        crate::permissions::LIST,
        crate::permissions::REVOKE,
        crate::management::OPEN_GRANT,
        "unheard.of",
    ] {
        let (kind, reply) = call(&planes, route("callosum"), method, json!({})).await;
        assert_eq!(
            (kind, &reply["code"]),
            (FrameType::Error, &json!("principal_denied"))
        );
    }
}

#[test]
fn a_bind_for_records_is_admitted_to_the_management_surface_alone() {
    use super::super::operations::bind_admitted;
    use cerebellum_core::identity::PairedBind;
    let module_id = || "cerebellum".to_owned();
    let management = RouteTarget::ManagementSurface {
        module_id: module_id(),
    };
    assert!(bind_admitted(PairedBind::RecordCarrier, &management));
    for paired in [PairedBind::NotPaired, PairedBind::Refused] {
        assert!(!bind_admitted(paired, &management), "{paired:?}");
    }
    for target in [
        RouteTarget::ToolProvider {
            module_id: module_id(),
        },
        RouteTarget::InternalService {
            module_id: module_id(),
            service_id: cortexkit_role_agent_data::SERVICE_ID.into(),
        },
    ] {
        assert!(
            !bind_admitted(PairedBind::RecordCarrier, &target),
            "{target:?}"
        );
    }
}

#[tokio::test]
async fn a_computer_without_paired_computers_refuses_by_name_and_saves_nothing() {
    for (say, code) in [
        (Some(Value::Null), "no_current_fleet"),
        (None, "connected_devices_unavailable"),
    ] {
        let desk = Desk::new();
        match say {
            Some(fleet) => desk.devices.say(|book| book["fleet_id"] = fleet),
            None => desk.devices.go_silent(),
        }
        let planes = planes(&desk);
        for (method, params) in [
            (DELIVER, delivery(&permission(1))),
            (HELD, json!({})),
            (CAUGHT_UP, json!({"through": 1, "fleet_id": FLEET})),
        ] {
            let (kind, reply) = call(&planes, route("callosum"), method, params).await;
            assert_eq!(
                (kind, &reply["code"]),
                (FrameType::Error, &json!(code)),
                "{method}"
            );
            let message = reply["message"].as_str().unwrap();
            assert!(
                message.contains("ry again") || message.contains("then try"),
                "{message}"
            );
        }
        assert!(!desk.file().exists() && !desk.mark().exists());
    }
}

#[tokio::test]
async fn a_delivery_that_can_never_count_is_acknowledged_and_leaves_no_trace() {
    let desk = Desk::ready().await;
    let planes = planes(&desk);
    let saved = std::fs::read(desk.file()).unwrap();
    let mut elsewhere = Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]);
    elsewhere.computers = vec![ELSEWHERE.into()];
    let mut foreign = Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]);
    foreign.issuer = "plexus".into();
    let mut forged: Value = serde_json::from_slice(&permission(1)).unwrap();
    let other: Value = serde_json::from_slice(&permission(2)).unwrap();
    forged["signature"] = other["signature"].clone();
    for params in [
        json!({"container_b64url": "not base64!"}),
        delivery(b"{}"),
        delivery(&elsewhere.sign()),
        delivery(&foreign.sign()),
        delivery(forged.to_string().as_bytes()),
    ] {
        let reply = call(&planes, route("callosum"), DELIVER, params).await;
        assert_eq!(reply, (FrameType::Response, json!({"result": {}})));
    }
    assert_eq!(std::fs::read(desk.file()).unwrap(), saved);
    let (kind, reply) = call(&planes, route("callosum"), DELIVER, json!({})).await;
    assert_eq!(
        (kind, &reply["code"]),
        (FrameType::Error, &json!("invalid_params"))
    );
}

#[tokio::test]
async fn the_permissions_page_lists_a_shared_row_and_removes_it() {
    let desk = Desk::ready().await;
    let planes = planes(&desk);
    desk.deliver(&permission(1)).await.unwrap();
    let list = |params| {
        call(
            &planes,
            route("cingulate"),
            crate::permissions::LIST,
            params,
        )
    };
    let digest = desk.grants.shared_rows()[0].record().record_digest.clone();
    let row_id = format!("fleet:{}:0", id(1));
    let row = json!({
        "id": row_id,
        "agent_id": CEDAR,
        "holder": {"kind": "agent", "agent_id": CEDAR},
        "module": "cerebellum",
        "subject_label": "example.com and its subdomains: Browse",
        "scope": "site",
        "scope_label": "example.com and its subdomains in the Fonso browser. Only over HTTPS on the standard port (443).",
        "granted_at_ms": NOW - 999,
        "fleet": {
            "grant_id": id(1),
            "record_digest": digest,
            "row_key": row_key(CEDAR, EXAMPLE),
            "computers": [HERE, ELSEWHERE],
        },
    });
    let listed = |rows: Value| (FrameType::Response, json!({"grants": rows}));
    assert_eq!(list(json!({})).await, listed(json!([row])));
    assert_eq!(list(json!({"agent_id": CEDAR})).await, listed(json!([row])));
    assert_eq!(
        list(json!({"agent_id": "agent-marble"})).await,
        listed(json!([]))
    );

    let remove = || {
        call(
            &planes,
            route("cingulate"),
            crate::permissions::REVOKE,
            json!({"id": row_id}),
        )
    };
    assert_eq!(remove().await.1, json!({"outcome": "revoked"}));
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(remove().await.1, json!({"outcome": "not_found"}));
    assert_eq!(list(json!({})).await, listed(json!([])));
}

#[tokio::test]
async fn approvals_gets_the_signed_record_of_a_shared_row_as_it_came() {
    use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject};
    use crate::permissions::RECORD;
    let mut desk = Desk::ready().await;
    let container = permission(1);
    desk.deliver(&container).await.unwrap();
    let local = desk
        .grants
        .upsert(
            AgentGrant {
                id: String::new(),
                holder: cedar(),
                subject: GrantSubject::Domain("example.org".into()),
                browser_target: Some(BrowserTarget::AgentProfile),
                machine_uuid: "machine".into(),
                granted_at_ms: NOW,
                expires_at_ms: None,
                card_ref: Some("card".into()),
                max_level: COMPOSE,
                hazards: Vec::new(),
                team_id: None,
                designated_requirement: None,
            },
            NOW,
        )
        .unwrap();
    // Its delivery time ended long ago, and there is nobody to ask for keys.
    desk.clock.advance_ms(30 * DAY);
    desk.devices.go_silent();
    desk.restart();
    let planes = planes(&desk);
    let row = format!("fleet:{}:0", id(1));
    let ask = |module: &str, id: &str| call(&planes, route(module), RECORD, json!({"id": id}));
    assert_eq!(
        ask("cingulate", &row).await,
        (
            FrameType::Response,
            json!({
                "container_b64url": URL_SAFE_NO_PAD.encode(&container),
                "subject_names": {"browser": "the Fonso's own browser"},
            })
        )
    );
    for unknown in [local, id(1), format!("fleet:{}:1", id(1))] {
        let (kind, reply) = ask("cingulate", &unknown).await;
        assert_eq!(
            (kind, &reply["code"]),
            (FrameType::Error, &json!("not_found")),
            "{unknown}"
        );
    }
    for module in ["prefrontal", "plexus"] {
        let (kind, reply) = ask(module, &row).await;
        assert_eq!(kind, FrameType::Error);
        assert_eq!(reply["code"], "permissions_operator_required", "{module}");
    }
    // The removal is signed, too, and its signature needs the keys.
    desk.devices.say(|_| {});
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert_eq!(ask("cingulate", &row).await.1["code"], "not_found");
}

/// Approvals knows one reason for a row that waits: it needs the person's check
/// again. None of these records waits for that, so none is listed. What an
/// unchecked one says is only the claim of whoever sent it.
#[tokio::test]
async fn a_record_that_doesnt_count_yet_is_neither_listed_nor_handed_out() {
    let desk = Desk::ready().await;
    let planes = planes(&desk);
    let mut ahead = Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]);
    ahead.issued_at_ms = NOW + 10 * 60 * 1_000;
    desk.deliver(&ahead.sign()).await.unwrap();
    desk.devices.go_silent();
    desk.deliver(&permission(2)).await.unwrap();
    let approvals = || route("cingulate");
    let listed = call(&planes, approvals(), crate::permissions::LIST, json!({})).await;
    assert_eq!(listed, (FrameType::Response, json!({"grants": []})));
    for number in [1, 2] {
        let row = json!({"id": format!("fleet:{}:0", id(number))});
        let (_, reply) = call(&planes, approvals(), crate::permissions::RECORD, row).await;
        assert_eq!(reply["code"], "not_found", "{number}");
    }
}

#[tokio::test]
async fn a_list_says_when_shared_permissions_couldnt_be_read() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    std::fs::write(desk.file(), b"damaged").unwrap();
    desk.restart();
    let planes = planes(&desk);
    let reply = call(
        &planes,
        route("cingulate"),
        crate::permissions::LIST,
        json!({}),
    )
    .await;
    assert_eq!(
        reply,
        (
            FrameType::Response,
            json!({"grants": [], "incomplete": true})
        )
    );
}

/// Nothing that this program says about a problem names a site, a Fonso or a
/// part of a record.
#[tokio::test]
async fn no_debug_output_shows_a_record() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let shown = format!("{:?}", desk.grants);
    for secret in [CEDAR, "example.com", &id(1), HERE] {
        assert!(!shown.contains(secret), "{shown}");
    }
}
