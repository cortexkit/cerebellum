//! The assigned reader has no account selector or outgoing actions. The tool
//! arguments describe a search within an assignment, not authority to use it.

use cerebellum_ability::{caps, items::Address};
use cortexkit_role_tool_provider::result::{self, ContentPart, ToolResult};
use serde_json::{json, Map, Value};
use subc_protocol::manifest::{ExecutionMode, Tool};

pub(super) const NAME: &str = "mail_apple";
pub(super) const CAPABILITY: &str = "mail.read/v1";
const MAX_ASSIGNMENT: usize = 64;
const MAX_REF: usize = 256;

pub(super) fn definition() -> Tool {
    Tool {
        name: NAME.into(),
        execution_mode: ExecutionMode::Pure,
        description: Some("Read the mail that the user assigned to you at one of their addresses in Apple Mail. You see only messages that match the rule the user set, each one by itself, never the rest of the mailbox or of a conversation. It can't send, answer, move or delete mail.".into()),
        schema: json!({
            "type":"object",
            "properties":{
                "action":{"type":"string","enum":["list","open"],"description":"`list` shows sender, subject and time, `open` the text of one message"},
                "assignment_id":{"type":"string","minLength":1,"maxLength":MAX_ASSIGNMENT,"description":"from the notice"},
                "revision":{"type":"string","minLength":1,"maxLength":20,"description":"from the notice; it changes when the user changes the rule"},
                "batch_ref":{"type":"string","minLength":1,"maxLength":MAX_REF,"description":"with `list`: only the messages of this notice. Leave it out for the matching messages that are still available"},
                "cursor":{"type":"string","minLength":1,"maxLength":MAX_REF,"description":"with `list`: `next_cursor` of the previous page, with the same other fields"},
                "message_ref":{"type":"string","minLength":1,"maxLength":MAX_REF,"description":"with `open`: from the list"}
            },
            "required":["action","assignment_id","revision"],
            "additionalProperties":false
        }),
    }
}

pub(super) struct Request<'a> {
    pub assignment_id: &'a str,
    pub revision: u64,
    pub action: Action<'a>,
}

pub(super) enum Action<'a> {
    List {
        batch_ref: Option<&'a str>,
        cursor: Option<&'a str>,
    },
    Open {
        message_ref: &'a str,
    },
}

fn is_token(s: &str, limit: usize) -> bool {
    (1..=limit).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn token(value: &Value, limit: usize) -> Option<&str> {
    value.as_str().filter(|s| is_token(s, limit))
}

fn optional<'a>(fields: &'a Map<String, Value>, key: &str) -> Option<Option<&'a str>> {
    // Omitting batch_ref searches all eligible mail. A bad reference from a
    // new-mail notification must not widen a search for just those messages.
    match fields.get(key) {
        None => Some(None),
        Some(value) => token(value, MAX_REF).map(Some),
    }
}

pub(super) fn parse(value: &Value) -> Result<Request<'_>, Refusal> {
    arguments(value).ok_or(Refusal::InvalidRequest)
}

