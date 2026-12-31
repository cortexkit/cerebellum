use serde_json::Value;

use super::{Object, Parsed};
use crate::{
    caps::{serialized_string_bytes, FREE_TEXT_BYTES},
    changes::{DecodeError, EventFields, EventSpan, NoteFields, ReminderFields},
    ids::validate_id,
    items::valid_date,
};

pub(super) const LINE_BYTES: usize = 1024;
pub(super) const BODY_BYTES: usize = 32 * 1024;
pub(super) const OLD_TEXT_BYTES: usize = 16 * 1024;
const MAX_MS: i64 = 9_007_199_254_740_991;

pub(super) enum Text {
    Line,
    Lines,
    LineAllowBlank,
    LinesAllowBlank,
}

pub(super) fn string(value: Value) -> Parsed<String> {
    match value {
        Value::String(value) => Ok(value),
        _ => Err(DecodeError::Shape),
    }
}

fn forbidden(c: char, multiline: bool) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        || (c.is_control() && !(multiline && matches!(c, '\t' | '\n')))
        || (!multiline && matches!(c, '\u{2028}' | '\u{2029}'))
}

pub(super) fn blank(value: &str) -> bool {
    value.chars().all(char::is_whitespace)
}

pub(super) fn text(value: Value, cap: usize, kind: Text) -> Parsed<String> {
    let value = string(value)?;
    let multiline = matches!(kind, Text::Lines | Text::LinesAllowBlank);
    let allow_blank = matches!(kind, Text::LineAllowBlank | Text::LinesAllowBlank);
    if value.chars().any(|c| forbidden(c, multiline)) || (!allow_blank && blank(&value)) {
        return Err(DecodeError::FieldInvalid);
    }
    if serialized_string_bytes(&value) > cap {
        return Err(DecodeError::FieldTooLong);
    }
    Ok(value)
}

pub(super) fn id(value: Value) -> Parsed<String> {
    let value = string(value)?;
    validate_id("id", &value).map_err(|_| DecodeError::FieldInvalid)?;
    if value.chars().any(|c| forbidden(c, false)) {
        return Err(DecodeError::FieldInvalid);
    }
    Ok(value)
}

pub(super) fn note_passage(value: Value, min: usize, max: usize) -> Parsed<String> {
    let value = string(value)?;
    if value.len() < min || value.chars().any(|c| forbidden(c, true)) {
        return Err(DecodeError::FieldInvalid);
    }
    if value.len() > max {
        return Err(DecodeError::FieldTooLong);
    }
    Ok(value)
}

pub(super) fn name(value: Value) -> Parsed<String> {
    text(value, LINE_BYTES, Text::Line)
}

fn free_text(value: Value) -> Parsed<String> {
    text(value, FREE_TEXT_BYTES, Text::Lines)
}

fn ms(value: Value) -> Parsed<i64> {
    let Value::Number(number) = value else {
        return Err(DecodeError::Shape);
    };
    // serde_json represents fractions, exponents and negative zero as floats.
    number
        .as_i64()
        .filter(|value| (-MAX_MS..=MAX_MS).contains(value))
        .ok_or(DecodeError::FieldInvalid)
}

fn date(value: Value) -> Parsed<String> {
    let value = string(value)?;
    if !valid_date(&value) {
        return Err(DecodeError::FieldInvalid);
    }
    Ok(value)
}

fn title(fields: &mut Object, creating: bool) -> Parsed<Option<String>> {
    if creating {
        fields.required("title", name).map(Some)
    } else {
        fields.optional("title", name)
    }
}

fn span(fields: &mut Object, creating: bool) -> Parsed<Option<EventSpan>> {
    let span = match (
        fields.optional("start_ms", ms)?,
        fields.optional("end_ms", ms)?,
        fields.optional("start_date", date)?,
        fields.optional("end_date", date)?,
    ) {
        (Some(start_ms), Some(end_ms), None, None) => {
            if start_ms >= end_ms {
                return Err(DecodeError::FieldInvalid);
            }
            EventSpan::Timed { start_ms, end_ms }
        }
        (None, None, Some(start_date), Some(end_date)) => {
            // Valid fixed-width Gregorian dates sort in chronological order.
            if start_date >= end_date {
                return Err(DecodeError::FieldInvalid);
            }
            EventSpan::Date {
                start_date,
                end_date,
            }
        }
        (None, None, None, None) if !creating => return Ok(None),
        _ => return Err(DecodeError::Shape),
    };
    Ok(Some(span))
}

pub(super) fn reminders(mut fields: Object, creating: bool) -> Parsed<ReminderFields> {
    let parsed = ReminderFields {
        title: title(&mut fields, creating)?,
        notes: fields.nullable("notes", free_text)?,
        due_ms: fields.nullable("due_ms", ms)?,
    };
    fields.finish(parsed)
}

pub(super) fn events(mut fields: Object, creating: bool) -> Parsed<EventFields> {
    let parsed = EventFields {
        title: title(&mut fields, creating)?,
        location: fields.nullable("location", name)?,
        notes: fields.nullable("notes", free_text)?,
        span: span(&mut fields, creating)?,
    };
    fields.finish(parsed)
}

pub(super) fn notes(mut fields: Object) -> Parsed<NoteFields> {
    let parsed = NoteFields {
        title: Some(fields.required("title", name)?),
        body: fields.optional("body", |v| text(v, BODY_BYTES, Text::LinesAllowBlank))?,
    };
    fields.finish(parsed)
}
