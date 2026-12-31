use super::agent_enforcement::SiteUse;
use super::*;
use cerebellum_browser::browser::keys::Key;
use cerebellum_core::action_result_line::Line;

pub const NATIVE_SELECT_METHOD: &str = "Extension.chooseNativeOption";
const WORDS_AFTER_FOCUS: &str = "input.words_after_focus";

fn words_refusal(
    change: cerebellum_browser::browser::navigation::shown::Changed,
    focused: bool,
) -> Value {
    if focused {
        let mut reply = prior_input(refusal("classification_changed"), true);
        reply["detail"] = json!({"step": WORDS_AFTER_FOCUS});
        reply["remedy"] = json!(change.after_focus());
        return reply;
    }
    let mut reply = refusal("target_changed");
    reply["input_dispatched"] = json!(false);
    reply["effect_status"] = json!("not_dispatched");
    reply["remedy"] = json!(change.remedy());
    reply
}

pub(super) fn compare_words(
    capture: &serde_json::Map<String, Value>,
    identity: &BackendNodeIdentity,
    expected: Option<&cerebellum_browser::browser::navigation::shown::Shown>,
    focused: bool,
) -> Result<Option<Box<str>>, Value> {
    let Some(expected) = expected else {
        return Ok(None);
    };
    let Some(actual) = cerebellum_browser::browser::navigation::shown::one_from_capture(
        capture,
        identity.backend_node_id,
    ) else {
        // The effect and hit checks already own the refusal for a missing node.
        return Ok(None);
    };
    expected
        .compare(&actual)
        .map_err(|change| words_refusal(change, focused))?;
    Ok(actual.option_label)
}
const TYPING_BATCH_LIMIT: usize = 255; // One slot in the 256-command plan is for focus emulation.

pub(super) type Destinations = [Option<String>; 2];

fn typing_command_width(command: &Value) -> usize {
    if command["method"] != "Input.dispatchKeyEvent" {
        return 0;
    }
    match command["params"]["type"].as_str() {
        Some("char") => 1,
        Some("rawKeyDown") if command["params"].get("commands").is_some() => 2,
        _ => 0,
    }
}

/// The steps after the focus that enter the text of a `type` call with keys.
fn append_key_steps(steps: &mut Vec<Value>, args: &Value) {
    steps.push(if args["clear_first"] == true {
        command(typing::TYPE_CLEAR_STATE_METHOD, json!({}))
    } else {
        command(
            "Runtime.callFunctionOn",
            json!({"functionDeclaration":functions::APPEND_CARET,"returnByValue":true}),
        )
    });
    append_typing_steps(steps, args["text"].as_str().expect("validated type text"));
}

fn append_typing_steps(steps: &mut Vec<Value>, text: &str) {
    let mut scalars = text.chars().peekable();
    while let Some(scalar) = scalars.next() {
        let editor_command = match scalar {
            '\t' => "insertTab",
            '\r' | '\n' => {
                if scalar == '\r' {
                    scalars.next_if_eq(&'\n');
                }
                "insertLineBreak"
            }
            _ => {
                // One scalar fits Chrome's UTF-16 key buffer, even as part of a larger grapheme.
                steps.push(command(
                    "Input.dispatchKeyEvent",
                    json!({"type":"char","text":scalar.to_string()}),
                ));
                continue;
            }
        };
        // A neutral key invokes only the editing command, not Tab traversal or Enter submission.
        steps.push(command(
            "Input.dispatchKeyEvent",
            json!({"type":"rawKeyDown","key":"Unidentified","commands":[editor_command]}),
        ));
        steps.push(command(
            "Input.dispatchKeyEvent",
            json!({"type":"keyUp","key":"Unidentified"}),
        ));
    }
}

/// What one input call has done so far. `input_inner` can fail at any await,
/// so this lives with its caller, which words the reply and reads the page.
#[derive(Default)]
struct Attempt {
    text_attempted: bool,
    clear_attempted: bool,
    /// The approvals this call acts under, once it holds all of them.
    access: Option<Access>,
    /// The ref of the element that gets the input, where it has one. The page
    /// report lists the changes around it first.
    acted: Option<String>,
    /// The page went quiet after the last input plan.
    settled: bool,
    /// The input replaced the top page, whose observer did not come in time.
    page_replaced: bool,
    /// When the look for a replaced page began. An unconfirmed reply reads the
    /// page in what is left of that time, so that it doesn't come later.
    looked_since: Option<tokio::time::Instant>,
}

struct Access {
    once: InvocationGrant,
    destinations: BTreeMap<String, InvocationGrant>,
}

/// A reply for input that did not end as `ok`, before any page is added.
struct Unconfirmed {
    reply: Value,
    /// The remedy to use instead when the reply carries the page.
    remedy_with_page: String,
    /// Typing replies whose text was never sent start without a result line,
    /// because their remedy already says what was and wasn't sent.
    result_line: bool,
}

const PAGE_READ_REMEDY: &str = "The page in this reply was read right after the action, so it may not show the effect yet. If it doesn't show what happened, don't repeat the action; read the page again.";
const CARET_UNCONFIRMED: &str = "Sent, but not confirmed. The caret keys may have gone elsewhere. The requested text was not sent.";
const KEYS_UNCONFIRMED: &str = "Sent, but not confirmed. Keyboard input may have gone elsewhere.";

pub(super) async fn input(
    context: &Context<'_>,
    tab: &str,
    action: &str,
    args: &Value,
    current: &Document,
) -> Result<Value, Value> {
    let mut attempt = Attempt::default();
    let result = input_inner(context, tab, action, args, current, &mut attempt).await;
    focus_hold::release(context, tab).await;
    let reply = match result {
        Ok(reply) => return Ok(reply),
        Err(reply) => reply,
    };
    let Unconfirmed {
        mut reply,
        remedy_with_page,
        result_line,
    } = word_failure(action, reply, &attempt);
    if reply["outcome"] != "outcome_unknown" || reply["input_dispatched"] != true {
        return Err(reply);
    }
    let page = match &attempt.access {
        // A link opened in a new tab names that tab in its refusal. Its
        // failure happened there, so the clicked page cannot show the result.
        Some(access)
            if !person_or_guard_stopped(&reply)
                && reply.get("tab").is_none_or(|named| named == tab) =>
        {
            Box::pin(unconfirmed_read::read(
                context,
                tab,
                current,
                &access.once,
                &access.destinations,
                attempt.acted.as_deref(),
                attempt.looked_since,
            ))
            .await
        }
        _ => settle::Read::NotReady,
    };
    let settled = attempt.settled && !matches!(page, settle::Read::NotReady);
    let line = if let settle::Read::Page { page, .. } = &page {
        settle::add_to_reply(&mut reply, Some(page), settled, false);
        reply["remedy"] = json!(remedy_with_page);
        prompts::add(&mut reply, page["needs_person"].clone());
        Line::UnconfirmedPage
    } else {
        if attempt.page_replaced {
            settle::add_to_reply(&mut reply, None, settled, false);
        }
        Line::UnconfirmedNoPage
    };
    if result_line {
        line.prepend(&mut reply);
    }
    Err(reply)
}

