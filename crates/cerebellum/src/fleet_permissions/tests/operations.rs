//! The calls on their routes: who may make them, and what they answer.

use subc_protocol::{BindIdentity, Frame, FrameType, Principal, RouteTarget};
use tokio::sync::mpsc;

use super::super::operations::{CAUGHT_UP, DELIVER, HELD, RECOVERY_INVENTORY};
use super::*;
use crate::authorization::COMPOSE;
use crate::test_support::{cause_samples, HANG_GUARD};
use crate::{AcceptedBindFacts, Planes};

const SITE: &str = "https://www.example.com";
const HOLD: &str = "hold-1";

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
    let resolver = Arc::new(crate::computer_capability::apps::PlatformResolver::new());
    let mut management = crate::management::ManagementPlane::new(resolver);
    management.abilities.email_rules = desk.rules.same();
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
    desk.hear().await;
    let planes = planes(&desk);
    let ok = |reply: Value| (FrameType::Response, json!({"result": reply}));
    let container = permission(1);
    let reply = call(&planes, route("callosum"), DELIVER, delivery(&container)).await;
    assert_eq!(reply, ok(json!({})));
    assert!(
        !desk.allows(SITE, COMPOSE),
        "a new guard has to catch up first"
    );
    let mut caught_up = json!({"through": 43, "fleet_id": FLEET});
    let reply = call(&planes, route("callosum"), CAUGHT_UP, caught_up.clone()).await;
    assert_eq!(reply, ok(json!({})));
    assert!(!desk.allows(SITE, COMPOSE), "nobody has asked for it yet");
    desk.outbox(false).await;
    caught_up["request"] = json!(desk.devices.last_question());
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
async fn recovery_inventory_is_only_for_the_carrier_and_the_current_hold_and_fleet() {
    let desk = Desk::ready().await;
    let container = permission(1);
    desk.deliver(&container).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));

    let planes = planes(&desk);
    let ask = |caller, hold, fleet_id| {
        call(
            &planes,
            caller,
            RECOVERY_INVENTORY,
            json!({"hold": hold, "fleet_id": fleet_id}),
        )
    };
    let refused = |(kind, reply): (FrameType, Value), code| {
        assert_eq!(
            (kind, reply["code"].as_str()),
            (FrameType::Error, Some(code))
        );
        assert!(reply.get("result").is_none(), "{reply}");
    };

    refused(ask(route("callosum"), HOLD, FLEET).await, "hold_unknown");
    desk.devices.say(|book| book["hold"] = json!(HOLD));
    desk.hear().await;
    assert!(
        !desk.allows(SITE, COMPOSE),
        "the book paused the live grant"
    );
    refused(
        ask(route("callosum"), "not-this-hold", FLEET).await,
        "hold_unknown",
    );
    refused(
        ask(route("callosum"), HOLD, "other-fleet").await,
        "hold_unknown",
    );

    let mut phone = route("callosum");
    phone.paired_device = Some(cerebellum_core::identity::PairedDevice::ProductionPhone);
    let mut unbound = route("callosum");
    unbound.record_carrier = false;
    for caller in [phone, unbound, route("prefrontal")] {
        refused(ask(caller, HOLD, FLEET).await, "principal_denied");
    }

    let (kind, reply) = ask(route("callosum"), HOLD, FLEET).await;
    assert_eq!(kind, FrameType::Response, "{reply}");
    let snapshot = reply["result"]["snapshot"].as_str().unwrap();
    assert_eq!(snapshot.len(), 64);
    assert!(snapshot
        .bytes()
        .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
    let containers = json!([URL_SAFE_NO_PAD.encode(container)]);
    assert_eq!(
        reply,
        json!({"result": {
            "snapshot": snapshot,
            "containers_b64url": containers,
            "to_sign": 0,
        }})
    );
    assert!(!desk.allows(SITE, COMPOSE), "reading did not end the pause");
    let held = call(&planes, route("callosum"), HELD, json!({})).await;
    assert_eq!(
        held,
        (
            FrameType::Response,
            json!({"result": {"containers_b64url": containers}})
        )
    );

    desk.devices.go_silent();
    desk.hear().await;
    refused(ask(route("callosum"), HOLD, FLEET).await, "hold_unknown");
    desk.devices.say(|book| book["hold"] = json!(HOLD));
    desk.hear().await;
    assert_eq!(ask(route("callosum"), HOLD, FLEET).await.1, reply);

    // A book that omits the fleet leaves the last known hold intact, but isn't
    // authoritative for handing the inventory to that fleet.
    desk.devices.say(|book| {
        book.as_object_mut().unwrap().remove("fleet_id");
        book["hold"] = json!(HOLD);
    });
    desk.hear().await;
    refused(ask(route("callosum"), HOLD, FLEET).await, "hold_unknown");
}

