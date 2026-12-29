//! Ordinary text goes into a field with one checked edit instead of a key event
//! for each character. The extension checks the field and writes the text in one
//! step in the page (`extension/checked-edit.mjs`), and answers with one word.

use super::*;

pub(super) const METHOD: &str = "Extension.editText";

/// Whether an extension must know about checked edits to run `command`.
pub(crate) fn needed(command: &Value) -> bool {
    command["commands"]
        .as_array()
        .is_some_and(|commands| commands.iter().any(|command| command["method"] == METHOD))
}

/// `text` as a field holds it, or `None` if it takes keys to enter it. A tab
/// needs the editor's own command, and an empty text only clears the field.
pub(super) fn plain(text: &str) -> Option<String> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    (!text.is_empty() && !text.contains('\t')).then_some(text)
}

/// Whether the edit may be tried on this field. A single-line input leaves line
/// breaks out, which only the keys do, and the other input types have no
/// selection that the edit could check. Textareas and editable regions have no
/// input type.
pub(super) fn fits(record: &NonTypeClassificationRecord, text: &str) -> bool {
    match record.effective_input_type.as_deref() {
        None => true,
        Some("text" | "search") => !text.contains('\n'),
        Some(_) => false,
    }
}

pub(super) enum Edited {
    /// The field holds the text.
    Entered(Box<Plan>),
    /// Nothing at all happened, because this field needs keys.
    NeedsKeys,
    /// The field can't take this text, and neither text nor keys were sent.
    Refused(Value),
    /// `sent` is false only if the page certainly never got the text.
    Failed { reply: Value, sent: bool },
}

fn refused(reason: &str) -> Edited {
    let mut reply = refusal(reason);
    reply["remedy"] = json!(refusal_text::for_code(reason));
    Edited::Refused(reply)
}

/// Try the edit, once. Whatever comes back, the text is never sent again.
pub(super) async fn send(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    frame: &FrameDocument,
    identity: &BackendNodeIdentity,
    edit: (&str, bool),
    policy: &navigation_guard::Policy,
) -> Edited {
    let (text, replace) = edit;
    let commands = vec![
        input::focus_emulation(),
        command(
            METHOD,
            json!({"backendNodeId":identity.backend_node_id,"text":text,"replace":replace}),
        ),
    ];
    let plan = match context
        .cdp_with_navigation_policy(
            tab,
            Some(snapshot.interaction),
            scope_commands(frame, commands),
            Some(policy),
        )
        .await
    {
        Ok(plan) => plan,
        Err(reply) => {
            let sent = reply["input_dispatched"] != false;
            return Edited::Failed { reply, sent };
        }
    };
    match plan.results[1]
        .pointer("/result/value")
        .and_then(Value::as_str)
    {
        Some("verified") => Edited::Entered(Box::new(plan)),
        Some("unsupported") => Edited::NeedsKeys,
        Some("too_long") => refused("type_field_limit"),
        Some("not_writable") => refused("type_field_not_writable"),
        Some("stopped") => Edited::Failed {
            reply: refusal("type_focus_not_ready"),
            sent: false,
        },
        // "unconfirmed", or an answer this build doesn't know.
        _ => Edited::Failed {
            reply: json!({
                "browser":"user",
                "outcome":"outcome_unknown",
                "input_dispatched":true,
                "effect_status":"effect_indeterminate",
                "remedy":UNKNOWN_DISPATCH_REMEDY,
            }),
            sent: true,
        },
    }
}
