use serde_json::{json, Value};

use crate::app_command::AppCommand;

use super::{load_bytes, load_dir, parse_builtin, refused, TestDir, MODULE};
use crate::package::{
    builtin_names, check_guide, review_manifest, PackageReason, PackageReason::*, ReviewedManifest,
    HOST_BUILTINS, MAX_MANIFEST_BYTES, PHOTOSHOP_EXPORT,
};

const COMMAND_MANIFEST: &str = r#"{
    "format":"ck-ability/1",
    "name":"@acme/ability-drafts",
    "version":"1.0.0",
    "title":"Drafts",
    "operations":[{"name":"create","title":"Draft","summary":"Prepares a draft.","acts":true,
        "input":{"type":"object","properties":{},"required":[],"additionalProperties":false},
        "output":{"type":"object","properties":{},"required":[],"additionalProperties":false}}],
    "reach":{"apps":[],"sites":[],"stores":[],"app_commands":[
        {"platform":"macos","app":"com.apple.mail","command":"create_draft","operation":"create","outside":true}
    ]},
    "platforms":["macos"]
}"#;

const COMMANDS: &str = "/reach/app_commands";
const ENTRY: &str = "/reach/app_commands/0";
const PRIVATE: &str = "review-private-marker";
const PRIVATE_KEY: &str = r#""review-private-marker\u0001~/""#;

fn manifest() -> Value {
    serde_json::from_str(COMMAND_MANIFEST).unwrap()
}

fn review(value: &Value) -> ReviewedManifest {
    review_manifest(&serde_json::to_vec(value).unwrap()).unwrap()
}

fn review_refused(raw: &str, field: &str, reason: PackageReason) {
    let error = review_manifest(raw.as_bytes()).unwrap_err();
    assert_eq!((error.field.as_str(), error.reason), (field, reason));
    for text in [error.field.clone(), error.to_string(), format!("{error:?}")] {
        assert!(!text.contains(PRIVATE));
        assert!(!text.chars().any(char::is_control));
    }
}

fn refused_value(value: &Value, field: &str, reason: PackageReason) {
    review_refused(&value.to_string(), field, reason);
}

#[test]
fn review_binds_the_named_operation_and_hashes_only_the_canonical_reach() {
    let initial = review_manifest(COMMAND_MANIFEST.as_bytes()).unwrap();
    let [binding] = initial.commands() else {
        panic!("expected one checked command");
    };
    assert_eq!(binding.command(), AppCommand::MailCreateDraft);
    assert_eq!(binding.operation(), "create");

    let mut renamed = manifest();
    renamed["operations"][0]["name"] = json!("draft.compose");
    renamed["reach"]["app_commands"][0]["operation"] = json!("draft.compose");
    let renamed = review(&renamed);
    assert_eq!(renamed.commands()[0].command(), binding.command());
    assert_eq!(renamed.commands()[0].operation(), "draft.compose");
    assert_ne!(renamed.reach_digest(), initial.reach_digest());

    let reordered = COMMAND_MANIFEST.replace(
        r#""operation":"create","outside":true"#,
        r#""outside":true,"operation":"create""#,
    );
    assert_ne!(reordered, COMMAND_MANIFEST);
    let reordered = review_manifest(reordered.as_bytes()).unwrap();
    assert_eq!(reordered.reach_digest(), initial.reach_digest());
    let mut retitled = manifest();
    retitled["operations"][0]["title"] = json!("Compose");
    assert_eq!(review(&retitled).reach_digest(), initial.reach_digest());
}

#[test]
fn command_declarations_never_reach_the_loaders() {
    let bytes = COMMAND_MANIFEST.as_bytes();
    assert_eq!(review_manifest(bytes).unwrap().commands().len(), 1);
    let temp = TestDir::new();
    let dir = temp.package("@acme/ability-drafts", bytes, MODULE);
    refused(load_dir(dir), COMMANDS, MemberUnknown);
    refused(load_bytes(bytes, MODULE.into()), COMMANDS, MemberUnknown);
    refused(parse_builtin(bytes), COMMANDS, MemberUnknown);

    let mut removed = manifest();
    removed["reach"]
        .as_object_mut()
        .unwrap()
        .remove("app_commands");
    refused_value(&removed, "/reach", ReachEmpty);
    let bytes = serde_json::to_vec(&removed).unwrap();
    refused(load_bytes(&bytes, MODULE.into()), "/reach", ReachEmpty);
}

