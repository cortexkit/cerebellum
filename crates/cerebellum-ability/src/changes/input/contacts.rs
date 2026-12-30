use serde_json::Value;

use super::{
    fields::{blank, name, text, Text, LINE_BYTES},
    Object, Parsed,
};
use crate::{
    caps::ENTRY_BYTES,
    changes::{ContactFields, DecodeError, LabeledValueChange, NullableField, PostalAddressChange},
};

const MAX_ENTRIES: usize = 32;

pub(super) fn parse(mut fields: Object, creating: bool) -> Parsed<ContactFields> {
    let parsed = ContactFields {
        given_name: fields.nullable("given_name", name)?,
        family_name: fields.nullable("family_name", name)?,
        organization: fields.nullable("organization", name)?,
        phones: fields.optional("phones", |v| entries(v, labeled_value))?,
        emails: fields.optional("emails", |v| entries(v, labeled_value))?,
        addresses: fields.optional("addresses", parse_addresses)?,
    };
    let parsed = fields.finish(parsed)?;
    if creating
        && ![
            &parsed.given_name,
            &parsed.family_name,
            &parsed.organization,
        ]
        .iter()
        .any(|value| matches!(value, NullableField::Set(_)))
    {
        return Err(DecodeError::FieldInvalid);
    }
    Ok(parsed)
}

pub(in crate::changes) fn parse_addresses(value: Value) -> Parsed<Vec<PostalAddressChange>> {
    entries(value, address)
}

fn entries<T>(value: Value, parse: impl FnMut(Value) -> Parsed<T>) -> Parsed<Vec<T>> {
    let Value::Array(values) = value else {
        return Err(DecodeError::Shape);
    };
    if values.len() > MAX_ENTRIES {
        return Err(DecodeError::FieldTooLong);
    }
    values.into_iter().map(parse).collect()
}

fn label(value: Value) -> Parsed<Option<String>> {
    if value.is_null() {
        Ok(None)
    } else {
        text(value, ENTRY_BYTES, Text::Line).map(Some)
    }
}

fn labeled_value(value: Value) -> Parsed<LabeledValueChange> {
    let mut entry = Object::new(value)?;
    let parsed = LabeledValueChange {
        label: entry.required("label", label)?,
        value: entry.required("value", |v| text(v, ENTRY_BYTES, Text::Line))?,
    };
    entry.finish(parsed)
}

fn address_line(value: Value) -> Parsed<String> {
    text(value, LINE_BYTES, Text::LineAllowBlank)
}

fn address(value: Value) -> Parsed<PostalAddressChange> {
    let mut entry = Object::new(value)?;
    let parsed = PostalAddressChange {
        label: entry.required("label", label)?,
        street: entry.required("street", |v| text(v, LINE_BYTES, Text::LinesAllowBlank))?,
        city: entry.required("city", address_line)?,
        region: entry.required("region", address_line)?,
        postal_code: entry.required("postal_code", address_line)?,
        country: entry.required("country", address_line)?,
    };
    let parsed = entry.finish(parsed)?;
    if [
        &parsed.street,
        &parsed.city,
        &parsed.region,
        &parsed.postal_code,
        &parsed.country,
    ]
    .into_iter()
    .all(|component| blank(component))
    {
        return Err(DecodeError::FieldInvalid);
    }
    Ok(parsed)
}
