//! The revision handshake between cerebellum and the Chrome extension.

use serde_json::{json, Value};

use super::{
    edit_text, extension_frame, focus_hold, input, invoke, refusal, screenshot, settle, Context,
};

/// The revision of the cerebellum-to-extension contract this build speaks. It
/// is told to the extension on each connection. The extension stamps its own
/// revision (`EXTENSION_REVISION` in `extension/revision.mjs`) on each Attach
/// acknowledgement and terminal result, or this one if this is lower, because
/// Chrome can update the extension before the person updates cerebellum.
/// `extension/PROTOCOL.md` says how to change the contract; both numbers rise
/// together then, and when an extension fix must reach the person's Chrome. The
/// manifest `version` is not used for this: the person's Chrome can keep
/// running an old copy that reports the same `version`, and replies
/// from such a copy must refuse with a remedy instead of failing to
/// decode.
pub(crate) const EXTENSION_REVISION: u64 = 46;

// An extension newer than this build stamps this build's revision, so that number
// has to meet every minimum below. A revision never switches a check off. A lower
// one gets the operation refused, except for features with a legacy path.
const _: () = {
    let minimums = [
        SETTLE_MIN_REVISION,
        PAINT_INPUT_MIN_REVISION,
        TYPE_CLEAR_MIN_REVISION,
        VERIFIED_CLICK_MIN_REVISION,
        NAVIGATION_GUARD_MIN_REVISION,
        RELEASE_TAB_MIN_REVISION,
        FOCUS_HOLD_MIN_REVISION,
        LEAVE_FRAME_MIN_REVISION,
        FRAME_RECTS_MIN_REVISION,
        PRESENT_MIN_REVISION,
        DOCUMENT_PEERS_MIN_REVISION,
        MINIMUM_EXTENSION_REVISION,
        NATIVE_SELECT_MIN_REVISION,
        BOUND_NATIVE_SELECT_MIN_REVISION,
        PRESS_GUARD_MIN_REVISION,
        LABELLED_NATIVE_SELECT_MIN_REVISION,
        EDIT_TEXT_MIN_REVISION,
    ];
    let mut index = 0;
    while index < minimums.len() {
        assert!(minimums[index] <= EXTENSION_REVISION);
        index += 1;
    }
};

pub(super) const SETTLE_MIN_REVISION: u64 = 11;
pub(super) const PAINT_INPUT_MIN_REVISION: u64 = 11;
pub(super) const TYPE_CLEAR_MIN_REVISION: u64 = 37;
pub(super) const VERIFIED_CLICK_MIN_REVISION: u64 = 13;
pub(crate) const NAVIGATION_GUARD_MIN_REVISION: u64 = 38;
pub(crate) const RELEASE_TAB_MIN_REVISION: u64 = 36;
/// The oldest revision that can keep the debugger attached between the plans of
/// one call. Older copies still click and type as before, one attachment per plan.
pub(crate) const FOCUS_HOLD_MIN_REVISION: u64 = 39;
/// The oldest revision whose `navigate` can leave a page that another extension
/// has a frame in. From older copies such a page is refused as before.
pub(crate) const LEAVE_FRAME_MIN_REVISION: u64 = 43;
pub(super) const FRAME_RECTS_MIN_REVISION: u64 = 18;
pub(super) const PRESENT_MIN_REVISION: u64 = 14;
pub(super) const DOCUMENT_PEERS_MIN_REVISION: u64 = 14;

/// The oldest revision whose replies existing actions still decode.
pub(super) const MINIMUM_EXTENSION_REVISION: u64 = 4;

/// The oldest revision that handles native option selection in an isolated world.
pub(super) const NATIVE_SELECT_MIN_REVISION: u64 = 8;
/// Older extensions still use the original command, which binds only the option.
pub(super) const BOUND_NATIVE_SELECT_MIN_REVISION: u64 = 43;
/// Older extensions still use the verified hit test without an event guard.
pub(crate) const PRESS_GUARD_MIN_REVISION: u64 = 45;
/// Older contracts bind the option but cannot check its words in the same step.
pub(super) const LABELLED_NATIVE_SELECT_MIN_REVISION: u64 = 45;
/// Older extensions still get a key event for each character of a text.
pub(crate) const EDIT_TEXT_MIN_REVISION: u64 = 46;

pub(crate) fn needs_press_guard(command: &Value) -> bool {
    command["commands"].as_array().is_some_and(|commands| {
        commands
            .iter()
            .any(|command| command["params"]["clickTarget"]["approvedBackendNodeId"].is_u64())
    })
}

