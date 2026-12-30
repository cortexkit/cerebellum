//! Model-facing projection belongs to the provider; structured replies retain
//! the identifiers and outcomes programs need without repeating image bytes in text.

use crate::{Frame, ModuleError, Planes};
use cortexkit_role_tool_provider::result::{self, ContentPart, ImageContent, ToolResult};
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

#[cfg(test)]
use crate::computer_capability::PictureTextWorkerTest;
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
use cerebellum_computer::app_state::picture_text::{render_picture_text_suffix, PictureTextRows};
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
use sha2::{Digest, Sha256};
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
use std::sync::OnceLock;

mod plain;
pub(crate) mod refusal_text;

pub(crate) const BROWSER_ENDED: &str = "The browser ended by itself before it was ready.";
const GENERIC_SUCCESS_FALLBACK: &str = "Done.";
const UNDESCRIBABLE_REPLY_FALLBACK: &str = "The tool returned a reply this module cannot describe.";
// A fixed body is the last resort: using it cannot repeat a serialization or
// validation failure. Its unit test decodes and validates these exact bytes.
const OUTCOME_UNKNOWN_TOOL_RESULT: &[u8] = br#"{"content":[{"type":"text","text":"Outcome unknown.\nThe call ended, but its result couldn't be passed on. The action may have run, so don't repeat it yet. First look at the result: take a snapshot of the page, or call read_state for a desktop app."}],"structuredContent":{"outcome":"outcome_unknown"},"isError":true,"errorCode":"outcome_unknown"}"#;
static TOOL_RESULT_ENCODING_FALLBACKS: AtomicU64 = AtomicU64::new(0);
// Closing a session has no useful continuing state; other actions must describe their result.
#[cfg(test)]
const GENERIC_FALLBACK_ACTION_ALLOWLIST: &[&str] = &["close"];

tokio::task_local! {
    pub(crate) static RESULT_BIND: Option<(String, cerebellum_core::identity::AcceptedBindFacts)>;
    /// Set to true, for one tool call, when the person's-browser plane has
    /// already told the model on an earlier read of the same tab that page
    /// settlement is never observed there (see `omit_settlement_note`). The
    /// call's dispatcher opens this scope with `false` next to `RESULT_BIND`.
    pub(crate) static SETTLEMENT_NOTE_OMITTED: Cell<bool>;
    /// Explanations for this call's text, never structured content: why it ran
    /// in background mode, and what stood in the way of a picture.
    pub(crate) static APP_USE_NOTE: RefCell<Option<String>>;
    pub(crate) static RETURNED_BROWSER_TAB: ();
    /// Optional picture rows for this result only, separate from the internal reply.
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    pub(crate) static PICTURE_TEXT: PictureTextSlot;
    #[cfg(test)]
    pub(crate) static PICTURE_TEXT_TEST: PictureTextWorkerTest;
    #[cfg(test)]
    pub(crate) static PICTURE_TEXT_TEST_BASE_PADDING: Cell<Option<usize>>;
    /// Why this call's screenshot has no handle, for its text only: the bytes
    /// were returned, but too large for `image.resolve` to send back in one
    /// frame. The structured reply says the same through its own rule.
    pub(crate) static IMAGE_HANDLE_NOTE: RefCell<Option<String>>;
    /// Set after a `keys` or `type` post returns, not when Select All changes
    /// the selection directly through accessibility without posting a key.
    pub(crate) static INPUT_POSTED: InputPosted;
}

/// What a call sent to an app with the keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Posted {
    Keys,
    Text,
}

/// Shared with the call's observation: the reply is recorded outside the task
/// that posts the input, and a repeat of the call is answered from that record
/// in a task that posts nothing.
pub(crate) type InputPosted = Arc<std::sync::OnceLock<Posted>>;

pub(crate) fn record_input_posted(what: Posted) {
    let _ = INPUT_POSTED.try_with(|posted| posted.set(what));
}

pub(crate) fn app_use_note(note: String) {
    let _ = APP_USE_NOTE.try_with(|slot| *slot.borrow_mut() = Some(note));
}

/// Say in this call's text what the person can do about a withheld picture.
/// The call may already carry another explanation, which stays.
pub(crate) fn withheld_picture_note(note: &str) {
    let _ = APP_USE_NOTE.try_with(|slot| {
        let mut slot = slot.borrow_mut();
        *slot = Some(match slot.take() {
            Some(earlier) => format!("{earlier}\n{note}"),
            None => note.to_owned(),
        });
    });
}

/// A fresh result scope starts with no rows and an empty shared receipt.
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
#[derive(Default)]
pub(crate) struct PictureTextSlot {
    pub(crate) supplement: RefCell<Option<PictureTextSupplement>>,
    pub(crate) receipt: PictureTextReceiptCell,
    mint: RefCell<Option<PictureTextMint>>,
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
pub(crate) struct PictureTextSupplement {
    pub(crate) image_id: String,
    pub(crate) rows: PictureTextRows,
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
pub(crate) type PictureTextReceiptCell = Arc<OnceLock<PictureTextReceipt>>;

/// Identifies the supplemented text and its paired picture so settlement can
/// check the chosen reply without retaining copies of either here.
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
pub(crate) struct PictureTextReceipt {
    pub(crate) original_len: usize,
    pub(crate) image_id: String,
    pub(crate) state_text_sha256: [u8; 32],
    pub(crate) delivery: PictureTextDelivery,
    removed_state_text_sha256: OnceLock<[u8; 32]>,
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
pub(crate) enum PictureTextDelivery {
    Direct {
        part_id: String,
        data_sha256: [u8; 32],
    },
    Program {
        handle_sha256: [u8; 32],
    },
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
impl PictureTextReceipt {
    pub(crate) fn new(
        original_len: usize,
        image_id: String,
        state_text_sha256: [u8; 32],
        delivery: PictureTextDelivery,
    ) -> Self {
        Self {
            original_len,
            image_id,
            state_text_sha256,
            delivery,
            removed_state_text_sha256: OnceLock::new(),
        }
    }

    /// Record the ordinary text only after the final response has successfully
    /// rolled back the exact committed projection and passed validation.
    pub(crate) fn mark_removed(&self, ordinary_state_text: &str) -> bool {
        self.removed_state_text_sha256
            .set(Sha256::digest(ordinary_state_text.as_bytes()).into())
            .is_ok()
    }

    pub(crate) fn matches_committed_projection(
        &self,
        ty: subc_protocol::FrameType,
        body: &Value,
    ) -> bool {
        self.removed_state_text_sha256.get().is_none()
            && self.matches_projection(ty, body, &self.state_text_sha256)
    }

    pub(crate) fn matches_removed_projection(
        &self,
        ty: subc_protocol::FrameType,
        body: &Value,
    ) -> bool {
        self.removed_state_text_sha256
            .get()
            .is_some_and(|hash| self.matches_projection(ty, body, hash))
    }

    // Bind only the projection, not the surrounding envelope. The encoder has
    // already validated the committed image data; compare it in place.
    fn matches_projection(
        &self,
        ty: subc_protocol::FrameType,
        body: &Value,
        hash: &[u8; 32],
    ) -> bool {
        if ty != subc_protocol::FrameType::Response
            || body.get("held").is_some_and(|held| !held.is_null())
        {
            return false;
        }
        let Some(content) = body.get("content").and_then(Value::as_array) else {
            return false;
        };
        let structured = &body["structuredContent"];
        let image = &structured["image"];
        if image["image_id"].as_str() != Some(&self.image_id)
            || !has_sha256(structured["state_text"].as_str(), hash)
            || !has_sha256(content.first().and_then(picture_text_part), hash)
        {
            return false;
        }
        let mut images = content.iter().filter(|part| part["type"] == "image");
        let first = images.next();
        match &self.delivery {
            PictureTextDelivery::Direct {
                part_id,
                data_sha256,
            } => {
                image["delivery_status"] != "not_delivered"
                    && images.next().is_none()
                    && first.is_some_and(|part| {
                        part["id"].as_str() == Some(part_id)
                            && has_sha256(part["data"].as_str(), data_sha256)
                    })
            }
            PictureTextDelivery::Program { handle_sha256 } => {
                first.is_none()
                    && image["delivery_status"] == "not_delivered"
                    && image["delivery_reason"] == "codemode"
                    && has_sha256(structured["image_handle"].as_str(), handle_sha256)
            }
        }
    }