#[tokio::test]
async fn recovery_inventory_validates_params_and_refuses_a_hold_without_a_fleet() {
    let desk = Desk::new();
    let planes = planes(&desk);
    let ask = |params| call(&planes, route("callosum"), RECOVERY_INVENTORY, params);
    for fleet_id in [Value::Null, json!(FLEET)] {
        let no_fleet = fleet_id.is_null();
        desk.devices.say(|book| {
            book["fleet_id"] = fleet_id;
            if no_fleet {
                book["hold"] = json!(HOLD);
            }
        });
        desk.hear().await;
        let (kind, reply) = ask(json!({"hold": HOLD, "fleet_id": FLEET})).await;
        assert_eq!(
            (kind, reply["code"].as_str()),
            (FrameType::Error, Some("hold_unknown"))
        );
    }

    for (field, params) in [
        ("hold", json!({"fleet_id": FLEET})),
        ("fleet_id", json!({"hold": HOLD})),
        (
            "snapshot",
            json!({"hold": HOLD, "fleet_id": FLEET, "cursor": "x"}),
        ),
        (
            "cursor",
            json!({"hold": HOLD, "fleet_id": FLEET, "snapshot": "x"}),
        ),
    ] {
        let (kind, reply) = ask(params).await;
        assert_eq!(
            (kind, reply["code"].as_str()),
            (FrameType::Error, Some("invalid_params"))
        );
        assert!(
            reply["message"]
                .as_str()
                .unwrap()
                .contains(&format!("params.{field}")),
            "{reply}"
        );
    }
    for field in ["hold", "fleet_id", "snapshot", "cursor"] {
        for invalid in [json!(""), Value::Null, json!(1)] {
            let mut params =
                json!({"hold": HOLD, "fleet_id": FLEET, "snapshot": "x", "cursor": "x"});
            params[field] = invalid;
            let (kind, reply) = ask(params).await;
            assert_eq!(
                (kind, reply["code"].as_str()),
                (FrameType::Error, Some("invalid_params"))
            );
            assert!(
                reply["message"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("params.{field}")),
                "{reply}"
            );
        }
    }
}