/// The person used the page, or the navigation guard stopped its load. What
/// the page shows then is not the result of this action.
fn person_or_guard_stopped(reply: &Value) -> bool {
    reply["reason"] == "state_changed_by_person" || navigation_guard::is_blocked(reply)
}

fn word_failure(action: &str, mut reply: Value, attempt: &Attempt) -> Unconfirmed {
    let &Attempt {
        text_attempted,
        clear_attempted,
        ..
    } = attempt;
    let mut remedy_with_page = PAGE_READ_REMEDY.to_owned();
    let mut result_line = false;
    if reply["detail"]["step"] == WORDS_AFTER_FOCUS {
        remedy_with_page = reply["remedy"]
            .as_str()
            .unwrap_or(PAGE_READ_REMEDY)
            .to_owned();
        reply = dispatched_outcome(reply);
        reply["remedy"] = json!(remedy_with_page);
    } else if reply["reason"] == "type_clear_not_ready" && reply["input_dispatched"] == false {
        reply["remedy"] = json!(cerebellum_browser::browser_type::CLEAR_NOT_SENT_REMEDY);
    } else if reply["reason"] == "type_clear_not_ready"
        || clear_attempted && !text_attempted && !navigation_guard::is_blocked(&reply)
    {
        if reply["input_dispatched"] == true {
            reply["outcome"] = json!("outcome_unknown");
            reply["effect_status"] = json!("effect_indeterminate");
        }
        let clear = if clear_attempted {
            "The clear keys may already have removed text. "
        } else {
            ""
        };
        let state = format!(
            "Could not confirm the field was cleared. The requested text was not sent. {clear}"
        );
        let retry =
            "the person to select all and delete in separate steps, then type without clear_first.";
        reply["remedy"] = json!(format!("{state}Take a fresh read and ask {retry}"));
        remedy_with_page = format!("{state}Ask {retry}");
    } else if action == "type"
        && !text_attempted
        && reply["input_dispatched"] == true
        && !navigation_guard::is_blocked(&reply)
        && !(reply["reason"] == "type_focus_not_ready" && reply["outcome"] == "outcome_unknown")
    {
        // Focus and caret events can affect the page, but they do not send
        // the requested text. Do not discourage a retry as if insertion ran.
        reply["outcome"] = json!("outcome_unknown");
        let state = "The requested text was not sent. Focus or caret input may have taken effect.";
        reply["remedy"] = json!(format!(
            "{state} Take a fresh read before deciding whether to retry typing."
        ));
        remedy_with_page = format!(
            "{state} Check the page in this reply before deciding whether to retry typing."
        );
    } else {
        reply = dispatched_outcome(reply);
        result_line = true;
        if reply["reason"] == "type_focus_not_ready" {
            remedy_with_page = if action == "type" && !text_attempted {
                // Typing again is safe, and the result line says not to.
                result_line = false;
                format!("{CARET_UNCONFIRMED} Check the page in this reply before retrying.")
            } else {
                format!("{KEYS_UNCONFIRMED} {PAGE_READ_REMEDY}")
            };
        }
    }
    Unconfirmed {
        reply,
        remedy_with_page,
        result_line,
    }
}

/// How long the page may take to get quiet after it gets focus. It is short
/// because it delays every click; a page that is still changing then gets the
/// one second try.
const FOCUS_SETTLE_MS: u64 = 2_000;

/// Give a background page focus before anything on it is located, and let it
/// react. Its reaction can replace the element that the action is for. With
/// `keep`, the page keeps the focus for the following plans of this call.
pub(super) async fn give_focus(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    frame: &FrameDocument,
    policy: navigation_guard::Policy,
    keep: bool,
) -> Result<(), Value> {
    input_document(context, tab, snapshot, false).await?;
    let policy = if keep {
        focus_hold::begin();
        policy.settle_within(FOCUS_SETTLE_MS)
    } else {
        policy
    };
    // The extension also waits for this document's first paint on a
    // focus-only plan.
    context
        .cdp_with_navigation_policy(
            tab,
            Some(snapshot.interaction),
            scope_commands(frame, vec![focus_emulation()]),
            Some(&policy),
        )
        .await?;
    Ok(())
}

