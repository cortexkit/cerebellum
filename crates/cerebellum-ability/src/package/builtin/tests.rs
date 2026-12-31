use serde_json::{json, Value};

use super::{builtin_guide, builtin_manifest};
use crate::{
    package::{
        builtin_names, check_guide, codemode_operation_name, parse_builtin, HOST_BUILTINS,
        MAIL_ADDRESS,
    },
    schema::{args_schema, result_schema, validate_shape},
    Operation, Platform, Token, TOKENS,
};

fn identity(token: Token) -> (&'static str, &'static str) {
    match token {
        Token::Calendar => ("calendar", "Calendar"),
        Token::Reminders => ("reminders", "Reminders"),
        Token::Contacts => ("contacts", "Contacts"),
        Token::Messages => ("messages", "Messages"),
        Token::Mail => ("mail", "Mail"),
        Token::Notes => ("notes", "Notes"),
    }
}

fn wording(token: Token, op: &str) -> (&'static str, &'static str) {
    match (token, op) {
        (Token::Calendar, "calendars.list") => ("List calendars", "Lists the person's calendars."),
        (Token::Calendar, "events.list") => (
            "List events",
            "Lists events between two times at most 92 days apart.",
        ),
        (Token::Calendar, "events.get") => ("Get event", "Returns one event by id."),
        (Token::Reminders, "lists.list") => {
            ("List reminder lists", "Lists the person's reminder lists.")
        }
        (Token::Reminders, "reminders.list") => (
            "List reminders",
            "Lists reminders, optionally including completed ones.",
        ),
        (Token::Reminders, "reminders.get") => ("Get reminder", "Returns one reminder by id."),
        (Token::Contacts, "groups.list") => {
            ("List contact groups", "Lists the person's contact groups.")
        }
        (Token::Contacts, "contacts.list") => ("List contacts", "Lists contacts."),
        (Token::Contacts, "contacts.get") => ("Get contact", "Returns one contact by id."),
        (Token::Messages, "conversations.list") => (
            "List conversations",
            "Lists the person's message conversations.",
        ),
        (Token::Messages, "messages.list") => {
            ("List messages", "Lists messages in one conversation.")
        }
        (Token::Mail, "mailboxes.list") => ("List mailboxes", "Lists the person's mailboxes."),
        (Token::Mail, "messages.list") => {
            ("List messages", "Lists message summaries in one mailbox.")
        }
        (Token::Mail, "messages.get") => ("Get message", "Returns one mail message by id."),
        (Token::Notes, "folders.list") => (
            "List note folders",
            "Lists the note folders the person picked.",
        ),
        (Token::Notes, "notes.list") => (
            "List notes",
            "Lists notes in one picked folder, with optional search.",
        ),
        (Token::Notes, "notes.get") => ("Get note", "Reads one note by id."),
        _ => panic!("missing title and summary for {token:?} {op}"),
    }
}

fn generate_manifest(token: Token) -> String {
    let (stem, title) = identity(token);
    let platforms: Vec<_> = [
        (Platform::MacOs, "macos"),
        (Platform::Windows, "windows"),
        (Platform::Linux, "linux"),
    ]
    .into_iter()
    .filter_map(|(platform, name)| {
        (if token == Token::Notes {
            platform == Platform::MacOs
        } else {
            platform.tokens().contains(&token)
        })
        .then_some(name)
    })
    .collect();
    let operations: Vec<_> = token
        .info()
        .ops
        .iter()
        .map(|op| {
            let (title, summary) = wording(token, op.name);
            let mut input = args_schema(op);
            // Event window checks still happen in validate_args, not in the package schema.
            input.as_object_mut().unwrap().remove("x-maxWindowMs");
            let mut output = result_schema(op);
            if let Some(from) = output.pointer_mut(from_pointer(op)) {
                lift_nullable_name(from);
            }
            use_safe_integer_bounds(&mut input);
            use_safe_integer_bounds(&mut output);
            json!({
                "name": op.name,
                "title": title,
                "summary": summary,
                "acts": false,
                "input": input,
                "output": output,
            })
        })
        .collect();
    let manifest = json!({
        "format": "ck-ability/1",
        "name": format!("@cortexkit/ability-{stem}"),
        "namespace": stem,
        "version": "1.0.0",
        "title": title,
        "operations": operations,
        "reach": {"apps": [], "sites": [], "stores": [token.as_str()]},
        "platforms": platforms,
    });
    serde_json::to_string_pretty(&manifest).unwrap() + "\n"
}