#[tokio::test]
async fn recovery_inventory_pages_share_one_snapshot_and_refuse_stale_continuations() {
    let desk = Desk::ready().await;
    let mut containers = Vec::new();
    for number in 1..=65 {
        let container = permission(number);
        desk.deliver(&container).await.unwrap();
        containers.push(URL_SAFE_NO_PAD.encode(container));
    }
    desk.devices.say(|book| book["hold"] = json!(HOLD));
    desk.hear().await;

    let planes = planes(&desk);
    let ask = |params| call(&planes, route("callosum"), RECOVERY_INVENTORY, params);
    let (kind, first) = ask(json!({"hold": HOLD, "fleet_id": FLEET})).await;
    assert_eq!(kind, FrameType::Response, "{first}");
    assert_eq!(
        first["result"]["containers_b64url"],
        json!(containers[..64])
    );
    assert_eq!(first["result"]["to_sign"], 0);
    let snapshot = first["result"]["snapshot"].as_str().unwrap();
    let cursor = first["result"]["next_cursor"].as_str().unwrap();
    let next = json!({"hold": HOLD, "fleet_id": FLEET, "snapshot": snapshot, "cursor": cursor});
    assert_eq!(
        ask(next.clone()).await,
        (
            FrameType::Response,
            json!({"result": {
                "snapshot": snapshot,
                "containers_b64url": containers[64..],
                "to_sign": 0,
            }})
        )
    );

    let held = |params| call(&planes, route("callosum"), HELD, params);
    let (kind, older) = held(json!({})).await;
    assert_eq!(kind, FrameType::Response, "{older}");
    let older_cursor = older["result"]["next_cursor"].as_str().unwrap();
    assert_ne!(cursor, older_cursor);
    let mut crossed = next.clone();
    crossed["cursor"] = json!(older_cursor);
    for (kind, reply) in [ask(crossed).await, held(json!({"cursor": cursor})).await] {
        assert_eq!(
            (kind, reply["code"].as_str()),
            (FrameType::Error, Some("cursor_invalid"))
        );
    }

    // The grants' delivery times end without any new record being saved.
    desk.clock.advance_ms(7 * DAY);
    let (kind, reply) = ask(next).await;
    assert_eq!(
        (kind, reply["code"].as_str()),
        (FrameType::Error, Some("snapshot_changed"))
    );
    assert!(reply["message"]
        .as_str()
        .unwrap()
        .contains("without a snapshot or cursor"));
    let (kind, fresh) = ask(json!({"hold": HOLD, "fleet_id": FLEET})).await;
    assert_eq!(kind, FrameType::Response, "{fresh}");
    assert_ne!(fresh["result"]["snapshot"], snapshot);
    assert_eq!(fresh["result"]["containers_b64url"], json!([]));
    assert!(fresh["result"].get("next_cursor").is_none());
}