async fn input_inner(
    context: &Context<'_>,
    tab: &str,
    action: &str,
    args: &Value,
    current: &Document,
    attempt: &mut Attempt,
) -> Result<Value, Value> {
    let key = context.key;
    let keyboard = action == "type" || key.is_some();
    let snapshot = context
        .target()
        .snapshot(context.route, tab, context.connection, args)?;
    current.check_observer(Some(snapshot.observer_continuity))?;
    bind_observer_continuity(snapshot.observer_continuity);
    if snapshot.document != current.committed || snapshot.interaction != current.interaction {
        return Err(read_again(false));
    }
    let read_ref = args["ref"]
        .as_str()
        .and_then(|name| snapshot.refs.get(name));
    let words_for = |identity: &BackendNodeIdentity| {
        read_ref
            .filter(|reference| reference.identity == *identity)
            .and_then(|reference| reference.shown.as_ref())
    };
    let mut verified_extension = None;
    let (mut identity, frame, position) = if action == "click_point" {
        verified_extension =
            Some(revision::require_revision(context, revision::VERIFIED_CLICK_MIN_REVISION).await?);
        let image = snapshot
            .image
            .as_ref()
            .ok_or_else(|| refusal("snapshot_kind_mismatch"))?;
        let (width, height) = (image.width, image.height);
        if args["image_width_px"] != width || args["image_height_px"] != height {
            return Err(invalid("image_width_px", "dimension_mismatch"));
        }
        let x = args["point"]["x"].as_i64().unwrap();
        let y = args["point"]["y"].as_i64().unwrap();
        if x < 0 || y < 0 || x as u64 >= width || y as u64 >= height {
            return Err(refusal("point_outside_viewport"));
        }
        let metrics = context
            .cdp(
                tab,
                Some(snapshot.interaction),
                vec![command("Page.getLayoutMetrics", json!({}))],
            )
            .await?;
        check_screenshot_viewport(&image.viewport, &metrics.results[0]["cssVisualViewport"])?;
        let mapped = cerebellum_browser::coordinate::map_pixel_center(
            image.frame,
            width as u32,
            height as u32,
            x,
            y,
        )
        .map_err(|_| refusal("invalid_coordinates"))?;
        let (x, y) = mapped.tuple();
        let hit = context
            .cdp(
                tab,
                Some(snapshot.interaction),
                vec![command(
                    "DOM.getNodeForLocation",
                    json!({"x":x,"y":y,"includeUserAgentShadowDOM":false}),
                )],
            )
            .await?;
        let frame_id = hit.results[0]["frameId"].as_str().ok_or_else(|| {
            classification_failure(
                "click_point.hit_frame",
                "",
                None,
                "hit_test_frame_id_missing",
            )
        })?;
        let frame = current
            .frames
            .iter()
            .find(|frame| frame.frame_id == frame_id)
            .ok_or_else(|| refusal("frame_not_authorized"))?
            .clone();
        let backend = hit.results[0]["backendNodeId"].as_u64().ok_or_else(|| {
            classification_failure(
                "click_point.hit_node",
                &frame.url,
                Some(false),
                "hit_test_backend_node_id_missing",
            )
        })?;
        let local = &hit.results[0]["frame_point"];
        let position = if local.is_null() {
            (x, y)
        } else {
            (
                local["x"]
                    .as_f64()
                    .ok_or_else(|| protocol_field_error("DOM.getNodeForLocation", "frame_point"))?,
                local["y"]
                    .as_f64()
                    .ok_or_else(|| protocol_field_error("DOM.getNodeForLocation", "frame_point"))?,
            )
        };
        (
            BackendNodeIdentity::new(tab, frame_id, backend).map_err(|_| {
                classification_failure(
                    "click_point.node_identity",
                    &frame.url,
                    Some(true),
                    "invalid_backend_node_identity",
                )
            })?,
            frame,
            Some(position),
        )
    } else {
        let reference = snapshot
            .refs
            .get(args["ref"].as_str().unwrap())
            .ok_or_else(|| refusal("ref_scope_mismatch"))?;
        (reference.identity.clone(), reference.frame.clone(), None)
    };
    if let Some(reason) = current.unreadable_frames.get(&frame.frame_id) {
        return Err(reason.refusal());
    }
    let live_frame = current
        .frames
        .iter()
        .find(|live| live.same_document(&frame))
        .ok_or_else(|| refusal("frame_changed"))?;
    // An ungranted frame cannot even be classified for input. A top-level
    // screenshot grant does not authorize acting inside a cross-site frame.
    let input_origin = origin(&frame.origin)?;
    let peer = context.peer_scope(&input_origin, live_frame.network);
    let requested = if keyboard {
        Severity::new(2, false, false)
    } else {
        declared_severity(args)?
    };
    let read_grant = context
        // Classification reads the frame; it does not perform the declared
        // action. Ask for that action only after its hazards are known, so a
        // form submit gets one correctly disclosed higher-risk approval.
        .authorize_site(
            &input_origin,
            Severity::new(authorization::OBSERVE, false, false),
            BTreeSet::new(),
            peer,
            SiteUse::Classification,
        )
        .await
        .map_err(static_refusal)?;
    let mut classification_commands = flattened_document();
    if action == "click_point" {
        classification_commands.splice(
            0..0,
            [
                command("Accessibility.enable", json!({})),
                command(
                    "Accessibility.getFullAXTree",
                    json!({"frameId":frame.frame_id}),
                ),
            ],
        );
    }
    let observed = context
        .cdp_frame(
            tab,
            Some(snapshot.interaction),
            &frame,
            classification_commands,
        )
        .await?;
    let (dom_object, mut classification) = classify_frame_capture(
        observed.results.last(),
        &identity,
        &frame,
        snapshot.interaction,
        "input.classify_flattened_document",
    )?;
    let role_name = if action == "click_point" {
        observed.results[1]["nodes"]
            .as_array()
            .and_then(|nodes| typing::role_name(nodes, classification.activation_backend_node_id))
    } else {
        args["ref"]
            .as_str()
            .and_then(|reference| snapshot.refs.get(reference))
            .and_then(|shown| shown.role_name.clone())
    };
    attempt.acted = args["ref"].as_str().map(str::to_owned).or_else(|| {
        // A point can hit the text inside a control, so name the control.
        context
            .target()
            .prior_refs(&snapshot)
            .name(&frame, classification.activation_backend_node_id)
            .cloned()
    });
    let sign_in_control = !keyboard && role_name.as_ref().is_some_and(prompts::sign_in_control);
    let destinations_before = destinations(context, dom_object, &classification, &frame.url);
    let click_destination = destinations_before[0].clone().filter(|_| !keyboard);
    let native_option = action == "click"
        && cerebellum_browser::browser::navigation::native_select::target_from_capture(
            dom_object,
            &identity,
            &classification,
        )
        .map_err(|problem| {
            let mut reply = refusal("target_not_interactive");
            reply["detail"] = json!({"step":"input.native_option","problem":problem});
            reply
        })?;
    let expected = args["ref"]
        .as_str()
        .and_then(|reference| snapshot.refs.get(reference))
        .and_then(|reference| reference.classification.as_ref());
    if key.is_some() && expected.is_none() {
        return Err(refusal("classification_unavailable"));
    }
    if let Some(expected) = expected {
        if *expected != classification {
            return Err(classification_changed(
                expected,
                &classification,
                InputCheck::PreDispatch,
            ));
        }
        if key == Some(Key::Enter) && expected.implicit_submit != classification.implicit_submit {
            return Err(refusal("classification_changed"));
        }
    }
    compare_words(dom_object, &identity, words_for(&identity), false)?;
    if key.is_some_and(|key| key.field_refusal(&classification).is_some()) {
        let mut reply = type_field_refusal(&classification).expect("sensitive field refusal");
        if let Some(person) = prompts::probe(context, tab, current, Some(&read_grant)).await {
            prompts::add(&mut reply, person);
        }
        return Err(reply);
    }
    if action == "type" {
        if let Some(mut reply) = type_field_refusal(&classification) {
            if let Some(person) = prompts::probe(context, tab, current, Some(&read_grant)).await {
                prompts::add(&mut reply, person);
            }
            return Err(reply);
        }
        let target = cerebellum_browser::browser::navigation::type_target_from_capture(
            dom_object,
            &identity,
            &classification,
        )
        .map_err(|cause| {
            classification_failure(
                "input.type_target_from_capture",
                &frame.url,
                Some(true),
                &cause.to_string(),
            )
        })?;
        if !cerebellum_browser::browser_type::browser_type_dispatch_eligible(&target)
            || target.classification().credential
            || target.classification().financial
        {
            return Err(refusal("target_not_interactive"));
        }
    }
    if action == "click_point" && sign_in_control {
        // A screenshot has no outline for the existing after-click diff.
        // Take an authorized baseline so the hint requires an actual comparison.
        let _ = Box::pin(capture(
            context,
            tab,
            &json!({}),
            current,
            (&read_grant).into(),
            None,
        ))
        .await;
    }
    let authorized_action = if action == "click_point" {
        Action::ClickPoint
    } else {
        Action::Click
    };
    let policy_error = |_| {
        classification_failure(
            "input.target_hazards",
            &frame.url,
            Some(true),
            "hazard_projection_failed",
        )
    };
    let (severity, hazards, destinations) = if let Some(key) = key {
        let policy = key.policy(&classification).map_err(policy_error)?;
        (
            policy.severity,
            policy.hazards,
            policy.destinations.map(|origin| origin.map(str::to_owned)),
        )
    } else {
        let (severity, hazards) = if action == "type" {
            (requested, BTreeSet::new())
        } else {
            (
                authorization::effective_severity(
                    authorized_action,
                    requested,
                    Some(&classification),
                )
                .map_err(|error| match error {
                    authorization::AuthorizationError::SeverityBelowFloor { required } => {
                        let mut reply = refusal("severity_below_floor");
                        reply["remedy"] = json!(format!("{action} needs tier {} for this target (credential: {}, financial: {}). Resubmit with that severity; a grant must cover it.", required.tier, required.credential, required.financial));
                        reply
                    }
                    _ => policy_error(error),
                })?,
                authorization::target_hazards(authorized_action, Some(&classification))
                    .map_err(policy_error)?,
            )
        };
        (
            severity,
            hazards,
            [classification.activation_destination_origin.clone(), None],
        )
    };
    let severity = severity.maximum(authorization::site_input_floor(
        if action == "type" {
            Action::Type
        } else {
            authorized_action
        },
        Some(&classification),
        key,
        native_option,
    ));
    let once = if read_grant.covers(&input_origin, severity, &hazards) {
        read_grant
    } else {
        context
            .authorize_site(
                &input_origin,
                severity,
                hazards.clone(),
                peer,
                SiteUse::Upgrade(read_grant.classification.as_ref()),
            )
            .await
            .map_err(static_refusal)?
    };
    let mut destination_grants = BTreeMap::new();
    for destination in destinations.iter().flatten() {
        if destination != &frame.origin && !destination_grants.contains_key(destination) {
            let grant = context
                .authorize(destination, severity, hazards.clone())
                .await
                .map_err(static_refusal)?;
            destination_grants.insert(destination.clone(), grant);
        }
    }
    let Access {
        once,
        destinations: destination_grants,
    } = &*attempt.access.insert(Access {
        once,
        destinations: destination_grants,
    });
    let policy = || {
        context.navigation_policy(
            severity,
            &hazards,
            std::iter::once(once).chain(destination_grants.values()),
        )
    };
    // Resolve explicit new-tab links as a background open instead of letting
    // Chrome activate the page's new target, even briefly.
    if !keyboard {
        if let Some(url) = cerebellum_browser::browser::navigation::new_tab_link_from_capture(
            dom_object, &identity, &frame.url,
        ) {
            let destination = origin(&url)?;
            if !context.granted(
                &destination,
                severity,
                &hazards,
                destination_grants.get(&destination),
            ) && !context.granted(&destination, severity, &hazards, Some(once))
            {
                return Err(refusal("grant_revoked"));
            }
            verify_input(
                context,
                tab,
                &snapshot,
                &frame,
                &identity,
                (
                    &mut classification,
                    &destinations_before,
                    words_for(&identity),
                ),
                InputCheck::PreDispatch,
            )
            .await?;
            prompts::guard_dispatch(context, tab)?;
            let (raw, _) = invoke(
                context.bridge(),
                context.route,
                &context.cancel,
                "open_tab",
                json!({}),
                Some(context.connection),
            )
            .await?;
            let opened: Claimed = decode("tab_reply", raw)?;
            if opened.connection_epoch != context.connection
                || context.bridge().connected_epoch() != Some(context.connection)
            {
                return Err(read_again(false));
            }
            {
                let mut state = context.target().state();
                if state.ended_routes.contains(&context.route)
                    || state.connection != Some(context.connection)
                {
                    return Err(refusal("route_closed"));
                }
                state
                    .claims
                    .insert(opened.tab.clone(), Arc::new(context.route));
                state.opened.insert(opened.tab.clone());
                // Chrome's _blank links are openerless by default. Opening a
                // blank without an opener also lets the guarded first load run
                // when Chrome cannot yet install a document observer.
                state.unobserved_blank.insert(opened.tab.clone());
            }
            let grant = destination_grants.get(&destination).unwrap_or(once);
            let navigated = async {
                let blank = context.document(&opened.tab).await?;
                navigate_with_policy(
                    context,
                    &opened.tab,
                    &json!({"url":url}),
                    &blank,
                    grant,
                    policy(),
                )
                .await
            }
            .await
            .map_err(|mut reply| {
                reply["tab"] = json!(opened.tab);
                reply
            })?;
            let mut reply = json!({"browser":"user","outcome":"ok","tab":opened.tab,"connection_epoch":context.connection,"interaction_epoch":navigated["interaction_epoch"],"input_dispatched":false});
            if let Some(person) = prompts::probe(context, tab, current, Some(once)).await {
                prompts::add(&mut reply, person);
            }
            return Ok(reply);
        }
    }
    let physical_input = !keyboard && !native_option
        || key.is_some()
        || (action == "type"
            && args["clear_first"] != true
            && matches!(
                classification.effective_input_type.as_deref(),
                Some("number" | "email")
            ));
    let extension = if keyboard {
        let required = if action == "type" && args["clear_first"] == true {
            revision::TYPE_CLEAR_MIN_REVISION
        } else {
            revision::PAINT_INPUT_MIN_REVISION
        };
        revision::require_revision(context, required).await?
    } else if native_option {
        revision::require_revision(context, revision::NAVIGATION_GUARD_MIN_REVISION).await?
    } else if let Some(found) = verified_extension {
        found
    } else {
        revision::require_revision(context, revision::VERIFIED_CLICK_MIN_REVISION).await?
    };
    // Native selection sends the page no focus, so it needs none of this. An
    // extension without holds gives focus with every plan anyway, so there it
    // only comes first where the paint wait needs it.
    let holds = !native_option && extension >= revision::FOCUS_HOLD_MIN_REVISION;
    let anchor = if action == "click_point" {
        classification.activation_backend_node_id
    } else {
        identity.backend_node_id
    };
    let mut second_try = replacement::SecondTry {
        context,
        tab,
        snapshot: &snapshot,
        original: replacement::Original::new(
            dom_object,
            anchor,
            &frame,
            &classification,
            role_name,
            destinations_before.clone(),
        ),
        allowed: !native_option,
        used: false,
    };
    if physical_input || holds {
        give_focus(context, tab, &snapshot, &frame, policy(), holds).await?;
    }
    // The focus to give again before the second try, if the page has lost it.
    let focus_again = || (holds && !focus_hold::held()).then(|| (&frame, policy()));
    let by_ref = !keyboard && !native_option && position.is_none();
    let mut position = position;
    let mut label = None;
    if by_ref {
        let checkable = matches!(
            classification.effective_input_type.as_deref(),
            Some("checkbox" | "radio")
        );
        label = checkable
            .then(|| {
                cerebellum_browser::browser::navigation::checkable_label_from_capture(
                    dom_object,
                    identity.backend_node_id,
                )
            })
            .flatten();
        let measure = |backend, label| {
            click_position(context, tab, &snapshot, &frame, backend, label, &policy)
        };
        position = Some(match measure(identity.backend_node_id, label).await {
            Ok(position) => position,
            Err(reply) => {
                if let Some(found) = second_try.after(reply, focus_again()).await? {
                    identity = found.identity;
                    classification = found.classification;
                    label = found.label;
                }
                measure(identity.backend_node_id, label)
                    .await
                    .map_err(|reply| second_try.explain_if_missing(reply))?
            }
        });
    }
    let approved_select = classification.native_option_select;
    let edit = (action == "type" && extension >= revision::EDIT_TEXT_MIN_REVISION)
        .then(|| edit_text::plain(args["text"].as_str().expect("validated type text")))
        .flatten();
    let build_steps = |identity: &BackendNodeIdentity, position: Option<(f64, f64)>| {
        let mut steps = Vec::new();
        if native_option {
            let mut params = json!({"backendNodeId":identity.backend_node_id});
            if extension >= revision::BOUND_NATIVE_SELECT_MIN_REVISION {
                params["selectBackendNodeId"] = json!(approved_select);
            }
            steps.push(command(NATIVE_SELECT_METHOD, params));
        } else if keyboard {
            steps.push(command(
                "DOM.focus",
                json!({"backendNodeId":identity.backend_node_id}),
            ));
            if let Some(key) = key {
                for down in [true, false] {
                    steps.push(command(
                        "Input.dispatchKeyEvent",
                        cerebellum_browser::browser::keys::event(key, down),
                    ));
                }
            } else if edit.is_some() {
                steps.push(command(edit_text::METHOD, json!({})));
            } else {
                append_key_steps(&mut steps, args);
            }
        } else {
            let (x, y) = position.expect("a click has a position");
            for event in ["mousePressed", "mouseReleased"] {
                steps.push(command(
                    "Input.dispatchMouseEvent",
                    json!({"type":event,"x":x,"y":y,"button":"left","clickCount":1}),
                ));
            }
        }
        steps.into_iter().peekable()
    };
    let still_granted = |dispatched: bool| {
        if context.granted_with_peer(&input_origin, severity, &hazards, Some(once), peer)
            && destinations.iter().flatten().all(|destination| {
                context.granted(
                    destination,
                    severity,
                    &hazards,
                    destination_grants.get(destination),
                ) || context.granted(destination, severity, &hazards, Some(once))
            })
        {
            return Ok(());
        }
        let mut reply = refusal("grant_revoked");
        reply["input_dispatched"] = json!(dispatched);
        Err(reply)
    };
    let mut dispatched = false;
    let mut popup = false;
    let mut download = None;
    let mut after_focus = false;
    let mut selected = None;
    let mut clear_kind = None;
    let mut replaced_during_plan = None;
    let mut steps = build_steps(&identity, position);
    let mut failed: Option<Value> = None;
    loop {
        if let Some(reply) = failed.take() {
            // Nothing was sent yet. If the page replaced the element, go
            // through every check again with the new one.
            let found = second_try.after(reply, focus_again()).await?;
            if let Some(found) = found {
                identity = found.identity;
                classification = found.classification;
                label = found.label;
            }
            if by_ref {
                position = Some(
                    click_position(
                        context,
                        tab,
                        &snapshot,
                        &frame,
                        identity.backend_node_id,
                        label,
                        &policy,
                    )
                    .await
                    .map_err(|reply| second_try.explain_if_missing(reply))?,
                );
            }
            steps = build_steps(&identity, position);
        }
        let Some(mut step) = steps.next() else {
            break;
        };
        let just_focused = std::mem::take(&mut after_focus);
        still_granted(dispatched)?;
        let verification = verify_input(
            context,
            tab,
            &snapshot,
            &frame,
            &identity,
            (
                &mut classification,
                &destinations_before,
                words_for(&identity),
            ),
            if just_focused {
                InputCheck::PostFocus
            } else if dispatched {
                InputCheck::PreInsertion
            } else {
                InputCheck::PreDispatch
            },
        )
        .await;
        let option_label = match verification {
            Ok(label) => label,
            Err(reply) => {
                if !dispatched {
                    failed = Some(reply);
                    continue;
                }
                if !just_focused || key.is_some() || reply["detail"]["step"] == WORDS_AFTER_FOCUS {
                    return Err(prior_input(reply, dispatched));
                }
                let original = snapshot.refs.get(args["ref"].as_str().unwrap()).unwrap();
                let Some(replacement) =
                    typing::after_focus(context, tab, &snapshot, original, &policy())
                        .await
                        .map_err(|reply| prior_input(reply, dispatched))?
                else {
                    return Err(prior_input(reply, dispatched));
                };
                identity = replacement.identity;
                classification = replacement.classification.expect("classified replacement");
                verify_input(
                    context,
                    tab,
                    &snapshot,
                    &frame,
                    &identity,
                    (
                        &mut classification,
                        &destinations_before,
                        words_for(&identity),
                    ),
                    InputCheck::PostFocus,
                )
                .await
                .map_err(|reply| prior_input(reply, dispatched))?;
                None
            }
        };
        if native_option && extension >= revision::LABELLED_NATIVE_SELECT_MIN_REVISION {
            let label = option_label
                .as_deref()
                .ok_or_else(|| refusal("classification_unavailable"))?;
            step["params"]["optionLabel"] = json!(label);
        }
        if let Some((x, y)) = position {
            let hit = verify_click_position(
                context,
                tab,
                &snapshot,
                &frame,
                &identity,
                (
                    &classification,
                    click_destination.as_deref(),
                    words_for(&identity),
                ),
                (x, y),
            )
            .await;
            match hit {
                Ok(mut target) => {
                    if extension >= revision::PRESS_GUARD_MIN_REVISION {
                        target["approvedBackendNodeId"] = json!(identity.backend_node_id);
                    }
                    step["params"]["clickTarget"] = target;
                }
                Err(reply) if !dispatched => {
                    failed = Some(reply);
                    continue;
                }
                Err(reply) => return Err(prior_input(reply, dispatched)),
            }
        }
        if let Some(text) = edit
            .as_deref()
            .filter(|_| step["method"] == edit_text::METHOD)
        {
            // The focus may have brought another field, so its kind counts now.
            if edit_text::fits(&classification, text) {
                typing::confirm_focus(context, tab, &snapshot, &frame, &identity, &policy())
                    .await
                    .map_err(|reply| prior_input(reply, dispatched))?;
                verify_input(
                    context,
                    tab,
                    &snapshot,
                    &frame,
                    &identity,
                    (&mut classification, &destinations_before, None),
                    InputCheck::PreInsertion,
                )
                .await
                .map_err(|reply| prior_input(reply, dispatched))?;
                still_granted(dispatched)?;
                let edited = Box::pin(edit_text::send(
                    context,
                    tab,
                    &snapshot,
                    &frame,
                    &identity,
                    (text, args["clear_first"] == true),
                    &policy(),
                ))
                .await;
                match edited {
                    edit_text::Edited::Entered(result) => {
                        attempt.text_attempted = true;
                        attempt.settled = result.navigation_settled;
                        popup |= result.popup;
                        download = result.download.or(download);
                        // This call sends nothing more that needs the focus.
                        focus_hold::release(context, tab).await;
                        break;
                    }
                    edit_text::Edited::NeedsKeys => {}
                    // The focus before it isn't an edit, so the call sent nothing.
                    edit_text::Edited::Refused(reply) => return Err(reply),
                    edit_text::Edited::Failed { reply, sent } => {
                        attempt.text_attempted = sent;
                        return Err(prior_input(reply, dispatched));
                    }
                }
            }
            // Every check of the first key step runs again before it.
            let mut keys = Vec::new();
            append_key_steps(&mut keys, args);
            steps = keys.into_iter().peekable();
            continue;
        }
        let clears = step["method"] == typing::TYPE_CLEAR_STATE_METHOD;
        let mut commands = if native_option {
            vec![step]
        } else if clears {
            typing::clear_plan(&identity)
        } else if action == "type" && step["method"] == "Runtime.callFunctionOn" {
            if args["clear_first"] != true
                && matches!(
                    classification.effective_input_type.as_deref(),
                    Some("number" | "email")
                )
            {
                // Choose the caret operation after any focus replacement: number and
                // email inputs reject setSelectionRange, unlike text inputs.
                vec![
                    focus_emulation(),
                    command(
                        "Input.dispatchKeyEvent",
                        json!({"type":"keyDown","key":"End","code":"End","windowsVirtualKeyCode":35}),
                    ),
                    command(
                        "Input.dispatchKeyEvent",
                        json!({"type":"keyUp","key":"End","code":"End","windowsVirtualKeyCode":35}),
                    ),
                ]
            } else {
                runtime_plan(
                    &identity,
                    step["params"]["functionDeclaration"]
                        .as_str()
                        .expect("pinned declaration"),
                )
            }
        } else {
            let keypress = key.is_some() && step["method"] == "Input.dispatchKeyEvent";
            let typing_width = typing_command_width(&step);
            if typing_width > 0 || keypress {
                // Focus emulation can run page handlers. Reclassify after this
                // preparation; only the extension's in-plan check can authorize input.
                typing::confirm_focus(context, tab, &snapshot, &frame, &identity, &policy())
                    .await
                    .map_err(|reply| prior_input(reply, dispatched))?;
                verify_input(
                    context,
                    tab,
                    &snapshot,
                    &frame,
                    &identity,
                    (&mut classification, &destinations_before, None),
                    InputCheck::PreInsertion,
                )
                .await
                .map_err(|reply| prior_input(reply, dispatched))?;
            }
            // Background pages can acknowledge mouse input without delivering
            // it. Emulate page focus without activating the person's tab or
            // window. Keep each pair in one attachment so the extension can
            // release the press even if the interaction check refuses the release.
            let mut commands = vec![focus_emulation()];
            commands.push(step);
            if !keyboard || keypress {
                commands.extend(steps.by_ref());
            } else if typing_width > 0 {
                if typing_width == 2 {
                    commands.push(steps.next().expect("neutral editor key release"));
                }
                while let Some(next) = steps.peek() {
                    let width = typing_command_width(next);
                    if width == 0 || commands.len() + width > TYPING_BATCH_LIMIT + 1 {
                        break;
                    }
                    commands.extend(steps.by_ref().take(width));
                }
            }
            commands
        };
        for step in &mut commands {
            if typing_command_width(step) > 0 {
                step["params"]["focusBackendNodeId"] = json!(identity.backend_node_id);
                // The extension omits line breaks in single-line inputs.
                // Bind the readback to the first key that can actually edit.
                let clear_check = if classification.effective_input_type.is_some()
                    && step["params"]["commands"][0] == "insertLineBreak"
                {
                    None
                } else {
                    clear_kind.take()
                };
                if let Some(kind) = clear_check {
                    step["params"]["clearKind"] = json!(kind);
                }
            } else if step["method"] == "Input.dispatchKeyEvent"
                && step["params"]["type"] == "keyDown"
            {
                step["params"]["focusBackendNodeId"] = json!(identity.backend_node_id);
            }
        }
        let is_focus = keyboard
            && commands
                .iter()
                .any(|command| command["method"] == "DOM.focus");
        let inserts_text = commands
            .iter()
            .any(|command| typing_command_width(command) > 0);
        // A click or key press goes out in one plan, which has no result to
        // lose. A refused plan of typing or of a selection leaves open how
        // much text went in or which option was taken.
        let sends_click_or_key = action != "type"
            && commands.iter().any(|command| {
                matches!(
                    command["params"]["type"].as_str(),
                    Some("mousePressed" | "keyDown")
                )
            });
        if steps.peek().is_none() {
            focus_hold::end_after_next_plan();
        }
        let outcome = context
            .cdp_with_navigation_policy(
                tab,
                Some(snapshot.interaction),
                scope_commands(&frame, commands),
                Some(&policy()),
            )
            .await;
        attempt.text_attempted |= inserts_text
            && !matches!(&outcome, Err(reply) if matches!(reply["reason"].as_str(), Some("type_focus_not_ready" | "type_clear_not_ready")) && reply["input_dispatched"] == false);
        attempt.clear_attempted |=
            clears && !matches!(&outcome, Err(reply) if reply["input_dispatched"] == false);
        match outcome {
            Ok(result) => {
                if extension >= revision::PRESS_GUARD_MIN_REVISION
                    && position.is_some()
                    && result
                        .results
                        .last()
                        .is_some_and(|release| release["press_guard"] == "unseen")
                {
                    return Err(json!({
                        "browser":"user",
                        "outcome":"outcome_unknown",
                        "input_dispatched":true,
                        "effect_status":"effect_indeterminate",
                        "remedy":UNKNOWN_DISPATCH_REMEDY,
                    }));
                }
                if clears {
                    let Some(kind) = typing::cleared_kind(&result.results) else {
                        return Err(prior_input(refusal("type_clear_not_ready"), true));
                    };
                    clear_kind = Some(kind.to_owned());
                }
                if result
                    .results
                    .iter()
                    .any(|result| result.get("exceptionDetails").is_some())
                {
                    let mut reply = refusal(if native_option {
                        "target_not_interactive"
                    } else {
                        "runtime_exception"
                    });
                    if native_option {
                        reply["detail"] = json!({"step":"input.native_option","problem":"option or select is disabled or unavailable"});
                    }
                    return Err(prior_input(reply, true));
                }
                if native_option {
                    use cerebellum_browser::browser::navigation::native_select::{
                        selection_result, SelectionResult,
                    };
                    match result.results.last().and_then(selection_result) {
                        Some(SelectionResult::Confirmed(value, index)) => {
                            selected = Some((value, index))
                        }
                        Some(SelectionResult::Unconfirmed) => {
                            return Err(json!({
                                "browser":"user",
                                "outcome":"outcome_unknown",
                                "input_dispatched":true,
                                "remedy":"The choice was sent, but it couldn't be confirmed. Don't repeat it. Take a snapshot to see what is selected."
                            }));
                        }
                        Some(SelectionResult::LabelChanged(now)) => {
                            let Some(label) = option_label.as_deref() else {
                                return Err(prior_input(refusal("runtime_exception"), true));
                            };
                            return Err(words_refusal(
                                cerebellum_browser::browser::navigation::shown::Changed::option(
                                    label, &now,
                                ),
                                false,
                            ));
                        }
                        None => return Err(prior_input(refusal("runtime_exception"), true)),
                    }
                }
                dispatched = true;
                attempt.settled = result.navigation_settled;
                after_focus = is_focus;
                popup |= result.popup;
                download = result.download.or(download);
            }
            // The extension confirmed that nothing reached a control.
            Err(mut reply) if !dispatched && reply["input_dispatched"] == false => {
                if reply["reason"] == "target_moved" {
                    reply["effect_status"] = json!("not_dispatched");
                }
                failed = Some(reply);
            }
            Err(mut reply) => {
                if sends_click_or_key && landing::can_follow_a_replaced_page(&reply) {
                    attempt.looked_since = Some(tokio::time::Instant::now());
                    replaced_during_plan = Box::pin(landing::replaced(
                        context,
                        tab,
                        current,
                        &frame.frame_id,
                        landing::Seen::Nothing,
                    ))
                    .await;
                    if replaced_during_plan.is_some() {
                        dispatched = true;
                        break;
                    }
                }
                if clears
                    && reply["reason"] == "type_clear_not_ready"
                    && reply["input_dispatched"] == false
                {
                    // The preparation refused before sending a clear key. A
                    // preceding DOM focus did not dispatch any text edit.
                    return Err(reply);
                }
                if reply["reason"] == "type_focus_not_ready" && reply["input_dispatched"] == true {
                    // This plan sent keyboard input, but its focus readback
                    // could not confirm the intended recipient.
                    reply["outcome"] = json!("outcome_unknown");
                    reply["remedy"] = if action == "type" && !attempt.text_attempted {
                        json!(format!(
                            "{CARET_UNCONFIRMED} Take a fresh read before retrying."
                        ))
                    } else {
                        json!(format!(
                            "{KEYS_UNCONFIRMED} Do not repeat this action; take a fresh read."
                        ))
                    };
                }
                return Err(prior_input(reply, dispatched));
            }
        }
    }
    let landed = match replaced_during_plan {
        Some(landed) => landed,
        None => {
            let landed = context.document(tab).await.map_err(|mut reply| {
                if dispatched {
                    reply["input_dispatched"] = json!(true);
                }
                reply
            })?;
            match landed.check_observer(None) {
                Ok(()) => landed,
                Err(refusal) => {
                    let replaced =
                        dispatched && landed.committed.loader_id != current.committed.loader_id;
                    // An error page never gets an observer.
                    let observed = if replaced && landed.error_page.is_none() {
                        attempt.looked_since = Some(tokio::time::Instant::now());
                        Box::pin(landing::replaced(
                            context,
                            tab,
                            current,
                            &frame.frame_id,
                            landing::Seen::Unobserved,
                        ))
                        .await
                    } else {
                        None
                    };
                    let Some(observed) = observed else {
                        attempt.page_replaced = replaced;
                        return Err(prior_input(refusal, dispatched));
                    };
                    observed
                }
            }
        }
    };
    let landing_allowed = |origin: &str, peer| {
        context.granted_with_peer(
            origin,
            Severity::new(1, false, false),
            &BTreeSet::new(),
            Some(once),
            peer,
        ) || context.granted_with_peer(
            origin,
            Severity::new(1, false, false),
            &BTreeSet::new(),
            destination_grants.get(origin),
            peer,
        )
    };
    // Acting inside a child does not revisit the unchanged top page. A real
    // top-page navigation, or a child redirect, still needs its landing grant.
    // If the person moved the tab since, its new site isn't this action's result.
    let refused = |site: &str, peer: PeerScope| {
        let reply = if landed.interaction == snapshot.interaction {
            context.landing_refusal(site, peer)
        } else {
            peer.refusal()
        };
        prior_input(reply, dispatched)
    };
    let frame = landed
        .frames
        .iter()
        .find(|live| live.frame_id == frame.frame_id);
    let site = frame.map_or("null", |live| live.origin.as_str());
    let peer = context.peer_scope(
        site,
        frame.map_or_else(Default::default, |live| live.network),
    );
    if !landing_allowed(site, peer) {
        return Err(refused(site, peer));
    }
    if landed.committed != current.committed {
        let site = origin(&landed.committed.url)?;
        let peer = context.peer_scope(&site, landed.root_network());
        if !landing_allowed(&site, peer) {
            return Err(refused(&site, peer));
        }
    }
    let mut reply = json!({"browser":"user","outcome":"ok","tab":tab,"input_dispatched":dispatched,"connection_epoch":context.connection,"interaction_epoch":landed.interaction});
    if key.is_some() {
        let changed = landed.committed != current.committed
            || landed.frames.len() != current.frames.len()
            || !current
                .frames
                .iter()
                .all(|frame| landed.frames.iter().any(|live| live.same_document(frame)));
        reply["page_changed"] = json!(changed);
    }
    if let Some((value, selected_index)) = selected {
        reply["value"] = json!(value);
        reply["selectedIndex"] = json!(selected_index);
    }
    if popup {
        reply["popup_activated_briefly"] = json!(true);
    }
    let downloaded = download.is_some();
    if let Some(download) = download {
        let attributed = origin(&download.url).is_ok_and(|download_origin| {
            let exact = click_destination
                .as_deref()
                .is_some_and(|declared| download_url_matches(declared, &download.url));
            (download_origin == input_origin || exact)
                && context.granted(
                    &download_origin,
                    severity,
                    &hazards,
                    destination_grants.get(&download_origin).or(Some(once)),
                )
        });
        reply["remedy"] = json!(if attributed {
            "Chrome started a download."
        } else {
            "Chrome started a download from a site this action wasn't approved for, so it isn't counted as this click's result."
        });
    }
    if dispatched {
        let unchanged = Box::pin(settle::readback(
            context,
            tab,
            current,
            once,
            destination_grants,
            attempt.acted.as_deref(),
            attempt.settled,
            &mut reply,
        ))
        .await;
        if sign_in_control && unchanged && !popup && !downloaded && !POPUP_SEEN.with(Cell::get) {
            if let Some(text) = reply["state_text"].as_str() {
                reply["state_text"] = json!(format!("{text}{}\n", prompts::CLICK_HINT));
            }
        }
    }
    Ok(reply)
}

