//! The build variable that names the agent allowed to drive the desktop app's
//! review copy (see `crates/cerebellum-desktop/src/computer_capability/operator_apps.rs`).
//!
//! Only a build staged on a CortexKit Mac names one. A public release names
//! none, and then every agent is refused the review copy.

/// Set by whoever builds. `scripts/stage.sh` hands it to the release build;
/// every other caller of the release launcher has it dropped.
pub(crate) const KEY: &str = "CEREBELLUM_REVIEW_COPY_DRIVER";

/// The agent id in `value`, or `None` when the build names no agent.
///
/// An id is `agent_` and 8 to 32 lowercase hex digits. Anything else stops the
/// build: it would match no agent, and the exemption would be missing from a
/// build that asked for it.
pub(crate) fn parse(value: &str) -> Result<Option<&str>, &'static str> {
    if value.is_empty() {
        return Ok(None);
    }
    value
        .strip_prefix("agent_")
        .filter(|digits| {
            (8..=32).contains(&digits.len())
                && digits
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        })
        .map(|_| Some(value))
        .ok_or("must be one agent id: agent_ and 8 to 32 lowercase hex digits")
}
