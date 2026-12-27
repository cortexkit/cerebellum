use cerebellum_core::activity::{ActivityLog, Code, Detail, Place, Who};

use crate::AcceptedBindFacts;

pub(crate) fn who(facts: &AcceptedBindFacts) -> Who {
    attributed(
        facts,
        &facts.identity.agent_project_id,
        facts.flow_id.as_deref(),
    )
}

pub(crate) fn attributed(facts: &AcceptedBindFacts, agent: &str, flow: Option<&str>) -> Who {
    Who::for_call(
        agent,
        &facts.identity.conversation_key,
        &crate::principal_label(&facts.principal),
        &facts.identity.origin,
        flow,
    )
}

pub(crate) fn note(
    log: &ActivityLog,
    facts: &AcceptedBindFacts,
    what: &str,
    place: Place,
    how: &str,
    count: Option<usize>,
) {
    let details = count.map(Detail::ItemsRead);
    log.note_with(
        who(facts),
        Code::new(what),
        place,
        Code::new(how),
        details.as_slice(),
    );
}

pub(crate) fn item_count(body: &serde_json::Value) -> Option<usize> {
    body.get("items")
        .or_else(|| body.get("choices"))
        .and_then(serde_json::Value::as_array)
        .map(Vec::len)
        .or_else(|| body.get("item").map(|_| 1))
}
