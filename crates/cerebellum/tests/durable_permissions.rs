// Separate binary: changes XDG_DATA_HOME, which the permission store of a real start reads.
//! Permissions can be saved with the identity that this computer really has.
//! Every other test gives the store a made-up one, so without this test a system
//! that has none would only show when a person can't allow anything.

#[path = "support/machine_identity.rs"]
mod machine_identity;

use cerebellum::{
    agent_grants::AgentGrants,
    computer_grants::{durable_grant_store_health, this_machine_uuid, ComputerGrants},
};

#[test]
fn the_permission_store_of_a_real_start_can_record() {
    if !machine_identity::present() {
        return;
    }
    let identity = this_machine_uuid().unwrap();
    assert_eq!(this_machine_uuid().as_ref(), Some(&identity));

    let scratch = std::env::temp_dir().join(format!(
        "cerebellum-durable-permissions-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&scratch).unwrap();
    std::env::set_var("XDG_DATA_HOME", &scratch);
    let store = cerebellum_core::journal::journal_data_path("agent-grants.json").unwrap();
    assert!(store.starts_with(&scratch), "{}", store.display());

    let grants = AgentGrants::open_durable(this_machine_uuid()).unwrap();
    assert!(grants.can_record());
    assert_eq!(grants.machine_uuid(), Some(identity.as_str()));
    ComputerGrants::open_durable(this_machine_uuid());
    assert_eq!(durable_grant_store_health(), "loaded");

    // Without an identity nothing can be allowed, and the health reply says so.
    assert!(!AgentGrants::open_durable(None).unwrap().can_record());
    ComputerGrants::open_durable(None);
    assert_eq!(durable_grant_store_health(), "unreadable");
    std::fs::remove_dir_all(&scratch).unwrap();
}
