use super::*;
use crate::package::{load_bytes, parse_builtin, PackageReason};

#[test]
fn keyed_manifests_add_only_eleven_changes_and_optional_read_revisions() {
    for (token, names) in [
        (
            Token::Calendar,
            &["events.create", "events.edit", "events.delete"][..],
        ),
        (
            Token::Reminders,
            &[
                "reminders.complete",
                "reminders.reopen",
                "reminders.create",
                "reminders.edit",
                "reminders.delete",
            ][..],
        ),
        (
            Token::Contacts,
            &["contacts.create", "contacts.edit", "contacts.delete"][..],
        ),
    ] {
        let reader = parse_builtin(builtin_manifest(token)).unwrap();
        let keyed = parse_builtin(builtin_organizer_changes_manifest(token).unwrap()).unwrap();
        assert_eq!(reader.reach_digest(), keyed.reach_digest());
        let mut pared = keyed.manifest().clone();
        let ops = pared["operations"].as_array_mut().unwrap();
        assert_eq!(ops.len(), 3 + names.len());
        for (op, name) in ops.drain(3..).zip(names) {
            assert_eq!(op["name"], *name);
            assert_eq!(op["changes"], true);
            assert_eq!(op["acts"], false);
        }
        for (index, op) in ops.iter_mut().enumerate() {
            assert!(op.get("changes").is_none());
            let item_path = match index {
                0 | 1 => "/output/properties/items/items",
                _ => "/output/properties/item",
            };
            let item = op.pointer_mut(item_path).unwrap();
            let rev = item["properties"]
                .as_object_mut()
                .unwrap()
                .remove("revision");
            if index == 0 {
                assert!(rev.is_none());
            } else {
                let rev = rev.unwrap();
                assert!(!item["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("revision")));
                assert!(
                    crate::schema::validate_shape(&rev, &json!("é".repeat(64)), "revision").is_ok()
                );
                assert!(
                    crate::schema::validate_shape(&rev, &json!("é".repeat(65)), "revision")
                        .is_err()
                );
                assert!(crate::schema::validate_shape(&rev, &Value::Null, "revision").is_err());
            }
        }
        assert_eq!(&pared, reader.manifest());
    }
    for token in [Token::Messages, Token::Mail] {
        assert!(builtin_organizer_changes_manifest(token).is_none());
    }
}

#[test]
fn installed_and_modified_builtins_cannot_declare_changes() {
    let bytes = builtin_organizer_changes_manifest(Token::Reminders).unwrap();
    let mut copy: Value = serde_json::from_slice(bytes).unwrap();
    copy["title"] = json!("Not the compiled-in manifest");
    let altered = serde_json::to_vec(&copy).unwrap();
    let error = parse_builtin(&altered).unwrap_err();
    assert_eq!(error.reason, PackageReason::MemberUnknown);
    assert_eq!(error.field, "/operations/3/changes");

    copy.as_object_mut().unwrap().remove("namespace");
    // Keep the built-in name: it cannot authorize the member by itself.
    let installed = serde_json::to_vec(&copy).unwrap();
    let error = load_bytes(&installed, b"\0asm\x01\0\0\0".to_vec()).unwrap_err();
    assert_eq!(error.reason, PackageReason::MemberUnknown);
    assert_eq!(error.field, "/operations/3/changes");
}

#[test]
fn change_output_distinguishes_done_uncertain_and_refused() {
    let package =
        parse_builtin(builtin_organizer_changes_manifest(Token::Reminders).unwrap()).unwrap();
    for (name, deleted) in [("reminders.complete", false), ("reminders.delete", true)] {
        let output = package.operation_schemas(name).unwrap().output();
        for (reply, accepted) in [
            (
                json!({"result": {"status": "done", "id": "opaque", "revision": "new"}}),
                !deleted,
            ),
            (
                json!({"result": {"status": "done", "id": "opaque"}}),
                deleted,
            ),
            (
                json!({"result": {"status": "done", "id": "opaque", "revision": null}}),
                false,
            ),
            (
                json!({"result": {"status": "uncertain"}, "effect_status": "effect_indeterminate"}),
                true,
            ),
            (json!({"result": {"status": "uncertain"}}), false),
            (json!({"outcome": "item_changed"}), true),
            (
                json!({"outcome": "consent_unavailable", "retryable": true}),
                true,
            ),
            (json!({"outcome": "item_changed", "recorded": false}), true),
            (json!({"outcome": "made_up"}), false),
            (
                json!({"outcome": "item_changed", "result": {"status": "uncertain"}}),
                false,
            ),
            (json!({}), false),
        ] {
            assert_eq!(
                output.validate(&reply, None).is_ok(),
                accepted,
                "{name}: {reply}"
            );
        }
    }
}
