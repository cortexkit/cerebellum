use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::{
    canonical::canonical_json_bytes,
    schema::{validate_shape, CheckedSchema},
};

use super::{contains_control, invalid, pointer, PackageError, PackageReason::*};

const MAX_DEPTH: usize = 16;
const MAX_BRANCHES: usize = 8;
const MAX_UNIQUE_ITEMS: u64 = 1000;

type Node = Map<String, Value>;

pub(super) enum Keyword {
    Type,
    Annotation,
    Default,
    Enum,
    Properties,
    Required,
    AdditionalProperties,
    Items,
    UniqueItems,
    ItemLimit,
    StringLimit,
    Format,
    IntegerLimit,
    AnyOf,
}

impl Keyword {
    pub(super) fn parse(key: &str) -> Option<Self> {
        Some(match key {
            "type" => Self::Type,
            "title" | "description" => Self::Annotation,
            "default" => Self::Default,
            "enum" => Self::Enum,
            "properties" => Self::Properties,
            "required" => Self::Required,
            "additionalProperties" => Self::AdditionalProperties,
            "items" => Self::Items,
            "uniqueItems" => Self::UniqueItems,
            "minItems" | "maxItems" => Self::ItemLimit,
            "minLength" | "maxLength" | "x-maxUtf8Bytes" | "x-maxSerializedBytes" => {
                Self::StringLimit
            }
            "format" => Self::Format,
            "minimum" | "maximum" => Self::IntegerLimit,
            "anyOf" => Self::AnyOf,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Location {
    InputRoot,
    OptionalInput,
    Other,
}

struct DefaultValue<'a> {
    schema: &'a Value,
    value: &'a Value,
    field: String,
}

/// Defer checking default values until all input and output schema nodes are safe to walk.
#[derive(Default)]
pub(super) struct Defaults<'a>(Vec<DefaultValue<'a>>);

impl<'a> Defaults<'a> {
    // Only the compiled-in organizer operations can declare distinct success
    // and refusal envelopes at the root. Package schemas retain the same grammar.
    pub(super) fn check_change_output(
        &mut self,
        schema: &'a Value,
        field: &str,
    ) -> Result<CheckedSchema, PackageError> {
        let branches = schema
            .get("anyOf")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid(field, SchemaType))?;
        if !branches.iter().all(|branch| branch["type"] == "object") {
            return Err(invalid(field, SchemaType));
        }
        self.check_node(schema, field, 1, false, Location::Other)?;
        Ok(CheckedSchema::from_checked(schema.clone(), "output"))
    }

    pub(super) fn check_root(
        &mut self,
        schema: &'a Value,
        field: &str,
        input: bool,
    ) -> Result<CheckedSchema, PackageError> {
        if schema.get("type").and_then(Value::as_str) != Some("object")
            || schema.get("anyOf").is_some()
        {
            return Err(invalid(field, SchemaType));
        }
        let location = if input {
            Location::InputRoot
        } else {
            Location::Other
        };
        self.check_node(schema, field, 1, false, location)?;
        Ok(CheckedSchema::from_checked(
            schema.clone(),
            if input { "input" } else { "output" },
        ))
    }

    pub(super) fn validate(self) -> Result<(), PackageError> {
        for DefaultValue {
            schema,
            value,
            field,
        } in self.0
        {
            if validate_shape(schema, value, &field).is_err() {
                return Err(invalid(field, SchemaDefaultInvalid));
            }
        }
        Ok(())
    }

    fn check_node(
        &mut self,
        schema: &'a Value,
        field: &str,
        depth: usize,
        inside_anyof: bool,
        location: Location,
    ) -> Result<(), PackageError> {
        if depth > MAX_DEPTH {
            return Err(invalid(field, SchemaDepth));
        }
        let node = schema
            .as_object()
            .ok_or_else(|| invalid(field, SchemaType))?;
        if let Some(anyof) = node.get("anyOf") {
            let branches = anyof
                .as_array()
                .filter(|branches| (1..=MAX_BRANCHES).contains(&branches.len()));
            let anyof_field = pointer(field, "anyOf");
            let Some(branches) = branches.filter(|_| {
                !inside_anyof
                    && node.keys().all(|key| {
                        matches!(
                            Keyword::parse(key),
                            Some(Keyword::AnyOf | Keyword::Annotation)
                        )
                    })
            }) else {
                return Err(invalid(anyof_field, SchemaAnyOf));
            };
            check_text(node, field)?;
            for (index, branch) in branches.iter().enumerate() {
                let branch_field = format!("{anyof_field}/{index}");
                self.check_node(branch, &branch_field, depth + 1, true, Location::Other)?;
            }
            return Ok(());
        }

        let kind = Kind::read(node, field)?;
        check_keywords(node, field, kind)?;
        check_text(node, field)?;
        if let Some(values) = node.get("enum") {
            check_enum(values, field, kind)?;
        }
        if let Some(value) = node.get("default") {
            let field = pointer(field, "default");
            if location != Location::OptionalInput {
                return Err(invalid(field, SchemaDefaultPlacement));
            }
            self.0.push(DefaultValue {
                schema,
                value,
                field,
            });
        }

        match kind {
            Kind::Object => {
                let properties = node
                    .get("properties")
                    .and_then(Value::as_object)
                    .ok_or_else(|| keyword_error(node, field, "properties"))?;
                let required = check_required(node, field, properties)?;
                match node.get("additionalProperties") {
                    Some(Value::Bool(false)) => {}
                    None | Some(Value::Bool(true) | Value::Object(_)) => {
                        let field = keyword_field(node, field, "additionalProperties");
                        return Err(invalid(field, SchemaNotClosed));
                    }
                    _ => return Err(keyword_error(node, field, "additionalProperties")),
                }
                let properties_field = pointer(field, "properties");
                for (name, child) in properties {
                    let child_field = pointer(&properties_field, name);
                    let location =
                        if location == Location::InputRoot && !required.contains(name.as_str()) {
                            Location::OptionalInput
                        } else {
                            Location::Other
                        };
                    self.check_node(child, &child_field, depth + 1, inside_anyof, location)?;
                }
            }
            Kind::Array => {
                let items = node
                    .get("items")
                    .ok_or_else(|| invalid(field, SchemaItemsMissing))?;
                self.check_node(
                    items,
                    &pointer(field, "items"),
                    depth + 1,
                    inside_anyof,
                    Location::Other,
                )?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Object,
    Array,
    String,
    Integer,
    Boolean,
    Null,
}

impl Kind {
    fn read(node: &Node, field: &str) -> Result<Self, PackageError> {
        Ok(match node.get("type").and_then(Value::as_str) {
            Some("object") => Self::Object,
            Some("array") => Self::Array,
            Some("string") => Self::String,
            Some("integer") => Self::Integer,
            Some("boolean") => Self::Boolean,
            Some("null") => Self::Null,
            _ => return Err(invalid(keyword_field(node, field, "type"), SchemaType)),
        })
    }

    fn matches(self, value: &Value) -> bool {
        match self {
            Self::Object => value.is_object(),
            Self::Array => value.is_array(),
            Self::String => value.is_string(),
            Self::Integer => value.as_i64().is_some(),
            Self::Boolean => value.is_boolean(),
            Self::Null => value.is_null(),
        }
    }
}

fn keyword_field(node: &Node, field: &str, key: &str) -> String {
    if node.contains_key(key) {
        pointer(field, key)
    } else {
        field.to_owned()
    }
}

fn keyword_error(node: &Node, field: &str, key: &str) -> PackageError {
    invalid(keyword_field(node, field, key), SchemaKeyword)
}

fn check_keywords(node: &Node, field: &str, kind: Kind) -> Result<(), PackageError> {
    use Keyword::*;

    if let Some(unique) = node.get("uniqueItems") {
        if kind != Kind::Array
            || !unique.is_boolean()
            || !node
                .get("maxItems")
                .and_then(Value::as_u64)
                .is_some_and(|max| max <= MAX_UNIQUE_ITEMS)
        {
            return Err(invalid(pointer(field, "uniqueItems"), SchemaUniqueItems));
        }
    }
    for (key, value) in node {
        let valid = match (kind, Keyword::parse(key)) {
            (_, Some(Type | Annotation | Default | Enum)) => true,
            (Kind::Object, Some(Properties | Required | AdditionalProperties)) => true,
            (Kind::Array, Some(Items | UniqueItems)) => true,
            (Kind::Array, Some(ItemLimit)) | (Kind::String, Some(StringLimit)) => {
                value.as_u64().is_some()
            }
            (Kind::String, Some(Format)) => value == "date",
            (Kind::Integer, Some(IntegerLimit)) => value.as_i64().is_some(),
            _ => false,
        };
        if !valid {
            return Err(invalid(pointer(field, key), SchemaKeyword));
        }
    }
    Ok(())
}

fn check_text(node: &Node, field: &str) -> Result<(), PackageError> {
    for key in ["title", "description"] {
        if let Some(value) = node.get(key) {
            let text = value
                .as_str()
                .ok_or_else(|| invalid(pointer(field, key), SchemaKeyword))?;
            if contains_control(text) {
                return Err(invalid(pointer(field, key), TextControl));
            }
            if text.chars().count() > 400 {
                return Err(invalid(pointer(field, key), LengthOutOfRange));
            }
        }
    }
    Ok(())
}

fn check_enum(values: &Value, field: &str, kind: Kind) -> Result<(), PackageError> {
    let values = values
        .as_array()
        .ok_or_else(|| invalid(pointer(field, "enum"), SchemaKeyword))?;
    let mut seen = HashSet::new();
    if !values.is_empty()
        && values
            .iter()
            .all(|value| kind.matches(value) && seen.insert(canonical_json_bytes(value)))
    {
        Ok(())
    } else {
        Err(invalid(pointer(field, "enum"), SchemaEnumType))
    }
}

fn check_required<'a>(
    node: &'a Node,
    field: &str,
    properties: &Node,
) -> Result<HashSet<&'a str>, PackageError> {
    let list = node
        .get("required")
        .and_then(Value::as_array)
        .ok_or_else(|| keyword_error(node, field, "required"))?;
    let mut required = HashSet::new();
    for value in list {
        let name = value
            .as_str()
            .ok_or_else(|| keyword_error(node, field, "required"))?;
        if !required.insert(name) {
            return Err(keyword_error(node, field, "required"));
        }
        if !properties.contains_key(name) {
            return Err(invalid(
                pointer(field, "required"),
                SchemaRequiredUndeclared,
            ));
        }
    }
    Ok(required)
}
