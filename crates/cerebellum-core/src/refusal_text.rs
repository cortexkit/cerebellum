//! What an agent is told when a browser or desktop call is refused and the
//! reply carries no `remedy` of its own.
//!
//! The reader is a language model that knows none of our code. Each text says
//! first what happened, then what to do, with the action names the tools use.
//! A text claims only what its code proves, and never invites a repeat of an
//! action that may have run: an uncertain outcome gets `UNKNOWN_EFFECT`
//! whatever its reason. Where nothing the agent can do helps, the text says to
//! stop and tell the person. Without that, agents repeat the same call.
//!
//! `tests/it/refusal_texts.rs` collects the codes from the sources and fails when
//! one of them has neither its own remedy nor a text here.

use serde_json::{Map, Value};

/// The action may have run, so no reason may turn into advice to repeat it.
#[doc(hidden)]
pub const UNKNOWN_EFFECT: &str = "It isn't known whether the action ran. Don't repeat it yet. First look at the result: take a snapshot of the page, or call read_state for a desktop app.";

#[doc(hidden)]
pub const NOT_SENT_IN_TIME: &str = "The time limit passed before anything was sent, so nothing was done. You can call it once more. If it runs out of time again, tell the person.";

const RELOAD_EXTENSION: &str = "This tool and the Alfonso extension in Chrome didn't understand each other. Repeating the call won't help. Ask the person to reload the Alfonso extension in chrome://extensions, then call status.";

const UNVERIFIED_CONNECTOR: &str = "The program that connects Chrome to this tool couldn't be verified, so its connection was refused. Repeating the call won't help. Tell the person, so they can check how the Alfonso extension was installed.";

#[doc(hidden)]
pub const NOT_CLAIMED: &str = "You have no claim on this tab. A claim reserves a tab for you, so that no other agent uses it at the same time, and every page action needs one. Call status, then claim_tab with the handle of a listed tab. If this tab isn't listed, ask the person to hand it over, or open its page again with open_tab.";

const OTHER_AGENTS_TAB: &str = "Another agent is using this tab, so you can't use it. Don't keep trying. Pick another tab from status, or open the page in a new tab with open_tab.";

const FRAME_REPLACED: &str = "The embedded frame that holds this element was reloaded, replaced or removed after your last read. Take a new snapshot and use a ref from it.";

const PAGE_USED: &str = "The page changed, or the person used it, after your last read. Take a new snapshot and act on what it shows now.";

const PERMISSIONS_NOT_STORED: &str = "The list of the person's permissions can't be read or written now, so this call wasn't allowed. Repeating it won't help. Tell the person that Browser and Computer Use can't store permissions.";

const NO_PERMISSION_HOLDER: &str = "This session can't hold permissions from the person, so it can't ask for one. Don't repeat the call. Pass this step back to the agent that started you, or tell the person.";

const EXTENSION_BUSY: &str = "The Alfonso extension in Chrome is still busy with another call. Wait a few seconds, then call again.";

const EXTENSION_SLOW: &str = "The Alfonso extension in Chrome didn't answer in time. Call status to see whether it's still connected, then take a snapshot. If this happens again, ask the person to reload the extension in chrome://extensions.";

const MESSAGE_TOO_LARGE: &str = "This call was too large to send to Chrome. Split it into smaller calls, for example a long text into parts.";

const BROWSER_NOT_VERIFIED: &str = "Google Chrome on this computer couldn't be verified, so it wasn't started. Repeating the call won't help. Tell the person to check the Chrome installation.";
pub const TARGET_MOVED: &str = "The press was stopped before any button, link or field got it: the page changed at the last moment, and something else was in that place. Read the page and click again.";
pub const WINDOW_CLOSED: &str = "The window of the Fonso's browser was closed. Call navigate with the page's address: it opens a new one. Most sign-ins in this browser are kept.";

pub const CLOSED_DURING_NAVIGATION: &str = "The window of the Fonso's browser was closed while this page was loading. The site may have got the request already. If opening this address changes something there, look at another page of the site first. Otherwise call navigate again: it opens a new window.";

const PROFILE_UNAVAILABLE: &str = "The browser's own profile folder can't be used now, so the browser wasn't started. Repeating the call won't help. Tell the person.";

const SESSION_ENDED: &str =
    "That browser session has ended. Call launch for a new one, then navigate to the page again.";