fn arguments(value: &Value) -> Option<Request<'_>> {
    let fields = value.as_object()?;
    let assignment_id = token(fields.get("assignment_id")?, MAX_ASSIGNMENT)?;
    let decimal = fields.get("revision")?.as_str()?;
    if decimal.len() > 20
        || !decimal.bytes().all(|b| b.is_ascii_digit())
        || (decimal.len() > 1 && decimal.starts_with('0'))
    {
        return None;
    }
    let revision = decimal.parse().ok()?;
    let action = match fields.get("action")?.as_str()? {
        "list" => {
            let batch_ref = optional(fields, "batch_ref")?;
            let cursor = optional(fields, "cursor")?;
            if fields.len() != 3 + usize::from(batch_ref.is_some()) + usize::from(cursor.is_some())
            {
                return None;
            }
            Action::List { batch_ref, cursor }
        }
        "open" if fields.len() == 4 => Action::Open {
            message_ref: token(fields.get("message_ref")?, MAX_REF)?,
        },
        _ => return None,
    };
    Some(Request {
        assignment_id,
        revision,
        action,
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Refusal {
    InvalidRequest,
    MessageUnavailable,
    AssignmentNotCurrent,
    SourceUnavailable,
    InvalidCursor,
}

impl Refusal {
    pub(super) fn reply(self) -> ToolResult {
        let (code, text) = match self {
            Self::InvalidRequest => ("invalid_request", "This call isn't valid. Check the tool's description and try again."),
            Self::MessageUnavailable => ("message_unavailable", "This message can't be opened. It may have been moved or deleted, or it no longer matches the user's rule."),
            Self::AssignmentNotCurrent => ("assignment_not_current", "This address is no longer assigned to you, or the user changed its rule. Use the latest notice for this address, if there is one."),
            Self::SourceUnavailable => ("source_unavailable", "Apple Mail can't be read right now. Try again in a few minutes."),
            Self::InvalidCursor => ("invalid_cursor", "This cursor belongs to another list. Start again without it."),
        };
        ToolResult::new(vec![ContentPart::text(text)]).with_error(code)
    }
}

/// Only fields eligible for both list and open. No account, thread, other
/// recipients, provider identifiers, attachments or body can appear here.
pub(super) struct Header<'a> {
    pub message_ref: &'a str,
    pub from: Option<&'a Address>,
    pub subject: &'a str,
    pub received_at_ms: u64,
}

impl Header<'_> {
    fn validate(&self) -> Result<(), Refusal> {
        if !is_token(self.message_ref, MAX_REF)
            || self.received_at_ms == 0
            || self.received_at_ms > super::LAST_MAIL_MS
            || self.subject.contains(['\n', '\r', '\0'])
            || caps::serialized_string_bytes(self.subject) > caps::FREE_TEXT_BYTES
            || self.from.is_some_and(|sender| {
                sender.address.is_empty()
                    || !sender.address.bytes().all(|b| b.is_ascii_graphic())
                    || sender.address.len() > caps::FREE_TEXT_BYTES
                    || sender.name.as_ref().is_some_and(|name| {
                        name.contains(['\n', '\r', '\0'])
                            || caps::serialized_string_bytes(name) > caps::FREE_TEXT_BYTES
                    })
            })
        {
            return Err(Refusal::SourceUnavailable);
        }
        Ok(())
    }

    fn fields(&self) -> Map<String, Value> {
        let mut fields = Map::new();
        fields.insert("message_ref".into(), json!(self.message_ref));
        let from = self.from.map(|sender| {
            let mut value = json!({"address":sender.address});
            if let Some(name) = sender.name.as_ref().filter(|n| !n.trim().is_empty()) {
                value["name"] = json!(name);
            }
            value
        });
        fields.insert("from".into(), from.unwrap_or(Value::Null));
        fields.insert("subject".into(), json!(self.subject));
        fields.insert("received_at_ms".into(), json!(self.received_at_ms));
        fields
    }

    fn line(&self) -> String {
        let sender = self.from.map_or("Sender not known", |from| &from.address);
        let subject = if self.subject.is_empty() {
            "No subject"
        } else {
            self.subject
        };
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(self.received_at_ms);
        let received = crate::browser_session::render_rfc3339_millis(time);
        format!("{} · {received} · {sender} · {subject}", self.message_ref)
    }
}

fn checked(text: String, fields: Map<String, Value>) -> Result<ToolResult, Refusal> {
    let result = ToolResult::new(vec![ContentPart::text(text)]).with_structured_content(fields);
    result::validate(&result).map_err(|_| Refusal::SourceUnavailable)?;
    Ok(result)
}

pub(super) fn list(headers: &[Header<'_>], next: Option<&str>) -> Result<ToolResult, Refusal> {
    if headers.len() > super::PAGE_SIZE
        || next.is_some_and(|cursor| headers.is_empty() || !is_token(cursor, MAX_REF))
    {
        return Err(Refusal::SourceUnavailable);
    }
    for (index, header) in headers.iter().enumerate() {
        header.validate()?;
        if headers[..index]
            .iter()
            .any(|old| old.message_ref == header.message_ref)
        {
            return Err(Refusal::SourceUnavailable);
        }
    }
    let mut fields = Map::new();
    fields.insert(
        "messages".into(),
        Value::Array(headers.iter().map(|h| Value::Object(h.fields())).collect()),
    );
    let mut lines: Vec<_> = headers.iter().map(Header::line).collect();
    if lines.is_empty() {
        lines.push("No matching messages are available.".into());
    }
    if let Some(cursor) = next {
        lines.push(format!("Next cursor: {cursor}"));
        fields.insert("next_cursor".into(), json!(cursor));
    }
    checked(lines.join("\n"), fields)
}

pub(super) fn open(
    header: Header<'_>,
    body: &str,
    already_shortened: bool,
) -> Result<ToolResult, Refusal> {
    header.validate()?;
    let prefix = caps::string_prefix(body, caps::BODY_BYTES);
    let shortened = already_shortened || prefix.len() != body.len();
    let mut fields = header.fields();
    fields.insert("text".into(), json!(prefix));
    fields.insert("text_shortened".into(), json!(shortened));
    let mut text = header.line();
    if shortened {
        text.push_str("\nThe message was shortened.");
    }
    text.push_str("\nMessage text:");
    for line in prefix.split('\n') {
        text.push_str("\n> ");
        text.push_str(line);
    }
    checked(text, fields)
}

#[cfg(test)]
mod tests;
