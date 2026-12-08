use super::{manifest, parse, parse_builtin, refused, Package, PackageError, Value};
use crate::{package::PackageReason::*, schema::SchemaValidationError};
use serde_json::json;

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false})
}

fn parse_schema(side: &str, schema: Value) -> Result<Package, PackageError> {
    let mut value = manifest();
    value["operations"][0][side] = schema;
    parse(&value)
}

fn parse_input_member(member: Value) -> Result<Package, PackageError> {
    parse_schema("input", object(json!({"a~/b":member}), &[]))
}

const MEMBER_FIELD: &str = "/operations/0/input/properties/a~0~1b";

#[test]
fn schema_types_and_keywords_are_closed() {
    for (node, suffix, reason) in [
        (json!({"type":"number"}), "/type", SchemaType),
        (json!({"type":["string","null"]}), "/type", SchemaType),
        (json!({}), "", SchemaType),
        (json!(false), "", SchemaType),
        (
            json!({"type":"string","minimum":-1}),
            "/minimum",
            SchemaKeyword,
        ),
        (
            json!({"type":"null","maximum":0}),
            "/maximum",
            SchemaKeyword,
        ),
        (
            json!({"type":"integer","maximum":"1"}),
            "/maximum",
            SchemaKeyword,
        ),
        (
            json!({"type":"string","items":{"type":"null"}}),
            "/items",
            SchemaKeyword,
        ),
        (json!({"type":"null","$ref":"#"}), "/$ref", SchemaKeyword),
        (
            json!({"type":"integer","x-maxWindowMs":1}),
            "/x-maxWindowMs",
            SchemaKeyword,
        ),
        (
            json!({"type":"string","format":"time"}),
            "/format",
            SchemaKeyword,
        ),
        (
            json!({"type":"string","x-maxUtf8Bytes":-1}),
            "/x-maxUtf8Bytes",
            SchemaKeyword,
        ),
        (
            json!({"type":"array","items":{"type":"null"},"minItems":true}),
            "/minItems",
            SchemaKeyword,
        ),
    ] {
        refused(
            parse_input_member(node),
            &format!("{MEMBER_FIELD}{suffix}"),
            reason,
        );
    }
    refused(
        parse_schema("input", json!({"anyOf":[{"type":"null"}]})),
        "/operations/0/input",
        SchemaType,
    );
}

#[test]
fn arrays_require_items_and_bound_unique_items() {
    refused(
        parse_input_member(json!({"type":"array"})),
        MEMBER_FIELD,
        SchemaItemsMissing,
    );
    for node in [
        json!({"type":"array","items":{"type":"null"},"uniqueItems":"yes","maxItems":1}),
        json!({"type":"array","items":{"type":"null"},"uniqueItems":false}),
        json!({"type":"array","items":{"type":"null"},"uniqueItems":true,"maxItems":1001}),
        json!({"type":"array","items":{"type":"null"},"uniqueItems":true,"maxItems":-1}),
        json!({"type":"array","items":{"type":"null"},"uniqueItems":false,"maxItems":"1"}),
        json!({"type":"string","uniqueItems":true}),
    ] {
        refused(
            parse_input_member(node),
            &format!("{MEMBER_FIELD}/uniqueItems"),
            SchemaUniqueItems,
        );
    }
    for unique in [false, true] {
        parse_input_member(
            json!({"type":"array","items":{"type":"null"},"uniqueItems":unique,"maxItems":1000}),
        )
        .unwrap();
    }
}

#[test]
fn objects_require_well_typed_members_and_are_closed() {
    let base = object(json!({"a":{"type":"null"}}), &["a"]);
    for (key, value, reason) in [
        ("properties", json!([]), SchemaKeyword),
        ("required", json!(null), SchemaKeyword),
        ("required", json!([1]), SchemaKeyword),
        ("required", json!(["a", "a"]), SchemaKeyword),
        ("required", json!(["b"]), SchemaRequiredUndeclared),
        ("additionalProperties", json!(true), SchemaNotClosed),
        (
            "additionalProperties",
            json!({"type":"string"}),
            SchemaNotClosed,
        ),
        ("additionalProperties", json!(1), SchemaKeyword),
    ] {
        let mut node = base.clone();
        node[key] = value;
        refused(
            parse_schema("output", node),
            &format!("/operations/0/output/{key}"),
            reason,
        );
    }
    for (key, reason) in [
        ("properties", SchemaKeyword),
        ("required", SchemaKeyword),
        ("additionalProperties", SchemaNotClosed),
    ] {
        let mut node = base.clone();
        node.as_object_mut().unwrap().remove(key);
        refused(parse_schema("output", node), "/operations/0/output", reason);
    }
}

