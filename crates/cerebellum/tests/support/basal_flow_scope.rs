use subc_protocol::scope::{ScopeAttributes, ScopeCarrier, ScopeKind, ScopeRecord};
use subc_protocol::Principal;

pub const AGENT: &str = "ag_fixture";
pub const FLOW_ID: &str = "flow-x";

/// Synthetic installed flow records shared by the Prefrontal and Basal owner
/// cases. The carrier names Cerebellum because the tests open routes to it.
pub fn installed_record(global: bool) -> ScopeRecord {
    let attributes = ScopeAttributes::new()
        .with_flow_id(Some(if global { "global" } else { FLOW_ID }.into()))
        .with_flow_version(Some(1))
        .with_flow_code_hash(Some("a".repeat(64)))
        .with_flow_install_id(Some("install-1".into()))
        .with_agent_id((!global).then(|| AGENT.into()))
        .with_delegates(!global);
    ScopeRecord::new("0123456789abcdef0123456789abcdef", 1, ScopeKind::Head)
        .with_attributes(attributes)
        .with_carriers(vec![ScopeCarrier::new(Principal::Reserved {
            module_id: "basal".into(),
        })
        .with_targets(Some(vec!["cerebellum".into()]))])
}
