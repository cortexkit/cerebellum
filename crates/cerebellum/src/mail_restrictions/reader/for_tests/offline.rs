use super::*;
use crate::fleet_permissions::tests::Desk;
use cerebellum_core::format_floor::module_directory;
use std::path::{Path, PathBuf};

pub(crate) const MEMBER: &str = "00000000000000000000000000000001";
const MAIL: &str = "@cortexkit/ability-mail";

pub(crate) async fn membership(desk: &Desk, member: Option<&str>) {
    desk.devices.say(|book| {
        if let Some(member) = member {
            book["membership"] = json!(member);
        } else {
            book["fleet_id"] = Value::Null;
        }
    });
    desk.hear().await;
    assert_eq!(
        desk.grants.fleet.mail_membership().borrow().is_some(),
        member.is_some()
    );
}

pub(crate) fn marked_rig_at(
    desk: &Desk,
    home: Arc<ScratchDir>,
    peer: Peer,
    open: bool,
    limit: Option<usize>,
) -> Rig {
    let store = Arc::new(AbilityGrants::at_data_home(
        home.path(),
        Some("hardware".into()),
    ));
    store.mail_call_records_opened(true).unwrap();
    let mark = MailListMark::new(module_directory(home.path()), &desk.grants.fleet);
    Rig::attach_mark(home, store, peer, Some(ID), limit, Some(mark), open)
}

pub(crate) fn mark_file(rig: &Rig) -> PathBuf {
    module_directory(rig.home.path()).join(MailListMark::FILE)
}

pub(crate) fn offline(position: u64, rows: &[(&str, u64, bool)]) -> Value {
    let mut list = inventory(position, rows);
    list["sync_state"] = json!("offline");
    list
}

pub(crate) fn live_reply(peer: &Peer, owner: &str, reply: Reply) {
    peer.0
        .lock()
        .unwrap()
        .access
        .insert(owner.to_owned(), reply);
}

/// Sleeps between looks: on a paused clock the test then looks only while the
/// reader has nothing to do. A look can take the store's lock, and the reader
/// answers a lock that is taken with a retry, which a clock that never moves
/// would hold back for good.
pub(crate) async fn reached(mut predicate: impl FnMut() -> bool) {
    let deadline = std::time::Instant::now() + crate::test_support::HANG_GUARD;
    while !predicate() {
        assert!(
            std::time::Instant::now() < deadline,
            "Mail reader did not reach the expected state"
        );
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

pub(crate) fn seed_read(home: &Path, owner: &str, hardware: &str) {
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
        "agent_id":owner,"ability":MAIL,"reach":version.reach,"reach_digest":version.reach_digest,
        "acts_allowed":false,"picks":{"apps":[],"sites":[],"stores":{(Token::Mail.as_str()):["first"]}},
        "granted_at_ms":1,"machine_uuid":hardware
    }]})).unwrap()).unwrap();
}