/// The full addresses this action can open: of the link or form it is for, and
/// for Enter in a field also of the form that Enter submits.
pub(super) fn destinations(
    context: &Context<'_>,
    dom: &serde_json::Map<String, Value>,
    record: &NonTypeClassificationRecord,
    url: &str,
) -> Destinations {
    let address =
        |record| cerebellum_browser::browser::navigation::click_destination(dom, record, url);
    match context.key {
        None if context.action == "type" => [None, None],
        None => [address(record), None],
        Some(Key::Enter) => {
            let submit = record
                .implicit_submit
                .as_ref()
                .and_then(|submit| submit.as_ref().ok());
            [
                address(record),
                submit.and_then(|submit| address(&submit.activation)),
            ]
        }
        Some(_) => [None, None],
    }
}

fn download_url_matches(declared: &str, observed: &str) -> bool {
    // Chrome reports the request URL without its fragment.
    let request_url = |url: &str| {
        cerebellum_browser::network::url::CanonicalUrl::parse(
            url.split('#').next().unwrap_or_default(),
        )
        .ok()
    };
    request_url(declared).is_some_and(|declared| request_url(observed) == Some(declared))
}

pub(super) fn focus_emulation() -> Value {
    command(
        "Emulation.setFocusEmulationEnabled",
        json!({"enabled":true}),
    )
}

