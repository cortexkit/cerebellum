use serde_json::{json, Value};

use super::builtin_manifest;
use crate::{
    package::{parse_builtin, BUILTIN_NAMES},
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
    .filter_map(|(platform, name)| platform.tokens().contains(&token).then_some(name))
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
    for token in TOKENS.map(|info| info.token) {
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
                "sha256:7a05a55cee1820f3b9941f88e16203a4574677c72d27bae7640a024ac022b224"
            }
            Token::Reminders => {
                "sha256:c65360ef916d5a77e0564adde1d10c47bb6810bc347f559f4ae875429a5f22d4"
            }
            Token::Contacts => {
                "sha256:fabe079a16baba5c8b4cf39aa29fede754f2f1ae7355e42c99f9af032b17b73f"
            }
            Token::Messages => {
                "sha256:c9f8c303d333c9076830845aad4da5bd70099edd0df06ef3a7a8f25863d271a0"
            }
            Token::Mail => {
                "sha256:fb19739a967274ffaf24c2f0568a6b83ab53a91782dc2b3405efacde8bfb9e76"
            }
        };
        let package = parse_builtin(builtin_manifest(token))
            .unwrap_or_else(|err| panic!("{token:?} manifest failed to parse: {err}"));
        assert_eq!(package.package_digest(), expected, "{token:?}");
        assert_eq!(package.module_bytes(), None, "{token:?}");
        let name = package.manifest()["name"].as_str().unwrap();
        assert!(BUILTIN_NAMES.contains(&name), "{name} must be reserved");
    }
}

#[test]
fn contacts_list_output_allows_only_positive_integer_omission_counts() {
    let package = parse_builtin(builtin_manifest(Token::Contacts)).unwrap();
    let schema = package.operation_schemas("contacts.list").unwrap().output();
    for (result, accepted) in [
        (json!({"items": []}), true),
        (json!({"items": [], "omitted": 1}), true),
        (json!({"items": [], "omitted": 0}), false),
        (json!({"items": [], "omitted": -1}), false),
        (json!({"items": [], "omitted": 1.5}), false),
        (json!({"items": [], "omitted": "1"}), false),
    ] {
        assert_eq!(schema.validate(&result, None).is_ok(), accepted, "{result}");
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
