//! The browser:user scroll action and the page-position helpers it shares
//! with screenshots.

use super::*;

const SCROLL_FRAME_REMEDY: &str = "The ref is in an embedded site that isn't approved anymore. Ask the person to approve that site, then take a new snapshot.";

/// Where the top document is scrolled, from a `Page.getLayoutMetrics`
/// result, in CSS pixels.
struct PagePosition {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    content_height: f64,
}

/// Device pixels per CSS pixel, from one `Page.getLayoutMetrics` result: the
/// layout viewport's width in device pixels over its width in CSS pixels.
/// This covers both the display's scale and the tab's zoom.
pub(super) fn device_pixels_per_css_pixel(metrics: &Value) -> Result<f64, Value> {
    let device = metrics["layoutViewport"]["clientWidth"].as_f64();
    let css = metrics["cssLayoutViewport"]["clientWidth"].as_f64();
    match (device, css) {
        (Some(device), Some(css))
            if device.is_finite() && css.is_finite() && css > 0.0 && device > 0.0 =>
        {
            Ok(device / css)
        }
        _ => Err(refusal("viewport_not_ready")),
    }
}

fn page_position(metrics: &Value) -> Result<PagePosition, Value> {
    let number = |value: &Value| {
        value
            .as_f64()
            .filter(|number| number.is_finite())
            .ok_or_else(|| refusal("viewport_not_ready"))
    };
    let viewport = &metrics["cssLayoutViewport"];
    Ok(PagePosition {
        x: number(&viewport["pageX"])?,
        y: number(&viewport["pageY"])?,
        width: number(&viewport["clientWidth"])?,
        height: number(&viewport["clientHeight"])?,
        content_height: number(&metrics["cssContentSize"]["height"])?,
    })
}

/// The backend node id of the document's root element (`<html>`), from a
/// depth-1 `DOM.getFlattenedDocument` result.
fn document_element(flattened: &Value) -> Result<u64, Value> {
    let nodes = flattened["nodes"]
        .as_array()
        .ok_or_else(|| refusal("no_geometry"))?;
    let document = nodes
        .iter()
        .find(|node| node["nodeType"] == 9 && node.get("parentId").is_none())
        .and_then(|node| node["nodeId"].as_u64())
        .ok_or_else(|| refusal("no_geometry"))?;
    nodes
        .iter()
        .find(|node| node["nodeType"] == 1 && node["parentId"] == document)
        .and_then(|node| node["backendNodeId"].as_u64())
        .ok_or_else(|| refusal("no_geometry"))
}

/// The plain-text report of a scroll: what was asked, where the page moved,
/// and whether the page grew taller, as an infinite feed does when it loads
/// more posts.
fn scroll_report(
    asked: &str,
    page_scroll: bool,
    before: &PagePosition,
    after: &PagePosition,
) -> String {
    let mut lines = vec![asked.to_owned()];
    if (after.x, after.y) == (before.x, before.y) {
        lines.push(format!(
            "The page did not move from x {:.0}, y {:.0}.",
            before.x, before.y
        ));
        lines.push(if page_scroll {
            "It may already be at its end in that direction, or its content scrolls inside an element; scroll a ref in that element into view instead.".into()
        } else {
            "The element was already in view, or it scrolls inside an embedded frame or element.".to_owned()
        });
    } else {
        lines.push(format!(
            "The page moved from x {:.0}, y {:.0} to x {:.0}, y {:.0}; the viewport is {:.0} x {:.0} px.",
            before.x, before.y, after.x, after.y, after.width, after.height
        ));
    }
    if after.content_height > before.content_height {
        lines.push(format!(
            "The page grew from {:.0} to {:.0} px tall during the scroll: more content loaded.",
            before.content_height, after.content_height
        ));
    } else if after.content_height < before.content_height {
        lines.push(format!(
            "The page shrank from {:.0} to {:.0} px tall during the scroll.",
            before.content_height, after.content_height
        ));
    } else {
        lines.push(format!(
            "The page is {:.0} px tall, unchanged so far; content it loads after the scroll shows on the next read.",
            after.content_height
        ));
    }
    lines.join("\n")
}