#[tokio::test]
async fn recovery_inventory_counts_taken_over_removals_until_the_signature_comes_back() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let (removed, signed) = desk.remove_everywhere(1, &row_key(CEDAR, EXAMPLE)).await;
    assert!(removed);
    desk.outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::SIGN_REMOVAL).len(), 1);

    desk.devices.say(|book| book["hold"] = json!(HOLD));
    desk.hear().await;
    let planes = planes(&desk);
    let ask = || {
        call(
            &planes,
            route("callosum"),
            RECOVERY_INVENTORY,
            json!({"hold": HOLD, "fleet_id": FLEET}),
        )
    };
    let (kind, before) = ask().await;
    assert_eq!(kind, FrameType::Response, "{before}");
    assert_eq!(before["result"]["to_sign"], 1);

    let reply = call(&planes, route("callosum"), DELIVER, delivery(&signed)).await;
    assert_eq!(reply, (FrameType::Response, json!({"result": {}})));
    let (kind, after) = ask().await;
    assert_eq!(kind, FrameType::Response, "{after}");
    assert_eq!(after["result"]["to_sign"], 0);
    assert_ne!(after["result"]["snapshot"], before["result"]["snapshot"]);
    assert_eq!(
        after["result"]["containers_b64url"][0],
        URL_SAFE_NO_PAD.encode(signed)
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
        desk.hear().await;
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
        "scope_label": "example.com and its subdomains, in the Fonso's own browser. Only over HTTPS on the standard port (443).",
        "words": {
            "subject_label":{"code":"website_permission","values":{"access":"browse","reach":"with_subdomains","site":"example.com"}},
            "scope_label":{"join":"sentences","of":[
                {"code":"site_with_subdomains_in_browser","values":{"browser":"own","site":"example.com"}},
                {"code":"only_over_https"},
            ]},
        },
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

/// Starts the module again so that nobody can tell which shared permissions there
/// are, and returns what makes it right again.
type Trouble = fn(&mut Desk) -> Box<dyn FnOnce(&mut Desk)>;

/// How the recorded refusals of these are named, in the same order.
const TROUBLE_NAMES: [&str; 4] = ["newer", "not_opened", "silent", "damaged"];

const TROUBLES: [(&str, Trouble); 4] = [
    ("a newer file", |desk| {
        let good = std::fs::read(desk.file()).unwrap();
        let mut newer: Value = serde_json::from_slice(&good).unwrap();
        newer["version"] = json!(2);
        std::fs::write(desk.file(), newer.to_string()).unwrap();
        desk.restart();
        Box::new(move |desk| {
            std::fs::write(desk.file(), good).unwrap();
            desk.restart();
        })
    }),
    ("a first look that wasn't saved", |desk| {
        std::fs::remove_file(desk.mark()).unwrap();
        desk.reopen(|file| Box::new(super::durable::block(file)));
        Box::new(|_| {})
    }),
    ("a journal without the file", |desk| {
        std::fs::remove_file(desk.file()).unwrap();
        desk.restart();
        Box::new(|_| {})
    }),
    ("a damaged file", |desk| {
        let good = std::fs::read(desk.file()).unwrap();
        std::fs::write(desk.file(), "not JSON").unwrap();
        desk.restart();
        Box::new(move |desk| {
            std::fs::write(desk.file(), good).unwrap();
            desk.restart();
        })
    }),
];

/// "Not found" would mean for the person that the permission is gone. It would count
/// again as soon as the records can be read.
#[tokio::test]
async fn a_removal_isnt_answered_while_nobody_can_tell_what_is_there() {
    use crate::browser_standing_grants::RevokeTarget;
    use crate::grant_revokes::tests::{comes_again, confirmed};
    use crate::management::retained_browser_ops::revoke_rows;
    use crate::permissions::{LIST, RECORD, REVOKE};
    let email = Permission::new(
        2,
        vec![signed_mail::sending(CEDAR, "ada@work.example", "anyone")],
    );
    for ((case, trouble), name) in TROUBLES.into_iter().zip(TROUBLE_NAMES) {
        let mut desk = Desk::ready().await;
        desk.deliver(&permission(1)).await.unwrap();
        desk.deliver(&email.sign()).await.unwrap();
        let repair = trouble(&mut desk);
        let before = planes(&desk);
        let ask = |method, params| call(&before, route("cingulate"), method, params);
        let listed = ask(LIST, json!({})).await.1;
        assert_eq!(listed, json!({"grants": [], "incomplete": true}), "{case}");
        let ids = [1, 2].map(|number| format!("fleet:{}:0", id(number)));
        for row in &ids {
            for method in [REVOKE, RECORD] {
                let (kind, reply) = ask(method, json!({"id": row})).await;
                assert_eq!(kind, FrameType::Error, "{case}: {reply}");
                assert_eq!(reply["code"], "permissions_unavailable", "{case}");
                // The sentence says more on a Mac. The samples are those of the others.
                if row == &ids[0] && !cfg!(target_os = "macos") {
                    let name = format!("{method}.shared_{name}");
                    cause_samples::sample(&name, kind, &reply);
                }
            }
            comes_again(&before, row, None).await;
        }
        let target = crate::agent_grants::BrowserTarget::AgentProfile;
        let mine = |holder: &GrantHolder| *holder == cedar();
        let gives_up = RevokeTarget::Everything;
        let reply = revoke_rows(&desk.grants, target, &gives_up, mine).await;
        assert_eq!(reply["outcome"], "revoke_failed", "{case}: {reply}");
        let reason = reply["reason"].as_str().unwrap();
        assert!(
            reason.starts_with("shared_permissions_") || reason == "connected_devices_unavailable",
            "{case}: {reason}"
        );
        // Chrome of the person has nothing to do with it.
        let chrome = crate::agent_grants::BrowserTarget::UserBrowser;
        let reply = revoke_rows(&desk.grants, chrome, &gives_up, mine).await;
        assert_eq!(reply["outcome"], "nothing_to_revoke", "{case}");

        repair(&mut desk);
        desk.outbox(false).await;
        for record in [permission(1), email.sign()] {
            desk.deliver(&record).await.unwrap();
        }
        desk.caught_up().await;
        assert!(
            desk.grants.shared_rows().iter().any(|row| !row.is_paused()),
            "{case}: the fleet has the permission again"
        );
        assert_eq!(
            desk.allows(SITE, COMPOSE),
            desk.grants.revoke_drain.ready(),
            "{case}: an unfinished queued removal still holds back use"
        );
        let after = planes(&desk);
        for row in &ids {
            let confirmation = confirmed(&after, row, None).await;
            assert_eq!(confirmation["outcome"], "revoked", "{case}");
        }
        assert!(!desk.allows(SITE, COMPOSE), "{case}");
        let listed = call(&after, route("cingulate"), LIST, json!({})).await.1;
        assert_eq!(listed, json!({"grants": []}), "{case}");
    }
}

/// The mark alone doesn't make a computer wait for ever that shares nothing.
#[tokio::test]
async fn a_computer_without_a_group_and_without_the_file_has_no_shared_permission() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    std::fs::remove_file(desk.file()).unwrap();
    desk.restart();
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.outbox(false).await;
    let planes = planes(&desk);
    let row = json!({"id": format!("fleet:{}:0", id(1))});
    let ask = |method, params| call(&planes, route("cingulate"), method, params);
    let revoked = ask(crate::permissions::REVOKE, row).await.1;
    assert_eq!(revoked, json!({"outcome": "not_found"}));
    let listed = ask(crate::permissions::LIST, json!({})).await.1;
    assert_eq!(listed, json!({"grants": []}));
}