#[test]
fn any_of_is_bounded_and_checks_all_branches_and_descendants() {
    for branches in [
        json!([]),
        json!(null),
        json!(vec![json!({"type":"null"}); 9]),
    ] {
        refused(
            parse_input_member(json!({"anyOf":branches})),
            &format!("{MEMBER_FIELD}/anyOf"),
            SchemaAnyOf,
        );
    }
    let branches = vec![json!({"type":"null"}); 8];
    parse_input_member(json!({"anyOf":branches,"title":"","description":"🪁".repeat(400)}))
        .unwrap();
    refused(
        parse_input_member(json!({"anyOf":[{"type":"null"}],"type":"null"})),
        &format!("{MEMBER_FIELD}/anyOf"),
        SchemaAnyOf,
    );
    let nested = object(
        json!({"values":{"type":"array","items":{"anyOf":[{"type":"null"}]}}}),
        &[],
    );
    refused(
        parse_input_member(json!({"anyOf":[nested]})),
        &format!("{MEMBER_FIELD}/anyOf/0/properties/values/items/anyOf"),
        SchemaAnyOf,
    );
    refused(
        parse_input_member(json!({"anyOf":[{"type":"null"},{"type":"number"}]})),
        &format!("{MEMBER_FIELD}/anyOf/1/type"),
        SchemaType,
    );
}

#[test]
fn enums_require_unique_values_of_the_declared_type() {
    for operands in [json!([]), json!([1, 1]), json!(["1"])] {
        refused(
            parse_input_member(json!({"type":"integer","enum":operands})),
            &format!("{MEMBER_FIELD}/enum"),
            SchemaEnumType,
        );
    }
    refused(
        parse_input_member(json!({"type":"integer","enum":1})),
        &format!("{MEMBER_FIELD}/enum"),
        SchemaKeyword,
    );
    let item = object(json!({"a":{"type":"integer"},"b":{"type":"integer"}}), &[]);
    refused(
        parse_input_member(
            json!({"type":"array","items":item,"enum":[[{"a":1,"b":2}],[{"b":2,"a":1}]]}),
        ),
        &format!("{MEMBER_FIELD}/enum"),
        SchemaEnumType,
    );
    parse_input_member(json!({"type":"integer","enum":[-1,0,1]})).unwrap();
}

#[test]
fn schema_annotations_have_only_schema_and_text_errors() {
    for (key, value, reason) in [
        ("title", json!(1), SchemaKeyword),
        ("title", json!("abc\u{202e}"), TextControl),
        ("description", json!("abc\u{0085}"), TextControl),
        ("description", json!("🪁".repeat(401)), LengthOutOfRange),
        ("wrong~/keyword", json!(true), SchemaKeyword),
    ] {
        let mut node = json!({"type":"string"});
        node[key] = value;
        let key = if key == "wrong~/keyword" {
            "wrong~0~1keyword"
        } else {
            key
        };
        refused(
            parse_input_member(node),
            &format!("{MEMBER_FIELD}/{key}"),
            reason,
        );
    }
    let bytes = super::MANIFEST.replace(
        r#""input":{"type":"object","properties":{}"#,
        r#""input":{"type":"object","properties":{"n":{"type":"number","minimum":1e0}}"#,
    );
    refused(
        parse_builtin(bytes.as_bytes()),
        "/operations/0/input/properties/n/minimum",
        NumberNotInteger,
    );
}

fn arrays(count: usize, mut item: Value) -> Value {
    for _ in 0..count {
        item = json!({"type":"array","items":item});
    }
    item
}

#[test]
fn schema_depth_counts_the_root_properties_items_and_any_of_branches() {
    let leaf = json!({"anyOf":[{"type":"null"}]});
    // The root, 13 array nodes, one anyOf node and one branch make depth 16.
    parse_input_member(arrays(13, leaf.clone())).unwrap();
    refused(
        parse_input_member(arrays(14, leaf)),
        &format!("{MEMBER_FIELD}{}/anyOf/0", "/items".repeat(14)),
        SchemaDepth,
    );
    refused(
        parse_input_member(arrays(128, json!({"type":"null"}))),
        "",
        ManifestNotJson,
    );
}

