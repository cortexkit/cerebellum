//! The refusals among the examples on the Permissions page. They are for display
//! only, and nobody can ask for others.

use super::{row_id, SharedDeny, ABILITY};
use crate::fleet_permissions::display_samples::{AGENT, AT, DOMAIN, TO};
use cingulate_grant::{
    resource_label, DenyComputers, DenyInput, DenyPayload, DenyRowInput, DenySubject, Resource,
    ResourceKind, SubjectKind,
};
use cortexkit_fleet_guard::cingulate_grant::DenyHolder;

/// To one address, to a domain, to anyone, and every use of the ability.
pub(crate) fn display_denials() -> Vec<SharedDeny> {
    let exact = format!("exact:{TO}");
    let domain = format!("domain:{DOMAIN}");
    let keys = [
        Some(exact.as_str()),
        Some(domain.as_str()),
        Some("anyone"),
        None,
    ];
    let denial = |(number, key): (u64, Option<&str>)| {
        let alone = DenyPayload::encode(DenyInput {
            deny_id: format!("{number:032x}"),
            issuer: "cerebellum".into(),
            computers: DenyComputers::Fleet,
            rows: vec![DenyRowInput {
                holder: DenyHolder::Agent {
                    agent_id: AGENT.into(),
                },
                subject: DenySubject {
                    kind: SubjectKind::Ability,
                    id: ABILITY.into(),
                },
                resource: key.map(|key| Resource {
                    kind: ResourceKind::Email,
                    key: key.into(),
                    label: resource_label(ResourceKind::Email, key).unwrap(),
                }),
                actions: None,
            }],
        })
        .unwrap();
        let deny_id = alone.deny_id().to_owned();
        SharedDeny {
            id: row_id(&deny_id, 0),
            deny_id,
            record_digest: cortexkit_fleet_guard::cortexkit_fleet_records::fingerprint(
                alone.canonical_bytes(),
            ),
            denied_at_ms: Some(AT),
            alone,
        }
    };
    (20..).zip(keys).map(denial).collect()
}
