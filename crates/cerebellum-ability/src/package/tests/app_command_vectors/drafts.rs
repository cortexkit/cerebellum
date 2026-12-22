use std::fs;

use serde_json::json;

use super::{corpus, inventory, read_json};
use crate::app_command::{decode, AppCommand};

#[test]
fn draft_vectors_match_the_registry_decoder() {
    let cases = inventory::cases("draft");
    let mut accepted = Vec::new();
    for case in cases.keys().map(String::as_str) {
        let path = corpus().join(case);
        let raw = fs::read(path.join("input.json")).unwrap();
        let expected = read_json(&path.join("expected.json"));
        let actual = match decode(AppCommand::MailCreateDraft, &raw) {
            Ok(_) => {
                accepted.push(case);
                json!({"kind": "draft", "accepted": true})
            }
            Err(error) => {
                for diagnostic in [&error.field, &error.to_string(), &format!("{error:?}")] {
                    assert!(
                        !diagnostic.contains("draft-vector-private"),
                        "{case}: echoed a key"
                    );
                    assert!(
                        !diagnostic.chars().any(char::is_control),
                        "{case}: echoed a control"
                    );
                }
                json!({"kind": "draft", "field": error.field, "reason": error.reason.as_str()})
            }
        };
        assert_eq!(actual, expected, "{case}");
    }
    assert!(!accepted.is_empty() && accepted.len() < cases.len());
    inventory::check_controls(&cases, &accepted);
}