fn use_safe_integer_bounds(schema: &mut Value) {
    const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

    if schema["type"] == "integer" {
        if schema["minimum"] == i64::MIN {
            schema["minimum"] = json!(-MAX_SAFE_INTEGER);
        }
        if schema["maximum"] == i64::MAX {
            schema["maximum"] = json!(MAX_SAFE_INTEGER);
        }
    }
    if let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for property in properties.values_mut() {
            use_safe_integer_bounds(property);
        }
    }
    if let Some(items) = schema.get_mut("items") {
        use_safe_integer_bounds(items);
    }
    if let Some(branches) = schema.get_mut("anyOf").and_then(Value::as_array_mut) {
        for branch in branches {
            use_safe_integer_bounds(branch);
        }
    }
}

fn from_pointer(op: &Operation) -> &'static str {
    if op.is_list {
        "/properties/items/items/properties/from"
    } else {
        "/properties/item/properties/from"
    }
}

fn lift_nullable_name(from: &mut Value) {
    let branches = from["anyOf"].as_array_mut().expect("nullable sender");
    let mut lifted = Vec::new();
    for branch in std::mem::take(branches) {
        if let Some(name) = branch.pointer("/properties/name") {
            // Keep the address schema intact in each branch, changing only the name schema.
            let name = name.as_object().expect("name schema");
            assert_eq!(name.len(), 1, "expected a bare anyOf for the sender name");
            for name_branch in name["anyOf"].as_array().expect("nullable sender name") {
                let mut address = branch.clone();
                address["properties"]["name"] = name_branch.clone();
                lifted.push(address);
            }
        } else {
            lifted.push(branch);
        }
    }
    assert!((1..=8).contains(&lifted.len()));
    *branches = lifted;
}

#[test]
fn included_manifests_match_the_live_schema_generator_byte_for_byte() {
    for token in TOKENS
        .map(|info| info.token)
        .into_iter()
        .filter(|&token| token != Token::Notes)
        .chain([Token::Notes])
    {
        let included = builtin_manifest(token);
        let generated = generate_manifest(token);
        if included != generated.as_bytes() {
            let first_difference = included
                .iter()
                .copied()
                .zip(generated.bytes())
                .position(|(a, b)| a != b)
                .unwrap_or(included.len().min(generated.len()));
            panic!("{token:?} manifest differs from the generator at byte {first_difference}");
        }
    }
}

#[test]
fn included_manifests_parse_with_pinned_package_digests() {
    for token in TOKENS.map(|info| info.token) {
        let expected = match token {
            Token::Calendar => {
                "sha256:6e780f2d34d7cc9697da69f5a21bdca2a23e15f06accfc82ec581e31e4798768"
            }
            Token::Reminders => {
                "sha256:0915e450c419566637f824381e75d425c81c0c936a9d38655c7e2ec2a6fdfb10"
            }
            Token::Contacts => {
                "sha256:32e083b224439a372b29393ffe19e733c47b58adef9314daeb14de430aeb7379"
            }
            Token::Messages => {
                "sha256:5a041263c715b74eab54aa1742ba8e92a7e3b7d4eb93a9180b23fb411a742c83"
            }
            Token::Mail => {
                "sha256:d5fa3b4cdf01a5e76f14a2bd619d4bb65d3c7aaa7ee4f14d38e05544d1ef07ea"
            }
            Token::Notes => {
                "sha256:fd0f3d1722a904ec4789dfbad21e8eab5f3f9221242343ab78813b5d2dd41848"
            }
        };
        let package = parse_builtin(builtin_manifest(token))
            .unwrap_or_else(|err| panic!("{token:?} manifest failed to parse: {err}"));
        assert_eq!(package.package_digest(), expected, "{token:?}");
        assert_eq!(package.module_bytes(), None, "{token:?}");
        let name = package.manifest()["name"].as_str().unwrap();
        assert!(
            builtin_names().any(|reserved| reserved == name),
            "{name} must be reserved"
        );
    }
}

#[test]
fn notes_is_not_a_recognized_store_without_its_review() {
    if !cfg!(notes_reviewed) {
        assert!(parse_builtin(builtin_manifest(Token::Notes)).is_err());
        assert!(!builtin_names().any(|name| name == "@cortexkit/ability-notes"));
        assert!(serde_json::from_value::<Token>(json!("cap/notes.read@1")).is_err());
    }
}

#[test]
fn retired_mail_address_has_no_builtin_manifest_but_stays_reserved() {
    assert!(builtin_names().any(|name| name == MAIL_ADDRESS));
    assert!(!HOST_BUILTINS
        .iter()
        .any(|builtin| builtin.name == MAIL_ADDRESS));
}

