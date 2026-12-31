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
