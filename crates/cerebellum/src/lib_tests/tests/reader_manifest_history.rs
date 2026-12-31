use serde_json::Value;

pub(super) fn remove_later_declarations(manifest: &mut Value) {
    let provides = manifest["capabilities"]["provides"].as_array_mut().unwrap();
    // The snapshots of the module's startup manifest predate the Notes capability.
    let before = provides.len();
    provides.retain(|entry| entry != "cap-notes-read/v1");
    assert_eq!(before - provides.len(), usize::from(cfg!(notes_reviewed)));

    // The snapshots also predate the Mail source capability, tool and operations.
    let keyed = usize::from(cfg!(mail_source_reviewed));
    let before = provides.len();
    provides.retain(|entry| entry != "mail-source/v1");
    assert_eq!(before - provides.len(), keyed);
    let (mut removed_tools, mut removed_methods) = (0, 0);
    for role in manifest["provides"].as_array_mut().unwrap() {
        if let Some(tools) = role.get_mut("tools").and_then(Value::as_array_mut) {
            let before = tools.len();
            tools.retain(|tool| tool["name"] != "mail_apple");
            removed_tools += before - tools.len();
        }
        if let Some(operations) = role.get_mut("operations").and_then(Value::as_array_mut) {
            let before = operations.len();
            operations.retain(|op| {
                !matches!(
                    op["name"].as_str(),
                    Some(
                        "mail.source_addresses"
                            | "mail.source_state"
                            | "mail.source_state_watch"
                            | "mail.gap_seen"
                            | "mail.next_batch"
                    )
                )
            });
            removed_methods += before - operations.len();
        }
    }
    assert_eq!(removed_tools, keyed);
    assert_eq!(removed_methods, 5 * keyed);
}

pub(super) fn remove_original_reader_capabilities(legacy: &mut Value) {
    // The Notes capability was already removed. Remove Calendar, Contacts,
    // Mail, Messages and Reminders for the snapshot before any reader existed.
    let ability_provides: Vec<_> = crate::ability::manifest_capabilities()
        .filter(|name| name != "cap-notes-read/v1")
        .collect();
    let provides = legacy["capabilities"]["provides"].as_array_mut().unwrap();
    let before = provides.len();
    provides.retain(|name| !ability_provides.iter().any(|token| name == token.as_str()));
    assert_eq!(before - provides.len(), ability_provides.len());
}
