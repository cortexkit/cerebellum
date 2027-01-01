//! Test helpers for isolated stores and their scripted peers.

#[cfg(test)]
pub(crate) fn head_stamp(scope: &str, agent: &str) -> subc_protocol::scope::ScopeStamp {
    use subc_protocol::{
        scope::{ScopeAttributes, ScopeKind, ScopeStamp},
        Principal,
    };
    let owner = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    ScopeStamp::new(owner, scope, 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(agent.into())))
}

pub use crate::agent_data::checkpoint::replacement::faults as checkpoint_faults;
#[cfg(agent_data_fixtures)]
pub use crate::agent_data::fixtures::ReadPoint;
pub use crate::agent_data::test_fixture::{params, FakeDoor};
pub use crate::private_content::fixtures::{
    read_marks, write_restore_marker, write_restore_marks, MarkScratch, MARKER_NAME,
};

pub fn hex(bytes: &[u8]) -> String {
    crate::agent_data::door::hex(bytes)
}

pub fn is_lower_hex(text: &str) -> bool {
    crate::agent_data::door::is_lower_hex(text)
}
