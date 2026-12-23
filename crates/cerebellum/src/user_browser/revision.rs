//! The revision handshake between cerebellum and the Chrome extension.

use serde_json::{json, Value};

use super::{invoke, refusal, Context};

/// The revision of the cerebellum-to-extension contract this build speaks.
/// The extension stamps its own revision (`EXTENSION_REVISION` in
/// `extension/revision.mjs`) on each Attach acknowledgement and terminal result, and
/// both numbers must change together whenever a plan, reply or refusal shape
/// changes, or when an extension fix must reach the person's Chrome. The
/// manifest `version` is not used for this: the person's Chrome can keep
/// running an old unpacked copy that reports the same `version`, and replies
/// from such a copy must refuse with a reload remedy instead of failing to
/// decode.
pub(crate) const EXTENSION_REVISION: u64 = 39;

pub(super) const SETTLE_MIN_REVISION: u64 = 11;
pub(super) const PAINT_INPUT_MIN_REVISION: u64 = 11;
pub(super) const TYPE_CLEAR_MIN_REVISION: u64 = 37;
pub(super) const VERIFIED_CLICK_MIN_REVISION: u64 = 13;
pub(crate) const NAVIGATION_GUARD_MIN_REVISION: u64 = 38;
pub(crate) const RELEASE_TAB_MIN_REVISION: u64 = 36;
/// The oldest revision that can keep the debugger attached between the plans of
/// one call. Older copies still click and type as before, one attachment per plan.
pub(crate) const FOCUS_HOLD_MIN_REVISION: u64 = 39;
pub(super) const FRAME_RECTS_MIN_REVISION: u64 = 18;
pub(super) const PRESENT_MIN_REVISION: u64 = 14;
pub(super) const DOCUMENT_PEERS_MIN_REVISION: u64 = 14;

/// The oldest revision whose replies existing actions still decode.
pub(super) const MINIMUM_EXTENSION_REVISION: u64 = 4;

/// The oldest revision that handles native option selection in an isolated world.
pub(super) const NATIVE_SELECT_MIN_REVISION: u64 = 8;

const EXTENSION_OUTDATED_REMEDY: &str = "The Alfonso extension in Chrome is out of date. Ask the person to reload it in chrome://extensions, then call status.";
const EXTENSION_NEWER_REMEDY: &str = "The Alfonso extension in Chrome is newer than Browser and Computer Use. Ask the person to update Browser and Computer Use, or to load the extension copy installed with it and reload that in chrome://extensions. Then call status.";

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
    let found = status["extension_revision"].as_u64();
    found
        .filter(|revision| *revision >= required)
        .ok_or_else(|| extension_revision_mismatch(found, Some(false), required))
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