const MODULE_FAULT: &str = "This tool hit an internal error, so it isn't certain what was done. Look at the page or the app first. If the same call fails again, stop and tell the person, with the code below.";

const RESTART_RUNNING: &str = "This tool is restarting, so the call was stopped. Wait a few seconds, then call status before you go on.";

const SCREEN_CHANGED: &str = "The page or the view changed after the image you used was taken. Take a new screenshot and choose the point again.";

const FIELD_NOT_READY: &str = "The field didn't get or keep the keyboard focus, so the text wasn't confirmed. Take a snapshot to see what the field holds before you type again.";

/// Said in a text read too, which leaves such a page out instead of refusing.
pub const EMBEDDED_LOCAL_PAGE: &str = "This page shows content from the person's own network, so it needs their approval for this site.";

/// The extension knows no tab under this handle, which says nothing about the
/// tab itself: a tab gets a new handle, or none, when its claim ends. `status`
/// lists only handed-over tabs, so a tab the agent opened needs another way back.
pub const UNKNOWN_TAB_REMEDY: &str = "This handle is no longer valid, but the tab may still be open. Call status: use claim_tab with the handle of a listed tab. A tab you opened with open_tab isn't listed once your claim on it has ended. Open its page again with open_tab, or ask the person to hand the tab over to you.";
pub const NOT_CONNECTED_REMEDY: &str = "The Alfonso extension in Chrome isn't connected, so the person's tabs can't be reached. Ask the person to check that Chrome is open and that the Alfonso extension is turned on in chrome://extensions. Then call status.";
pub const CDP_ERROR_REMEDY: &str = "Take a fresh snapshot, then try again. If Chrome rejects it again, don't keep repeating it: try another way, or tell the person.";
/// Store and folder installs have the same extension ID, so name both ways to update.
pub const EXTENSION_OUTDATED_REMEDY: &str = "The Alfonso extension in Chrome is out of date. If it came from the Chrome Web Store, Chrome updates it by itself within a few hours. To have it now, ask the person to open chrome://extensions, turn on Developer mode and press Update. If they loaded it from a folder, ask them to press its reload button there instead. Then call status.";
pub const CLASSIFICATION_CHANGED_REMEDY: &str = "The form or target changed since the last read. Take a new snapshot and use its snapshot_id and refs.";