#[test]
fn defaults_are_valid_only_for_optional_members_of_the_input_root() {
    let child = json!({"type":"integer","minimum":1,"default":1});
    parse_input_member(child.clone()).unwrap();
    refused(
        parse_input_member(json!({"type":"integer","minimum":1,"default":0})),
        &format!("{MEMBER_FIELD}/default"),
        SchemaDefaultInvalid,
    );
    refused(
        parse_input_member(object(json!({"nested":child}), &[])),
        &format!("{MEMBER_FIELD}/properties/nested/default"),
        SchemaDefaultPlacement,
    );
    refused(
        parse_schema("input", object(json!({"must":child}), &["must"])),
        "/operations/0/input/properties/must/default",
        SchemaDefaultPlacement,
    );
    refused(
        parse_schema("output", object(json!({"optional":child}), &[])),
        "/operations/0/output/properties/optional/default",
        SchemaDefaultPlacement,
    );
    let mut root = object(json!({}), &[]);
    root["default"] = json!({});
    refused(
        parse_schema("input", root),
        "/operations/0/input/default",
        SchemaDefaultPlacement,
    );
}

#[test]
fn malformed_schema_nodes_are_refused_before_any_default_value_walk() {
    let mut child = object(
        json!({"nested":{"type":"object","properties":false,"required":[],"additionalProperties":false}}),
        &[],
    );
    child["default"] = json!({"nested":{}});
    refused(
        parse_input_member(child),
        &format!("{MEMBER_FIELD}/properties/nested/properties"),
        SchemaKeyword,
    );

    let mut value = manifest();
    value["operations"][0]["input"] = object(json!({"n":{"type":"integer","default":null}}), &[]);
    value["operations"][0]["output"]["properties"] = json!(false);
    refused(
        parse(&value),
        "/operations/0/output/properties",
        SchemaKeyword,
    );
}

#[test]
fn parsed_operations_expose_distinct_checked_input_and_output_schemas() {
    let mut value = manifest();
    value["operations"][0]["input"] = object(
        json!({
            "date":{"type":"string","format":"date","minLength":10,"maxLength":10},
            "labels":{"type":"array","items":{"type":"string","x-maxUtf8Bytes":3,"x-maxSerializedBytes":3},"minItems":1,"maxItems":2,"uniqueItems":true}
        }),
        &["date", "labels"],
    );
    value["operations"][0]["output"] = object(
        json!({"found":{"type":"boolean","enum":[true]}}),
        &["found"],
    );
    let package = parse(&value).unwrap();
    assert!(package.operation_schemas("unknown").is_none());
    let operation = package.operation_schemas("sample.read").unwrap();
    assert_eq!(
        operation
            .input()
            .validate(&json!({"date":"2026-12-07","labels":["日"]}), None),
        Ok(())
    );
    for invalid in [
        json!({"date":"2026-02-30","labels":["a"]}),
        json!({"date":"2026-12-07","labels":["a","a"]}),
        json!({"date":"2026-12-07","labels":["🪁"]}),
        json!({"date":"2026-12-07","labels":["\u{001f}"]}),
        json!({"date":"2026-12-07","labels":[]}),
        json!({"date":"2026-12-07","labels":["a","b","c"]}),
        json!({"found":true}),
    ] {
        assert!(
            matches!(
                operation.input().validate(&invalid, None),
                Err(SchemaValidationError::Shape(_))
            ),
            "{invalid}"
        );
    }
    assert_eq!(
        operation.output().validate(&json!({"found":true}), None),
        Ok(())
    );
    assert!(matches!(
        operation.output().validate(&json!({"found":false}), None),
        Err(SchemaValidationError::Shape(_))
    ));
}

#[test]
fn package_schema_value_propagates_deadline_between_any_of_branches() {
    let package = parse_input_member(json!({"anyOf":[{"type":"string"},{"type":"null"}]})).unwrap();
    let input = package.operation_schemas("sample.read").unwrap().input();
    let value = json!({"a~/b":null});
    // After the root and anyOf, the string branch fails shape and the null branch matches.
    for checks in [1, 2, 3] {
        let error = input.validate_with_check_limit(&value, checks).unwrap_err();
        assert_eq!(error, SchemaValidationError::Deadline);
        assert_eq!(error.to_string(), "ability_deadline");
    }
    assert_eq!(input.validate_with_check_limit(&value, 4), Ok(()));
}
