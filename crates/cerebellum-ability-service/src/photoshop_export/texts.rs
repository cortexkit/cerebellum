//! Every sentence a caller reads about the two Photoshop commands. The wording
//! is provisional: the product owner still has to approve it.
//!
//! None of it comes from Photoshop, and none of it names a document or a path.

#![cfg_attr(
    not(any(
        target_os = "macos",
        all(
            unix,
            photoshop_export_reviewed,
            any(test, ability_fixtures, app_commands_test_support)
        )
    )),
    allow(dead_code, reason = "a build without the two commands needs no texts")
)]

use cerebellum_ability::app_command::AppCommand;

/// The export was lost after it had committed.
pub(super) const MAY_BE_SAVED: &str =
    "The picture may be in Pictures › Alfonso. Look there before exporting again.";

/// Added to the reply of an export after which Photoshop couldn't bring the
/// person's document back to the front.
pub(super) const OTHER_DOCUMENT_IN_FRONT: &str =
    "Photoshop shows another document than before. Tell the person.";

pub(super) fn document_kind(detail: &str) -> String {
    format!("Only RGB documents with 8 or 16 bits per channel can be exported for now. {detail}")
}

pub(super) const UNKNOWN_DOCUMENT_KIND: &str = "This one is of a kind this version doesn't know.";

pub(super) fn temporary_disk(before_changes: bool) -> &'static str {
    if before_changes {
        "There isn't enough free space to export a picture. Nothing was changed in Photoshop."
    } else {
        "There isn't enough free space to export a picture."
    }
}

pub(super) const EXPORT_TIMED_OUT: &str = "Photoshop didn't finish in time. No picture was saved. It may be showing a window that somebody has to close.";

/// The sentence for a refused `command`. There is none for a code that every
/// ability can answer with, such as `cancelled` or `withdrawn`.
pub(super) fn refusal(command: AppCommand, code: &str) -> Option<&'static str> {
    let documents = command == AppCommand::PhotoshopDocuments;
    Some(match code {
        "photoshop_not_running" => "Photoshop isn't open. Open it and the document first.",
        "photoshop_several_copies" => {
            "Two copies of Photoshop are open. Ask the person to close one."
        }
        "photoshop_identity_refused" => {
            "The open Photoshop couldn't be verified as Adobe's, so it wasn't asked. Tell the person."
        }
        "photoshop_restarted" => "Photoshop was closed or restarted. List the documents again.",
        "document_not_open" => "That document isn't open anymore. List the documents again.",
        "photoshop_in_use" => "The person is working in another document in Photoshop. Try again when Photoshop isn't in front, or ask them to bring this document to the front.",
        "document_not_in_front" => "Another document came to the front in Photoshop during the export. No picture was saved. Try again when the person isn't using Photoshop.",
        "photoshop_window_closed" => "Photoshop stopped the export; a window of it may have been closed. No picture was saved. Look at Photoshop, then try again once.",
        "photoshop_busy" => {
            "Photoshop is busy. It may be showing a dialog. Look at it, then try again."
        }
        "export_waiting" => "Another export is still running. Try again later.",
        "expired" if documents => "Photoshop didn't finish in time. Try again once, then tell the person.",
        "expired" => "Photoshop didn't finish in time. No picture was saved. Try again once, then tell the person.",
        "export_several_files" => {
            "This document exports as several files. Use Photoshop's own export instead."
        }
        "export_too_large" => "The picture is larger than 200 MiB. No picture was saved. Try JPEG, or tell the person.",
        "export_invalid" => "Photoshop didn't produce a usable picture. No picture was saved. Try again once, then tell the person.",
        "photoshop_failed" if documents => "Photoshop couldn't list its open documents. Look at Photoshop for a message, then try again.",
        "photoshop_failed" => "Photoshop couldn't export this document. No picture was saved. Try again once, then tell the person.",
        "export_names_taken" => {
            "Pictures › Alfonso already has too many pictures with this name. Choose another name."
        }
        "picture_not_saved" => "The picture couldn't be saved to Pictures › Alfonso. Ask the person to check that folder and the free space.",
        "automation_permission_required" => "Alfonso needs permission to control Photoshop. If macOS asks, choose Allow. Otherwise, check System Settings → Privacy & Security → Automation. If Photoshop is listed under Browser and Computer Use or ck-cerebellum, turn it on.",
        _ => return None,
    })
}