/// Reason and outcome codes with the text for each. Keep one code once, in the
/// group it belongs to.
#[rustfmt::skip]
#[doc(hidden)]
pub const TEXTS: &[(&str, &str)] = &[
    // Tabs in the person's Chrome.
    ("tab_not_claimed", NOT_CLAIMED),
    ("tab_not_claimed_by_route", NOT_CLAIMED),
    ("tab_already_claimed", OTHER_AGENTS_TAB),
    ("tab_claimed_by_other_route", OTHER_AGENTS_TAB),
    ("unknown_tab", UNKNOWN_TAB_REMEDY),
    ("tab_not_handed", "The person hasn't handed this tab over. claim_tab and release_tab work only on tabs the person handed to you, not on tabs an agent opened. Call status to see the tabs you can claim, or ask the person to hand one over."),
    ("tab_not_in_agent_group", "This tab isn't shared with you any more: it was closed or it left the Fonso group in Chrome. Call status to see which tabs you can use. To get this one back, ask the person to move it into the Fonso group or hand it over with the toolbar button."),
    ("tab_release_refused", "Chrome didn't take the tab out of the Fonso group, so you still have it. Call status to check. If it stays, ask the person to move the tab out of the group."),
    ("tab_release_unconfirmed", "It isn't known whether the tab went back to the person. Call status to see which tabs you still have. Don't repeat release_tab before that."),
    ("present_failed", "Chrome didn't bring the tab to the front. Call status to check that the tab is still there, then call present once more. If that fails too, ask the person to open the tab."),
    ("human_in_control", "The person is using this tab after you called present. Wait until they are done, then call resume before you act on the tab."),

    // The connection to the extension.
    ("not_connected", NOT_CONNECTED_REMEDY),
    ("connection_lost", "The connection to the Alfonso extension in Chrome was lost, so the call was stopped. Call status. Once it says connected, claim your tab again with claim_tab and take a snapshot."),
    ("connection_busy", EXTENSION_BUSY),
    ("action_busy", EXTENSION_BUSY),
    ("cdp_error", CDP_ERROR_REMEDY),
    ("debugger_busy", "Chrome refused to connect to this tab. Another program may be debugging it. Take a snapshot to try once more. If it's refused again, tell the person."),
    ("queue_deadline", "Earlier calls in the person's Chrome took too long, so this one never started. Wait a few seconds, then call again."),
    ("attach_deadline", "Chrome didn't connect to this tab in time, so nothing was done. Take a snapshot to try once more. If that fails too, tell the person."),
    ("dispatch_deadline", EXTENSION_SLOW),
    ("reply_deadline", "The page didn't finish this step in time. Take a snapshot to see what it shows now. If that times out too, tell the person that the page doesn't respond."),
    ("chunk_deadline", "The reply was too slow to arrive in full. Take a smaller snapshot with text_filter, role_filter or zoom."),
    ("cancel_deadline", EXTENSION_SLOW),
    ("hello_deadline", EXTENSION_SLOW),
    ("message_too_large", MESSAGE_TOO_LARGE),
    ("command_too_large", MESSAGE_TOO_LARGE),
    ("reply_too_large", "The page's reply was too large to send. Take a smaller snapshot with text_filter, role_filter or zoom, or a screenshot with a smaller region."),
    ("protocol_error", RELOAD_EXTENSION),
    ("protocol_mismatch", RELOAD_EXTENSION),
    ("invalid_plan", RELOAD_EXTENSION),
    ("invalid_command", RELOAD_EXTENSION),
    ("invalid_result_reference", RELOAD_EXTENSION),
    ("unsupported_cdp_method", RELOAD_EXTENSION),
    ("invalid_route", RELOAD_EXTENSION),
    ("invalid_message", RELOAD_EXTENSION),
    ("invalid_frame", RELOAD_EXTENSION),
    ("invalid_handshake", RELOAD_EXTENSION),
    ("invalid_contract", RELOAD_EXTENSION),
    ("extension_outdated", EXTENSION_OUTDATED_REMEDY),
    ("extension_newer", "The Alfonso extension in Chrome is newer than this tool. Ask the person to update Browser and Computer Use, then call status."),
    ("extension_error", "The Alfonso extension in Chrome hit an unexpected error. Take a snapshot to see what the tab shows. If this happens again, ask the person to reload the extension in chrome://extensions."),
    ("extension_refused", "The Alfonso extension in Chrome refused the call without a reason we know. Take a snapshot. If this happens again, ask the person to reload the extension in chrome://extensions."),
    ("bridge_refused", "The connection to the Alfonso extension in Chrome refused the call without a reason we know. Call status. If this happens again, ask the person to reload the extension in chrome://extensions."),
    ("unsigned_peer", UNVERIFIED_CONNECTOR),
    ("wrong_user", UNVERIFIED_CONNECTOR),
    ("parent_attestation_invalid", UNVERIFIED_CONNECTOR),
    ("extension_origin_mismatch", UNVERIFIED_CONNECTOR),

    // Reading a page, and what a read still allows afterwards.
    ("fresh_read_required", "You can only act on a page as you last read it. This one changed, was used by the person, or wasn't read yet. Take a snapshot, then act on it."),
    ("state_changed_by_person", PAGE_USED),
    ("interaction_epoch_changed", PAGE_USED),
    ("target_moved", TARGET_MOVED),
    ("target_changed", "Nothing was pressed: the target no longer says what it did when you read the page. Read the page and choose again."),
    ("interaction_continuity_lost", "It couldn't be confirmed that the person left the page alone since your last read, so nothing more was sent. Take a new snapshot before you act."),
    ("observer_unavailable", "It couldn't be confirmed that the person left the page or the app alone since your last read, so nothing more was sent. Read it again before you act. If this keeps happening, tell the person."),
    ("snapshot_scope_mismatch", "The snapshot this call refers to isn't available for this tab: it's too old, or it belongs to another tab or session. Take a new snapshot of this tab and use its snapshot_id and refs."),
    ("ref_scope_mismatch", "This ref isn't part of the snapshot this call refers to. Take a new snapshot of this tab and use a ref it lists."),
    ("snapshot_kind_mismatch", "This needs the snapshot_id of a screenshot, but the one you gave belongs to a text snapshot. Take a screenshot and use its snapshot_id."),
    ("stale_snapshot", "The page changed after this snapshot was taken. Take a new snapshot and use its snapshot_id and refs."),
    ("document_epoch_changed", "The page loaded again after this snapshot was taken. Take a new snapshot and use its snapshot_id and refs."),
    ("resolved_node_changed", "The element behind this ref was replaced after the snapshot was taken. Take a new snapshot and use its refs."),
    ("ref_not_found", "This ref isn't on the page any more. Take a new snapshot without zoom and use a ref it lists."),
    ("snapshot_not_ready", "Chrome didn't give a complete picture of the page, for example because it's still loading. Take the snapshot again after a moment. If it fails again, tell the person."),
    ("document_not_ready", "The tab has no page to read yet, for example because it's still loading. Take a snapshot after a moment. If it fails again, navigate to the page."),
    ("result_schema_violation", "The reply didn't have the expected form, so its content was held back. Take a snapshot to see the page. If this happens again, tell the person."),
    ("image_too_large", "The screenshot is too large to send. Raise max_bytes, ask for a smaller region, or take a text snapshot."),
    ("screenshot_not_ready", "Chrome couldn't confirm the screenshot, for example because the page was moving. Take a text snapshot instead."),

    // Embedded frames.
    ("frame_changed", FRAME_REPLACED),
    ("frame_stale", FRAME_REPLACED),
    ("frame_ambiguous", "This page has several embedded frames that can't be told apart, so this one wasn't used. Take a new snapshot once. If it's refused again, ask the person to do this step."),
    ("frame_tree_changed", "The page's embedded frames kept changing while it was read. Wait a moment, then take a new snapshot."),
    ("frame_limit", "This page has more embedded frames than this tool can handle. Repeating the call won't help. Open the part you need as its own page with navigate, or ask the person to do this step."),
    ("frame_geometry_unavailable", "The position of an embedded frame couldn't be measured, for example because the page was moving. Take a new snapshot and use a ref from it. If it's refused again, ask the person to do this step."),
    ("frame_not_authorized", "The point is in an embedded frame that wasn't part of the page as it was read. Take a snapshot. If the frame's element is listed there, use its ref with click."),

    // Acting on an element.
    ("classification_changed", CLASSIFICATION_CHANGED_REMEDY),
    ("classification_unavailable", "It couldn't be checked what this element does, so it wasn't used. Take a new snapshot once the page has loaded, and use a ref from it. If it's refused again, ask the person to do this step."),
    ("target_not_interactive", "This element can't take that action. It may be disabled, or the wrong kind of element. Take a snapshot and choose an enabled button, link or field."),
    ("no_geometry", "This element has no visible place on the page. It may be hidden or inside something that's closed. Take a snapshot, open what contains it, then use its ref from a new snapshot."),
    ("element_intercepted", "Something else on the page lies over the element, for example a dialog, a banner or a menu. Take a snapshot to see what it is. Close it with its own button or with press_key and key escape, or use scroll to move the element clear of it. Then use the element's ref from a new snapshot."),
    ("point_outside_viewport", "The point is outside the visible part of the page. Use scroll to bring the element into view, then take a new snapshot or screenshot and act on that."),
    ("point_outside_frame", "The click position is outside the visible part of the embedded frame. Use scroll with the element's ref to bring it into view, then take a new snapshot."),
    ("viewport_changed", SCREEN_CHANGED),
    ("viewport_transform_changed", SCREEN_CHANGED),
    ("viewport_not_ready", "The visible part of the page couldn't be measured, for example because the tab hasn't drawn it yet. Take a snapshot, then act on it. If it's refused again, call present to bring the tab to the front, or ask the person to do that."),
    ("invalid_coordinates", "This point couldn't be matched to a place on the page. Take a new screenshot and choose a point inside it."),
    ("type_focus_not_ready", FIELD_NOT_READY),
    ("type_not_ready", FIELD_NOT_READY),
    ("type_field_limit", "The requested text was not sent. The result would exceed the field's length limit. Use shorter text."),
    ("type_field_not_writable", "The requested text was not sent. The field is disabled or read-only."),
    ("type_clear_not_ready", "It couldn't be confirmed that the field was cleared, so the text wasn't typed. Take a snapshot to see what the field holds. Ask the person to clear it, then type without clear_first."),
    ("runtime_exception", "The page raised an error while the element was being changed. Take a snapshot to see what changed before you do anything else."),
    ("input_release_unconfirmed", "It couldn't be confirmed that the mouse button or key was let go. The action may have run, so don't repeat it. Take a snapshot to see the page. If the page behaves strangely, tell the person."),

    // Navigation.
    ("navigation_failed", "Chrome couldn't open the page. Check the address, then take a snapshot to see what the tab shows. If the address is right, the site may be down: tell the person."),
    ("navigation_read_deadline", "The navigation started, but the new page didn't appear in time. Take a snapshot to see what the tab shows before you navigate again."),
    ("navigation_blocked", "Chrome stopped a navigation to a site that isn't approved. Take a snapshot to see what the tab shows. Don't repeat an action that was already sent."),
    ("granted_navigation_blocked", "Chrome stopped a navigation although the site is approved. Ask the person to open the page in Chrome and hand the tab over, then take a snapshot."),
    ("navigation_guard_busy", "The rules that keep the previous action on approved sites are still active. Wait a few seconds, then take a snapshot before you act again."),
    ("landing_site_not_authorized", "The tab shows a site the person hasn't approved, so it wasn't read. Call open_grant with that site, then take a snapshot."),
    ("invalid_navigation", "Only http and https addresses can be opened here. Call again with a full address such as https://example.com."),
    ("ungrantable_origin", "This page isn't on an http or https site, so the person can't approve it. Navigate to a web page, or ask the person to do this step."),

    // Permission from the person.
    ("no_grant", "The person hasn't approved this action on this site. Call open_grant for the site, then call again."),
    ("embedded_local_page", "This page shows content from the person's own network, so it needs their approval for this site. Call open_grant for the site, then call again."),
    ("authorization_denied", "The person's permissions don't cover this call. Don't repeat it unchanged. For a web page, call open_grant for its site. Otherwise tell the person what you need."),
    ("consent_declined", "The person said no. Don't ask again and don't look for a way around it. Tell them what you wanted to do, and go on only if they change their mind."),
    ("consent_unavailable", "The person couldn't be asked, or didn't answer, so nothing was done. Tell them what you need. Call again only when they're available."),
    ("unrecognized_answer", "The person's answer couldn't be read, so it doesn't count as a yes. Call again to ask once more. If it happens again, tell the person."),
    ("answer_lost", "The person's answer was lost, so nothing was done. Call again to ask once more."),
    ("grant_not_recorded", "The person's answer couldn't be saved, so nothing was done. Call again to ask once more. If it happens again, tell the person."),
    ("grant_revoked", "The permission for this ended while the call was running, so it was stopped. Tell the person. Call open_grant to ask again only if they still want this."),
    ("grant_storage_unavailable", PERMISSIONS_NOT_STORED),
    ("grant_store_unavailable", PERMISSIONS_NOT_STORED),
    ("grant_store_unreadable", PERMISSIONS_NOT_STORED),
    ("grant_store_write_failed", PERMISSIONS_NOT_STORED),
    ("grant_not_found", "There is no such permission to end. It may have ended already, so there is nothing more to do."),
    ("no_grant_holder", NO_PERMISSION_HOLDER),
    ("agent_not_attested", NO_PERMISSION_HOLDER),
    ("unattended_flow", "This runs without a person, so nobody can be asked. The permission has to exist beforehand. Stop here and report which permission is missing."),
    ("severity_ungrantable", "This action goes beyond what the person can approve for you. Don't try it another way. Ask the person to do it themselves."),

    // Requests that name a wrong or missing argument.
    ("invalid_request", "The call has a wrong or missing argument, so nothing was done. Correct it, then call again."),
    ("missing_field", "The argument named here is required but missing, so nothing was done. Add it, then call again."),
    ("empty_value", "The argument named here is empty, so nothing was done. Give it a value, then call again."),
    ("wrong_type", "The argument named here has the wrong type, so nothing was done. Check its type in the tool description, then call again."),
    ("out_of_range", "The argument named here is outside its allowed range, so nothing was done. Check the range in the tool description, then call again."),
    ("exceeds_maximum", "The argument named here is above its maximum, so nothing was done. Use a smaller value, then call again."),
    ("wrong_type_or_range", "The argument named here has the wrong type or is outside its allowed range, so nothing was done. Check it in the tool description, then call again."),
    ("unknown_field", "This action doesn't take the argument named here, so nothing was done. Leave it out, then call again."),
    ("unknown_value", "The argument named here has a value this action doesn't know, so nothing was done. Use a value from the tool description."),
    ("unsupported_value", "This action doesn't accept that value for the argument named here, so nothing was done. Use a value from the tool description, or leave the argument out if it's optional."),
    ("unsupported_mode", "The argument named here can't be used in this mode, so nothing was done. Leave it out, or use the default mode."),
    ("mutually_exclusive", "Two arguments that can't be used together were given, so nothing was done. Keep one of them, then call again."),
    ("noncanonical_origin", "A site must be written as an http or https address without a path, such as https://example.com. Correct it, then call again."),
    ("dimension_mismatch", "The image size you gave doesn't match the screenshot. Copy image_width_px and image_height_px from the screenshot's reply, then call again."),
    ("out_of_bounds", "The point is outside the image, so nothing was done. Choose a point inside the image you were given."),
    ("unusable_element_name", "This element name can't be used to find an element, so nothing was done. Call read_state and use an identifier, or a role and title, that it shows."),
    ("own_browser_only", "This action, or the argument named here, works only in the Fonso browser, not in the person's Chrome. Call again with browser own, or leave the argument out."),
    ("invalid_point", "A point needs whole numbers x and y inside the image, so nothing was done. Correct it, then call again."),
    ("scheme_not_allowed", "Only http and https addresses can be opened. Call again with a full address such as https://example.com."),
    ("severity_below_floor", "The severity you gave is too low for this action. Call again with a higher severity tier. The person's permission must cover it."),

    // Calls that were stopped, or that never started.
    ("cancelled", "The call was stopped before it finished. If you still need it, read the page or the app first to see what it shows now."),
    ("cancel_requested", "The call was stopped before it finished, because your session asked for that. Read the page or the app before you act again."),
    ("not_started", "This call was stopped before it started, so nothing was done. Call it again only if you still need it."),
    ("launch_cancelled", "Starting the browser was stopped, so no browser is running for this call. Call launch again only if you still need it."),
    ("route_closed", "The connection between your session and this tool closed during the call. Call status or read the app again before you act: earlier tab claims may have ended."),
    ("route_goodbye", "The connection between your session and this tool closed during the call. Call status, claim your tab again with claim_tab, then take a snapshot."),
    ("module_draining", RESTART_RUNNING),
    ("request_not_interruptible", "This call couldn't be tracked, so it wasn't started. Call it once more. If it's refused again, tell the person."),
    ("blocking_capacity_exhausted", "Too many earlier calls are still running, so this one wasn't started. Wait a few seconds, then call again."),
    ("action_deadline_exceeded", UNKNOWN_EFFECT),
    ("outcome_unknown", "The call ended before its result arrived. The action may have run, so don't repeat it yet. First look at the result: take a snapshot of the page, or call read_state for a desktop app."),
    ("dispatch_outcome_unknown", UNKNOWN_EFFECT),
    ("delivery_unconfirmed", "The input was sent, but it couldn't be confirmed that the app took it. Call read_state to see the result before you send it again."),

    // The Fonso browser.
    ("browser_launch_pending", "The Fonso browser is still starting. Call status until it says ready, then call again."),
    ("window_closed", WINDOW_CLOSED),
    ("no_session", "No Fonso browser is open. Call navigate with the page's address: it starts the browser."),
    ("browser_session_not_found", "There is no browser session with this id. It may have ended already. Call status to see the current one."),
    ("browser_session_exists", "A Fonso browser is already open for this conversation. Use the browser_session_id below instead of starting another one."),
    ("executable_missing", "Google Chrome wasn't found on this computer, so the browser wasn't started. Repeating the call won't help. Tell the person."),
    ("browser_launch_unsupported", "The Fonso browser can't run on this computer. Repeating the call won't help. Use the person's Chrome with browser user, or tell the person."),
    ("identity_unverifiable", BROWSER_NOT_VERIFIED),
    ("executable_identity_mismatch", BROWSER_NOT_VERIFIED),
    ("executable_probe_failed", BROWSER_NOT_VERIFIED),
    ("final_image_mismatch_undisclosed", BROWSER_NOT_VERIFIED),
    ("configured_digest_invalid", BROWSER_NOT_VERIFIED),
    ("no_profile", "This session has no browser profile of its own, so it can't start the Fonso browser. Repeating the call won't help. Pass this step back to the agent that started you, or tell the person."),
    ("profile_storage_unavailable", PROFILE_UNAVAILABLE),
    ("custody_locks_unavailable", PROFILE_UNAVAILABLE),
    ("profile_startup_indeterminate", "The browser didn't get ready, and it isn't known why. Its profile may be open in another Chrome window. Call status. If no browser is running, call launch once more. If that fails too, tell the person."),
    ("child_exit", "Its profile may be open in another Chrome window. Call status. If no browser is running, call launch once more. If that fails too, tell the person."),
    ("durable_state_at_risk", "The browser session ended, but it couldn't be confirmed that its logins and settings were saved. Tell the person. A new session may ask them to sign in again."),
    ("profile_grant_required", "This session may not use the Fonso browser's saved profile, so the browser wasn't started. Repeating the call won't help. Pass this step back to the agent that started you, or tell the person."),
    ("profile_registry_untrusted_root", PROFILE_UNAVAILABLE),
    ("resource_busy", "The browser's profile is in use by another session, so the browser wasn't started. Wait a few seconds, then call launch again. If it stays busy, tell the person."),
    ("cleanup_failure", "The browser session ended, but not everything was cleaned up. Call status. If a new launch is refused, tell the person."),
    ("browser_crashed", "The browser crashed. Call launch to start a new one, then navigate to the page again. If it crashes again on the same page, tell the person."),
    ("connector_failure", SESSION_ENDED),
    ("idle_expired", "The browser session ended because it wasn't used for a while. Call launch for a new one, then navigate to the page again."),
    ("route_unbound", SESSION_ENDED),
    ("scope_revoked", SESSION_ENDED),
    ("module_shutdown", SESSION_ENDED),
    ("startup_indeterminate", SESSION_ENDED),
    ("browser_launch_recovery_failed", "The previous browser couldn't be cleaned up, so no new one was started. Repeating the call won't help. Tell the person to restart Browser and Computer Use with `ck module restart cerebellum`."),

    // Desktop apps.
    ("launch_failed", "The app wasn't started. Call list_apps to see whether it's running. If it isn't, ask the person to open it."),
    ("backend_unavailable", "The desktop service this needs can't be used now, so nothing was done. Call list_apps to see whether it's running. If it isn't, ask the person to open the app."),
    ("launch_scope_unavailable", "The app couldn't be started safely in this desktop session. Call list_apps to see whether it's running. If it isn't, ask the person to open it."),
    ("stale_reference", "The app was replaced or restarted during the call. Call list_apps, then try once more."),
    ("route_not_reviewed", "This tool can't act on this desktop yet. Repeating the call won't help. Ask the person to do this step."),
    ("wayland_seat_input_unverifiable", "On this desktop it can't be confirmed that the person isn't using the mouse or keyboard, so nothing was sent. Repeating the call won't help. Ask the person to do this step."),
    ("accessibility_tree_unavailable", "The content of apps can't be read on this desktop now. Wait a moment, then call read_state once more. If that fails too, tell the person."),
    ("focus_unreadable", "It couldn't be checked which field has the keyboard focus, so nothing was sent. Call read_state, then try again with its new ids."),
    ("indeterminate", "Call read_state to see what the app shows before you act on it."),
    ("dispatch_stopped", "The action was stopped before it finished. Call read_state to see what the app shows before you try again."),
    ("audit_unavailable", "The action couldn't be recorded, so it was stopped. Call read_state to see what the app shows. If this happens again, tell the person."),

    // Mail to one address.
    ("mail_address_off", "The person turned Mail to one address off for this Fonso, so nothing was checked. Stop here."),
    ("mail_not_found", "This message is no longer there, or it isn't for the address the person chose. List the messages again and use an id from that list."),

    // Faults of this tool.
    ("call_record_unavailable", MODULE_FAULT),
    ("internal_error", MODULE_FAULT),
    ("internal_failure", MODULE_FAULT),
];