pub(super) fn health(planes: &Planes) -> String {
    let state = crate::HealthState::default();
    let report = crate::control::health_report(&state, &planes.routes, Some(planes));
    let subc_protocol::session::ModuleControlResponse::HealthCheck { detail, .. } = report else {
        panic!("not a health report");
    };
    detail.unwrap_or_default()
}

/// A removal comes before everything that a card gave. If it can't be carried out,
/// the person has to learn why their answers don't count.
#[tokio::test]
async fn health_says_that_permissions_from_cards_wait_and_why() {
    use crate::grant_revokes::tests::comes_again;
    const WAITS: &str = "What you allowed on cards doesn't count yet";
    for everywhere in [true, false] {
        let mut desk = Desk::ready().await;
        desk.deliver(&permission(1)).await.unwrap();
        std::fs::write(desk.file(), b"damaged").unwrap();
        desk.restart();
        let planes = planes(&desk);
        let drain = &desk.grants.revoke_drain;
        let row = format!("fleet:{}:0", id(1));
        let fleet = everywhere.then(|| {
            json!({
                "scope": "all_computers",
                "grant_id": id(1),
                "row_key": row_key(CEDAR, EXAMPLE),
            })
        });
        assert!(drain.ready());
        comes_again(&planes, &row, fleet).await;
        assert!(!drain.ready());
        let said = health(&planes);
        assert!(said.contains(WAITS), "{said}");
        assert_eq!(said.matches("can't be read").count(), 1, "{said}");
        assert!(said.contains("Restart Browser and Computer Use"), "{said}");
    }
}

/// The queue brings it again until it works, but nobody here would hear why the
/// permission still counts.
#[tokio::test]
async fn health_says_when_a_removal_from_the_queue_couldnt_be_saved() {
    use crate::grant_revokes::tests::{comes_again, confirmed};
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let planes = planes(&desk);
    let row = format!("fleet:{}:0", id(1));
    let unblock = super::durable::block(&desk.file());
    comes_again(&planes, &row, None).await;
    let said = health(&planes);
    assert!(
        said.contains("What you allowed on cards doesn't count yet"),
        "{said}"
    );
    assert!(
        said.contains("The change to the shared permissions couldn't be saved"),
        "{said}"
    );
    unblock();
    confirmed(&planes, &row, None).await;
    let said = health(&planes);
    assert!(!said.contains("couldn't be saved"), "{said}");
}

