//! Whether the checked field has the keyboard focus, and whether input reached
//! its document.
//!
//! Text and keys name no element. Chrome gives them to whatever has the focus
//! when they arrive, which can be a field in an embedded page of another site.
//! So both questions are asked in an isolated world, where the page's own
//! scripts can't replace the functions that answer them.

use super::*;
use serde_json::json;

const WORLD: &str = "cerebellum-input-focus";

/// True while the field has the focus. From then on the field's document notes
/// whether trusted keyboard or text input arrives. The page can't see the note,
/// and it can't make an event trusted.
pub(super) const WATCH_FOCUS: &str = "function() { \
    globalThis.cerebellumInput?.stop.abort(); \
    if (!this.ownerDocument.hasFocus() || this.getRootNode().activeElement !== this) return false; \
    const note = globalThis.cerebellumInput = {arrived:false, stop:new AbortController()}; \
    for (const type of ['keydown', 'beforeinput', 'textInput', 'input']) { \
        this.ownerDocument.defaultView.addEventListener(type, event => { if (event.isTrusted) note.arrived = true; }, {capture:true, passive:true, signal:note.stop.signal}); \
    } \
    return true; }";

/// False when the document saw no input and the field has lost the focus. A
/// field that still has the focus counts as reached, because a page may keep
/// events from every later listener.
pub(super) const INPUT_ARRIVED: &str = "function() { \
    const note = globalThis.cerebellumInput; \
    note?.stop.abort(); \
    return note?.arrived === true || (this.ownerDocument.hasFocus() && this.getRootNode().activeElement === this); }";

/// The field as an object of its frame's isolated world, or `None` when Chrome
/// names no such world or object.
pub(super) fn resolve<E>(
    node: &BackendNodeIdentity,
    mut command: impl FnMut(&str, Value) -> Result<Map<String, Value>, E>,
) -> Result<Option<String>, E> {
    let world = command(
        "Page.createIsolatedWorld",
        json!({"frameId":node.frame_id,"worldName":WORLD}),
    )?;
    let Some(context) = world
        .get("executionContextId")
        .and_then(Value::as_u64)
        .filter(|id| *id != 0)
    else {
        return Ok(None);
    };
    let resolved = command(
        "DOM.resolveNode",
        json!({"backendNodeId":node.backend_node_id,"executionContextId":context}),
    )?;
    Ok(resolved
        .get("object")
        .and_then(|object| object["objectId"].as_str())
        .map(str::to_owned))
}

/// Ask right before the input: any other command in between gives the page
/// time to move the focus.
pub(super) fn watch<E>(
    object_id: &str,
    command: impl FnMut(&str, Value) -> Result<Map<String, Value>, E>,
) -> Result<bool, E> {
    ask(object_id, WATCH_FOCUS, command).map(|answer| answer == Some(true))
}

/// Whether the input went to the document that [`watch`] checked. The focus
/// can still move between that check and the input, and nothing in Chrome's
/// protocol ties the two together, so a miss can only be noticed afterwards.
///
/// No answer counts as arrived: input often makes a page load another one, and
/// the embedded frames of the old page are gone with it.
pub(super) fn arrived<E>(
    object_id: &str,
    command: impl FnMut(&str, Value) -> Result<Map<String, Value>, E>,
) -> bool {
    !matches!(ask(object_id, INPUT_ARRIVED, command), Ok(Some(false)))
}

fn ask<E>(
    object_id: &str,
    function: &str,
    mut command: impl FnMut(&str, Value) -> Result<Map<String, Value>, E>,
) -> Result<Option<bool>, E> {
    let reply = command(
        "Runtime.callFunctionOn",
        json!({"objectId":object_id,"functionDeclaration":function,"returnByValue":true}),
    )?;
    Ok(reply
        .get("result")
        .and_then(|result| result["value"].as_bool()))
}
