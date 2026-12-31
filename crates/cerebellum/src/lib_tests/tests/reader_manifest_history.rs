use serde_json::Value;

pub(super) fn remove_later_capabilities(provides: &mut Vec<Value>, mail_tool: usize) {
    // The snapshots of the module's startup manifest predate these capabilities.
    // Check each one separately before comparing with the earlier snapshots.
    for (capability, expected) in [
        ("cap-mail-address/v1", mail_tool),
        ("cap-notes-read/v1", usize::from(cfg!(notes_reviewed))),
    ] {
        let before = provides.len();
        provides.retain(|entry| entry != capability);
        assert_eq!(before - provides.len(), expected, "{capability}");
    }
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