/// Cerebellum can't tell a copy from the Chrome Web Store from one loaded from a
/// folder, because both have the same ID. So this says what to do for each.
pub(crate) const EXTENSION_OUTDATED_REMEDY: &str = "The Alfonso extension in Chrome is out of date. If it came from the Chrome Web Store, Chrome updates it by itself within a few hours. To have it now, ask the person to open chrome://extensions, turn on Developer mode and press Update. If they loaded it from a folder, ask them to press its reload button there instead. Then call status.";
/// Only an extension from before contracts were named can be newer than this
/// build and say so, or a broken one. Later ones keep to this build's contract.
const EXTENSION_NEWER_REMEDY: &str = "The Alfonso extension in Chrome is newer than Browser and Computer Use. Ask the person to update Browser and Computer Use, or to load the extension copy installed with it and reload that in chrome://extensions. Then call status.";

/// The oldest revision whose reply to `command` can be used, and the one to name
/// in an outdated refusal.
pub(super) fn needed(command: &Value) -> (u64, u64) {
    let has_command = |method: &str| {
        command["commands"]
            .as_array()
            .is_some_and(|commands| commands.iter().any(|command| command["method"] == method))
    };
    // First, because every edit also has a guard and may be part of a focus hold,
    // which need less.
    let minimum = if edit_text::needed(command) {
        EDIT_TEXT_MIN_REVISION
    } else if needs_press_guard(command) {
        PRESS_GUARD_MIN_REVISION
    } else if focus_hold::needed(command) {
        FOCUS_HOLD_MIN_REVISION
    } else if extension_frame::needed(command) {
        LEAVE_FRAME_MIN_REVISION
    } else if command.get("navigation_guard").is_some() {
        NAVIGATION_GUARD_MIN_REVISION
    } else if has_command(screenshot::FRAME_RECTS) {
        FRAME_RECTS_MIN_REVISION
    } else if has_command(settle::METHOD) {
        SETTLE_MIN_REVISION
    } else if has_command(input::NATIVE_SELECT_METHOD) {
        NATIVE_SELECT_MIN_REVISION
    } else {
        return (MINIMUM_EXTENSION_REVISION, EXTENSION_REVISION);
    };
    (minimum, minimum)
}

/// Refuse an extension older than `required`, and return the revision found.
pub(super) async fn require_revision(context: &Context<'_>, required: u64) -> Result<u64, Value> {
    // The operation that follows is bound to this same bridge connection. A
    // reload between this read and the operation cannot substitute an older
    // extension.
    let (status, _) = invoke(
        context.bridge(),
        context.route,
        &context.cancel,
        "status",
        json!({}),
        Some(context.connection),
    )
    .await?;
    // The stamped number, never the installed one: only the stamped one says
    // what the extension will do for this build.
    let found = status["extension_revision"].as_u64();
    found
        .filter(|revision| *revision >= required)
        .ok_or_else(|| extension_revision_mismatch(found, Some(false), required))
}

/// The revision of the extension copy that Chrome runs, taken out of a status
/// reply. An extension newer than this build stamps this build's revision and
/// names its own beside it. That one is only shown; no check may use it.
pub(super) fn take_installed(status: &mut Value) -> Option<u64> {
    let fields = status.as_object_mut()?;
    let installed = fields.remove("installed_revision");
    let stamped = fields.remove("extension_revision")?.as_u64()?;
    Some(
        installed
            .and_then(|installed| installed.as_u64())
            .map_or(stamped, |installed| installed.max(stamped)),
    )
}

/// The refusal for a reply whose extension revision cannot serve the
/// operation, naming the revision `required` for it. A missing revision means
/// an extension older than the handshake itself, so it counts as outdated.
/// Every reply from such an extension is untrusted for decoding, so nothing of
/// it is relayed except whether input was dispatched.
pub(super) fn extension_revision_mismatch(
    found: Option<u64>,
    input_dispatched: Option<bool>,
    required: u64,
) -> Value {
    let newer = found.is_some_and(|revision| revision > EXTENSION_REVISION);
    let mut reply = refusal(if newer {
        "extension_newer"
    } else {
        "extension_outdated"
    });
    reply["remedy"] = json!(if newer {
        EXTENSION_NEWER_REMEDY
    } else {
        EXTENSION_OUTDATED_REMEDY
    });
    reply["detail"] = json!({"extension_revision":found, "required_revision":required});
    reply["input_dispatched"] = json!(input_dispatched);
    reply
}
