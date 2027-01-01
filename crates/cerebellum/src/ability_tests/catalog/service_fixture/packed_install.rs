use std::{fs, path::Path, sync::Arc};

use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

use super::{
    calls::{reply, settings},
    Home,
};
use crate::ability_catalog::reconcile::tests::{
    copy_store, grant_store, next, untimed_deadline, ACK, INSTALL,
};
use crate::{
    ability_catalog::{CHECK, PREFETCH, SERVICE},
    for_tests::abilities::catalog as check_tests,
    Planes,
};
use cerebellum_permissions::ability_catalog::test_packages::{self, Published};

const NAME: &str = "@cortexkit/ability-install-check";

pub(crate) async fn install_and_grant(planes: &mut Planes, agent: &str, site: &str) -> Home {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../abilities/install-check");
    let manifest = fs::read(folder.join("ck.json")).unwrap();
    let ck: Value = serde_json::from_slice(&manifest).unwrap();
    let mut archive = Vec::new();
    test_packages::append_ustar(&mut archive, "ck.json", &manifest);
    for member in ck["files"].as_array().unwrap() {
        let path = member["path"].as_str().unwrap();
        test_packages::append_ustar(&mut archive, path, &fs::read(folder.join(path)).unwrap());
    }
    archive.extend_from_slice(&[0; 1_024]);
    let pin = json!({
        "name": NAME, "version": "1.1.0", "kind": "ability", "root": true, "incarnation": "first",
        "manifest_sha256": test_packages::digest(&manifest), "archive_sha256": test_packages::digest(&archive),
    });
    let bytes = Published {
        pin: pin.clone(),
        manifest,
        archive,
    };
    let pins = std::slice::from_ref(&pin);
    let route = next(1, pins, vec![bytes]);
    let home = Home::new();
    let install = home.load();
    let consumer = Arc::new(
        cerebellum_ability_service::for_tests::catalog::consumer_with(
            Arc::new(route.clone()),
            Some(copy_store(&install)),
            Some(Arc::clone(&install)),
            Arc::default(),
        ),
    );
    planes.catalog = Some(Arc::clone(&consumer));
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::clone(grant_store(&install)));

    let (kind, body) = check_tests::bind(planes, Some(check_tests::entorhinal()), SERVICE).await;
    assert_eq!(kind, FrameType::Response, "{body}");
    let (kind, checked) = check_tests::call(planes, CHECK, pins).await;
    assert_eq!(kind, FrameType::Response, "{checked}");
    assert_eq!(checked["result"]["ok"], true);
    assert_eq!(checked["result"]["card_facts"]["abilities"], 1);
    assert_eq!(
        checked["result"]["card_section"],
        concat!(
            "Install check (@cortexkit/ability-install-check · version 1.1.0)\n",
            "It can read.\nSites: https://example.com.\n",
            "Each Fonso can use it only after you turn it on in that Fonso's settings.",
        )
    );
    assert!(!home.copy(&pin).exists());
    assert_eq!(
        check_tests::call(planes, PREFETCH, pins).await,
        (FrameType::Response, json!({"result":{"ready":true}}))
    );
    assert!(home.copy(&pin).is_dir());
    assert_eq!(route.methods(), ["catalog.read_blob"; 4]);

    consumer
        .reconcile_installations(Some("next"), untimed_deadline())
        .await
        .unwrap();
    assert_eq!(&route.methods()[4..], [INSTALL, ACK]);
    let applied = install.applied_snapshot();
    assert_eq!(applied.generation_id.as_deref(), Some("next"));
    let installed = &applied.packages[NAME];
    assert_eq!(installed.namespace.as_deref(), Some("install_check"));
    assert_eq!(installed.operations.as_ref().unwrap(), &["page.title"]);
    assert!(!installed.acts);
    assert_eq!(
        applied.packages[NAME].copy.pin.archive_sha256,
        pin["archive_sha256"]
    );
    assert!(grant_store(&install)
        .snapshot(agent, NAME)
        .unwrap()
        .row
        .is_none());

    let choices = settings(
        planes,
        "ability_access.choices",
        json!({"agent_id":agent,"ability":NAME}),
    )
    .await;
    assert_eq!(choices.header.ty, FrameType::Response);
    let choices = &reply(&choices)["result"];
    let [section] = choices["sections"].as_array().unwrap().as_slice() else {
        panic!("expected one pick section: {choices}");
    };
    let [choice] = section["options"].as_array().unwrap().as_slice() else {
        panic!("expected one pick: {section}");
    };
    assert_eq!(choice["label"], site);
    let key = section["key"].as_str().unwrap();
    let params = json!({"agent_id":agent,"ability":NAME,"reach_digest":choices["reach_digest"],"picks":{(key):[choice["id"]]}});
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame(
        frame(
            FrameType::Request,
            19,
            1,
            8,
            json!({"method":"ability_access.grant","params":params}),
        ),
        &writer,
        planes,
    )
    .await
    .unwrap();
    let confirm = receive(&mut outgoing).await;
    assert_eq!(
        (confirm.header.ty, confirm.header.channel),
        (FrameType::Request, 0)
    );
    assert_eq!(reply(&confirm)["op"], "operator.confirm");
    assert!(crate::deliver_control_reply(
        &frame(
            FrameType::Response,
            0,
            0,
            confirm.header.corr,
            json!({"op":"operator.confirm","outcome":"confirmed"})
        ),
        planes
    ));
    let granted = receive(&mut outgoing).await;
    assert_eq!(
        (granted.header.ty, granted.header.channel),
        (FrameType::Response, 19)
    );
    assert_eq!(reply(&granted), json!({"result":{"state":"granted"}}));
    let row = grant_store(&install)
        .snapshot(agent, NAME)
        .unwrap()
        .row
        .unwrap();
    assert_eq!(row.picks.sites, [site]);
    assert!(!row.acts_allowed);
    home
}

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

async fn receive(outgoing: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(crate::test_support::HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap()
}
