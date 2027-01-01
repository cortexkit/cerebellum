use std::{sync::Arc, time::Duration};

use serde_json::{json, Value};
use subc_protocol::{
    session::ModuleControlRequest, BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::{sync::mpsc, time::Instant};

use crate::{call_context::CALL_DEADLINE, HealthState, Planes};

use crate::ability_catalog::{copy_store::CopyStore, module_load};
use cerebellum_ability_service::for_tests::catalog as for_tests;
use cerebellum_permissions::ability_catalog::test_packages::{
    append_ustar, digest, Catalog, Change, Fixture, Published, ARCHIVE, MODULE,
};

const CHANNEL: u16 = 7;
const EPOCH: u32 = 1;

pub(crate) fn entorhinal() -> Principal {
    Principal::Reserved {
        module_id: "entorhinal".into(),
    }
}

fn planes(opener: Arc<Catalog>) -> Planes {
    let mut planes = Planes::new(Arc::new(HealthState::default()));
    planes.catalog = Some(Arc::new(for_tests::consumer(opener)));
    planes
}

fn request(channel: u16, body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        if channel == 0 { 0 } else { EPOCH },
        5,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

pub(crate) async fn bind(
    planes: &Planes,
    principal: Option<Principal>,
    service_id: &str,
) -> (FrameType, Value) {
    let bind = ModuleControlRequest::RouteBind {
        route_channel: CHANNEL,
        epoch: EPOCH,
        identity: BindIdentity::new("test", "catalog-consumer"),
        principal,
        target: RouteTarget::InternalService {
            module_id: "cerebellum".into(),
            service_id: service_id.into(),
        },
        admission_facts: None,
        consumer_capabilities: None,
        scope: None,
        role_versions: None,
        call_mode: None,
    };
    let frame = request(0, serde_json::to_value(bind).unwrap());
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    decode(outgoing.try_recv().unwrap())
}

fn decode(frame: Frame) -> (FrameType, Value) {
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

pub(crate) fn consumer_request(method: &str, packages: &[Value]) -> Frame {
    request(
        CHANNEL,
        json!({"method": method, "params": {
             "plan_id": "plan:fixture", "packages": packages,
             "generation_id": "generation:fixture", "card_id": {"ignored": true},
            "unknown_request_member": {"principal": "reserved:entorhinal"},
        }}),
    )
}

mod guide;
mod install_review_vectors;
mod prefetch_tests;
mod present_deps;

pub(crate) async fn call(planes: &Planes, method: &str, packages: &[Value]) -> (FrameType, Value) {
    decode(call_frame(planes, consumer_request(method, packages)).await)
}

async fn call_frame(planes: &Planes, frame: Frame) -> Frame {
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::handle_route_request(frame, &writer, planes)
        .await
        .unwrap();
    let reply = outgoing.try_recv().unwrap();
    assert_eq!(
        (reply.header.channel, reply.header.epoch, reply.header.corr),
        (CHANNEL, EPOCH, 5)
    );
    reply
}

struct Check {
    catalog: Arc<Catalog>,
    planes: Planes,
    pins: Vec<Value>,
}

impl Check {
    async fn new(packages: Vec<Published>, change: Option<Change>, seconds: u64) -> Self {
        let pins = packages.iter().map(|p| p.pin.clone()).collect();
        let mut catalog = Catalog::new(packages);
        catalog.change = change;
        catalog.delay = Duration::from_secs(seconds);
        let catalog = Arc::new(catalog);
        let planes = planes(catalog.clone());
        let (ty, response) = bind(&planes, Some(entorhinal()), "catalog-consumer").await;
        assert_eq!(ty, FrameType::Response, "{response}");
        Self {
            catalog,
            planes,
            pins,
        }
    }

    async fn run(&self) -> (FrameType, Value) {
        call(&self.planes, "catalog_consumer.check", &self.pins).await
    }

    async fn assert_row(&self, code: &str, message: &str) {
        let (ty, reply) = self.run().await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        assert_eq!(
            reply,
            json!({"result": {"ok": false, "refusals": [{
                "package": self.pins[0]["name"], "version": self.pins[0]["version"],
                "code": code, "message": message,
            }]}})
        );
    }

    async fn accepted(&self) -> Value {
        let (ty, reply) = self.run().await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        assert_eq!(reply["result"]["ok"], true, "{reply}");
        reply["result"].clone()
    }
}

async fn assert_row(fixture: Fixture, change: Option<Change>, code: &str, message: &str) {
    Check::new(vec![fixture.publish()], change, 0)
        .await
        .assert_row(code, message)
        .await;
}

#[tokio::test]
async fn check_rejects_a_builtin_name() {
    let mut fixture = Fixture::new();
    fixture.ability["name"] = json!("@cortexkit/ability-mail");
    fixture.ck["name"] = fixture.ability["name"].clone();
    assert_row(fixture, None, "package_invalid", "/name").await;
}

#[tokio::test]
async fn check_rejects_a_name_different_from_the_pin() {
    let mut fixture = Fixture::new();
    fixture.ability["name"] = json!("@acme/ability-another");
    assert_row(fixture, None, "package_invalid", "/name").await;
}

#[tokio::test]
async fn check_rejects_a_version_different_from_the_pin() {
    let mut fixture = Fixture::new();
    fixture.ability["version"] = json!("1.1.0");
    assert_row(fixture, None, "package_invalid", "/version").await;
}

#[tokio::test]
async fn check_rejects_an_extra_platform_in_ability_json() {
    let mut fixture = Fixture::new();
    fixture.ability["platforms"] = json!(["linux", "windows", "macos"]);
    assert_row(fixture, None, "package_invalid", "/platforms").await;
}

#[tokio::test]
async fn check_rejects_an_extra_platform_in_ck_json() {
    let mut fixture = Fixture::new();
    fixture.ck["body"]["ability"]["platforms"] = json!(["linux", "windows", "macos"]);
    assert_row(fixture, None, "package_invalid", "/platforms").await;
}

#[tokio::test]
async fn check_names_the_bad_phase_one_field() {
    let mut fixture = Fixture::new();
    fixture.ability["operations"][0]["acts"] = json!("neither read nor act");
    assert_row(fixture, None, "package_invalid", "/operations/0/acts").await;
}

#[tokio::test]
async fn check_rejects_manifest_digest_mismatch() {
    assert_row(
        Fixture::new(),
        Some(Change::FlipByte("ck.json")),
        "package_mismatch",
        "ck.json",
    )
    .await;
}

#[tokio::test]
async fn check_rejects_duplicate_ck_json_keys_before_reading_members() {
    for (key, first) in [
        ("\"kind\":", r#""kind":"not-an-ability","#),
        ("\"module\":", r#""mod\u0075le":"other.wasm","#),
        ("\"path\":", r#""path":"unlisted.json","#),
    ] {
        let package = Fixture::new().publish_with(|ck, _| {
            let text = std::str::from_utf8(ck).unwrap();
            assert!(text.contains(key));
            *ck = text.replacen(key, &format!("{first}{key}"), 1).into_bytes();
        });

        let check = Check::new(vec![package], None, 0).await;
        check.assert_row("package_invalid", "json").await;
        assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
    }
}

#[tokio::test]
async fn check_still_accepts_numbers_in_unused_ck_json_fields() {
    let mut fixture = Fixture::new();
    fixture.ck["extension"] = json!([1.5, 9_007_199_254_740_992_u64]);
    Check::new(vec![fixture.publish()], None, 0)
        .await
        .accepted()
        .await;
}

#[tokio::test]
async fn check_rejects_ability_digest_mismatch() {
    let package = Fixture::new().publish_with(|_, files| {
        files
            .iter_mut()
            .find(|(path, _)| path == "ability.json")
            .unwrap()
            .1[0] ^= 1;
    });
    Check::new(vec![package], None, 0)
        .await
        .assert_row("package_mismatch", "ability.json")
        .await;
}

#[tokio::test]
async fn check_rejects_an_unlisted_module_without_reading_payloads() {
    let mut fixture = Fixture::new();
    fixture.ck["body"]["ability"]["module"] = json!("missing.wasm");
    let check = Check::new(vec![fixture.publish()], None, 0).await;
    check
        .assert_row("package_invalid", "/body/ability/module")
        .await;
    assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
}

#[tokio::test]
async fn check_rejects_invalid_record_member_paths_before_reading_payloads() {
    for (manifest, module, field) in [
        ("ability.json", "lib/../module.wasm", "/body/ability/module"),
        ("ability.json", "/module.wasm", "/body/ability/module"),
        ("ability.json", "lib\\module.wasm", "/body/ability/module"),
        ("ability.json", "module.bin", "/body/ability/module"),
        ("data/other.json", "module.wasm", "/body/ability/manifest"),
    ] {
        let fixture = Fixture::new().with_member_paths(manifest, module);
        let check = Check::new(vec![fixture.publish()], None, 0).await;
        check.assert_row("package_invalid", field).await;
        assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
    }
}

#[tokio::test]
async fn check_rejects_inventory_paths_that_collide_after_ascii_folding() {
    let mut fixture = Fixture::new();
    fixture.extra.push(("Ability.json".into(), vec![]));
    let check = Check::new(vec![fixture.publish()], None, 0).await;
    check.assert_row("package_invalid", "/files/path").await;
    assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
}

#[tokio::test]
async fn check_rejects_module_size_mismatch() {
    let package = Fixture::new().publish_with(|_, files| {
        files
            .iter_mut()
            .find(|(path, _)| path == "module.wasm")
            .unwrap()
            .1
            .pop();
    });
    Check::new(vec![package], None, 0)
        .await
        .assert_row("package_mismatch", "module.wasm")
        .await;
}

#[tokio::test]
async fn check_maps_a_missing_listed_member_to_mismatch() {
    let package =
        Fixture::new().publish_with(|_, files| files.retain(|(path, _)| path != "module.wasm"));
    Check::new(vec![package], None, 0)
        .await
        .assert_row("package_mismatch", "module.wasm")
        .await;
}

#[tokio::test]
async fn check_rejects_package_limits_counting_ck_json_in_the_inventory_cap() {
    let package = Fixture::new().publish_with(|ck, _| {
        // Use small entries to reach the member count check within the manifest byte limit.
        let mut value: Value = serde_json::from_slice(ck).unwrap();
        value["files"] = json!(vec![Value::Null; 1000]);
        *ck = serde_json::to_vec(&value).unwrap();
    });
    let check = Check::new(vec![package], None, 0).await;
    check.assert_row("package_too_large", "/files").await;
    assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
}

#[tokio::test]
async fn check_rejects_package_limits_above_64_kib_for_ck_json() {
    let fixture = || Fixture::new().publish_with(|ck, _| ck.resize(65_536, b' '));
    Check::new(vec![fixture()], None, 0).await.accepted().await;
    let package = Fixture::new().publish_with(|ck, _| ck.resize(65_537, b' '));
    let check = Check::new(vec![package], None, 0).await;
    check.assert_row("package_too_large", "ck.json").await;
    assert_eq!(*check.catalog.requests.lock().unwrap(), ["open", "ck.json"]);
}

#[tokio::test]
async fn check_rejects_oversized_inventory_bytes() {
    let mut fixture = Fixture::new();
    fixture.extra.push(("extra".into(), vec![0; 10_485_760]));
    assert_row(fixture, None, "package_too_large", "/files/bytes").await;
}

#[tokio::test]
async fn check_reads_only_pinned_blobs_for_its_review() {
    let mut fixture = Fixture::new();
    // Platform collection order is not part of package identity.
    fixture.ck["body"]["ability"]["platforms"] = json!(["windows", "linux"]);
    let check = Check::new(vec![fixture.publish()], None, 0).await;
    let request = consumer_request("catalog_consumer.check", &check.pins);
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::handle_frame_for_test(request, &writer, &check.planes)
        .await
        .unwrap();
    let (ty, reply) = decode(
        tokio::time::timeout(Duration::from_secs(5), outgoing.recv())
            .await
            .unwrap()
            .unwrap(),
    );
    assert_eq!(ty, FrameType::Response, "{reply}");
    let reply = &reply["result"];
    let section = include_str!(
        "../../../../cerebellum-ability-service/src/ability_catalog/goldens/one_root.txt"
    )
    .trim_end_matches('\n');
    let facts = &reply["card_facts"];
    let digest = facts["digest"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    assert_eq!(
        *reply,
        json!({"ok": true, "card_section": section, "card_facts": {
            "abilities": 1, "digest": digest,
        }, "package_asks": [{
            "package": "@acme/ability-sample", "version": "1.0.0", "asks": true,
        }]})
    );
    assert_eq!(
        *check.catalog.requests.lock().unwrap(),
        ["open", "ck.json", ARCHIVE]
    );
}

#[tokio::test]
async fn check_rejects_non_ability_pins_before_opening_a_route() {
    let mut check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    check.pins[0]["kind"] = json!("plugin");
    let (ty, reply) = check.run().await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "invalid_params");
    assert!(check.catalog.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn check_accepts_an_unlisted_platform() {
    let mut fixture = Fixture::new();
    let other = if cfg!(target_os = "windows") {
        "macos"
    } else {
        "windows"
    };
    fixture.ability["platforms"] = json!([other]);
    fixture.ck["body"]["ability"]["platforms"] = fixture.ability["platforms"].clone();
    Check::new(vec![fixture.publish()], None, 0)
        .await
        .accepted()
        .await;
}

#[tokio::test]
async fn check_accepts_linux_app_reach() {
    let check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    let reply = check.accepted().await;
    assert!(reply["card_section"]
        .as_str()
        .unwrap()
        .contains("Apps: Alpha, Zulu."));
}

#[tokio::test]
async fn check_refuses_verified_bytes_that_are_not_wasm() {
    let mut fixture = Fixture::new();
    fixture.module = b"not a WebAssembly module".to_vec();
    Check::new(vec![fixture.publish()], None, 0)
        .await
        .assert_row("package_invalid", "/body/ability/module")
        .await;
}

#[tokio::test]
async fn check_leaves_other_read_refusals_as_rpc_errors() {
    for (path, code) in [
        ("ck.json", "blob_unknown"),
        (ARCHIVE, "blob_not_found"),
        (ARCHIVE, "blob_io"),
    ] {
        let check = Check::new(
            vec![Fixture::new().publish()],
            Some(Change::Refuse(path, code)),
            0,
        )
        .await;
        let (ty, reply) = check.run().await;
        assert_eq!(ty, FrameType::Error, "{code}: {reply}");
        assert_eq!(reply["code"], "unavailable");
        assert!(reply.get("refusals").is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn check_shares_the_nineteen_second_deadline_across_packages() {
    static SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let fixture = Fixture::new().publish();
    let mut second = Fixture::new();
    second.ability["version"] = json!("1.1.0");
    second.ck["version"] = second.ability["version"].clone();
    let check = Check::new(vec![fixture, second.publish()], None, 5).await;
    let start = Instant::now();
    let (ty, reply) = module_load::TEST_COMPILE_SLOT
        .scope(&SLOT, check.run())
        .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "action_deadline_exceeded");
    assert_eq!(start.elapsed(), Duration::from_secs(19));
    assert_eq!(
        *check.catalog.requests.lock().unwrap(),
        ["open", "ck.json", ARCHIVE, "ck.json", ARCHIVE]
    );
}

#[tokio::test(start_paused = true)]
async fn check_respects_an_earlier_inbound_deadline_on_a_read() {
    let check = Check::new(vec![Fixture::new().publish()], None, 4).await;
    let start = Instant::now();
    let (ty, reply) = CALL_DEADLINE
        .scope(start + Duration::from_secs(3), check.run())
        .await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "action_deadline_exceeded");
    assert_eq!(start.elapsed(), Duration::from_secs(3));
}

#[tokio::test]
async fn check_and_prefetch_bind_refuse_every_caller_except_reserved_entorhinal() {
    let check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    for principal in [
        None,
        Some(Principal::Direct),
        Some(Principal::Unverified),
        Some(Principal::Reserved {
            module_id: "prefrontal".into(),
        }),
    ] {
        let planes = planes(check.catalog.clone());
        let (ty, reply) = bind(&planes, principal.clone(), "catalog-consumer").await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(reply["code"], "caller_forbidden");
        assert!(planes.routes.get(CHANNEL, EPOCH).is_none());

        // Even a retained bind cannot authorize a different caller at dispatch.
        let facts = crate::AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "catalog-consumer"),
            principal,
            None,
            None,
            &RouteTarget::InternalService {
                module_id: "cerebellum".into(),
                service_id: "catalog-consumer".into(),
            },
        );
        planes.routes.insert(CHANNEL, EPOCH, facts);
        for op in ["catalog_consumer.check", "catalog_consumer.prefetch"] {
            let (ty, reply) = call(&planes, op, &check.pins).await;
            assert_eq!(ty, FrameType::Error);
            assert_eq!(reply["code"], "caller_forbidden");
        }
    }
    assert!(check.catalog.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn check_and_prefetch_refuse_entorhinal_on_another_bound_service() {
    let check = Check::new(vec![Fixture::new().publish()], None, 0).await;
    assert_eq!(
        bind(&check.planes, Some(entorhinal()), "agent-data")
            .await
            .0,
        FrameType::Response
    );
    for op in ["catalog_consumer.check", "catalog_consumer.prefetch"] {
        let (ty, reply) = call(&check.planes, op, &check.pins).await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(reply["code"], "caller_forbidden");
    }
    assert!(check.catalog.requests.lock().unwrap().is_empty());
}
