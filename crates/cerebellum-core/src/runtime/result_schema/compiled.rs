use std::borrow::Cow;

use serde_json::{Map, Number, Value};

use super::{CapabilityResultValidationError, CapabilityResultViolation};

/// Computer and browser result schemas each have their own grammar and alternative diagnostics.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ResultSchemaDialect {
    Computer,
    Browser,
}

/// Only the parts of a reply schema the runtime needs to check a reply.
#[derive(Debug)]
pub struct CompiledResultSchema(Node);

#[derive(Debug)]
enum Node {
    Typed(TypedSchema),
    ClosestAlternative(Box<[CompiledResultSchema]>),
}

#[derive(Debug)]
struct TypedSchema {
    types: Types,
    shape: Shape,
    choices: Box<[Literal]>,
    alternatives: Box<[CompiledResultSchema]>,
}

#[derive(Debug)]
enum Shape {
    Scalar,
    Array(Box<CompiledResultSchema>),
    ClosedObject(Box<ObjectSchema>),
}

#[derive(Debug)]
struct ObjectSchema {
    properties: Box<[(Box<str>, CompiledResultSchema)]>,
    required: Box<[usize]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Array,
    Boolean,
    Integer,
    Null,
    Number,
    Object,
    String,
}

impl Kind {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "array" => Self::Array,
            "boolean" => Self::Boolean,
            "integer" => Self::Integer,
            "null" => Self::Null,
            "number" => Self::Number,
            "object" => Self::Object,
            "string" => Self::String,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Array => "array",
            Self::Boolean => "boolean",
            Self::Integer => "integer",
            Self::Null => "null",
            Self::Number => "number",
            Self::Object => "object",
            Self::String => "string",
        }
    }

    fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

#[derive(Debug)]
struct Types {
    mask: u8,
    label: Cow<'static, str>,
}

impl Types {
    fn accepts(&self, value: &Value) -> bool {
        let bits = match value {
            Value::Array(_) => Kind::Array.bit(),
            Value::Bool(_) => Kind::Boolean.bit(),
            Value::Null => Kind::Null.bit(),
            Value::Number(number) => {
                let mut bits = Kind::Number.bit();
                if self.mask & Kind::Integer.bit() != 0 && (number.is_i64() || number.is_u64()) {
                    bits |= Kind::Integer.bit();
                }
                bits
            }
            Value::Object(_) => Kind::Object.bit(),
            Value::String(_) => Kind::String.bit(),
        };
        self.mask & bits != 0
    }
}

/// An enum can contain composite members. Keep their comparison data without
/// retaining a JSON tree or reconstructing one on the reply path.
#[derive(Debug)]
enum Literal {
    Null,
    Boolean(bool),
    Number(Number),
    String(Box<str>),
    Array(Box<[Literal]>),
    Object(Box<[(Box<str>, Literal)]>),
}

impl Literal {
    fn new(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Bool(value) => Self::Boolean(*value),
            Value::Number(value) => Self::Number(value.clone()),
            Value::String(value) => Self::String(value.as_str().into()),
            Value::Array(values) => Self::Array(values.iter().map(Self::new).collect()),
            Value::Object(values) => Self::Object(
                values
                    .iter()
                    .map(|(key, value)| (key.as_str().into(), Self::new(value)))
                    .collect(),
            ),
        }
    }

    fn matches(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Null, Value::Null) => true,
            (Self::Boolean(expected), Value::Bool(actual)) => expected == actual,
            (Self::Number(expected), Value::Number(actual)) => expected == actual,
            (Self::String(expected), Value::String(actual)) => &**expected == actual,
            (Self::Array(expected), Value::Array(actual)) => {
                expected.len() == actual.len()
                    && expected
                        .iter()
                        .zip(actual)
                        .all(|(item, value)| item.matches(value))
            }
            (Self::Object(expected), Value::Object(actual)) => {
                expected.len() == actual.len()
                    && expected.iter().all(|(key, item)| {
                        actual.get(&**key).is_some_and(|value| item.matches(value))
                    })
            }
            _ => false,
        }
    }
}

fn malformed(message: String) -> CapabilityResultValidationError {
    CapabilityResultValidationError::MalformedArtifact(message)
}