/// Why the extension stopped a call: its word (`cancelCause` in
/// `extension/agent.mjs`), what happened, and what to do.
#[rustfmt::skip]
#[doc(hidden)]
pub const CANCEL_CAUSES: &[(&str, &str, &str)] = &[
    ("tab_closed", "The tab was closed during the call.", "Call status to see which tabs you still have. Open the page again with open_tab if you need it."),
    ("tab_left_group", "The tab was taken out of the Fonso group in Chrome during the call, so you can't use it any more.", "Call status to see which tabs you can use. To get this one back, ask the person to hand it over again."),
    ("tab_replaced", "Chrome replaced the page in this tab with one it had prepared, and that ended the call. Your claim on the tab is still valid.", "Take a new snapshot of the same tab and act on that."),
    ("debugging_ended_by_person", "Someone closed the bar in Chrome that says the Alfonso extension is debugging the browser. That stops this tool on every tab.", "Don't try again by yourself. Ask the person whether you should go on."),
    ("debugger_detached", "Chrome ended this tool's connection to the tab during the call. That happens when the tab closes, when it goes to a page that extensions can't use, or when another extension opens a panel of its own in the page.", "Call status to see whether the tab is still there, then take a snapshot. If that's refused too, stop and tell the person."),
    ("tabs_released", "Your tabs were given back during the call.", "Call status, then claim_tab for the tab you need."),
];