/// Where to click `backend`, or its `label` if the control itself is hidden.
async fn click_position(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    frame: &FrameDocument,
    backend: u64,
    label: Option<u64>,
    policy: &impl Fn() -> navigation_guard::Policy,
) -> Result<(f64, f64), Value> {
    let measure = |backend| ref_click_position(context, tab, snapshot, frame, backend, policy());
    let Some(label) = label else {
        return measure(backend).await;
    };
    // Measure the label, but keep the input's identity and authorization.
    // The final hit must still classify to that same control.
    match measure(label).await {
        Err(reply)
            if reply["reason"] == "no_geometry"
                || reply["detail"]["message"] == "Could not compute content quads." =>
        {
            measure(backend).await
        }
        measured => measured,
    }
}

async fn ref_click_position(
    context: &Context<'_>,
    tab: &str,
    snapshot: &Snapshot,
    frame: &FrameDocument,
    backend: u64,
    policy: navigation_guard::Policy,
) -> Result<(f64, f64), Value> {
    // Measure after scrolling, through the same debugger session that will
    // send the input; the snapshot's old geometry does not describe the point
    // where Chrome will send it.
    let quad = context
        .cdp_with_navigation_policy(
            tab,
            Some(snapshot.interaction),
            scope_commands(
                frame,
                vec![
                    command(
                        "DOM.scrollIntoViewIfNeeded",
                        json!({"backendNodeId":backend}),
                    ),
                    command("Page.getLayoutMetrics", json!({})),
                    command("DOM.getContentQuads", json!({"backendNodeId":backend})),
                ],
            ),
            Some(&policy),
        )
        .await?;
    quad_center(&quad.results[2], &quad.results[1]["cssVisualViewport"])
}