#[test]
fn photoshop_commands_load_only_from_the_compiled_in_manifest() {
    let builtin = HOST_BUILTINS
        .iter()
        .find(|row| row.name == PHOTOSHOP_EXPORT)
        .unwrap();
    assert_eq!(builtin.platform, "macos");
    assert_eq!(
        builtin.review_key,
        "CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION"
    );
    let package = parse_builtin(builtin.manifest).unwrap();
    let manifest = package.manifest();
    assert_eq!(manifest["name"], PHOTOSHOP_EXPORT);
    assert_eq!(manifest["title"], "Photoshop export");
    assert_eq!(manifest["platforms"], json!(["macos"]));
    assert_eq!(package.namespace(), Some("photoshop_export"));
    assert!(package.module_bytes().is_none());
    assert_eq!(package.commands().len(), 2);
    let commands = [
        (AppCommand::PhotoshopDocuments, "documents"),
        (AppCommand::PhotoshopExport, "export"),
    ];
    for (index, (command, operation)) in commands.into_iter().enumerate() {
        let binding = &package.commands()[index];
        assert_eq!(binding.command(), command);
        assert_eq!(binding.operation(), operation);
        let spec = command.spec();
        assert_eq!(spec.platform, "macos");
        assert_eq!(spec.app, "com.adobe.Photoshop");
        assert_eq!(spec.command, operation);
        assert_eq!(spec.card, "none");
        assert!(!spec.outside);
        assert_eq!(manifest["operations"][index]["acts"], true);
    }
    check_guide(
        builtin.guide.as_bytes(),
        package.namespace(),
        ["documents", "export"],
    )
    .unwrap();

    let mut copied = builtin.manifest.to_vec();
    copied.push(b' ');
    refused(parse_builtin(&copied), COMMANDS, MemberUnknown);

    let mut external = manifest.clone();
    external.as_object_mut().unwrap().remove("namespace");
    let name = "@example/ability-export";
    external["name"] = json!(name);
    let reviewed = review(&external);
    let pairs = |bindings: &[crate::package::CheckedCommand]| {
        bindings
            .iter()
            .map(|binding| (binding.command(), binding.operation().to_owned()))
            .collect::<Vec<_>>()
    };
    assert_eq!(pairs(reviewed.commands()), pairs(package.commands()));
    let bytes = serde_json::to_vec(&external).unwrap();
    let temp = TestDir::new();
    refused(
        load_dir(temp.package(name, &bytes, MODULE)),
        COMMANDS,
        MemberUnknown,
    );
    refused(load_bytes(&bytes, MODULE.into()), COMMANDS, MemberUnknown);

    external["operations"][0]["acts"] = json!(false);
    refused_value(&external, "/operations/0/acts", CommandNotActing);
}

#[test]
fn photoshop_schema_accepts_both_documented_export_shapes() {
    let builtin = HOST_BUILTINS
        .iter()
        .find(|row| row.name == PHOTOSHOP_EXPORT)
        .unwrap();
    let package = parse_builtin(builtin.manifest).unwrap();
    let ops = &package.manifest()["operations"];
    assert_eq!(
        ops[0]["input"],
        json!({"type":"object","properties":{},"required":[],"additionalProperties":false})
    );
    assert_eq!(ops[1]["output"]["required"], json!([]));
    assert_eq!(ops[1]["output"]["additionalProperties"], false);
    assert!(ops[1]["output"].get("anyOf").is_none());
    assert_eq!(ops[1]["output"]["properties"].as_object().unwrap().len(), 5);
    let export = package.operation_schemas("export").unwrap();
    for (result, accepted) in [
        (
            json!({"file":"/Users/Example/Pictures/Alfonso/cover.png","width":80,"height":100,"bytes":4000}),
            true,
        ),
        (json!({"status":"uncertain"}), true),
        (json!({"status":"saved"}), false),
        (json!({"status":"uncertain","extra":true}), false),
    ] {
        assert_eq!(
            export.output().validate(&result, None).is_ok(),
            accepted,
            "{result}"
        );
    }
}

