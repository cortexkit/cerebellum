//! Work phases for ability access management requests.

use cerebellum_core::budgets::{budget, ActionBudget};
use cerebellum_permissions::fleet_permissions::budgets::{CALL_RECORD_BEGIN_MS, STORE_MS};

use super::operations as ability_access;

budget!(
    MANAGEMENT_ABILITY_ACCESS_CHOICES,
    ability_access::CHOICES,
    [("source", 10_000, 1), ("store", STORE_MS, 1)]
);
pub(crate) const ABILITY_GRANT_CONFIRM_MS: u64 = 290_000;
budget!(
    MANAGEMENT_ABILITY_ACCESS_GRANT,
    ability_access::GRANT,
    [(
        "validation_and_commit",
        300_000 - ABILITY_GRANT_CONFIRM_MS - CALL_RECORD_BEGIN_MS,
        1
    )]
);
budget!(
    MANAGEMENT_ABILITY_ACCESS_REVOKE,
    ability_access::REVOKE,
    [("store", STORE_MS, 2)]
);
budget!(
    MANAGEMENT_ABILITY_ACCESS_GET,
    ability_access::GET,
    [("store", STORE_MS, 1)]
);
budget!(
    MANAGEMENT_ABILITY_ACCESS_LIST,
    ability_access::LIST,
    [("store", STORE_MS, 1)]
);
budget!(
    MANAGEMENT_ABILITY_ACCESS_GUIDES,
    ability_access::GUIDES,
    [("store", STORE_MS, 1)]
);
budget!(
    MANAGEMENT_ABILITY_ACCESS_AUTOMATIONS,
    ability_access::AUTOMATIONS,
    [("store", STORE_MS, 1)]
);