/// Reject unknown or misplaced keywords while compiling a transient schema declaration.
pub fn validate_runtime_result_schema(
    schema: &Value,
    path: &str,
    dialect: ResultSchemaDialect,
) -> Result<CompiledResultSchema, CapabilityResultValidationError> {
    let object = schema
        .as_object()
        .ok_or_else(|| malformed(format!("{path} result schema is not an object")))?;
    let browser = dialect == ResultSchemaDialect::Browser;
    if browser {
        if let Some(alternatives) = object.get("anyOf") {
            if object.len() != 1 {
                return Err(malformed(format!(
                    "{path}.anyOf cannot be combined with other keywords"
                )));
            }
            return Ok(CompiledResultSchema(Node::ClosestAlternative(
                compile_alternatives(alternatives, path, dialect)?,
            )));
        }
    }

    for keyword in object.keys() {
        match keyword.as_str() {
            "additionalProperties"
            | "description"
            | "enum"
            | "items"
            | "properties"
            | "required"
            | "type" => {}
            "anyOf" | "minLength" | "maxLength" if !browser => {}
            _ => {
                return Err(malformed(format!(
                    "{path} uses unsupported result-schema keyword {keyword}"
                )))
            }
        }
    }
    let alternatives = object
        .get("anyOf")
        .map(|branches| compile_alternatives(branches, path, dialect))
        .transpose()?
        .unwrap_or_default();
    let (main_type, types) = compile_types(object, path, dialect)?;
    for keyword in object.keys() {
        let applicable = match keyword.as_str() {
            "additionalProperties" | "properties" | "required" => main_type == Kind::Object,
            "items" => main_type == Kind::Array,
            // These computer bounds describe what we promise to send; the reply check
            // has never enforced them, so the compiled form does not retain their values.
            "minLength" | "maxLength" => !matches!(main_type, Kind::Object | Kind::Array),
            _ => true,
        };
        if !applicable {
            return Err(malformed(format!(
                "{path}.{keyword} does not apply to result type {}",
                main_type.name()
            )));
        }
    }
    if object
        .get("description")
        .is_some_and(|value| !value.is_string())
    {
        return Err(malformed(format!("{path}.description is not a string")));
    }
    let choices = if let Some(choices) = object.get("enum") {
        let choices = choices
            .as_array()
            .ok_or_else(|| malformed(format!("{path}.enum is not an array")))?;
        if choices.is_empty() || choices.iter().any(|choice| !types.accepts(choice)) {
            return Err(malformed(format!(
                "{path}.enum is empty or disagrees with its type"
            )));
        }
        choices.iter().map(Literal::new).collect()
    } else {
        Box::default()
    };
    let shape = match main_type {
        Kind::Object => Shape::ClosedObject(Box::new(compile_object(object, path, dialect)?)),
        Kind::Array => {
            let items = object
                .get("items")
                .ok_or_else(|| malformed(format!("{path}.items is missing")))?;
            Shape::Array(Box::new(validate_runtime_result_schema(
                items,
                &format!("{path}[]"),
                dialect,
            )?))
        }
        _ => Shape::Scalar,
    };
    Ok(CompiledResultSchema(Node::Typed(TypedSchema {
        types,
        shape,
        choices,
        alternatives,
    })))
}

fn compile_alternatives(
    branches: &Value,
    path: &str,
    dialect: ResultSchemaDialect,
) -> Result<Box<[CompiledResultSchema]>, CapabilityResultValidationError> {
    let branches = branches
        .as_array()
        .filter(|branches| !branches.is_empty())
        .ok_or_else(|| {
            malformed(match dialect {
                ResultSchemaDialect::Computer => format!("{path}.anyOf is not a nonempty array"),
                ResultSchemaDialect::Browser => format!("{path}.anyOf must be a nonempty array"),
            })
        })?;
    branches
        .iter()
        .enumerate()
        .map(|(index, branch)| {
            validate_runtime_result_schema(branch, &format!("{path}.anyOf[{index}]"), dialect)
        })
        .collect()
}

