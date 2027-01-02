//! Reword a projected reply when cleanup after the worker adds desktop facts.

use super::{
    encode_bounded, encoding_fallback, fallback_text, result, ProjectionNotes, RefusedReply,
    ToolResult,
};
use crate::Frame;
use serde_json::{json, Map, Value};
use subc_protocol::FrameType;

pub(crate) fn rebuild_late_reply(
    mut frame: Frame,
    notes: Option<&ProjectionNotes>,
    picture_text_pending: bool,
    update: impl FnOnce(&mut Value),
) -> Frame {
    let Ok(mut envelope) = serde_json::from_slice::<Value>(&frame.body) else {
        return frame;
    };
    if frame.header.ty != FrameType::Response || !super::has_tool_result_shape(&envelope) {
        return crate::terminal_arbiter::rebuild_body(frame, update);
    }
    let Some(previous) = envelope.get("structuredContent").and_then(Value::as_object) else {
        return frame;
    };
    let mut updated_facts = Value::Object(previous.clone());
    update(&mut updated_facts);
    crate::computer_capability::fronting::normalize_fronting_reply(&mut updated_facts);
    let Some(updated) = updated_facts.as_object() else {
        return frame;
    };
    if updated == previous {
        return frame;
    }

    let default_notes = ProjectionNotes::default();
    let notes = notes.unwrap_or(&default_notes);
    let old_text = notes.text(previous, None);
    let new_text = notes.text(updated, restore_line(previous, updated));
    let old_error = notes.error(previous).map(str::to_owned);
    let new_error = notes.error(updated).map(str::to_owned);
    let old_refusal = refusal(previous, old_error.as_deref());
    let new_refusal = refusal(updated, new_error.as_deref());
    let old_size_remedy = previous
        .get("remedy")
        .filter(|_| old_error.as_deref() == Some("result_too_large"))
        .cloned();
    envelope["structuredContent"] = updated_facts;
    if let Some(content) = envelope["content"].as_array_mut() {
        replace_text(
            content,
            old_text,
            new_text,
            old_error.as_deref(),
            new_error.as_deref(),
            old_size_remedy.as_ref(),
        );
    }
    // Held program replies do not have a normal error classification. Leave
    // unchanged classifications alone, including fields the validator checks.
    if envelope.get("held").is_none_or(Value::is_null)
        && (old_error != new_error || old_refusal != new_refusal)
    {
        let fields = envelope
            .as_object_mut()
            .expect("tool-result/v1 envelope is an object");
        fields.remove("isError");
        fields.remove("errorCode");
        fields.remove("refused");
        if let Some(code) = new_error {
            fields.insert("isError".into(), json!(true));
            fields.insert("errorCode".into(), json!(code));
        }
        if let Some(refusal) = new_refusal {
            fields.insert("refused".into(), refusal);
        }
    }

    let bytes = serde_json::to_vec(&envelope).expect("terminal body serializes");
    // The picture-text finalizer gets the first chance to recover the ordinary
    // reply by removing the receipted supplement, without dropping the image.
    let bytes = if bytes.len() < result::MAX_RESULT_BYTES || picture_text_pending {
        bytes
    } else {
        let Some(bounded) = serde_json::from_value::<ToolResult>(envelope)
            .ok()
            .and_then(|result| encode_bounded(result).ok())
        else {
            return encoding_fallback(frame);
        };
        bounded
    };
    crate::egress::replace_body(&mut frame, bytes);
    frame
}

fn refusal(body: &Map<String, Value>, error: Option<&str>) -> Option<Value> {
    super::refused::refused_by(error?, body).map(|by| json!(RefusedReply::new(by)))
}

fn restore_status(body: &Map<String, Value>) -> Option<&str> {
    body.get("fronting")?.get("restore")?.as_str()
}

fn restore_line(
    previous: &Map<String, Value>,
    updated: &Map<String, Value>,
) -> Option<&'static str> {
    let restore = restore_status(updated);
    if restore == restore_status(previous) {
        return None;
    }
    match restore {
        Some("restored") => Some("The person's app is in front again."),
        Some("skipped_person") => {
            Some("The previous app was not brought back; focus was left alone.")
        }
        _ => None,
    }
}

fn replace_text(
    content: &mut Vec<Value>,
    mut old: Vec<String>,
    mut new: Vec<String>,
    old_error: Option<&str>,
    new_error: Option<&str>,
    old_size_remedy: Option<&Value>,
) {
    let is_text = |part: &Value, text: &str| part["type"] == "text" && part["text"] == text;
    // The size-limit fallback is already a deliberately minimal projection.
    if let Some(remedy) = old_size_remedy
        .and_then(Value::as_str)
        .filter(|text| content.first().is_some_and(|part| is_text(part, text)))
    {
        old = vec![remedy.into()];
    }
    if old.is_empty() {
        let fallback = fallback_text(old_error);
        if content.first().is_some_and(|part| is_text(part, &fallback)) {
            old.push(fallback);
        }
    }
    if old.len() == new.len() {
        // A picture receipt relies on the existing body part. Update only the
        // parts we recognize, and never repair an altered copy of picture text.
        for ((old, new), part) in old.iter().zip(new).zip(content.iter_mut()) {
            if old != &new && is_text(part, old) {
                *part = json!({"type":"text", "text":new});
            }
        }
        return;
    }
    if old.len() > content.len()
        || !old
            .iter()
            .zip(content.iter())
            .all(|(text, part)| is_text(part, text))
    {
        // A retained or malformed envelope may not have the ordinary projected
        // prefix. Do not rewrite an unrecognized attachment or text part.
        return;
    }
    if new.is_empty()
        && !content[old.len()..]
            .iter()
            .any(|part| part["type"] == "text")
    {
        new.push(fallback_text(new_error));
    }
    content.splice(
        ..old.len(),
        new.into_iter()
            .map(|text| json!({"type":"text", "text":text})),
    );
}