/// The words a refusal's `detail.cancel_cause` may hold.
pub fn cancel_causes() -> Vec<&'static str> {
    CANCEL_CAUSES.iter().map(|(word, _, _)| *word).collect()
}

fn of<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

/// The text for one code, for a reply that words itself.
pub fn for_code(code: &str) -> Option<&'static str> {
    TEXTS
        .iter()
        .find_map(|(known, text)| (*known == code).then_some(*text))
}

/// The event that stopped a call, if the reply names one. Older copies of the
/// extension name none.
fn cause(object: &Map<String, Value>) -> Option<(&'static str, &'static str)> {
    let word = object
        .get("detail")
        .and_then(Value::as_object)
        .and_then(|detail| of(detail, "cancel_cause"))
        .filter(|_| of(object, "reason") == Some("cancelled"))?;
    CANCEL_CAUSES
        .iter()
        .find_map(|(known, what, next)| (*known == word).then_some((*what, *next)))
}

/// What ended the call, for a reply that already says what to do next.
pub fn cause_line(object: &Map<String, Value>) -> Option<&'static str> {
    cause(object).map(|(what, _)| what)
}

/// Whether the action may have reached the page or the app.
fn may_have_run(object: &Map<String, Value>) -> bool {
    let detail = object.get("detail");
    // `null` means the action was sent but its confirmation was lost.
    object
        .get("input_dispatched")
        .is_some_and(|sent| sent.is_null() || *sent == true)
        || detail.is_some_and(|detail| detail["dispatched"] == true)
        || of(object, "effect_status") == Some("effect_indeterminate")
        || matches!(
            of(object, "outcome"),
            Some("dispatch_outcome_unknown" | "outcome_unknown")
        )
}

