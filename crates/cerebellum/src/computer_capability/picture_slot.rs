//! Per-call notes and picture evidence written by desktop actions.

#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
use std::sync::{Arc, OnceLock};

#[cfg(test)]
use super::PictureTextWorkerTest;
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
use cerebellum_computer::app_state::picture_text::PictureTextRows;
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
use serde_json::Value;
#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
use sha2::{Digest, Sha256};

tokio::task_local! {
    /// Explanations for this call's text, never structured content: why it ran
    /// in background mode, and what stood in the way of a picture.
    pub(crate) static APP_USE_NOTE: RefCell<Option<String>>;
    /// Optional picture rows for this result only, separate from the internal reply.
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    pub(crate) static PICTURE_TEXT: PictureTextSlot;
    #[cfg(test)]
    pub(crate) static PICTURE_TEXT_TEST: PictureTextWorkerTest;
    #[cfg(test)]
    pub(crate) static PICTURE_TEXT_TEST_BASE_PADDING: Cell<Option<usize>>;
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
    pub(crate) mint: RefCell<Option<PictureTextMint>>,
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
pub(crate) struct PictureTextMint {
    pub(crate) image_id: String,
    pub(crate) handle: String,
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