#[test]
fn ordinary_review_keeps_the_installed_digest_and_name_rules() {
    let mut ordinary = manifest();
    ordinary["reach"] = json!({"apps":[],"sites":["https://example.com"],"stores":[]});
    let bytes = serde_json::to_vec(&ordinary).unwrap();
    let loaded = load_bytes(&bytes, MODULE.into()).unwrap();
    let reviewed = review_manifest(&bytes).unwrap();
    assert!(reviewed.commands().is_empty());
    assert_eq!(reviewed.reach_digest(), loaded.reach_digest());

    let mut namespace = ordinary.clone();
    namespace["namespace"] = json!("demo_drafts");
    refused_value(&namespace, "", MemberUnknown);
    let reserved = "@cortexkit/ability-mail-drafts";
    for name in builtin_names() {
        ordinary["name"] = json!(name);
        refused_value(&ordinary, "/name", BuiltinName);
        let bytes = serde_json::to_vec(&ordinary).unwrap();
        refused(load_bytes(&bytes, MODULE.into()), "/name", BuiltinName);
    }
    ordinary["name"] = json!(reserved);
    let bytes = serde_json::to_vec(&ordinary).unwrap();
    let temp = TestDir::new();
    refused(load_bytes(&bytes, MODULE.into()), "/name", BuiltinName);
    refused(
        load_dir(temp.package(reserved, &bytes, MODULE)),
        "/name",
        BuiltinName,
    );

    let mut command = manifest();
    command["name"] = json!(reserved);
    refused_value(&command, "/name", BuiltinName);
    command["platforms"] = json!(["windows"]);
    refused_value(&command, "/platforms/0", ValueUnknown);
}

#[test]
fn command_entry_shape_is_checked_before_member_types_and_values() {
    let valid = manifest();
    let entry = valid["reach"]["app_commands"][0].clone();
    for (commands, field, reason) in [
        (Value::Null, COMMANDS, WrongType),
        (json!({"0":entry}), COMMANDS, WrongType),
        (json!([]), COMMANDS, CountOutOfRange),
        (json!([entry, entry, entry]), COMMANDS, CountOutOfRange),
        (json!([[]]), ENTRY, WrongType),
        (json!([{}]), ENTRY, MemberMissing),
        (json!([{"Outside":true}]), ENTRY, MemberUnknown),
    ] {
        let mut bad = valid.clone();
        bad["reach"]["app_commands"] = commands;
        refused_value(&bad, field, reason);
    }

    let mut bad = valid.clone();
    let members = ["platform", "app", "command", "operation", "outside"];
    for key in members {
        bad["reach"]["app_commands"][0][key] = Value::Null;
    }
    for key in members {
        refused_value(&bad, &format!("{ENTRY}/{key}"), WrongType);
        bad["reach"]["app_commands"][0][key] = entry[key].clone();
    }
    review(&bad);

    let invalid_values = [
        ("platform", json!("MacOS")),
        ("app", json!("com.acme.app")),
        ("command", json!("other")),
        ("outside", json!(false)),
        ("operation", json!("draft.compose")),
    ];
    for (key, value) in &invalid_values {
        bad["reach"]["app_commands"][0][*key] = value.clone();
    }
    bad["reach"]["app_commands"][0]["outside"] = json!("true");
    refused_value(&bad, &format!("{ENTRY}/outside"), WrongType);
    bad["reach"]["app_commands"][0]["outside"] = json!(false);
    for (key, _) in invalid_values {
        refused_value(&bad, &format!("{ENTRY}/{key}"), ValueUnknown);
        bad["reach"]["app_commands"][0][key] = entry[key].clone();
    }
    review(&bad);
}

#[test]
fn reach_members_and_generic_platforms_keep_their_precedence() {
    let mut bad = manifest();
    bad["reach"]["apps"] = json!([{"title":"A"}]);
    bad["reach"]["sites"] = json!(["http://example.com"]);
    bad["reach"]["stores"] = json!(["unrecognized"]);
    bad["reach"]["app_commands"][0]["outside"] = json!(false);
    bad["platforms"] = json!(["linux", "linux"]);
    refused_value(&bad, "/reach/apps/0", MemberMissing);
    bad["reach"]["apps"][0]["macos"] = json!({"bundle_id":"com.acme.app"});
    refused_value(&bad, "/reach/sites/0", OriginInvalid);
    bad["reach"]["sites"] = json!(["https://example.com"]);
    refused_value(&bad, "/reach/stores/0", ValueUnknown);
    bad["reach"]["stores"] = json!(["cap/mail.read@1"]);
    refused_value(&bad, &format!("{ENTRY}/outside"), ValueUnknown);
    bad["reach"]["app_commands"][0]["outside"] = json!(true);
    refused_value(&bad, "/reach", ReachMixed);
    let mut empty_reach = manifest();
    for key in ["apps", "sites", "stores"] {
        empty_reach["reach"][key] = bad["reach"][key].take();
        refused_value(&empty_reach, "/reach", ReachMixed);
        empty_reach["reach"][key] = json!([]);
    }
    bad["reach"] = empty_reach["reach"].take();
    bad["operations"][0]["acts"] = json!(false);
    refused_value(&bad, "/platforms/1", NotUnique);
    bad["platforms"] = json!([]);
    refused_value(&bad, "/platforms", CountOutOfRange);
    bad["platforms"] = json!(["macos"]);
    refused_value(&bad, "/operations/0/acts", CommandNotActing);
    bad["operations"][0]["acts"] = json!(true);
    review(&bad);
}

