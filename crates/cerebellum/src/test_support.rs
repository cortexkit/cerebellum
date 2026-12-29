mod hang_guard;
pub use hang_guard::HANG_GUARD;

#[cfg(test)]
pub(crate) mod cause_samples;
#[cfg(test)]
pub(crate) mod live_call;
#[cfg(test)]
pub(crate) mod mail_address_samples;
pub(crate) mod mail_vectors;

#[cfg(app_commands_test_support)]
pub mod mail_privacy;

#[cfg(test)]
pub(crate) fn contains_uuid(text: &str) -> bool {
    text.as_bytes().windows(36).any(|window| {
        window.iter().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => *b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
    })
}
#[cfg(test)]
pub(crate) fn head_website_facts(conversation: &str, agent: &str) -> crate::AcceptedBindFacts {
    crate::AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", conversation),
        Some(subc_protocol::Principal::Reserved {
            module_id: cerebellum_core::principal::SESSION_CALLER_MODULE_ID.into(),
        }),
        Some(&serde_json::json!({"agentProjectId": agent, "sessionKind": "primary"})),
        None,
        &subc_protocol::RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}