fn compile_types(
    object: &Map<String, Value>,
    path: &str,
    dialect: ResultSchemaDialect,
) -> Result<(Kind, Types), CapabilityResultValidationError> {
    let browser = dialect == ResultSchemaDialect::Browser;
    match object.get("type") {
        Some(Value::String(name)) => {
            let kind = Kind::parse(name).ok_or_else(|| {
                malformed(if browser {
                    format!("{path} has unsupported or incompatible result types")
                } else {
                    format!("{path} has unsupported result type {name}")
                })
            })?;
            Ok((
                kind,
                Types {
                    mask: kind.bit(),
                    label: Cow::Borrowed(kind.name()),
                },
            ))
        }
        Some(Value::Array(values)) if browser => {
            let names = values
                .iter()
                .map(Value::as_str)
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| malformed(format!("{path}.type contains a non-string")))?;
            let invalid = || {
                malformed(format!(
                    "{path} has unsupported or incompatible result types"
                ))
            };
            let kinds = names
                .iter()
                .map(|name| Kind::parse(name))
                .collect::<Option<Vec<_>>>()
                .filter(|kinds| !kinds.is_empty())
                .ok_or_else(invalid)?;
            let mask = kinds.iter().fold(0, |mask, kind| mask | kind.bit());
            if mask & (Kind::Object.bit() | Kind::Array.bit()) != 0
                && kinds.len() != 1
                && !(kinds.len() == 2 && mask == Kind::Object.bit() | Kind::Null.bit())
            {
                return Err(invalid());
            }
            let main = kinds
                .iter()
                .copied()
                .find(|kind| *kind != Kind::Null)
                .unwrap_or(Kind::Null);
            let label = if kinds.len() == 1 {
                Cow::Borrowed(main.name())
            } else {
                Cow::Owned(names.join("|"))
            };
            Ok((main, Types { mask, label }))
        }
        _ => Err(malformed(if browser {
            format!("{path} result schema has no string or string-array type")
        } else {
            format!("{path} result schema has no string type")
        })),
    }
}

