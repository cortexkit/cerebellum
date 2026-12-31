use serde_json::Value;

pub(super) fn remove_later_capabilities(provides: &mut Vec<Value>) {
    // The snapshots of the module's startup manifest predate the Notes capability.
    let before = provides.len();
    provides.retain(|entry| entry != "cap-notes-read/v1");
    assert_eq!(before - provides.len(), usize::from(cfg!(notes_reviewed)));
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