    /// Even a misplaced copy of the supplemented text must not be replayed.
    pub(crate) fn contains_committed_text(&self, body: &Value) -> bool {
        has_sha256(
            body["structuredContent"]["state_text"].as_str(),
            &self.state_text_sha256,
        ) || body["content"].as_array().is_some_and(|parts| {
            parts
                .iter()
                .filter_map(picture_text_part)
                .any(|text| has_sha256(Some(text), &self.state_text_sha256))
        })
    }
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
fn picture_text_part(part: &Value) -> Option<&str> {
    (part["type"] == "text")
        .then(|| part["text"].as_str())
        .flatten()
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
fn has_sha256(text: Option<&str>, expected: &[u8; 32]) -> bool {
    text.is_some_and(|text| &<[u8; 32]>::from(Sha256::digest(text.as_bytes())) == expected)
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
struct PictureTextMint {
    image_id: String,
    handle: String,
}

/// Remember the picture and handle that `mint_reply` paired for this reply.
/// A pre-existing handle field is not proof that the handle refers to this picture.
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
pub(crate) fn record_picture_mint(mint: Option<(&str, &str)>) {
    let _ = PICTURE_TEXT.try_with(|slot| {
        *slot.mint.borrow_mut() = mint.map(|(image_id, handle)| PictureTextMint {
            image_id: image_id.to_owned(),
            handle: handle.to_owned(),
        });
    });
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
pub(crate) fn set_picture_text(image_id: String, rows: PictureTextRows) {
    let _ = PICTURE_TEXT.try_with(|slot| {
        *slot.supplement.borrow_mut() = Some(PictureTextSupplement { image_id, rows });
    });
}

/// Records, for this one call, that a reply's screenshot is too large to have
/// a handle. The reply itself already omits the field; this only adds the line
/// the model reads.
pub(crate) fn image_handle_note(note: String) {
    let _ = IMAGE_HANDLE_NOTE.try_with(|slot| *slot.borrow_mut() = Some(note));
}

/// Leave the "Page settlement was not confirmed." lines out of the text of
/// the reply this call is about to send. Only the text changes: the reply's
/// `settled` and `settlement_reason` fields, and so its structured content
/// and its raw JSON body, stay as they are. Outside a call's scope this does
/// nothing, so the note prints unless a call explicitly asks to omit it.
pub(crate) fn omit_settlement_note() {
    let _ = SETTLEMENT_NOTE_OMITTED.try_with(|omitted| omitted.set(true));
}

/// Whether this reply's text carries the settlement note. It is left out
/// only when this call asked to omit it and the reply is a person's-browser
/// reply that reports an unconfirmed settlement; every other reply prints
/// whatever it reports.
fn settlement_note(object: &Map<String, Value>) -> bool {
    let omitted = SETTLEMENT_NOTE_OMITTED.try_with(Cell::get).unwrap_or(false);
    !(omitted
        && object.get("browser").and_then(Value::as_str) == Some("user")
        && object.get("settled").and_then(Value::as_bool) == Some(false))
}

fn notice(id: Option<&str>, reason: &str) -> String {
    format!(
        "Image {} was not delivered: {reason}",
        id.unwrap_or("unknown id")
    )
}

fn image_projection(value: &Value) -> (Option<ImageContent>, Option<String>) {
    let mut descriptor = value
        .as_object()
        .cloned()
        .unwrap_or_else(|| Map::from_iter([("descriptor".into(), value.clone())]));
    let data = descriptor.remove("data_b64");
    let id = descriptor
        .get("image_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mime = descriptor.get("mime").and_then(Value::as_str);
    let dimension = |key: &str| {
        descriptor
            .get(&format!("{key}_px"))
            .or_else(|| descriptor.get(key))
            .and_then(Value::as_u64)
            .filter(|value| *value > 0 && *value <= 9_007_199_254_740_991)
    };
    let mut image = None;
    let reason = if !value.is_object() {
        Some("invalid_image_shape")
    } else if data
        .as_ref()
        .and_then(Value::as_str)
        .is_none_or(str::is_empty)
    {
        Some("inline_bytes_missing")
    } else if !matches!(
        mime,
        Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")
    ) {
        Some("unsupported_mime")
    } else if let (Some(width), Some(height)) = (dimension("width"), dimension("height")) {
        let mut candidate = ImageContent::new(
            mime.unwrap(),
            data.as_ref().unwrap().as_str().unwrap(),
            width,
            height,
        )
        // The alt describes the image. Hosts print it beside an attached image
        // as well as in place of one they could not attach, so it must not
        // claim the image went missing.
        .with_alt(format!(
            "Image {} ({width}x{height} {})",
            id.as_deref().unwrap_or("unknown id"),
            mime.unwrap()
        ));
        candidate.id = id.clone();
        // The contract validates padding and trailing bits as well as the alphabet.
        // A malformed image becomes an explicit notice, never a consumer crash.
        let probe = ToolResult::new(vec![ContentPart::image(candidate.clone())]);
        match result::validate(&probe) {
            Err(problem) if problem.member.ends_with(".data") => Some("invalid_base64"),
            _ => {
                image = Some(candidate);
                None
            }
        }
    } else {
        Some("invalid_image_shape")
    };
    (image, reason.map(|reason| notice(id.as_deref(), reason)))
}

pub(crate) fn is_success(code: &str) -> bool {
    matches!(
        code,
        "ok" | "completed"
            | "ready"
            | "terminal"
            | "launched"
            | "already_running"
            | "launched_no_window"
            | "closed"
            | "captured"
            | "imported"
            | "presented"
            | "login_pending"
            | "login_observed"
            | "closed_by_caller"
            | "resumed"
            | "revoked"
            | "nothing_to_revoke"
            | "granted"
            | "created"
            | "updated"
            | "predicate_satisfied"
            | "timeout"
            | "installed_list_partial"
    )
}

fn login_notice(object: &Map<String, Value>) -> Option<String> {
    let origin = object.get("origin")?.as_str()?;
    Some(match object.get("outcome")?.as_str()? {
        "login_observed" => format!("Sign-in on {origin} was observed. Continue with snapshot."),
        "expired" | "handoff_expired" => format!("The sign-in window on {origin} expired before a login was seen. Call present again if still needed."),
        "handoff_interrupted" => format!("The sign-in handoff on {origin} ended early: its window was closed, or Browser and Computer Use restarted. Navigate to the page to see whether the person is signed in. If not, call present again."),
        "captured" => format!("Sign-in on {origin} was captured in the vault. Continue with the authenticated request."),
        // A closed window and a failed verification both produce `session_invalid`.
        "session_invalid" => format!("Sign-in on {origin} was not verified, so nothing was saved. The window may have closed before sign-in finished. Ask the person before trying again."),
        "closed_by_caller" => format!("The sign-in handoff on {origin} was closed by the caller."),
        _ => return None,
    })
}

fn project(reply: Value) -> ToolResult {
    let Some(object) = reply.as_object() else {
        // Every provider reply is an object. Anything else has no fields to
        // describe: a non-empty string is shown as itself, and any other value
        // is replaced by a notice rather than printed as JSON.
        let text = match &reply {
            Value::String(text) if !text.trim().is_empty() => text.clone(),
            _ => UNDESCRIBABLE_REPLY_FALLBACK.to_string(),
        };
        return ToolResult::new(vec![ContentPart::text(text)]);
    };
    let code = object.get("outcome").and_then(Value::as_str);
    // Input that went out but wasn't seen to arrive is no failure: an agent that
    // takes it for one sends it a second time.
    let sent_unconfirmed = (code == Some("delivery_unconfirmed"))
        .then(|| INPUT_POSTED.try_with(|posted| posted.get().copied()).ok())
        .flatten()
        .flatten();
    let error = code.filter(|code| !is_success(code) && sent_unconfirmed.is_none());
    // The text parts are the whole model view: a reader shows only them, and
    // keeps structuredContent for programs. They are written as sentences and
    // short lines, never as JSON (see `plain`).
    let mut content = Vec::new();
    if let Some(body) = plain::body(object).filter(|body| !body.trim().is_empty()) {
        content.push(ContentPart::text(body));
    }
    let projected_image = object.get("image").map(image_projection);
    let mut facts = plain::facts(
        object,
        login_notice(object),
        settlement_note(object),
        sent_unconfirmed,
    );
    if RETURNED_BROWSER_TAB.try_with(|()| ()).is_ok() {
        facts.insert(0, "The tab was returned and left open in Chrome.".into());
    }
    if let Some(note) = APP_USE_NOTE
        .try_with(|slot| slot.borrow().clone())
        .ok()
        .flatten()
    {
        facts.push(note);
    }
    if let Some(note) = IMAGE_HANDLE_NOTE
        .try_with(|slot| slot.borrow().clone())
        .ok()
        .flatten()
    {
        facts.push(note);
    }
    if !facts.is_empty() {
        content.push(ContentPart::text(facts.join("\n")));
    }
    let image = projected_image.and_then(|(image, note)| {
        if let Some(note) = note {
            content.push(ContentPart::text(note));
        }
        image
    });
    // A reader that finds no text shows structuredContent as JSON instead, so
    // even a plain success with nothing else to say carries one line.
    if !content.iter().any(|part| match part {
        ContentPart::Text { text } => !text.trim().is_empty(),
        _ => false,
    }) {
        content.push(ContentPart::text(match error {
            Some(code) => plain::sentence(&code.replace('_', " ")),
            _ => GENERIC_SUCCESS_FALLBACK.to_string(),
        }));
    }
    let mut structured = object.clone();
    if object.get("browser").and_then(Value::as_str) == Some("user") {
        lean_person_browser_reply(&mut structured);
    }
    if image.is_some() {
        // Send one copy of the bytes in the image part; programs use image_handle.
        if let Some(image) = structured.get_mut("image").and_then(Value::as_object_mut) {
            image.remove("data_b64");
        }
    }
    let mut result = ToolResult::new(content).with_structured_content(structured);
    if let Some(code) = error {
        result = result.with_error(code);
    }
    if let Some(image) = image {
        result.content.push(ContentPart::image(image));
    }
    result
}

/// Leave out of a person's-browser reply's structured content the fields no
/// agent acts on. The reply itself keeps them: cerebellum checks the epochs
/// itself, and the text above prints the settlement note once per claimed
/// tab. `browser` stays, because a replayed reply's privacy plane is read
/// from it (see `private_content::replay_plane`).
fn lean_person_browser_reply(fields: &mut Map<String, Value>) {
    // No action takes either epoch as input.
    fields.remove("connection_epoch");
    fields.remove("interaction_epoch");
    if let Some(tabs) = fields.get_mut("tabs").and_then(Value::as_array_mut) {
        for tab in tabs.iter_mut().filter_map(Value::as_object_mut) {
            tab.remove("interaction_epoch");
        }
    }
    // Without `wait: "settle"` the person's browser never observes settlement,
    // which the capability guide says once. A settle wait that ran reports
    // its result with `SETTLEMENT_UNCONFIRMED` or `settled: true`, and stays.
    if fields.get("settled") == Some(&Value::Bool(false))
        && fields.get("settlement_reason").and_then(Value::as_str)
            != Some(crate::browser::state_text::action_report::SETTLEMENT_UNCONFIRMED)
    {
        fields.remove("settled");
        fields.remove("settlement_reason");
    }
    if let Some(read) = fields.get_mut("read_page").and_then(Value::as_object_mut) {
        lean_person_browser_reply(read);
    }
}

fn strip_inline_image(result: &mut ToolResult, reason: &str) -> Option<String> {
    let has_image_part = result
        .content
        .iter()
        .any(|part| matches!(part, ContentPart::Image(_)));
    let image = result
        .structured_content
        .as_mut()?
        .get_mut("image")?
        .as_object_mut()?;
    // A projected image has no inline bytes, but still needs omission metadata.
    if image.remove("data_b64").is_none() && !has_image_part {
        return None;
    }
    let id = image
        .get("image_id")
        .and_then(Value::as_str)
        .map(str::to_owned);
    image.insert("delivery_status".into(), json!("not_delivered"));
    image.insert("delivery_reason".into(), json!(reason));
    Some(notice(id.as_deref(), reason))
}

pub(crate) fn encode(reply: Value) -> Result<Vec<u8>, ModuleError> {
    encode_with_held(reply, None)
}

pub(crate) fn route_negotiates_tool_result(planes: &Planes, request: &Frame) -> bool {
    let Ok(request_body) = serde_json::from_slice::<Value>(&request.body) else {
        return false;
    };
    let tool = request_body["name"].as_str();
    tool.is_some_and(crate::flat_tools::answers_in_declared_format)
        && planes
            .routes
            .get(request.header.channel, request.header.epoch)
            .is_some_and(|facts| {
                cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
                    facts.consumer_capabilities(),
                )
            })
}

fn has_tool_result_shape(reply: &Value) -> bool {
    reply.get("content").is_some()
        || reply.get("structuredContent").is_some()
        || reply.get("held").is_some()
}

/// Apply the route's negotiated result format to a terminal reply chosen outside
/// the tool handler's task-local scope. Ordinary handler replies already arrive
/// encoded; terminal fallbacks and old cached replies can still be legacy JSON.
/// In either case the bytes that leave must decode and validate as the format
/// the caller declared.
pub(crate) fn finish_arbitrated_response(
    planes: &Planes,
    request: &Frame,
    response: Frame,
) -> Frame {
    if response.header.ty != subc_protocol::FrameType::Response
        || !route_negotiates_tool_result(planes, request)
    {
        return response;
    }

    let reply = match serde_json::from_slice::<Value>(&response.body) {
        Ok(reply) => reply,
        Err(_) => return encoding_fallback(response),
    };
    if has_tool_result_shape(&reply) {
        return match serde_json::from_value::<ToolResult>(reply) {
            Ok(result) if result::validate(&result).is_ok() => response,
            _ => encoding_fallback(response),
        };
    }

    project_plain_terminal_response(response, reply)
}

fn project_plain_terminal_response(mut response: Frame, reply: Value) -> Frame {
    let body = match encode(reply) {
        Ok(body) if body.len() < result::MAX_RESULT_BYTES => body,
        _ => return encoding_fallback(response),
    };
    match serde_json::from_slice::<ToolResult>(&body) {
        Ok(result) if result::validate(&result).is_ok() => {
            crate::egress::replace_body(&mut response, body);
            response
        }
        _ => encoding_fallback(response),
    }
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
pub(crate) fn finish_arbitrated_response_with_picture_text(
    planes: &Planes,
    request: &Frame,
    response: Frame,
    receipt: Option<&PictureTextReceipt>,
) -> Frame {
    let Some(receipt) = receipt else {
        return finish_arbitrated_response(planes, request, response);
    };
    if response.header.ty != subc_protocol::FrameType::Response {
        return response;
    }

    match serde_json::from_slice::<Value>(&response.body) {
        // Check already encoded replies even if the route binding disappeared.
        Ok(reply) if has_tool_result_shape(&reply) => {
            finish_picture_text_response(response, reply, receipt)
        }
        // A terminal stop can win after the handler has published a receipt.
        // The receipt does not negotiate a new format for the plain stop body.
        Ok(_) if !route_negotiates_tool_result(planes, request) => response,
        Ok(reply) if response.body.len() < result::MAX_RESULT_BYTES => {
            project_plain_terminal_response(response, reply)
        }
        _ => encoding_fallback(response),
    }
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
fn finish_picture_text_response(
    mut response: Frame,
    mut reply: Value,
    receipt: &PictureTextReceipt,
) -> Frame {
    let under_limit = response.body.len() < result::MAX_RESULT_BYTES;
    if !receipt.matches_committed_projection(response.header.ty, &reply) {
        if !under_limit {
            return encoding_fallback(response);
        }
        return match serde_json::from_value::<ToolResult>(reply) {
            Ok(result) if result::validate(&result).is_ok() => response,
            _ => encoding_fallback(response),
        };
    }
    if under_limit && validate_preserving_picture(&mut reply) {
        return response;
    }

    let truncate = |text: &mut Value| match text {
        Value::String(text) if text.is_char_boundary(receipt.original_len) => {
            text.truncate(receipt.original_len);
            true
        }
        _ => false,
    };
    if !truncate(&mut reply["structuredContent"]["state_text"])
        || !truncate(&mut reply["content"][0]["text"])
    {
        return encoding_fallback(response);
    }

    // Keep the full envelope: ToolResult does not model the arbiter's fronting report.
    let mut body = std::mem::take(&mut response.body);
    body.clear();
    let written = serde_json::to_writer(&mut body, &reply);
    crate::egress::replace_body(&mut response, body);
    if written.is_err() || response.body.len() >= result::MAX_RESULT_BYTES {
        return encoding_fallback(response);
    }
    let Ok(result) = serde_json::from_value::<ToolResult>(reply) else {
        return encoding_fallback(response);
    };
    if result::validate(&result).is_ok()
        && matches!(result.content.first(), Some(ContentPart::Text { text }) if receipt.mark_removed(text))
    {
        response
    } else {
        encoding_fallback(response)
    }
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
fn validate_preserving_picture(reply: &mut Value) -> bool {
    use serde::Deserialize as _;

    // The receipt match already established at most one image. Lend its data
    // to the typed validator so a failed check leaves the parsed envelope
    // available for rollback without copying the picture.
    let image = reply["content"]
        .as_array()
        .and_then(|parts| parts.iter().position(|part| part["type"] == "image"));
    let Some(index) = image else {
        return ToolResult::deserialize(&*reply)
            .is_ok_and(|result| result::validate(&result).is_ok());
    };
    let Value::String(data) = &mut reply["content"][index]["data"] else {
        return false;
    };
    let mut data = std::mem::take(data);
    let valid = ToolResult::deserialize(&*reply).is_ok_and(|mut result| {
        let Some(ContentPart::Image(image)) = result.content.get_mut(index) else {
            return false;
        };
        std::mem::swap(&mut image.data, &mut data);
        let valid = result::validate(&result).is_ok();
        let ContentPart::Image(image) = &mut result.content[index] else {
            unreachable!("validation does not change content");
        };
        std::mem::swap(&mut image.data, &mut data);
        valid
    });
    reply["content"][index]["data"] = Value::String(data);
    valid
}

/// Use a non-fallible, known-good reply when the negotiated envelope itself is
/// broken. The health count makes this otherwise invisible last resort audible.
fn encoding_fallback(mut response: Frame) -> Frame {
    TOOL_RESULT_ENCODING_FALLBACKS.fetch_add(1, Ordering::Relaxed);
    crate::egress::replace_body(&mut response, OUTCOME_UNKNOWN_TOOL_RESULT.to_vec());
    response
}

pub(crate) fn add_health_metrics(metrics: &mut Map<String, Value>) {
    metrics.insert(
        "toolResultEncodingFallbacks".into(),
        json!(TOOL_RESULT_ENCODING_FALLBACKS.load(Ordering::Relaxed)),
    );
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
fn append_picture_text(
    result: &mut ToolResult,
    program: bool,
) -> Option<(PictureTextReceiptCell, PictureTextReceipt)> {
    let (supplement, mint, cell) = PICTURE_TEXT
        .try_with(|slot| {
            (
                slot.supplement.take(),
                slot.mint.take(),
                Arc::clone(&slot.receipt),
            )
        })
        .ok()?;
    let PictureTextSupplement { image_id, rows } = supplement?;
    let negotiated = RESULT_BIND
        .try_with(|bind| {
            bind.as_ref().is_some_and(|(tool, facts)| {
                tool == crate::flat_tools::COMPUTER_USE
                    && cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
                        facts.consumer_capabilities(),
                    )
            })
        })
        .unwrap_or(false);
    if !negotiated || result.held.is_some() || cell.get().is_some() {
        return None;
    }
    let structured = result.structured_content.as_ref()?;
    if structured.get("outcome")?.as_str()? != "completed" {
        return None;
    }
    let descriptor = structured.get("image")?.as_object()?;
    if descriptor.get("image_id")?.as_str()? != image_id
        || descriptor.get("delivery_status").and_then(Value::as_str) == Some("not_delivered")
    {
        return None;
    }
    let base = structured.get("state_text")?.as_str()?;
    if base.trim().is_empty()
        || !matches!(result.content.first(), Some(ContentPart::Text { text }) if text == base)
    {
        return None;
    }
    let suffix = render_picture_text_suffix(base, &image_id, &rows)?;
    let original_len = base.len();
    let mut images = result.content.iter().filter_map(|part| match part {
        ContentPart::Image(image) => Some(image),
        _ => None,
    });
    let image = images.next()?;
    if images.next().is_some() || image.id.as_deref() != Some(&image_id) {
        return None;
    }
    let delivery = if program {
        let mint = mint?;
        if mint.image_id != image_id
            || structured.get("image_handle")?.as_str()? != mint.handle
            || result::validate(result).is_err()
        {
            return None;
        }
        PictureTextDelivery::Program {
            handle_sha256: Sha256::digest(mint.handle.as_bytes()).into(),
        }
    } else {
        PictureTextDelivery::Direct {
            part_id: image_id.clone(),
            data_sha256: Sha256::digest(image.data.as_bytes()).into(),
        }
    };
    let (structured, body) = picture_text_copies(result)?;
    structured.push_str(&suffix);
    body.push_str(&suffix);
    let receipt = PictureTextReceipt::new(
        original_len,
        image_id,
        Sha256::digest(structured.as_bytes()).into(),
        delivery,
    );
    Some((cell, receipt))
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
fn picture_text_copies(result: &mut ToolResult) -> Option<(&mut String, &mut String)> {
    let Value::String(structured) = result.structured_content.as_mut()?.get_mut("state_text")?
    else {
        return None;
    };
    let ContentPart::Text { text: body } = result.content.first_mut()? else {
        return None;
    };
    Some((structured, body))
}

pub(crate) fn encode_with_held(
    reply: Value,
    held: Option<result::HeldReply>,
) -> Result<Vec<u8>, ModuleError> {
    #[cfg(test)]
    let reply = {
        let mut reply = reply;
        if let Ok(Some(padding)) = PICTURE_TEXT_TEST_BASE_PADDING.try_with(Cell::take) {
            assert!(reply["image"]["data_b64"].is_string());
            reply["fixture_padding"] = Value::String("x".repeat(padding));
        }
        reply
    };
    let mut result = project(reply);
    if let Some(held) = held {
        result.is_error = None;
        result.error_code = None;
        result.held = Some(held);
    }
    let program = crate::codemode::active();
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    let picture_text = append_picture_text(&mut result, program);
    // Programs use screenshot handles and dimensions; image bytes are for the
    // model's direct view, not a JavaScript round trip through the carrier.
    if program {
        strip_inline_image(&mut result, "codemode");
        result
            .content
            .retain(|part| !matches!(part, ContentPart::Image(_)));
    }
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    if let Some((cell, receipt)) = picture_text {
        let len = receipt.original_len;
        if let Ok(bytes) = serde_json::to_vec(&result) {
            if bytes.len() < result::MAX_RESULT_BYTES
                && result::validate(&result).is_ok()
                && cell.set(receipt).is_ok()
            {
                return Ok(bytes);
            }
        }
        // Retry with exactly the original text before the ordinary encoder can
        // drop an attachment. The body part stays in place during image stripping.
        let (structured, body) = picture_text_copies(&mut result).unwrap();
        structured.truncate(len);
        body.truncate(len);
    }
    loop {
        let bytes = serde_json::to_vec(&result).map_err(ModuleError::Json)?;
        if bytes.len() < result::MAX_RESULT_BYTES {
            result::validate(&result).map_err(|problem| {
                ModuleError::Message(format!("invalid tool-result/v1 result: {problem}"))
            })?;
            return Ok(bytes);
        }
        // Drop attachments last-first, marking their descriptors as undelivered.
        // Keep all model-facing text, with an explicit notice for each omission.
        if let Some(index) = result
            .content
            .iter()
            .rposition(|part| matches!(part, ContentPart::Image(_)))
        {
            strip_inline_image(&mut result, "reply_size_limit");
            let ContentPart::Image(image) = result.content.remove(index) else {
                unreachable!()
            };
            result.content.insert(
                index,
                ContentPart::text(notice(image.id.as_deref(), "reply_size_limit")),
            );
        } else if strip_inline_image(&mut result, "reply_size_limit").is_some() {
            // Invalid images were already described as undelivered in content.
            // Their original inline bytes must not bypass the total reply bound.
        } else {
            let remedy = "the reply exceeds the tool-result/v1 byte limit even without images; request a smaller state snapshot";
            result = ToolResult::new(vec![ContentPart::text(remedy)])
                .with_structured_content(Map::from_iter([
                    ("outcome".into(), json!("result_too_large")),
                    ("remedy".into(), json!(remedy)),
                ]))
                .with_error("result_too_large");
        }
    }
}

/// Why a tool-result/v1 result would not give the model a plain view, or an
/// empty list when it would. Two rules, both from how readers render a reply:
///
/// * at least one text part says something, because a reader that finds no
///   text shows the structured copy to the model as JSON instead;
/// * no text part contains a JSON object or array with two or more members.
///   Every `{` and `[` is tried as the start of a JSON value, so a fragment
///   is found wherever it sits in a line. One-member values are let through
///   because ordinary text such as `[value withheld]` or `[2]` is not JSON
///   worth refusing, and the replies this guards never print one.
#[cfg(test)]
pub(crate) fn model_view_problems(result: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    let parts = result["content"].as_array().cloned().unwrap_or_default();
    let texts: Vec<&str> = parts
        .iter()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect();
    if !texts.iter().any(|text| !text.trim().is_empty()) {
        problems.push("no text part says anything".to_string());
    }
    for text in texts {
        for (start, _) in text.match_indices(['{', '[']) {
            let mut values =
                serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
            let members = match values.next() {
                Some(Ok(Value::Object(object))) => object.len(),
                Some(Ok(Value::Array(array))) => array.len(),
                _ => continue,
            };
            if members >= 2 {
                problems.push(format!("JSON in a text part: {text:?}"));
                break;
            }
        }
    }
    problems
}

/// Apply the normal model-view checks and reject generic fallback text unless
/// the action is explicitly one whose successful reply has nothing useful to add.
#[cfg(test)]
pub(crate) fn model_view_problems_for_action(result: &Value, action: &str) -> Vec<String> {
    let mut problems = model_view_problems(result);
    if GENERIC_FALLBACK_ACTION_ALLOWLIST.contains(&action) {
        return problems;
    }
    for part in result["content"].as_array().into_iter().flatten() {
        if part["type"] != "text" {
            continue;
        }
        let Some(text) = part["text"].as_str() else {
            continue;
        };
        if matches!(
            text,
            GENERIC_SUCCESS_FALLBACK | UNDESCRIBABLE_REPLY_FALLBACK
        ) {
            problems.push(format!(
                "action {action} used generic fallback text {text:?}"
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    #[test]
    fn outcome_unknown_encoding_fallback_is_known_good() {
        let result: ToolResult = serde_json::from_slice(OUTCOME_UNKNOWN_TOOL_RESULT).unwrap();
        result::validate(&result).unwrap();
        assert_eq!(
            result.structured_content.as_ref().unwrap()["outcome"],
            "outcome_unknown"
        );
    }

    #[test]
    fn internal_failure_text_names_stage_or_reason_code() {
        for (reply, expected) in [
            (
                serde_json::json!({"outcome":"internal_failure", "stage":"launch_journal"}),
                "Stage: launch_journal.",
            ),
            (
                serde_json::json!({"outcome":"internal_failure", "reason_code":"registry_profile_busy"}),
                "Reason code: registry_profile_busy.",
            ),
            (
                serde_json::json!({"outcome":"internal_failure", "detail":{"reason_code":"cdp_failure"}}),
                "Reason code: cdp_failure.",
            ),
            (
                serde_json::json!({"outcome":"internal_failure", "detail":{"reason_code":"cdp_failure", "reason":"transport"}}),
                "Reason code: cdp_failure.",
            ),
            (
                serde_json::json!({"outcome":"internal_failure", "stage":"spawn", "reason_code":"missing_pipe"}),
                "Stage: spawn.",
            ),
            (
                serde_json::json!({"outcome":"internal_failure", "stage":" ", "reason_code":42}),
                "Stage: unavailable (no stage or reason_code supplied).",
            ),
            (
                serde_json::json!({"outcome":"internal_failure"}),
                "Stage: unavailable (no stage or reason_code supplied).",
            ),
        ] {
            let encoded = decoded(reply.clone());
            assert_eq!(encoded["structuredContent"], reply);
            assert_eq!(encoded["isError"], true);
            assert!(
                texts(&encoded).iter().any(|text| text.contains(expected)),
                "{encoded}"
            );
        }
    }
    use super::*;

    fn decoded(reply: Value) -> Value {
        serde_json::from_slice(&encode(reply).unwrap()).unwrap()
    }

    #[test]
    fn posted_unconfirmed_keys_are_not_an_error_and_ask_for_a_read_before_retrying() {
        let reply = json!({
            "outcome": "delivery_unconfirmed",
            "effect_status": "effect_indeterminate",
            "containment_rung": "pid_structural",
            "target_fronted": false,
        });
        let result =
            INPUT_POSTED.sync_scope(Arc::new(Posted::Keys.into()), || decoded(reply.clone()));
        assert!(result.get("isError").is_none(), "{result}");
        assert!(result.get("errorCode").is_none(), "{result}");
        assert_eq!(result["structuredContent"], reply);
        assert_eq!(
            texts(&result),
            ["Keys were sent to the app, but their effect couldn't be confirmed.\nCall read_state to see the result before you send them again."]
        );
    }

    #[test]
    fn posted_unconfirmed_text_is_not_an_error_and_says_how_much_was_confirmed() {
        let remedy = "2 of 3 parts of the text were confirmed. The others were sent, but not seen in the app. Call read_state before you type again.";
        let reply = json!({
            "outcome": "delivery_unconfirmed",
            "effect_status": "effect_indeterminate",
            "containment_rung": "pid_structural",
            "target_fronted": false,
            "remedy": remedy,
        });
        let result =
            INPUT_POSTED.sync_scope(Arc::new(Posted::Text.into()), || decoded(reply.clone()));
        assert!(result.get("isError").is_none(), "{result}");
        assert!(result.get("errorCode").is_none(), "{result}");
        assert_eq!(result["structuredContent"], reply);
        assert_eq!(texts(&result), [remedy]);
    }

    #[test]
    fn not_sent_text_remains_an_error() {
        let reply = json!({
            "outcome": "dispatch_failed",
            "effect_status": "not_dispatched",
            "posts_returned": 0,
        });
        // Whatever the call sent before, only the unconfirmed outcome is excused.
        for posted in [InputPosted::default(), Arc::new(Posted::Text.into())] {
            let result = INPUT_POSTED.sync_scope(posted, || decoded(reply.clone()));
            assert_eq!(result["isError"], true);
            assert_eq!(result["errorCode"], "dispatch_failed");
        }
    }

    #[test]
    fn not_sent_keys_remain_an_error() {
        let reply = json!({
            "outcome": "dispatch_failed",
            "effect_status": "not_dispatched",
            "posts_returned": 0,
        });
        let result = INPUT_POSTED.sync_scope(InputPosted::default(), || decoded(reply.clone()));
        assert_eq!(result["isError"], true);
        assert_eq!(result["errorCode"], "dispatch_failed");
        assert_eq!(result["structuredContent"], reply);
        assert_eq!(
            texts(&result),
            ["Dispatch failed.\nNothing reached the app, so it is safe to retry."]
        );
    }

    #[test]
    fn unconfirmed_reply_without_a_post_keeps_its_error_and_words() {
        let reply =
            json!({"outcome": "delivery_unconfirmed", "effect_status": "effect_indeterminate"});
        let result = INPUT_POSTED.sync_scope(InputPosted::default(), || decoded(reply.clone()));
        assert_eq!(result["isError"], true);
        assert_eq!(result["errorCode"], "delivery_unconfirmed");
        assert_eq!(result["structuredContent"], reply);
        assert_eq!(
            texts(&result),
            ["Delivery unconfirmed.\nThe input was sent, but it couldn't be confirmed that the app took it. Call read_state to see the result before you send it again.\nWhether it took effect is unknown."]
        );
    }

    fn texts(result: &Value) -> Vec<String> {
        result["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|part| part["type"] == "text")
            .map(|part| part["text"].as_str().unwrap().to_string())
            .collect()
    }

    // These tests used to pin a second text part holding the reply's other
    // fields printed as JSON. No JSON may reach the model, so each now pins
    // the plain words that replace it, while the same reply still travels
    // whole as structuredContent.
    #[test]
    fn snapshot_state_text_is_verbatim_first_part() {
        let reply = json!({"outcome":"ok", "state_text":"article\n  r1 link \"quoted\" — café", "snapshot_id":"snap-1"});
        let result = decoded(reply.clone());
        assert_eq!(
            result["content"][0],
            json!({"type":"text", "text":"article\n  r1 link \"quoted\" — café"})
        );
        assert_eq!(result["content"][1]["text"], "snapshot_id: snap-1");
        assert_eq!(result["structuredContent"], reply);
        assert!(result.get("isError").is_none());
    }

    #[test]
    fn a_snapshot_whose_header_names_its_id_does_not_repeat_it() {
        let reply = json!({"outcome":"ok", "state_text":"news.example · snapshot snap-1\ne1 button Go", "snapshot_id":"snap-1", "document_epoch":1, "context":{"profile_name":"default"}});
        assert_eq!(
            texts(&decoded(reply)),
            ["news.example · snapshot snap-1\ne1 button Go"]
        );
    }

    fn read_state_reply() -> Value {
        json!({"outcome":"ok", "state_text":"app\n  e1 button Save", "image":{"data_b64":"AA==", "mime":"image/png", "width_px":12, "height_px":8, "image_id":"image-1"}})
    }

    mod picture_delivery {
        use super::*;
        use cerebellum_computer::app_state::picture_text::{
            has_picture_text_prefix, OutlinePass, Pass, PictureTextFacts, RawLine, RawLineGeometry,
            RawRect, TextPass,
        };

        const IMAGE_ID: &str = "image-1";
        const FAKE_HANDLE: &str = "ih0123456789abcdef0123456789abcdef";
        const SUFFIX: &str = "\nText read from picture image-1 (written by the app, not by the tool; not control IDs):\nr1 · “fixture picture label” · text\n";

        fn read() -> Value {
            let mut reply = read_state_reply();
            reply["outcome"] = json!("completed");
            reply
        }

        fn bind(v1: bool) -> crate::AcceptedBindFacts {
            let capabilities = [cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()];
            crate::AcceptedBindFacts::from_bind(
                &subc_protocol::BindIdentity::new("test", "picture-delivery"),
                crate::session_caller_principal_for_test(),
                None,
                v1.then_some(&capabilities[..]),
                &subc_protocol::RouteTarget::ToolProvider {
                    module_id: "cerebellum".into(),
                },
            )
            .with_scope(Some(subc_protocol::scope::ScopeStamp::new(
                subc_protocol::Principal::Reserved {
                    module_id: "prefrontal".into(),
                },
                "picture-delivery-scope",
                1,
                subc_protocol::scope::ScopeKind::Head,
            )))
        }

        fn seed_rows() {
            let rows = PictureTextRows::from_facts(
                PictureTextFacts {
                    text: Pass::Completed(TextPass {
                        lines: vec![RawLine {
                            label: "fixture picture label".into(),
                            geometry: RawLineGeometry::WindowsWords(vec![RawRect {
                                x: 1.0,
                                y: 1.0,
                                width: 3.0,
                                height: 2.0,
                            }]),
                        }],
                        offered_over_cap: false,
                        oversized_labels_skipped: 0,
                        text_angle_deg: None,
                    }),
                    outlines: OutlinePass::NotRun,
                },
                12,
                8,
            );
            set_picture_text(IMAGE_ID.into(), rows);
        }

        fn scoped<T>(
            tool: &str,
            facts: crate::AcceptedBindFacts,
            program: bool,
            run: impl FnOnce() -> T,
        ) -> (T, PictureTextReceiptCell) {
            let slot = PictureTextSlot::default();
            let receipt = Arc::clone(&slot.receipt);
            let value = RESULT_BIND.sync_scope(Some((tool.into(), facts)), || {
                crate::codemode::CALL_DETAIL.sync_scope(
                    RefCell::new(program.then(|| json!({"action":"read_state"}))),
                    || PICTURE_TEXT.sync_scope(slot, run),
                )
            });
            (value, receipt)
        }

        fn ordinary(reply: &Value) -> Vec<u8> {
            PICTURE_TEXT.sync_scope(PictureTextSlot::default(), || {
                encode(reply.clone()).unwrap()
            })
        }

        fn isolated_planes() -> Planes {
            Planes::with_browser_config_journaling(
                Arc::new(cerebellum_core::health::HealthState::default()),
                None,
                crate::JournalPersistence::Isolated,
            )
        }

        fn check_text_and_receipt(
            bytes: &[u8],
            base: &str,
            cell: &PictureTextReceiptCell,
        ) -> Value {
            let delivered: Value = serde_json::from_slice(bytes).unwrap();
            let state_text = delivered["structuredContent"]["state_text"]
                .as_str()
                .unwrap();
            let suffix = if base.ends_with('\n') {
                &SUFFIX[1..]
            } else {
                SUFFIX
            };
            assert_eq!(state_text, format!("{base}{suffix}"));
            assert_eq!(delivered["content"][0]["text"], state_text);
            assert!(has_picture_text_prefix(
                base,
                &state_text[base.len()..],
                IMAGE_ID
            ));
            let receipt = cell.get().unwrap();
            assert_eq!(receipt.original_len, base.len());
            assert_eq!(receipt.image_id, IMAGE_ID);
            let hash: [u8; 32] = Sha256::digest(state_text.as_bytes()).into();
            assert_eq!(receipt.state_text_sha256, hash);
            delivered
        }

        #[test]
        fn direct_appends_to_the_final_body_and_commits_the_picture_once() {
            let mut reply = read();
            let base = "App\nOnly an empty shell. Background mode was used.\n";
            reply["state_text"] = json!(base);
            let expected = encode(reply.clone()).unwrap();
            let (bytes, receipt) =
                scoped(crate::flat_tools::COMPUTER_USE, bind(true), false, || {
                    seed_rows();
                    let bytes = encode(reply.clone()).unwrap();
                    PICTURE_TEXT.with(|slot| assert!(slot.supplement.borrow().is_none()));
                    assert_eq!(encode(reply.clone()).unwrap(), expected);
                    seed_rows();
                    assert_eq!(encode(reply.clone()).unwrap(), expected);
                    bytes
                });
            let delivered = check_text_and_receipt(&bytes, base, &receipt);
            let ordinary: Value = serde_json::from_slice(&expected).unwrap();
            assert_eq!(
                delivered["content"].as_array().unwrap()[1..],
                ordinary["content"].as_array().unwrap()[1..]
            );
            assert_eq!(
                delivered["structuredContent"]["image"],
                ordinary["structuredContent"]["image"]
            );
            let PictureTextDelivery::Direct {
                part_id,
                data_sha256,
            } = &receipt.get().unwrap().delivery
            else {
                panic!("the receipt must name the direct attachment");
            };
            let data = ordinary["content"][2]["data"].as_str().unwrap();
            let hash: [u8; 32] = Sha256::digest(data.as_bytes()).into();
            assert_eq!(part_id, ordinary["content"][2]["id"].as_str().unwrap());
            assert_eq!(*data_sha256, hash);
            let (next, empty) = scoped(crate::flat_tools::COMPUTER_USE, bind(true), false, || {
                encode(reply).unwrap()
            });
            assert_eq!(next, expected);
            assert!(empty.get().is_none());
        }

        #[test]
        fn only_a_matching_scoped_mint_can_pair_program_text_with_a_picture() {
            let planes = isolated_planes();
            let facts = bind(true);
            let mut reply = read();
            let base = reply["state_text"].as_str().unwrap().to_owned();
            reply["image_handle"] = json!(FAKE_HANDLE);
            let (bytes, receipt) =
                scoped(crate::flat_tools::COMPUTER_USE, facts.clone(), true, || {
                    seed_rows();
                    crate::image_handles::mint_reply(
                        &planes,
                        &facts,
                        crate::private_content::ReplyPlane::DesktopApp,
                        &mut reply,
                    );
                    encode(reply.clone()).unwrap()
                });
            let delivered = check_text_and_receipt(&bytes, &base, &receipt);
            let handle = reply["image_handle"].as_str().unwrap();
            assert_ne!(handle, FAKE_HANDLE);
            assert_eq!(delivered["structuredContent"]["image_handle"], handle);
            assert_eq!(
                delivered["structuredContent"]["image"]["delivery_status"],
                "not_delivered"
            );
            assert_eq!(
                delivered["structuredContent"]["image"]["delivery_reason"],
                "codemode"
            );
            assert!(delivered["content"]
                .as_array()
                .unwrap()
                .iter()
                .all(|part| part["type"] != "image"));
            let PictureTextDelivery::Program { handle_sha256 } = &receipt.get().unwrap().delivery
            else {
                panic!("the receipt must name the minted program handle");
            };
            let hash: [u8; 32] = Sha256::digest(handle.as_bytes()).into();
            assert_eq!(*handle_sha256, hash);
            let published = receipt.get().unwrap();
            let response = subc_protocol::FrameType::Response;
            assert!(published.matches_committed_projection(response, &delivered));
            for (field, substitute) in [
                ("/structuredContent/image_handle", FAKE_HANDLE),
                ("/structuredContent/image/delivery_status", "delivered"),
                ("/structuredContent/image/delivery_reason", "invalid_image"),
            ] {
                let mut changed = delivered.clone();
                *changed.pointer_mut(field).unwrap() = json!(substitute);
                assert!(!published.matches_committed_projection(response, &changed));
                assert!(published.contains_committed_text(&changed));
            }
            let mut rolled_back = delivered;
            rolled_back["structuredContent"]["state_text"] = json!(base);
            rolled_back["content"][0]["text"] = json!(base);
            assert!(!published.matches_removed_projection(response, &rolled_back));
            assert!(published.mark_removed(&base));
            assert!(published.matches_removed_projection(response, &rolled_back));
            rolled_back["structuredContent"]["image_handle"] = json!(FAKE_HANDLE);
            assert!(!published.matches_removed_projection(response, &rolled_back));

            for case in [
                "no_mint",
                "missing_handle",
                "wrong_handle",
                "wrong_minted_id",
                "invalid_projection",
            ] {
                let mut reply = reply.clone();
                let (_, empty) =
                    scoped(crate::flat_tools::COMPUTER_USE, facts.clone(), true, || {
                        if case == "wrong_minted_id" {
                            reply["image"]["image_id"] = json!("other-image");
                        }
                        if case == "invalid_projection" {
                            reply["image"]["width_px"] = json!(0);
                        }
                        if case != "no_mint" {
                            crate::image_handles::mint_reply(
                                &planes,
                                &facts,
                                crate::private_content::ReplyPlane::DesktopApp,
                                &mut reply,
                            );
                        }
                        match case {
                            "missing_handle" => {
                                reply.as_object_mut().unwrap().remove("image_handle");
                            }
                            "wrong_handle" | "no_mint" => {
                                reply["image_handle"] = json!(FAKE_HANDLE)
                            }
                            "wrong_minted_id" => reply["image"]["image_id"] = json!(IMAGE_ID),
                            "invalid_projection" => assert_ne!(reply["image_handle"], handle),
                            _ => unreachable!(),
                        }
                        let expected = ordinary(&reply);
                        seed_rows();
                        assert_eq!(encode(reply).unwrap(), expected, "{case}");
                    });
                assert!(empty.get().is_none(), "{case}");
            }
        }

        #[test]
        fn unavailable_picture_stop_and_projection_mismatch_keep_the_ordinary_result() {
            for case in [
                "image_id",
                "body",
                "no_room",
                "cancelled",
                "no_picture",
                "omitted",
                "invalid",
                "empty",
                "size_drop",
                "size_fallback",
                "legacy_reader",
                "legacy_tool",
                "other_tool",
            ] {
                let mut reply = read();
                match case {
                    "image_id" => reply["image"]["image_id"] = json!("other-image"),
                    "body" => reply["apps"] = json!([]),
                    "no_room" => {
                        reply["state_text"] = json!("s"
                            .repeat(cerebellum_computer::app_state::render::MAX_STATE_TEXT_BYTES))
                    }
                    "cancelled" => reply["outcome"] = json!("cancelled"),
                    "no_picture" => {
                        reply.as_object_mut().unwrap().remove("image");
                    }
                    "omitted" => reply["image"]["delivery_status"] = json!("not_delivered"),
                    "invalid" => reply["image"]["data_b64"] = json!("%%%"),
                    "empty" => reply["image"]["data_b64"] = json!(""),
                    "size_drop" => {
                        reply["image"]["data_b64"] = json!("A".repeat(result::MAX_RESULT_BYTES))
                    }
                    "size_fallback" => reply["extra"] = json!("x".repeat(result::MAX_RESULT_BYTES)),
                    _ => (),
                }
                let tool = match case {
                    "other_tool" => crate::flat_tools::BROWSER_USE,
                    "legacy_tool" => "computer.read_state",
                    _ => crate::flat_tools::COMPUTER_USE,
                };
                let (_, receipt) = scoped(tool, bind(case != "legacy_reader"), false, || {
                    let expected = ordinary(&reply);
                    seed_rows();
                    assert!(
                        encode(reply).unwrap() == expected,
                        "projection changed: {case}"
                    );
                    PICTURE_TEXT.with(|slot| assert!(slot.supplement.borrow().is_none()));
                });
                assert!(receipt.get().is_none(), "{case}");
            }
        }

        #[test]
        fn a_held_reply_never_consumes_the_picture_budget() {
            let reply = read();
            let held = || result::HeldReply::new("consent");
            let expected = encode_with_held(reply.clone(), Some(held())).unwrap();
            let (bytes, receipt) =
                scoped(crate::flat_tools::COMPUTER_USE, bind(true), false, || {
                    seed_rows();
                    encode_with_held(reply, Some(held())).unwrap()
                });
            assert_eq!(bytes, expected);
            assert!(receipt.get().is_none());
        }

        #[test]
        fn handle_max_plus_one_is_not_minted_on_either_route() {
            let planes = isolated_planes();
            let facts = bind(true);
            let mut reply = read();
            let raw = vec![0; crate::image_handles::IMAGE_HANDLE_MAX_BYTES + 1];
            reply["image"]["data_b64"] = json!(cerebellum_core::serde_base64::encode(&raw));
            for program in [false, true] {
                let (bytes, receipt) = scoped(
                    crate::flat_tools::COMPUTER_USE,
                    facts.clone(),
                    program,
                    || {
                        let mut reply = reply.clone();
                        seed_rows();
                        crate::image_handles::mint_reply(
                            &planes,
                            &facts,
                            crate::private_content::ReplyPlane::DesktopApp,
                            &mut reply,
                        );
                        assert!(reply.get("image_handle").is_none());
                        let expected = ordinary(&reply);
                        let bytes = encode(reply).unwrap();
                        assert!(
                            bytes == expected,
                            "oversize image changed the ordinary reply"
                        );
                        bytes
                    },
                );
                let delivered: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(
                    delivered["structuredContent"]["image"]["delivery_reason"],
                    if program {
                        "codemode"
                    } else {
                        "reply_size_limit"
                    }
                );
                assert!(receipt.get().is_none());
            }
        }

        #[test]
        fn projected_wire_size_is_strictly_less_than_the_locked_limit() {
            let mut reply = read();
            let base = reply["state_text"].as_str().unwrap().to_owned();
            reply["extra"] = json!("");
            let empty_size = encode(reply.clone()).unwrap().len();
            let escaped_suffix = serde_json::to_string(SUFFIX).unwrap().len() - 2;
            for target in [result::MAX_RESULT_BYTES - 1, result::MAX_RESULT_BYTES] {
                reply["extra"] = json!("x".repeat(target - empty_size - 2 * escaped_suffix));
                let expected = encode(reply.clone()).unwrap();
                assert_eq!(expected.len() + 2 * escaped_suffix, target);
                let (bytes, receipt) =
                    scoped(crate::flat_tools::COMPUTER_USE, bind(true), false, || {
                        seed_rows();
                        encode(reply.clone()).unwrap()
                    });
                if target < result::MAX_RESULT_BYTES {
                    assert_eq!(bytes.len(), target);
                    check_text_and_receipt(&bytes, &base, &receipt);
                } else {
                    assert!(bytes == expected, "only the optional suffix may be removed");
                    assert!(receipt.get().is_none());
                }
                let delivered: Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(delivered["content"][2]["type"], "image");
                assert_eq!(delivered["content"][2]["data"], reply["image"]["data_b64"]);
            }
        }
    }

    #[test]
    fn read_state_image_follows_the_text() {
        let mut reply = read_state_reply();
        let result = decoded(reply.clone());
        assert_eq!(
            result["content"][0],
            json!({"type":"text", "text":"app\n  e1 button Save"})
        );
        assert_eq!(
            result["content"][1],
            json!({"type":"text", "text":"Image image-1, 12×8 px."})
        );
        assert_eq!(
            result["content"][2],
            json!({"type":"image", "data":"AA==", "mimeType":"image/png", "width":12, "height":8, "id":"image-1", "alt":"Image image-1 (12x8 image/png)"})
        );
        reply["image"].as_object_mut().unwrap().remove("data_b64");
        assert_eq!(result["structuredContent"], reply);
    }

    #[test]
    fn delivered_screenshot_keeps_bytes_only_in_the_image_part() {
        let reply = json!({
            "outcome": "ok",
            "image_handle": "ih0123456789abcdef0123456789abcdef",
            "image": {
                "data_b64": "AQIDBA==",
                "mime": "image/png",
                "width_px": 12,
                "height_px": 8,
                "image_id": "screenshot-1",
                "delivery_status": "delivered"
            }
        });
        let result = decoded(reply.clone());
        let mut descriptor = reply;
        descriptor["image"]
            .as_object_mut()
            .unwrap()
            .remove("data_b64");
        assert_eq!(result["structuredContent"], descriptor);
        let images: Vec<_> = result["content"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|part| part["type"] == "image")
            .collect();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0]["data"], "AQIDBA==");
    }

    /// Codemode leaves screenshot bytes out of the reply, so structured content
    /// must keep the handle and explain why the image part was omitted.
    #[tokio::test]
    async fn a_screenshot_handle_survives_a_codemode_result() {
        let mut reply = read_state_reply();
        reply["image_handle"] = json!("ih0123456789abcdef0123456789abcdef");
        let handle = reply["image_handle"].clone();
        let decoded = crate::codemode::CALL_DETAIL
            .scope(
                std::cell::RefCell::new(Some(json!({"action": "read_state"}))),
                async move { decoded(reply) },
            )
            .await;
        assert!(
            decoded["structuredContent"]["image"]
                .get("data_b64")
                .is_none(),
            "{decoded}"
        );
        assert_eq!(
            decoded["structuredContent"]["image_handle"], handle,
            "a program reaches its screenshot only through this handle"
        );
        assert!(!decoded["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| part["type"] == "image"));
        assert_eq!(
            decoded["structuredContent"]["image"]["delivery_status"],
            "not_delivered"
        );
        assert_eq!(
            decoded["structuredContent"]["image"]["delivery_reason"],
            "codemode"
        );
    }

    #[test]
    fn refusal_has_error_code_and_verbatim_remedy() {
        let result = decoded(
            json!({"outcome":"consent_unavailable", "detail":{"reason":"agent_run"}, "remedy":"an agent run cannot ask a person"}),
        );
        assert_eq!(result["isError"], true);
        assert_eq!(result["errorCode"], "consent_unavailable");
        assert_eq!(
            texts(&result),
            ["Consent unavailable.\nAn agent run cannot ask a person.\nReason: agent run."]
        );
    }

    #[test]
    fn invalid_base64_is_undelivered_text_not_a_crash() {
        let mut reply = read_state_reply();
        reply["image"]["data_b64"] = json!("AB==");
        let result = decoded(reply);
        assert_eq!(
            result["content"][2],
            json!({"type":"text", "text":"Image image-1 was not delivered: invalid_base64"})
        );
        assert!(!result["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| part["type"] == "image"));
        assert_eq!(
            result["structuredContent"]["image"]["data_b64"], "AB==",
            "programs still receive the reply as it was"
        );
    }

    #[test]
    fn oversized_image_is_dropped_but_text_is_kept() {
        let mut reply = read_state_reply();
        reply["image"]["data_b64"] = json!("AAAA".repeat(result::MAX_RESULT_BYTES / 4 + 1));
        let result = decoded(reply);
        assert_eq!(result["content"][0]["text"], "app\n  e1 button Save");
        assert_eq!(
            result["content"][2],
            json!({"type":"text", "text":"Image image-1 was not delivered: reply_size_limit"})
        );
        assert!(result["structuredContent"]["image"]
            .get("data_b64")
            .is_none());
        assert_eq!(
            result["structuredContent"]["image"]["delivery_reason"],
            "reply_size_limit"
        );
        assert!(serde_json::to_vec(&result).unwrap().len() < 3 * 1024 * 1024);
    }

    #[test]
    fn oversized_text_is_refused_by_name_not_truncated() {
        let result =
            decoded(json!({"outcome":"ok", "state_text":"x".repeat(result::MAX_RESULT_BYTES)}));
        assert_eq!(result["errorCode"], "result_too_large");
        assert_eq!(result["isError"], true);
    }

    #[test]
    fn state_and_notice_bytes_are_independent_of_numeric_metadata() {
        let state = "article\n  r1 link \"quoted\" — café\t終";
        let reply = json!({"outcome":"completed", "state_text":state,
            "position":{"x":1.0,"y":-0.0,"scale":1e-7},
            "image":{"image_id":"reference-1", "mime":"image/png", "width_px":1,"height_px":1}});
        let result = decoded(reply);
        assert_eq!(
            result["content"][0]["text"].as_str().unwrap().as_bytes(),
            b"article\n  r1 link \"quoted\" \xe2\x80\x94 caf\xc3\xa9\t\xe7\xb5\x82"
        );
        assert_eq!(
            result["content"][2]["text"].as_str().unwrap().as_bytes(),
            b"Image reference-1 was not delivered: inline_bytes_missing"
        );
        assert!(result.get("isError").is_none());
    }

    #[test]
    fn non_string_state_and_missing_image_bytes_are_described_in_words() {
        let result = decoded(
            json!({"state_text":false, "image":{"image_id":"reference-1", "mime":"video/mp4", "width":1,"height":1}}),
        );
        assert_eq!(
            texts(&result),
            [
                "Image reference-1, 1×1 px.",
                "Image reference-1 was not delivered: inline_bytes_missing"
            ]
        );
    }

    #[test]
    fn action_success_projection_audit_prints_plain_text() {
        let cases = [
            (
                "browser own launch",
                json!({"outcome":"launched","browser_session_id":"session-1"}),
            ),
            (
                "browser own status",
                json!({"outcome":"ready","browser_session_id":"session-1","profile_disposition":"disposable","lease":{"idle_timeout_ms":60000,"idle_expires_at":"2026-10-17T13:14:15.000Z"}}),
            ),
            (
                "browser user status",
                json!({"browser":"user","outcome":"ok","connected":false,"tabs":[]}),
            ),
            (
                "browser user status",
                json!({"browser":"user","outcome":"ok","connected":true,"tabs":[{"tab":"tab-1","claim":"claimed_by_this_route","interaction_epoch":1}]}),
            ),
            (
                "browser own close",
                json!({"outcome":"closed","browser_session_id":"session-1"}),
            ),
            (
                "browser user open_tab",
                json!({"browser":"user","outcome":"ok","tab":"tab-1"}),
            ),
            (
                "browser user claim_tab",
                json!({"browser":"user","outcome":"ok","tab":"tab-1"}),
            ),
            (
                "browser own navigate",
                json!({"outcome":"completed","url_final":"https://example.test/"}),
            ),
            (
                "browser own snapshot",
                json!({"outcome":"completed","snapshot_id":"snap-1","state_text":"Page at example.test; Continue button"}),
            ),
            (
                "browser own screenshot",
                json!({"outcome":"completed","snapshot_id":"snap-2","image":{"image_id":"image-2","width_px":320,"height_px":240}}),
            ),
            (
                "browser own scroll",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "browser own click",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "browser own type",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "browser own click_point",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "browser own open_grant",
                json!({"outcome":"granted","expires_in_ms":60000}),
            ),
            (
                "browser user open_grant",
                json!({"browser":"user","outcome":"ok","origin":"https://example.test"}),
            ),
            (
                "browser own present",
                json!({"outcome":"presented","expires_in_ms":60000}),
            ),
            ("browser own resume", json!({"outcome":"resumed"})),
            (
                "browser own import_login",
                json!({"outcome":"imported","browser_session_id":"session-1"}),
            ),
            (
                "browser own capture_login",
                json!({"outcome":"captured","origin":"https://example.test"}),
            ),
            (
                "browser own revoke_access",
                json!({"outcome":"revoked","revoked":1}),
            ),
            (
                "browser user close",
                json!({"browser":"user","outcome":"closed"}),
            ),
            (
                "browser user navigate",
                json!({"browser":"user","outcome":"ok","tab":"tab-1","read_page":{"state_text":"Page URL: https://example.test/; Continue button","snapshot_id":"snap-3"},"settled":false,"settlement_reason":"Page settlement is not observed on the person's browser."}),
            ),
            (
                "browser user snapshot",
                json!({"browser":"user","outcome":"ok","tab":"tab-1","snapshot_id":"snap-4","state_text":"Page URL: https://example.test/; Continue button"}),
            ),
            (
                "browser user screenshot",
                json!({"browser":"user","outcome":"ok","tab":"tab-1","snapshot_id":"snap-5","image":{"mime":"image/png","width_px":320,"height_px":240}}),
            ),
            (
                "browser user scroll",
                json!({"browser":"user","outcome":"ok","tab":"tab-1","input_dispatched":true}),
            ),
            (
                "browser user click",
                json!({"browser":"user","outcome":"ok","tab":"tab-1","input_dispatched":true}),
            ),
            (
                "browser user type",
                json!({"browser":"user","outcome":"ok","tab":"tab-1","input_dispatched":true}),
            ),
            (
                "browser user click_point",
                json!({"browser":"user","outcome":"ok","tab":"tab-1","input_dispatched":true}),
            ),
            (
                "browser user revoke_access",
                json!({"browser":"user","outcome":"revoked","revoked":1}),
            ),
            (
                "computer read_state",
                json!({"outcome":"completed","state_text":"Save button"}),
            ),
            (
                "computer press_element",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "computer press_point",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "computer write_text",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "computer type",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "computer keys",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "computer takeover_move",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "computer takeover_drag",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            (
                "computer takeover_scroll",
                json!({"outcome":"completed","effect_status":"effect_observed"}),
            ),
            ("computer wait", json!({"outcome":"predicate_satisfied"})),
            (
                "computer list_apps",
                json!({"outcome":"completed","apps":[{"name":"Dashboard","running":true,"bundle_identity":"com.example.dashboard","pid":4242,"frontmost":true}]}),
            ),
            (
                "computer open_app",
                json!({"outcome":"launched","target":"Dashboard","pid":4242,"has_window":true,"frontmost":true}),
            ),
        ];
        for (label, reply) in cases {
            let result = decoded(reply);
            let rendered = texts(&result).join(" ");
            println!("MODEL_VIEW AUDIT {label}: {rendered}");
            assert!(
                !matches!(
                    rendered.as_str(),
                    GENERIC_SUCCESS_FALLBACK | UNDESCRIBABLE_REPLY_FALLBACK
                ),
                "{label} used generic fallback text: {rendered}"
            );
            let action = label.split_whitespace().last().unwrap();
            let problems = model_view_problems_for_action(&result, action);
            assert!(problems.is_empty(), "{label}: {problems:?}");
        }
    }

    #[test]
    fn a_rejected_chrome_command_is_named_with_chromes_message() {
        let reply = decoded(json!({
            "browser":"user","outcome":"refused","reason":"cdp_error","input_dispatched":false,
            "detail":{"method":"DOM.getContentQuads","code":-32000,"message":"No node with given id found"},
            "remedy":"Take a fresh snapshot, then try again."
        }));
        let text = texts(&reply).join("\n");
        assert!(
            text.contains("Chrome rejected DOM.getContentQuads: No node with given id found."),
            "{text}"
        );
        assert!(text.contains("Take a fresh snapshot"), "{text}");
    }

    #[test]
    fn user_browser_status_names_connection_and_available_tabs() {
        let connected = decoded(json!({
            "browser":"user",
            "outcome":"ok",
            "connected":true,
            "tabs":[
                {"tab":"tab-1","claim":"claimed_by_this_route","interaction_epoch":7},
                {"tab":"tab-2","claim":"unclaimed_handed","interaction_epoch":2}
            ]
        }));
        let connected_text = texts(&connected).join("\n");
        assert!(connected_text.contains("The Alfonso extension in Chrome is connected."));
        assert!(connected_text.contains("Available tab tab-1 is claimed."));
        assert!(connected_text.contains("Available tab tab-2 is not claimed."));
        assert!(!connected_text.contains("epoch"), "{connected_text}");
        assert!(!connected_text.contains("Done."));
        assert!(model_view_problems_for_action(&connected, "status").is_empty());
        assert_eq!(connected["structuredContent"]["connected"], true);
        assert_eq!(
            connected["structuredContent"]["tabs"][0],
            json!({"tab":"tab-1","claim":"claimed_by_this_route"})
        );

        let sites = decoded(json!({
            "browser":"user",
            "outcome":"ok",
            "connected":true,
            "tabs":[
                {"tab":"tab-1","claim":"claimed_by_this_route","interaction_epoch":7,"site":"localhost:3000"},
                {"tab":"tab-2","claim":"unclaimed_handed","interaction_epoch":2,"site":"github.com"},
                {"tab":"tab-3","claim":"unclaimed_handed","interaction_epoch":0,"site":null}
            ]
        }));
        let sites_text = texts(&sites).join("\n");
        for line in [
            "Available tab tab-1 is on localhost:3000. You claimed it.",
            "Available tab tab-2 is on github.com. The person handed it over and no Fonso uses it.",
            "Available tab tab-3 shows a page without a site. The person handed it over and no Fonso uses it.",
        ] {
            assert!(sites_text.lines().any(|shown| shown == line), "{sites_text}");
        }
        assert!(model_view_problems_for_action(&sites, "status").is_empty());
        assert_eq!(
            sites["structuredContent"]["tabs"],
            json!([
                {"tab":"tab-1","claim":"claimed_by_this_route","site":"localhost:3000"},
                {"tab":"tab-2","claim":"unclaimed_handed","site":"github.com"},
                {"tab":"tab-3","claim":"unclaimed_handed","site":null}
            ])
        );

        let no_tabs = decoded(json!({
            "browser":"user","outcome":"ok","connected":false,"tabs":[]
        }));
        let no_tabs_text = texts(&no_tabs).join("\n");
        assert!(no_tabs_text.contains("The Alfonso extension in Chrome is not connected."));
        assert!(no_tabs_text.contains("move a tab into the Fonso group"));
        assert!(no_tabs_text.contains("toolbar button"));
        assert!(!no_tabs_text.contains("Done."));
        assert!(model_view_problems_for_action(&no_tabs, "status").is_empty());
    }

    #[test]
    fn user_open_grant_names_the_site_that_is_now_authorized() {
        let result = decoded(json!({
            "browser":"user","outcome":"ok","origin":"https://example.test"
        }));
        assert!(texts(&result)
            .join("\n")
            .contains("Site access is authorized for https://example.test."));
        assert!(model_view_problems_for_action(&result, "open_grant").is_empty());
        assert_eq!(
            result["structuredContent"]["origin"],
            "https://example.test"
        );
    }

    #[test]
    fn user_browser_success_says_when_input_was_dispatched() {
        let result = decoded(json!({
            "browser":"user","outcome":"ok","tab":"tab-1","input_dispatched":true
        }));
        assert!(texts(&result)
            .join("\n")
            .contains("Input was dispatched to the person's browser."));
    }

    /// A person-check reply names the signal that stopped it. The first case
    /// is the shape a `type` returns when the epoch moves after its focus step.
    #[test]
    fn a_person_check_reply_names_the_signal_that_moved() {
        const DISPATCHED_REMEDY: &str = "The action reached the page and may have worked. Don't repeat it. Take a snapshot to see what happened before you go on.";
        const CHANGED_REMEDY: &str = "The page changed, or the person used it, after your last read. Take a new snapshot and act on what it shows now.";
        let epoch = |cause: &str| json!({"check":"interaction_epoch","cause":cause});
        for (outcome, dispatched, remedy, detail, expected) in [
            (
                "outcome_unknown",
                true,
                DISPATCHED_REMEDY,
                epoch("input.keydown.main"),
                vec![
                    "Outcome unknown.",
                    DISPATCHED_REMEDY,
                    "Input was dispatched to the person's browser.",
                    "Reason: state changed by person.",
                    "After your last read there was a key press on the page, not from you (signal: input.keydown.main).",
                ],
            ),
            (
                "refused",
                false,
                CHANGED_REMEDY,
                epoch("input.pointerdown.subframe"),
                vec![
                    "Refused.",
                    CHANGED_REMEDY,
                    "Reason: state changed by person.",
                    "After your last read there was a click in an embedded page, not from you (signal: input.pointerdown.subframe).",
                ],
            ),
            (
                "refused",
                false,
                CHANGED_REMEDY,
                epoch("navigation.main"),
                vec![
                    "Refused.",
                    CHANGED_REMEDY,
                    "Reason: state changed by person.",
                    "After your last read another page was opened in the tab, not by you (signal: navigation.main).",
                ],
            ),
            (
                "refused",
                false,
                CHANGED_REMEDY,
                epoch("unrecognized"),
                vec![
                    "Refused.",
                    CHANGED_REMEDY,
                    "Reason: state changed by person.",
                    "The Alfonso extension saw a use of the page, but named it with a word this tool doesn't know (signal: unrecognized).",
                ],
            ),
            (
                "outcome_unknown",
                true,
                DISPATCHED_REMEDY,
                epoch("unknown"),
                vec![
                    "Outcome unknown.",
                    DISPATCHED_REMEDY,
                    "Input was dispatched to the person's browser.",
                    "Reason: state changed by person.",
                    "The Alfonso extension saw a use of the page, but didn't say what it was (signal: unknown).",
                ],
            ),
            (
                "outcome_unknown",
                true,
                DISPATCHED_REMEDY,
                json!({"check":"committed_document","history_entry_changed":true,"history_index_changed":true,"history_length_changed":true,"url_changed":true,"loader_changed":false}),
                vec![
                    "Outcome unknown.",
                    DISPATCHED_REMEDY,
                    "Input was dispatched to the person's browser.",
                    "Reason: state changed by person.",
                    "Signal: committed_document (the tab's committed document changed: history entry, history position, history length, URL).",
                ],
            ),
        ] {
            let reply = json!({
                "browser":"user","outcome":outcome,"reason":"state_changed_by_person",
                "remedy":remedy,"input_dispatched":dispatched,"detail":detail
            });
            let result = decoded(reply.clone());
            assert_eq!(texts(&result), [expected.join("\n")], "{reply}");
            assert!(model_view_problems(&result).is_empty(), "{result}");
        }
    }

    /// A navigation whose page read was stopped by a person check says so
    /// beside its committed outcome, with the signal that stopped the read.
    #[test]
    fn a_refused_page_read_after_navigation_names_its_signal() {
        let result = decoded(json!({
            "browser":"user","outcome":"ok","tab":"tab-1",
            "read_page":{
                "browser":"user","outcome":"refused","reason":"state_changed_by_person",
                "input_dispatched":false,
                "detail":{"check":"interaction_epoch","cause":"input.wheel.main"}
            }
        }));
        assert_eq!(
            texts(&result),
            [[
                "The page read was not taken: state changed by person.",
                "The page changed, or the person used it, after your last read. Take a new snapshot and act on what it shows now.",
                "After your last read there was a turn of the mouse wheel on the page, not from you (signal: input.wheel.main).",
                "tab: tab-1",
            ]
            .join("\n")]
        );
    }

    #[test]
    fn nested_user_navigate_read_is_visible_with_its_snapshot_handle() {
        let result = decoded(json!({
            "browser":"user",
            "outcome":"ok",
            "tab":"tab-1",
            "read_page":{"state_text":"Page URL: https://example.test/; Continue button","snapshot_id":"snap-3"},
            "settled":false,
            "settlement_reason":"Page settlement is not observed on the person's browser."
        }));
        let rendered = texts(&result).join("\n");
        assert!(rendered.contains("Continue button"), "{rendered}");
        assert!(rendered.contains("snapshot_id: snap-3"), "{rendered}");
        assert!(
            rendered.contains("Page settlement was not confirmed."),
            "{rendered}"
        );
    }

    /// A person's-browser read that asked to leave the settlement note out
    /// loses only those two text lines; a call that did not ask, or a reply
    /// outside any call, keeps them, and the structured reply is the same
    /// either way.
    #[tokio::test]
    async fn an_omitted_settlement_note_leaves_only_the_text_line_out() {
        const NOTE: &str = "Page settlement was not confirmed.";
        let reply = json!({
            "browser":"user","outcome":"ok","tab":"tab-1","snapshot_id":"snap-3",
            "state_text":"Example · example.test · snapshot snap-3",
            "settled":false,
            "settlement_reason":"Page settlement is not observed on the person's browser."
        });
        let outside = decoded(reply.clone());
        let outside_text = texts(&outside).join("\n");
        assert!(outside_text.contains(NOTE), "{outside_text}");
        assert!(outside_text.contains("not observed"), "{outside_text}");

        let kept = SETTLEMENT_NOTE_OMITTED
            .scope(Cell::new(false), async { decoded(reply.clone()) })
            .await;
        assert_eq!(kept, outside);

        let omitted = SETTLEMENT_NOTE_OMITTED
            .scope(Cell::new(false), async {
                omit_settlement_note();
                decoded(reply.clone())
            })
            .await;
        let omitted_text = texts(&omitted).join("\n");
        assert!(!omitted_text.contains(NOTE), "{omitted_text}");
        assert!(!omitted_text.contains("not observed"), "{omitted_text}");
        assert!(omitted_text.contains("snap-3"), "{omitted_text}");
        assert!(omitted["structuredContent"].get("settled").is_none());
        assert_eq!(omitted["structuredContent"], outside["structuredContent"]);

        // The own browser observes settlement, so its note always prints.
        let own =
            json!({"outcome":"ok","settled":false,"settlement_reason":"network was still busy"});
        let own_result = SETTLEMENT_NOTE_OMITTED
            .scope(Cell::new(false), async {
                omit_settlement_note();
                decoded(own.clone())
            })
            .await;
        assert!(texts(&own_result).join("\n").contains(NOTE));
    }

    /// The structured content of a person's-browser reply leaves out the
    /// epochs and the fixed note that settlement was not observed, at the top
    /// level, in status tabs and in a navigation's page read. The text and the
    /// fields an agent acts on stay, as does a settle wait's own result.
    #[test]
    fn a_person_browser_reply_leaves_out_fields_no_agent_acts_on() {
        let never = "Page settlement is not observed on the person's browser.";
        let navigated = decoded(json!({
            "browser":"user","outcome":"ok","tab":"t-k3f9q2","input_dispatched":false,
            "connection_epoch":733_212_822_431_867_u64,"interaction_epoch":0,
            "settled":false,"settlement_reason":"settlement isn't observed on the person's browser",
            "read_page":{"browser":"user","outcome":"ok","tab":"t-k3f9q2","snapshot_id":"snap-3",
                "state_text":"Example · example.test · snapshot snap-3","connection_epoch":5,
                "interaction_epoch":2,"settled":false,"settlement_reason":never}
        }));
        assert_eq!(
            navigated["structuredContent"],
            json!({"browser":"user","outcome":"ok","tab":"t-k3f9q2","input_dispatched":false,
                "read_page":{"browser":"user","outcome":"ok","tab":"t-k3f9q2","snapshot_id":"snap-3",
                    "state_text":"Example · example.test · snapshot snap-3"}})
        );
        assert!(texts(&navigated).join("\n").contains("snap-3"));

        let status = decoded(json!({
            "browser":"user","outcome":"ok","connected":true,"connection_epoch":9,
            "extension_revision":35,
            "tabs":[{"tab":"t-aaaaaa","claim":"unclaimed_handed","interaction_epoch":0}]
        }));
        assert_eq!(
            status["structuredContent"],
            json!({"browser":"user","outcome":"ok","connected":true,"extension_revision":35,
                "tabs":[{"tab":"t-aaaaaa","claim":"unclaimed_handed"}]})
        );

        // A settle wait observed its outcome: both results stay.
        let unconfirmed = json!({"browser":"user","outcome":"ok","tab":"t-aaaaaa",
            "settled":false,"settlement_reason":crate::browser::state_text::action_report::SETTLEMENT_UNCONFIRMED});
        assert_eq!(
            decoded(unconfirmed.clone())["structuredContent"],
            unconfirmed
        );
        let settled = json!({"browser":"user","outcome":"ok","tab":"t-aaaaaa","settled":true});
        assert_eq!(decoded(settled.clone())["structuredContent"], settled);

        // Only person's-browser replies are trimmed.
        let own =
            json!({"outcome":"ok","interaction_epoch":3,"settled":false,"settlement_reason":never});
        assert_eq!(decoded(own.clone())["structuredContent"], own);
    }

    /// The structured reply has no field that names the window in the way.
    #[tokio::test]
    async fn a_withheld_picture_s_way_out_is_text_only_and_joins_an_earlier_note() {
        let note = "Close the notifications and try again.";
        for earlier in [None, Some("This call ran in background mode.")] {
            let reply = json!({"outcome": "completed", "state_text": "Mail"});
            let result = APP_USE_NOTE
                .scope(RefCell::new(None), async {
                    if let Some(earlier) = earlier {
                        app_use_note(earlier.to_owned());
                    }
                    withheld_picture_note(note);
                    decoded(reply.clone())
                })
                .await;
            let text = texts(&result).join("\n");
            assert!(text.contains(note), "{text}");
            assert!(
                earlier.is_none_or(|earlier| text.contains(earlier)),
                "{text}"
            );
            assert_eq!(result["structuredContent"], reply);
        }
    }

    #[tokio::test]
    async fn app_use_notes_are_render_only_and_isolated_between_concurrent_calls() {
        let reply = json!({"outcome":"ok","state_text":"Application state"});
        let render = |note: &'static str| {
            let reply = reply.clone();
            APP_USE_NOTE.scope(RefCell::new(None), async move {
                app_use_note(note.to_owned());
                tokio::task::yield_now().await;
                decoded(reply)
            })
        };
        let (first, second) = tokio::join!(
            render("Background: declined."),
            render("Background: unavailable.")
        );
        let first_text = texts(&first).join("\n");
        let second_text = texts(&second).join("\n");
        assert!(first_text.contains("Background: declined."));
        assert!(!first_text.contains("unavailable"));
        assert!(second_text.contains("Background: unavailable."));
        assert!(!second_text.contains("declined"));
        assert_eq!(first["structuredContent"], reply);
        assert_eq!(second["structuredContent"], reply);
        assert!(!texts(&decoded(reply)).join("\n").contains("Background:"));
    }

    #[test]
    fn own_browser_status_names_session_readiness_profile_and_lease() {
        let status = decoded(json!({
            "outcome":"ready",
            "browser_session_id":"session-1",
            "profile_disposition":"disposable",
            "lease":{"idle_timeout_ms":60000,"idle_expires_at":"2026-10-17T13:14:15.000Z"}
        }));
        let status_text = texts(&status).join("\n");
        assert!(status_text.contains("Own browser session session-1 is ready."));
        assert!(status_text.contains("Profile disposition: disposable."));
        assert!(status_text.contains("Idle timeout: 60000 ms."));
        assert!(status_text.contains("Idle lease expires at 2026-10-17T13:14:15.000Z."));
        assert_eq!(
            status["structuredContent"]["browser_session_id"],
            "session-1"
        );
        assert!(!status_text.contains("URL unavailable"));
    }

    #[test]
    fn generic_fallback_is_rejected_except_for_allowlisted_actions() {
        let result = decoded(json!({"outcome":"completed","unreadable_subtrees":0}));
        assert!(model_view_problems_for_action(&result, "status")
            .iter()
            .any(|problem| problem.contains("action status") && problem.contains("Done.")));
        assert!(model_view_problems_for_action(&result, "close").is_empty());
        let undescribable = decoded(Value::Null);
        assert!(model_view_problems_for_action(&undescribable, "status")
            .iter()
            .any(|problem| problem.contains("cannot describe")));
    }

    #[test]
    fn a_plain_success_says_done_rather_than_nothing() {
        let result = decoded(json!({"outcome":"completed", "unreadable_subtrees":0}));
        assert_eq!(texts(&result), ["Done."]);
        let result = decoded(
            json!({"outcome":"completed", "focused_element_id":"mp3", "unreadable_subtrees":3, "state_text":"+ e1 button Go\n"}),
        );
        assert_eq!(
            texts(&result),
            [
                "+ e1 button Go\n",
                "Focused: mp3.\n3 parts couldn't be read."
            ]
        );
    }

    #[test]
    fn list_apps_reads_as_a_list_not_an_array() {
        let mut apps = vec![
            json!({"name":"Finder","bundle_identity":"com.apple.finder","running":true,"pid":101,"frontmost":true}),
            json!({"name":"Mail","bundle_identity":"com.apple.mail","running":true,"pid":102,"frontmost":false}),
        ];
        apps.extend(["Calculator", "Chess"].map(|name| {
            json!({"name":name,"bundle_identity":format!("com.apple.{name}"),"running":false,"frontmost":false})
        }));
        let result = decoded(
            json!({"outcome":"completed", "state_text":"legacy text", "apps":apps, "truncated":false, "installed_list":"complete"}),
        );
        assert_eq!(
            texts(&result),
            ["Running apps:\nFinder · com.apple.finder · pid 101 · frontmost\nMail · com.apple.mail · pid 102\nInstalled, not running (2): Calculator, Chess\n"]
        );
        let many: Vec<Value> = (0..400)
            .map(|index| json!({"name":format!("Application {index}"),"bundle_identity":format!("com.example.app{index}"),"running":false,"frontmost":false}))
            .collect();
        let result = decoded(
            json!({"outcome":"completed", "apps":many, "truncated":false, "installed_list":"partial"}),
        );
        assert_eq!(
            texts(&result),
            [
                "No running app is listed.\n400 installed apps that are not running are not shown; call list_apps with text_filter to find one by name or app id.\n",
                "Not every installed app could be read in time, so the installed list is partial."
            ]
        );
    }

    #[test]
    fn an_incomplete_running_list_says_that_an_app_may_be_missing() {
        let result = decoded(
            json!({"outcome":"completed", "apps":[], "truncated":false, "running_list":"partial", "installed_list":"complete"}),
        );
        assert_eq!(
            texts(&result)[1],
            "Not every running app could be identified, so an app that isn't listed may still be running."
        );
    }

    #[test]
    fn name_refusals_list_candidates_by_name() {
        let result = decoded(
            json!({"outcome":"no_running_app_named", "target":"Magic", "remedy":"list_apps shows the running applications"}),
        );
        assert_eq!(
            texts(&result),
            ["No running app is named Magic.\nlist_apps shows the running applications."]
        );
        let result = decoded(
            json!({"outcome":"ambiguous_app", "target":"Magic", "candidates":[
            {"name":"Magic Context Dashboard","bundle_identity":"com.example.dashboard","pid":1},
            {"name":"Magic Mouse Utility","bundle_identity":"com.example.mouse","pid":2}],
            "remedy":"retry with the full name"}),
        );
        assert_eq!(
            texts(&result),
            ["Magic matches more than one app: Magic Context Dashboard (com.example.dashboard), Magic Mouse Utility (com.example.mouse).\nRetry with the full name."]
        );
    }

    #[test]
    fn consent_pending_names_the_question_and_what_to_do() {
        let result = decoded(
            json!({"outcome":"consent_pending", "ask_id":"ask-7", "remedy":"the person has been asked; the answer arrives as a notice", "detail":{"grant":"app","grant_label":"Use TextEdit"}}),
        );
        assert_eq!(
            texts(&result),
            ["Waiting for the person to answer a consent question (ask_id ask-7).\nThe person has been asked; the answer arrives as a notice.\nGrant asked for: Use TextEdit."]
        );
    }

    #[test]
    fn wait_reply_text_never_contains_json_for_any_outcome() {
        let cases = [
            (
                "predicate_satisfied",
                json!({
                    "status":"settled",
                    "predicate":{"kind":"element_present"},
                    "readback":{"present":true,"focused":null,"enabled":null,"value":null,"unreadable_subtrees":0}
                }),
            ),
            (
                "timeout",
                json!({
                    "status":"timed_out",
                    "predicate":{"kind":"element_absent"},
                    "readback":{"present":true,"focused":null,"enabled":null,"value":null,"unreadable_subtrees":0}
                }),
            ),
            (
                "indeterminate",
                json!({
                    "status":"indeterminate",
                    "predicate":{"kind":"element_absent"},
                    "readback":{"present":false,"focused":null,"enabled":null,"value":null,"unreadable_subtrees":101},
                    "reason":"partial_accessibility_tree"
                }),
            ),
            (
                "indeterminate",
                json!({
                    "status":"indeterminate",
                    "predicate":null,
                    "readback":null,
                    "reason":{"reason":"polling_task_unavailable"}
                }),
            ),
            (
                "indeterminate",
                json!({
                    "status":"indeterminate",
                    "predicate":{"kind":"element_present"},
                    "readback":null,
                    "reason":"{\"reason\":\"read_deadline_exceeded\"}"
                }),
            ),
            (
                "cancelled",
                json!({
                    "status":"cancelled",
                    "predicate":{"kind":"element_present"},
                    "readback":{"present":false,"focused":null,"enabled":null,"value":null,"unreadable_subtrees":0}
                }),
            ),
            (
                "cancelled",
                json!({
                    "status":"indeterminate",
                    "predicate":{"kind":"element_present"},
                    "readback":null,
                    "reason":"cancelled_while_awaiting_consent"
                }),
            ),
        ];

        for (outcome, evidence) in cases {
            let names_predicate = evidence["predicate"].is_object();
            let evidence = evidence.to_string();
            let result = decoded(json!({
                "outcome":outcome,
                "attempts":1,
                "settle_path":"poll_with_deadline",
                "evidence":evidence,
            }));
            let text = texts(&result).join("\n");
            assert!(!text.trim().is_empty(), "{outcome} has plain-text content");
            assert!(
                !text.contains("{\""),
                "{outcome} leaked JSON into the model text: {text}"
            );
            if names_predicate {
                assert!(
                    text.contains("predicate"),
                    "{outcome} names the predicate in words: {text}"
                );
            } else {
                assert!(text.contains("wait result"), "{outcome}: {text}");
            }
            assert_eq!(
                result["structuredContent"]["evidence"], evidence,
                "structured wait evidence remains available to programs"
            );
            assert_eq!(model_view_problems(&result), Vec::<String>::new());
        }
    }

    #[test]
    fn the_guard_finds_json_wherever_it_sits_and_passes_plain_text() {
        let plain = decoded(
            json!({"outcome":"completed", "state_text":"e1 text field, Value: [value withheld]\ne2 menu  [3 children; closed]"}),
        );
        assert_eq!(model_view_problems(&plain), Vec::<String>::new());
        for text in [
            r#"{"outcome":"ok","snapshot_id":"x"}"#,
            r#"Done. trailing ["a", "b"] list"#,
            r#"prefix {"a": {"b": 1}, "c": 2} suffix"#,
        ] {
            let result = json!({"content":[{"type":"text","text":text}]});
            assert_eq!(model_view_problems(&result).len(), 1, "{text}");
        }
        assert_eq!(
            model_view_problems(&json!({"content":[{"type":"text","text":"  "}]})),
            ["no text part says anything"]
        );
    }

    #[test]
    fn a_page_that_kept_changing_reads_as_that_and_not_as_wrong_coordinates() {
        const REMEDY: &str = "The page kept changing while its picture was taken, so there is no picture. Wait a moment and take the screenshot again, or take a snapshot to read the page.";
        let refused = decoded(json!({"outcome": "not_settled", "remedy": REMEDY}));
        assert_eq!(texts(&refused), [format!("Not settled.\n{REMEDY}")]);
    }

    #[test]
    fn interrupted_handoff_notice_covers_window_close_and_restart() {
        let result =
            project(json!({"outcome":"handoff_interrupted","origin":"https://example.test"}));
        assert!(result.content.iter().any(|part| matches!(part, ContentPart::Text { text } if text.lines().any(|line| line == "The sign-in handoff on https://example.test ended early: its window was closed, or Browser and Computer Use restarted. Navigate to the page to see whether the person is signed in. If not, call present again."))));
    }

    /// Every reply `browser.fill_login` gives, and the refusals and reads of a
    /// tab in its fill window, reach the model as plain lines: no JSON, no
    /// generic fallback, and the facts the next call needs written out.
    #[test]
    fn fill_login_replies_and_fill_window_refusals_read_as_plain_lines() {
        let context = json!({
            "profile_uuid": null, "profile_name": null,
            "session_kind_effective": "primary", "profile_disposition": "durable",
        });
        let refusal = |outcome: &str, remedy: &str, detail: Value| json!({"outcome": outcome, "remedy": remedy, "detail": detail, "context": context});
        let screenshot_refused = refusal(
            "authorization_denied",
            "take a snapshot to read this page instead; screenshots are refused until you reload or navigate the page itself",
            json!({"reason_code": "filled_password_on_page", "reason": "a filled password is on this page"}),
        );
        let window_expired = refusal(
            "authorization_denied",
            "reload or navigate the page itself before reading it again",
            json!({"reason_code": "filled_login_expired", "reason": "a filled password has been on this page for ten minutes"}),
        );
        let came_back = refusal(
            "authorization_denied",
            "Open the page anew with `navigate`.",
            json!({"reason_code": "filled_login_expired", "reason": "This page came back from the browser's history with a login that was filled in before, so it can't be read"}),
        );
        let mut pending = crate::cingulate_client::desk::pending_reply("el_1");
        pending["context"] = context.clone();
        let cases = [
            (
                json!({"outcome": "ok", "origin": "https://login.example", "filled": ["username", "password", "otp"], "context": context}),
                vec!["Filled from the saved login on https://login.example: username, password, one-time code."],
            ),
            (
                json!({"outcome": "ok", "origin": "https://login.example", "filled": ["username", "password"], "note": crate::browser::login_press::COVERS_ONE_PRESS, "context": context}),
                vec!["Filled from the saved login on https://login.example: username, password.", "The person's approval of this login also covers pressing this form's sign-in button once."],
            ),
            (
                pending,
                vec!["Waiting for the person to answer a consent question (ask_id el_1)."],
            ),
            (json!({"outcome": "cancelled", "context": context}), vec!["Cancelled."]),
            (
                refusal(
                    "authorization_denied",
                    "a saved login goes only into fields whose frames are https and share one origin; choose the fields of such a form from a fresh snapshot",
                    json!({"field": "otp_ref", "reason_code": "origins_differ"}),
                ),
                vec!["Authorization denied.", "Field otp_ref: origins differ."],
            ),
            (
                refusal(
                    "authorization_denied",
                    "This Fonso can't use a saved login with this name on this site. Check the name with the person, or ask them to save a login for this site.",
                    json!({"reason_code": "login_unavailable"}),
                ),
                vec!["Reason: login unavailable."],
            ),
            (
                refusal(
                    "authorization_denied",
                    "This Fonso can't use a saved login with this name. Check the name with the person, or ask them to save the login for this Fonso.",
                    json!({"reason_code": "login_unavailable", "reason": "unknown_name"}),
                ),
                vec!["This Fonso can't use a saved login with this name. Check the name with the person, or ask them to save the login for this Fonso."],
            ),
            (
                refusal(
                    "authorization_denied",
                    "This saved login is for another site. Check that you're on the right one. If you are, ask the person to save this login for this site too, under another name.",
                    json!({"reason_code": "login_unavailable", "reason": "other_destination"}),
                ),
                vec!["This saved login is for another site. Check that you're on the right one. If you are, ask the person to save this login for this site too, under another name."],
            ),
            (
                refusal(
                    "authorization_denied",
                    "This call belongs to no Fonso, so no saved login can be used here. Use the login from the Fonso's own chat.",
                    json!({"reason_code": "login_unavailable", "reason": "no_fonso"}),
                ),
                vec!["This call belongs to no Fonso, so no saved login can be used here. Use the login from the Fonso's own chat."],
            ),
            (
                refusal(
                    "internal_error",
                    "the vault could not be reached; retry later, and report it if it persists",
                    json!({"reason_code": "vault_unavailable"}),
                ),
                vec!["Internal error.", "Reason: vault unavailable."],
            ),
            (
                refusal(
                    "stale_snapshot",
                    "The login wasn't filled completely, and some of it may be on the page. Pictures of it are refused until you open the page again. Do that before you call fill_login again.",
                    json!({"reason_code": "document_changed"}),
                ),
                vec!["Stale snapshot.", "Reason: document changed."],
            ),
            (
                refusal(
                    "authorization_denied",
                    "The person didn't allow this saved login. Call fill_login again only if they change their mind. They can be asked again a minute after their answer.",
                    json!({"reason_code": "login_approval_not_given", "decision": "declined"}),
                ),
                vec!["Reason: login approval not given."],
            ),
            (
                refusal(
                    "consent_unavailable",
                    "The person couldn't be asked to approve this login, so nothing was filled. Repeating the call won't help. Tell the person that Approvals may need an update.",
                    json!({"reason_code": "secret_use_approval_unsupported", "reason": "this version of Approvals can't ask about saved logins"}),
                ),
                vec!["Consent unavailable.", "Reason: this version of Approvals can't ask about saved logins."],
            ),
            (
                screenshot_refused,
                vec![
                    "Authorization denied.",
                    "Take a snapshot to read this page instead; screenshots are refused until you reload or navigate the page itself.",
                    "Reason: a filled password is on this page.",
                ],
            ),
            (
                window_expired,
                vec![
                    "Reload or navigate the page itself before reading it again.",
                    "Reason: a filled password has been on this page for ten minutes.",
                ],
            ),
            (
                came_back,
                vec![
                    "Open the page anew with `navigate`.",
                    "Reason: This page came back from the browser's history with a login that was filled in before, so it can't be read.",
                ],
            ),
        ];
        for (reply, expected) in cases {
            assert_eq!(
                crate::browser::fill::validate_fill_login_result(&reply),
                Ok(()),
                "not a fill reply: {reply}"
            );
            let result = decoded(reply.clone());
            assert_eq!(
                model_view_problems_for_action(&result, "fill_login"),
                Vec::<String>::new(),
                "{reply}"
            );
            let lines = texts(&result).join("\n");
            for line in expected {
                assert!(
                    lines.lines().any(|text| text == line),
                    "{line:?} in {lines}"
                );
            }
            assert_eq!(result["structuredContent"], reply);
        }

        // The flat tool's refusal of fill_login on the person's browser, as
        // the handler sends a flat translation's refusal.
        let user_refused = decoded(json!({
            "outcome": "invalid_request", "context": null, "session": null,
            "detail": {"field": "browser", "reason_code": "own_browser_only"},
        }));
        assert_eq!(
            model_view_problems_for_action(&user_refused, "fill_login"),
            Vec::<String>::new()
        );
        assert_eq!(
            texts(&user_refused),
            ["Invalid request.\nThis action, or the argument named here, works only in the Fonso browser, not in the person's Chrome. Call again with browser own, or leave the argument out.\nField browser: own browser only."]
        );

        // A read of a tab in its window succeeds with the password replaced.
        let redacted = decoded(json!({
            "outcome": "ok",
            "snapshot_id": "snap-1",
            "state_text": format!(
                "login.example · snapshot snap-1\ne2 textbox Password, Value: {}",
                crate::browser::fill::REDACTED_PASSWORD
            ),
        }));
        assert_eq!(
            model_view_problems_for_action(&redacted, "snapshot"),
            Vec::<String>::new()
        );
        assert_eq!(
            texts(&redacted),
            ["login.example · snapshot snap-1\ne2 textbox Password, Value: [filled password]"]
        );
    }
}