#[test]
fn list_output_allows_only_positive_integer_omission_counts() {
    for (token, operation) in [
        (Token::Contacts, "contacts.list"),
        (Token::Calendar, "events.list"),
        (Token::Reminders, "reminders.list"),
    ] {
        let package = parse_builtin(builtin_manifest(token)).unwrap();
        let schema = package.operation_schemas(operation).unwrap().output();
        for (result, accepted) in [
            (json!({"items": []}), true),
            (json!({"items": [], "omitted": 1}), true),
            (json!({"items": [], "omitted": 0}), false),
            (json!({"items": [], "omitted": -1}), false),
            (json!({"items": [], "omitted": 1.5}), false),
            (json!({"items": [], "omitted": "1"}), false),
        ] {
            assert_eq!(
                schema.validate(&result, None).is_ok(),
                accepted,
                "{operation}: {result}"
            );
        }
    }
}

#[test]
fn flattened_mail_sender_schema_accepts_the_same_values_as_the_live_schema() {
    let token = Token::Mail;
    let package = parse_builtin(builtin_manifest(token)).unwrap();
    let operations = package.manifest()["operations"].as_array().unwrap();
    let cases = [
        (Value::Null, true),
        (json!({"name": null, "address": "x@example.com"}), true),
        (json!({"name": "x", "address": "x@example.com"}), true),
        (json!({"name": 42, "address": "x@example.com"}), false),
    ];
    for name in ["messages.list", "messages.get"] {
        let op = token.operation(name).unwrap();
        let output = result_schema(op);
        let live_from = output.pointer(from_pointer(op)).unwrap();
        let manifest_op = operations.iter().find(|op| op["name"] == name).unwrap();
        let manifest_from = manifest_op["output"].pointer(from_pointer(op)).unwrap();
        for (value, accepted) in &cases {
            let live = validate_shape(live_from, value, "from");
            let manifest = validate_shape(manifest_from, value, "from");
            assert_eq!(live.is_ok(), *accepted, "{name}: {value}");
            assert_eq!(manifest, live, "{name}: {value}");
        }
    }
}

#[test]
fn every_builtin_declares_its_short_name_as_namespace() {
    for token in TOKENS.map(|info| info.token) {
        let package = parse_builtin(builtin_manifest(token)).unwrap();
        assert_eq!(package.namespace(), Some(identity(token).0), "{token:?}");
    }
}

#[test]
fn only_a_builtin_manifest_may_name_a_namespace() {
    let mut manifest: Value = serde_json::from_slice(builtin_manifest(Token::Calendar)).unwrap();
    manifest["name"] = json!("@acme/ability-calendar");
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let error = crate::package::load_bytes(&bytes, b"\0asm\x01\0\0\0".to_vec()).unwrap_err();
    assert_eq!(error.field, "/namespace");
    assert_eq!(error.reason, crate::package::PackageReason::MemberUnknown);

    for bad in [json!("Calendar"), json!("then"), json!(7)] {
        let mut manifest: Value =
            serde_json::from_slice(builtin_manifest(Token::Calendar)).unwrap();
        manifest["namespace"] = bad.clone();
        let error = parse_builtin(&serde_json::to_vec(&manifest).unwrap()).unwrap_err();
        assert_eq!(error.field, "/namespace", "{bad}");
    }
}

#[test]
fn every_builtin_guide_passes_the_staging_guide_check() {
    for token in TOKENS.map(|info| info.token) {
        let package = parse_builtin(builtin_manifest(token)).unwrap();
        let operations = package.manifest()["operations"].as_array().unwrap();
        let guide = builtin_guide(token);
        assert_eq!(
            check_guide(
                guide.as_bytes(),
                package.namespace(),
                operations.iter().map(|op| op["name"].as_str().unwrap()),
            ),
            Ok(()),
            "{token:?}"
        );
        assert!(
            guide.len() <= 4096,
            "{token:?} guide is {} bytes",
            guide.len()
        );
    }
}

#[test]
fn builtin_operation_names_stay_distinct_in_codemode() {
    // Codemode names `events.list` as `events_list`. Two operations in one
    // ability must not collapse to the same name, or codemode refuses both.
    for token in TOKENS.map(|info| info.token) {
        let package = parse_builtin(builtin_manifest(token)).unwrap();
        let operations = package.manifest()["operations"].as_array().unwrap();
        let mut names = std::collections::BTreeSet::new();
        for operation in operations {
            let name = codemode_operation_name(operation["name"].as_str().unwrap());
            assert!(names.insert(name.clone()), "{token:?}: {name} collides");
        }
        assert_eq!(names.len(), operations.len(), "{token:?}");
    }
}