/// Scroll a claimed tab: bring a printed ref into view, or move the page by
/// `direction` and `amount` CSS pixels (600 when omitted), as browser:own
/// does.
///
/// Chrome acknowledges synthetic wheel and gesture input to a background
/// page without moving it (the own browser found this, and scrolls with a
/// native call instead), and the person's Agent-group tabs are usually in
/// the background. Both forms therefore use `DOM.scrollIntoViewIfNeeded`,
/// which Chrome performs in the page itself, with no page-supplied
/// JavaScript and no trusted input events for the interaction observer to
/// count as the person's. A page scroll asks the document's root element to
/// show a viewport-sized rectangle offset by the amount from what is shown
/// now. Chrome aligns that rectangle with the viewport, which moves the page
/// by the amount, stopping at its ends. The rectangle is placed relative to
/// the root element's box, which starts at the document's origin unless the
/// page gives `<html>` a margin; the reply reports where the page actually
/// ended up.
/// Focus emulation lets a background tab draw without activating it. Keep the
/// debugger attached for two seconds after scrolling so feeds can load, then
/// read the resulting height before detach restores normal visibility.
///
/// A scroll only changes what is shown, so like browser:own it needs the
/// page's tier-1 site grant, the one a snapshot uses. Like other input it
/// acts only under the agent's last read of the tab, so a page the person
/// has used since refuses.
pub(super) async fn scroll(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    current: &Document,
) -> Result<Value, Value> {
    let reference = args["ref"].as_str();
    let snapshot = match reference {
        Some(_) => context
            .target()
            .snapshot(context.route, tab, context.connection, args)?,
        None => context
            .target()
            .latest_read(context.route, tab, context.connection)?,
    };
    current.check_observer(Some(snapshot.observer_continuity))?;
    bind_observer_continuity(snapshot.observer_continuity);
    if snapshot.document != current.committed {
        return Err(document_moved(
            false,
            &snapshot.document,
            &current.committed,
        ));
    }
    if snapshot.interaction != current.interaction {
        return Err(epoch_moved(false, current.interaction_cause.as_deref()));
    }
    let site = origin(&current.committed.url)?;
    let once = context
        .authorize_with_peer(
            &site,
            Severity::new(authorization::OBSERVE, false, false),
            BTreeSet::new(),
            context.peer_scope(&site, current.root_network()),
        )
        .await
        .map_err(static_refusal)?;
    let policy = context.navigation_policy(once.severity, &once.hazards, [&once]);
    let interaction = Some(snapshot.interaction);
    let metrics = || command("Page.getLayoutMetrics", json!({}));
    let focus = || {
        command(
            "Emulation.setFocusEmulationEnabled",
            json!({"enabled":true}),
        )
    };
    let draw = || command("Extension.wait", json!({"ms":2000}));
    // Once the scroll step has run, any later failure still reports that
    // the page may have moved.
    let scrolled = |reply: Value| prior_input(reply, true);
    let (asked, before, after, plan) = if let Some(reference) = reference {
        let shown = snapshot
            .refs
            .get(reference)
            .ok_or_else(|| refusal("ref_scope_mismatch"))?;
        let frame = &shown.frame;
        if let Some(reason) = current.unreadable_frames.get(&frame.frame_id) {
            return Err(reason.refusal());
        }
        let live = current
            .frames
            .iter()
            .find(|live| live.same_document(frame))
            .ok_or_else(|| refusal("frame_changed"))?;
        // The approval checked above is the top page's. An embedded page needs
        // its own, which can have ended since the ref was printed.
        if !frame_privacy::ReadGrants::from(&once).covers_frame(context, live) {
            let mut reply = context.peer_scope(&live.origin, live.network).refusal();
            if reply.get("remedy").is_none() {
                reply["remedy"] = json!(SCROLL_FRAME_REMEDY);
            }
            return Err(reply);
        }
        // The ref can be in an embedded frame, so only the scroll step is
        // sent to the ref's frame; the page position either side of it is
        // the top document's.
        let mut step = command(
            "DOM.scrollIntoViewIfNeeded",
            json!({"backendNodeId":shown.identity.backend_node_id}),
        );
        step["frame_id"] = json!(frame.frame_id);
        step["loader_id"] = json!(frame.loader_id);
        step["session_id"] = json!(frame.session_id);
        let plan = context
            .cdp_with_navigation_policy(
                tab,
                interaction,
                vec![metrics(), focus(), step, draw(), metrics()],
                Some(&policy),
            )
            .await?;
        let before = page_position(&plan.results[0]).map_err(scrolled)?;
        let after = page_position(&plan.results[4]).map_err(scrolled)?;
        (
            format!("Scrolled {reference} into view."),
            before,
            after,
            plan,
        )
    } else {
        let read = context
            .cdp(
                tab,
                interaction,
                vec![
                    command("DOM.enable", json!({})),
                    command(
                        "DOM.getFlattenedDocument",
                        json!({"depth":1,"pierce":false}),
                    ),
                    metrics(),
                ],
            )
            .await?;
        let root = document_element(&read.results[1])?;
        let before = page_position(&read.results[2])?;
        let scale = device_pixels_per_css_pixel(&read.results[2])?;
        let direction = args["direction"].as_str().unwrap_or_default();
        let amount = args["amount"].as_u64().unwrap_or(600);
        let distance = amount as f64;
        let (dx, dy) = match direction {
            "up" => (0.0, -distance),
            "down" => (0.0, distance),
            "left" => (-distance, 0.0),
            "right" => (distance, 0.0),
            _ => return Err(invalid("direction", "unsupported_value")),
        };
        // Chrome reads this rectangle in device pixels, not CSS pixels: on a
        // 2x display a CSS-pixel rectangle moved the page about half the
        // amount, and less on long pages. The scale comes from the same
        // layout read as the position.
        let rect = json!({
            "x": (before.x + dx) * scale,
            "y": (before.y + dy) * scale,
            "width": before.width * scale,
            "height": before.height * scale,
        });
        let plan = context
            .cdp_with_navigation_policy(
                tab,
                interaction,
                vec![
                    focus(),
                    command(
                        "DOM.scrollIntoViewIfNeeded",
                        json!({"backendNodeId":root,"rect":rect}),
                    ),
                    draw(),
                    metrics(),
                ],
                Some(&policy),
            )
            .await?;
        let after = page_position(&plan.results[3]).map_err(scrolled)?;
        (
            format!("Scrolled {direction} {amount} px."),
            before,
            after,
            plan,
        )
    };
    let mut reply = json!({
        "browser":"user","outcome":"ok","tab":tab,"input_dispatched":true,
        "connection_epoch":context.connection,"interaction_epoch":plan.interaction,
        "state_text":scroll_report(&asked, reference.is_none(), &before, &after),
    });
    if plan.popup {
        reply["popup_activated_briefly"] = json!(true);
    }
    if let Some(person) = prompts::probe(context, tab, current, Some(&once)).await {
        prompts::add(&mut reply, person);
    }
    Ok(reply)
}
