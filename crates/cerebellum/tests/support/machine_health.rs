//! The health of a real module on a machine without `/etc/machine-id`, such as a
//! bare build container.

use subc_protocol::session::HealthStatus;

/// The answer without the notice that this machine has no identity. A test that
/// isn't about permissions needs the rest. Everywhere else the answer is returned
/// as it came, notice included.
pub fn without_identity_notice(
    status: HealthStatus,
    detail: Option<String>,
) -> (HealthStatus, Option<String>) {
    if cerebellum::computer_grants::this_machine_uuid().is_some() {
        return (status, detail);
    }
    let rest: Vec<&str> = detail
        .iter()
        .flat_map(|detail| detail.split("; "))
        .filter(|reason| !reason.starts_with("This computer has no valid ID in "))
        .collect();
    match (status, rest.is_empty()) {
        (HealthStatus::Degraded, true) => (HealthStatus::Ok, None),
        (_, true) => (status, None),
        (_, false) => (status, Some(rest.join("; "))),
    }
}