/// The text for a failed reply without a remedy: what happened, then what to
/// do. `None` when no code of the reply is known here.
pub fn text(object: &Map<String, Value>) -> Option<String> {
    let detail = object.get("detail").and_then(Value::as_object);
    let outcome = of(object, "outcome");
    // Abilities word their own refusals, and act on neither a page nor an app.
    if outcome.is_some_and(|outcome| outcome.starts_with("ability_")) {
        return None;
    }
    // Mail to one address has a sentence for each reason in the reply itself.
    // Its reasons, such as `timeout`, are too general for the table. A Mail that
    // has to be restarted has one for a read and one for an email, and so has
    // each way in which Alfonso's own restart of it can end.
    if matches!(
        outcome,
        Some("mail_unavailable" | "mail_restart_needed" | "mail_restarting" | "mail_not_reopened")
    ) {
        return of(object, "message").map(str::to_owned);
    }
    let reasons = [
        of(object, "reason"),
        detail.and_then(|detail| of(detail, "reason")),
        detail.and_then(|detail| of(detail, "reason_code")),
        of(object, "reason_code"),
    ];
    if may_have_run(object) {
        // The reason's own text may say to call again.
        if let Some((what, _)) = cause(object) {
            return Some(format!("{what} {UNKNOWN_EFFECT}"));
        }
        // An outcome that says itself how to look at the result comes first.
        return Some(
            outcome
                .filter(|outcome| matches!(*outcome, "outcome_unknown" | "delivery_unconfirmed"))
                .filter(|_| reasons.iter().all(Option::is_none))
                .and_then(for_code)
                .unwrap_or(UNKNOWN_EFFECT)
                .into(),
        );
    }
    if let Some((what, next)) = cause(object) {
        return Some(format!("{what} {next}"));
    }
    if outcome == Some("action_deadline_exceeded")
        && detail.is_some_and(|detail| detail.get("dispatched") == Some(&Value::Bool(false)))
    {
        return Some(NOT_SENT_IN_TIME.into());
    }
    // A browser that didn't get ready names how its start ended in `cause`.
    let startup_cause = outcome
        .filter(|outcome| *outcome == "profile_startup_indeterminate")
        .and_then(|_| of(object, "cause"));
    reasons
        .into_iter()
        .chain([startup_cause, outcome])
        .flatten()
        .find_map(for_code)
        .map(str::to_owned)
}