#[test]
fn command_binding_precedes_effect_and_platform_narrowing() {
    let mut bad = manifest();
    bad["operations"][0]["acts"] = json!(false);
    let mut extra = bad["operations"][0].clone();
    bad["operations"]
        .as_array_mut()
        .unwrap()
        .push(extra.clone());
    bad["reach"]["app_commands"][0]["operation"] = json!("draft.compose");
    bad["platforms"] = json!(["windows", "linux"]);
    refused_value(&bad, "/operations/1/name", NotUnique);
    extra["name"] = json!("other");
    bad["operations"][1] = extra;
    refused_value(&bad, "/operations", CountOutOfRange);
    bad["operations"].as_array_mut().unwrap().pop();
    refused_value(&bad, &format!("{ENTRY}/operation"), ValueUnknown);
    bad["reach"]["app_commands"][0]["operation"] = json!("create");
    refused_value(&bad, "/operations/0/acts", CommandNotActing);
    bad["operations"][0]["acts"] = json!(true);
    refused_value(&bad, "/platforms", CountOutOfRange);
    bad["platforms"] = json!(["windows"]);
    refused_value(&bad, "/platforms/0", ValueUnknown);
    bad["platforms"] = json!(["macos"]);
    review(&bad);
}

#[test]
fn scan_redacts_duplicates_and_uses_actual_array_positions() {
    assert!(review_manifest(COMMAND_MANIFEST.as_bytes()).is_ok());
    review_refused(r#"{"format":0,"format":1}"#, "", DuplicateMember);
    review_refused(
        r#"{"reach":{"app_commands":[],"app_commands":[]}}"#,
        "/reach",
        DuplicateMember,
    );
    let known_duplicate =
        COMMAND_MANIFEST.replace(r#""outside":true"#, r#""outside":true,"out\u0073ide":true"#);
    review_refused(&known_duplicate, ENTRY, DuplicateMember);

    let private = format!(r#"{PRIVATE_KEY}:0,"\u0072eview-private-marker\u0001~\/":1"#);
    let private_duplicate =
        COMMAND_MANIFEST.replace(r#""outside":true"#, &format!(r#""outside":true,{private}"#));
    review_refused(&private_duplicate, ENTRY, DuplicateMember);
    review_refused(
        &format!(r#"{{"reach":{{"app_commands":{{"0":{{{private}}}}}}}}}"#),
        COMMANDS,
        DuplicateMember,
    );
    let property_duplicate = COMMAND_MANIFEST.replacen(
        r#""properties":{}"#,
        &format!(r#""properties":{{{private}}}"#),
        1,
    );
    review_refused(
        &property_duplicate,
        "/operations/0/input/properties",
        DuplicateMember,
    );
}

#[test]
fn scan_keeps_known_numeric_fields_but_not_private_keys() {
    assert!(review_manifest(COMMAND_MANIFEST.as_bytes()).is_ok());
    for (number, reason) in [
        ("-0", NumberNotInteger),
        ("9007199254740992", NumberOutOfRange),
    ] {
        let under_private = COMMAND_MANIFEST.replace(
            r#""outside":true"#,
            &format!(r#""outside":true,{PRIVATE_KEY}:{number}"#),
        );
        review_refused(&under_private, ENTRY, reason);
        let under_known =
            COMMAND_MANIFEST.replace(r#""outside":true"#, &format!(r#""outside":{number}"#));
        review_refused(&under_known, &format!("{ENTRY}/outside"), reason);
        review_refused(
            &format!(r#"{{"reach":{{"app_commands":{{"0":{{"outside":{number}}}}}}}}}"#),
            COMMANDS,
            reason,
        );
    }
}

#[test]
fn validation_redacts_to_the_first_unknown_member_at_its_position() {
    let valid = manifest();
    let private_key = format!("{PRIVATE}\u{0001}~/");
    for (parent, field) in [
        ("", ""),
        ("/reach/app_commands/0", ENTRY),
        ("/operations/0", "/operations/0"),
    ] {
        let mut bad = valid.clone();
        bad.pointer_mut(parent)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .insert(private_key.clone(), Value::Null);
        refused_value(&bad, field, MemberUnknown);
    }

    let input = "/operations/0/input";
    let mut bad = valid.clone();
    bad["operations"][0]["input"][&private_key] = json!(1);
    refused_value(&bad, input, SchemaKeyword);
    bad["operations"][0]["input"] = valid["operations"][0]["input"].clone();
    bad["operations"][0]["input"]["minLength"] = json!(1);
    refused_value(&bad, &format!("{input}/minLength"), SchemaKeyword);
    for key in [private_key, "type".to_owned()] {
        bad["operations"][0]["input"] = valid["operations"][0]["input"].clone();
        bad["operations"][0]["input"]["properties"][&key] = json!({"type":"unknown"});
        refused_value(&bad, &format!("{input}/properties"), SchemaType);
        bad["operations"][0]["input"]["properties"][&key]["type"] = json!("string");
        review(&bad);
    }
}

#[test]
fn scan_redacts_schema_fields_by_keyword_and_container_position() {
    let output = "/operations/0/output";
    for (members, suffix) in [
        (
            r#""items":{"anyOf":[{}, {"minLength":-0}]}"#,
            "/items/anyOf/1/minLength",
        ),
        (
            r#""items":{"anyOf":{"1":{"minLength":-0}}}"#,
            "/items/anyOf",
        ),
        (r#""properties":{"type":{"minLength":-0}}"#, "/properties"),
        (r#""properties":[-0]"#, "/properties"),
        (r#""enum":[{}, {"type":-0}]"#, "/enum/1"),
        (r#""default":{"type":-0}"#, "/default"),
        (r#""x-maxUtf8Bytes":-0"#, "/x-maxUtf8Bytes"),
        (r#""x-maxUTF8Bytes":-0"#, ""),
    ] {
        let raw = format!(r#"{{"operations":[{{"output":{{{members}}}}}]}}"#);
        review_refused(&raw, &format!("{output}{suffix}"), NumberNotInteger);
    }
}

#[test]
fn redaction_does_not_change_legacy_scan_or_validator_pointers() {
    let mut ordinary = manifest();
    ordinary["reach"] = json!({"apps":[],"sites":["https://example.com"],"stores":[]});
    let valid = ordinary.to_string();
    let name = ordinary["name"].as_str().unwrap();
    let temp = TestDir::new();
    let dir = temp.package(name, valid.as_bytes(), MODULE);
    load_dir(&dir).unwrap();
    load_bytes(valid.as_bytes(), MODULE.into()).unwrap();
    parse_builtin(valid.as_bytes()).unwrap();
    review_manifest(valid.as_bytes()).unwrap();

    let legacy_root_key = "/review-private-marker\u{0001}~0~1";
    let properties = "/operations/0/input/properties";
    for (raw, review_field, legacy_field, reason) in [
        (
            valid.replacen('{', &format!(r#"{{{PRIVATE_KEY}:0,"#), 1),
            "",
            legacy_root_key.to_owned(),
            MemberUnknown,
        ),
        (
            valid.replacen(
                '{',
                &format!(r#"{{{PRIVATE_KEY}:0,"\u0072eview-private-marker\u0001~\/":1,"#),
                1,
            ),
            "",
            legacy_root_key.to_owned(),
            DuplicateMember,
        ),
        (
            valid.replacen(
                r#""properties":{}"#,
                &format!(r#""properties":{{{PRIVATE_KEY}:{{"type":"unknown"}}}}"#),
                1,
            ),
            properties,
            format!("{properties}{legacy_root_key}/type"),
            SchemaType,
        ),
    ] {
        review_refused(&raw, review_field, reason);
        let bytes = raw.as_bytes();
        refused(
            load_dir(temp.package(name, bytes, MODULE)),
            &legacy_field,
            reason,
        );
        refused(load_bytes(bytes, MODULE.into()), &legacy_field, reason);
        refused(parse_builtin(bytes), &legacy_field, reason);
    }
}

#[test]
fn review_uses_the_manifest_byte_and_document_depth_limits() {
    let mut boundary = COMMAND_MANIFEST.to_owned();
    boundary.push_str(&" ".repeat(MAX_MANIFEST_BYTES as usize - boundary.len()));
    review_manifest(boundary.as_bytes()).unwrap();
    boundary.push(' ');
    review_refused(&boundary, "", TooLarge);
    // The scan accepts the syntax, but serde_json refuses the whole document.
    let deep = format!("{}null{}", "[".repeat(128), "]".repeat(128));
    review_refused(&deep, "", ManifestNotJson);
}
