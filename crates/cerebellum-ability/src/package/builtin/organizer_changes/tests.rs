use super::*;
use crate::{
    changes::reply::{ORGANIZER_REFUSAL_COUNT, REFUSALS},
    package::{check_guide, codemode_operation_name, load_bytes, parse_builtin, PackageReason},
};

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

/// Refusals that this ability's changes can't get, so its guide leaves them out.
fn never_refused_with(token: Token) -> &'static [&'static str] {
    match token {
        Token::Calendar => &["contact_out_of_scope", "content_would_be_lost"],
        Token::Reminders => &[
            "contact_out_of_scope",
            "content_would_be_lost",
            "not_organizer",
        ],
        _ => &["item_recurring", "kind_mismatch", "not_organizer"],
    }
}

#[test]
fn keyed_guides_explain_every_change_and_refusal_and_keep_the_readers_guide() {
    const ONLY_READS: &str = "It can't change anything.";
    for token in ORGANIZERS {
        let package = parse_builtin(builtin_organizer_changes_manifest(token).unwrap()).unwrap();
        let guide = builtin_organizer_changes_guide(token).unwrap();
        let names = package.manifest()["operations"].as_array().unwrap().iter();
        let names: Vec<_> = names.map(|op| op["name"].as_str().unwrap()).collect();
        check_guide(guide.as_bytes(), package.namespace(), names.iter().copied()).unwrap();
        for name in names {
            let heading = format!(
                "`tools.{}.{}` (action `{name}`)",
                package.namespace().unwrap(),
                codemode_operation_name(name)
            );
            assert!(guide.contains(&heading), "{heading}");
        }
        for &code in &REFUSALS[..ORGANIZER_REFUSAL_COUNT] {
            let explained = guide.contains(&format!("`{code}`"));
            let possible = !never_refused_with(token).contains(&code);
            assert_eq!(explained, possible, "{token:?}: {code}");
        }
        let words = guide.split_whitespace().collect::<Vec<_>>().join(" ");
        for word in [
            "your settings in Alfonso",
            "without a `revision`",
            "always asks",
            "`status: \"uncertain\"`",
            "`unrecorded`",
            "`call_outcome_unknown`",
            "at most 48 hours",
        ] {
            assert!(words.contains(word), "{token:?}: {word}");
        }
        assert!(guide.len() <= 8192, "{token:?}: {} bytes", guide.len());

        // Apart from the one sentence, the keyed guide only adds to the other.
        assert!(!guide.contains(ONLY_READS));
        let reader = builtin_guide(token);
        let (before, after) = reader.split_once(ONLY_READS).unwrap();
        assert!(guide.starts_with(before) && guide.contains(after));
        assert!(!reader.contains("revision"));
    }
    let calendar = builtin_organizer_changes_guide(Token::Calendar).unwrap();
    assert!(calendar.contains("`id` can change when its time changes"));
    for token in [Token::Messages, Token::Mail] {
        assert!(builtin_organizer_changes_guide(token).is_none());
    }
}

#[test]
fn notes_change_package_exists_only_with_all_review_keys() {
    let keyed = builtin_organizer_changes_manifest(Token::Notes);
    let guide = builtin_organizer_changes_guide(Token::Notes);
    if !cfg!(all(notes_reviewed, organizer_changes_reviewed)) {
        assert!(keyed.is_none() && guide.is_none());
        return;
    }
    let reader = parse_builtin(builtin_manifest(Token::Notes)).unwrap();
    let package = parse_builtin(keyed.unwrap()).unwrap();
    assert_eq!(reader.reach_digest(), package.reach_digest());
    let mut reading = package.manifest().clone();
    let ops = reading["operations"].as_array_mut().unwrap();
    let changes = ops.split_off(3);
    let item = &mut ops[2]["output"]["properties"]["item"];
    assert_eq!(
        item["required"].as_array_mut().unwrap().pop(),
        Some(json!("revision"))
    );
    assert!(item["properties"]
        .as_object_mut()
        .unwrap()
        .remove("revision")
        .is_some());
    assert_eq!(&reading, reader.manifest());
    assert_eq!(changes.len(), 4);
    for (op, name) in
        changes
            .iter()
            .zip(["notes.create", "notes.append", "notes.edit", "notes.delete"])
    {
        assert_eq!(op["name"], name);
        assert_eq!(op["changes"], true);
        assert_eq!(
            op["output"]["anyOf"][2]["properties"]["outcome"]["enum"],
            json!(&REFUSALS[..])
        );
    }
    let ops = package.manifest()["operations"].as_array().unwrap();
    check_guide(
        guide.unwrap().as_bytes(),
        package.namespace(),
        ops.iter().map(|op| op["name"].as_str().unwrap()),
    )
    .unwrap();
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
            (json!({"outcome": "item_changed", "recorded": false}), false),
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