fn compile_object(
    object: &Map<String, Value>,
    path: &str,
    dialect: ResultSchemaDialect,
) -> Result<ObjectSchema, CapabilityResultValidationError> {
    let properties = object
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| malformed(format!("{path}.properties is not an object")))?;
    if object.get("additionalProperties") != Some(&Value::Bool(false)) {
        return Err(malformed(format!("{path} is not closed")));
    }
    let required = object
        .get("required")
        .and_then(Value::as_array)
        .ok_or_else(|| malformed(format!("{path}.required is not an array")))?;
    let required = required
        .iter()
        .map(|name| {
            let name = name
                .as_str()
                .ok_or_else(|| malformed(format!("{path}.required contains a non-string")))?;
            if !properties.contains_key(name) {
                return Err(malformed(format!(
                    "{path}.required names undeclared property {name}"
                )));
            }
            Ok(name)
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut compiled = properties
        .iter()
        .map(|(name, schema)| {
            let schema =
                validate_runtime_result_schema(schema, &format!("{path}.{name}"), dialect)?;
            Ok((Box::<str>::from(name.as_str()), schema))
        })
        .collect::<Result<Vec<_>, _>>()?;
    compiled.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
    let required = required
        .into_iter()
        .map(|name| {
            compiled
                .binary_search_by(|(property, _)| (&**property).cmp(name))
                .expect("the required property was checked above")
        })
        .collect();
    Ok(ObjectSchema {
        properties: compiled.into_boxed_slice(),
        required,
    })
}

impl CompiledResultSchema {
    /// Check the reply without cloning it. Return diagnostics in their wire order.
    pub fn violations(&self, result: &Value) -> Vec<CapabilityResultViolation> {
        let mut violations = Vec::new();
        self.collect(result, "$", &mut violations);
        violations.sort();
        violations
    }

    fn collect(&self, result: &Value, path: &str, violations: &mut Vec<CapabilityResultViolation>) {
        match &self.0 {
            Node::Typed(schema) => schema.collect(result, path, violations),
            Node::ClosestAlternative(alternatives) => {
                // Browser replies report the closest branch, breaking ties in declaration order.
                let mut closest: Option<Vec<CapabilityResultViolation>> = None;
                for alternative in alternatives {
                    let mut errors = Vec::new();
                    alternative.collect(result, path, &mut errors);
                    if errors.is_empty() {
                        return;
                    }
                    if closest
                        .as_ref()
                        .is_none_or(|prior| errors.len() < prior.len())
                    {
                        closest = Some(errors);
                    }
                }
                violations.extend(closest.expect("validated alternatives are nonempty"));
            }
        }
    }
}

impl TypedSchema {
    fn collect(&self, result: &Value, path: &str, violations: &mut Vec<CapabilityResultViolation>) {
        let initial_count = violations.len();
        if !self.types.accepts(result) {
            violations.push(CapabilityResultViolation::ExpectedType {
                path: path.into(),
                expected: self.types.label.to_string(),
            });
            return;
        }
        if !self.choices.is_empty() && !self.choices.iter().any(|choice| choice.matches(result)) {
            violations.push(CapabilityResultViolation::EnumMismatch { path: path.into() });
        }

        match (&self.shape, result) {
            (Shape::ClosedObject(schema), Value::Object(object)) => {
                for &index in &schema.required {
                    let (name, _) = &schema.properties[index];
                    if !object.contains_key(&**name) {
                        violations.push(CapabilityResultViolation::MissingRequiredProperty {
                            path: path.into(),
                            property: name.to_string(),
                        });
                    }
                }
                for (name, value) in object {
                    let property_path = format!("{path}.{name}");
                    match schema
                        .properties
                        .binary_search_by(|(property, _)| (&**property).cmp(name))
                    {
                        Ok(index) => {
                            schema.properties[index]
                                .1
                                .collect(value, &property_path, violations)
                        }
                        Err(_) => violations.push(CapabilityResultViolation::UndeclaredProperty {
                            path: property_path,
                        }),
                    }
                }
            }
            (Shape::Array(schema), Value::Array(values)) => {
                for (index, value) in values.iter().enumerate() {
                    schema.collect(value, &format!("{path}[{index}]"), violations);
                }
            }
            _ => {}
        }

        // Computer replies prefer precise common-field errors over a redundant mismatch.
        if !self.alternatives.is_empty()
            && violations.len() == initial_count
            && !self.alternatives.iter().any(|alternative| {
                let mut errors = Vec::new();
                alternative.collect(result, path, &mut errors);
                errors.is_empty()
            })
        {
            violations.push(CapabilityResultViolation::AnyOfMismatch { path: path.into() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unsupported_keywords_are_refused_in_nested_schemas() {
        for dialect in [ResultSchemaDialect::Computer, ResultSchemaDialect::Browser] {
            for keyword in ["oneOf", "pattern"] {
                let schema = json!({"type":"array", "items":{"type":"string", (keyword):[]}});
                assert_eq!(
                    validate_runtime_result_schema(&schema, "$", dialect).unwrap_err().to_string(),
                    format!("MalformedArtifact(\"$[] uses unsupported result-schema keyword {keyword}\")"),
                );
            }
        }
    }

    #[test]
    fn computer_bounds_are_annotations_but_browser_refuses_them() {
        let schema = json!({"type":"string", "minLength":2, "maxLength":3});
        let compiled =
            validate_runtime_result_schema(&schema, "$", ResultSchemaDialect::Computer).unwrap();
        assert!(compiled.violations(&json!("")).is_empty());
        assert!(compiled.violations(&json!("four")).is_empty());
        assert!(
            validate_runtime_result_schema(&schema, "$", ResultSchemaDialect::Browser).is_err()
        );
    }

    #[test]
    fn composite_enum_members_compare_recursively_without_coercion() {
        let schema = json!({"type":"array", "items":{"type":"object", "properties":{
            "key":{"type":"number"}, "name":{"type":"string"}
        }, "additionalProperties":false, "required":["key","name"]},
        "enum":[[{"key":1,"name":"sample"}]]});
        let compiled =
            validate_runtime_result_schema(&schema, "$", ResultSchemaDialect::Browser).unwrap();
        assert!(compiled
            .violations(&json!([{"name":"sample","key":1}]))
            .is_empty());
        assert_eq!(
            compiled.violations(&json!([{"name":"sample","key":1.0}])),
            [CapabilityResultViolation::EnumMismatch { path: "$".into() }]
        );
    }
}