#[tokio::test]
async fn a_permission_that_pauses_says_so_in_the_list_and_in_health() {
    use crate::email_rules::{Effect, RecipientScope};
    use subc_protocol::session::ModuleControlResponse;

    const SUMMARY: &str = "This computer is checking for changes to shared permissions. Until then, Fonsos ask again. If this lasts more than a few minutes, check your connection.";
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let email = signed_mail::sending(CEDAR, "ada@work.example", "anyone");
    desk.deliver(&Permission::new(2, vec![email]).sign())
        .await
        .unwrap();
    // Each email asks meanwhile, whatever this computer alone allows.
    for effect in [Effect::Allow, Effect::Block] {
        super::mail::local(&desk, CEDAR, RecipientScope::Anyone {}, effect).await;
    }
    let listed = |desk: &Desk| {
        let planes = planes(desk);
        async move {
            let approvals = route("cingulate");
            let listed = call(&planes, approvals, crate::permissions::LIST, json!({})).await;
            listed.1
        }
    };
    let problems = |listed: &Value| -> Vec<Value> {
        let rows = listed["grants"].as_array().unwrap();
        assert!(rows.iter().all(|row| row.get("waiting").is_none()));
        let shared = rows.iter().filter(|row| row.get("fleet").is_some());
        let allowed = rows
            .iter()
            .filter(|row| row.get("fleet").is_none() && row.get("effect").is_none());
        let refused = rows.iter().filter(|row| row["effect"] == "deny");
        let all: Vec<_> = shared.chain(allowed).chain(refused).collect();
        all.iter()
            .map(|row| {
                let problem = &row["problem"];
                if problem.is_null() {
                    assert!(row["words"].get("problem").is_none());
                } else {
                    assert_eq!(
                        row["words"]["problem"],
                        json!({"code":"permission_catching_up"})
                    );
                }
                problem.clone()
            })
            .collect()
    };
    let before = listed(&desk).await;
    assert_eq!(problems(&before), vec![Value::Null; 4]);
    assert_eq!(before.get("incomplete"), None);
    assert!(desk.health().is_empty());

    std::fs::remove_file(desk.mark()).unwrap();
    desk.restart();
    let during = listed(&desk).await;
    let catching_up = json!({
        "reason": "catching_up",
        "text": "This permission is on hold while this computer checks for changes.",
    });
    let mut expected = vec![catching_up; 3];
    expected.push(Value::Null);
    assert_eq!(problems(&during), expected);
    assert_eq!(during["incomplete"], true);
    let health = desk.health();
    assert_eq!(health.len(), 1, "{health:?}");
    let expected_detail = if cfg!(target_os = "macos") {
        format!("{SUMMARY} Until the check finishes, your Fonsos ask before every email.")
    } else {
        SUMMARY.to_owned()
    };
    assert_eq!(health[0], expected_detail);
    let planes = planes(&desk);
    let state = crate::HealthState::default();
    let report = crate::control::health_report(&state, &planes.routes, Some(&planes));
    let ModuleControlResponse::HealthCheck {
        detail, summary, ..
    } = report
    else {
        panic!("not a health report");
    };
    assert_eq!(summary.as_deref(), Some(SUMMARY));
    let detail = detail.expect("missing health detail");
    assert!(
        detail.split("; ").any(|reason| reason == expected_detail),
        "{detail}"
    );

    desk.caught_up().await;
    let after = listed(&desk).await;
    assert_eq!(problems(&after), vec![Value::Null; 4]);
    assert_eq!(after.get("incomplete"), None);
    assert!(desk.health().is_empty());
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

#[tokio::test]
async fn a_removal_that_isnt_saved_and_a_record_that_isnt_there_say_so() {
    use crate::permissions::{RECORD, REVOKE};
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let planes = planes(&desk);
    let ask = |method, params| call(&planes, route("cingulate"), method, params);
    let row = json!({"id": format!("fleet:{}:0", id(1))});
    let unblock = super::durable::block(&desk.file());
    let (kind, reply) = ask(REVOKE, row.clone()).await;
    unblock();
    assert_eq!(reply["code"], "permissions_unavailable", "{reply}");
    cause_samples::sample("permissions.revoke.shared_not_saved", kind, &reply);
    let (kind, reply) = ask(RECORD, json!({"id": "grt_nobody"})).await;
    assert_eq!(reply["code"], "not_found", "{reply}");
    cause_samples::sample("permissions.record.not_found", kind, &reply);
}
