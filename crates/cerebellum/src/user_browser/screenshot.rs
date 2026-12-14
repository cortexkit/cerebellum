use super::*;
use crate::browser::navigation::{screenshot_clip_scale, SCREENSHOT_SCALE_STEPS};
use crate::browser::screenshot_frame::{clip_params, fits_model, PixelRegion};

pub(super) async fn capture(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    document: &Document,
    once: &InvocationGrant,
) -> Result<Value, Value> {
    let site = origin(&document.committed.url)?;
    let peer = context.peer_scope(&site, document.root_network());
    if !context.granted_with_peer(
        &site,
        Severity::new(1, false, false),
        &BTreeSet::new(),
        Some(once),
        peer,
    ) {
        return Err(peer.refusal());
    }
    check_frame_peers(context, document, once)?;
    let metrics = context
        .cdp(
            tab,
            Some(document.interaction),
            vec![command("Page.getLayoutMetrics", json!({}))],
        )
        .await?;
    let viewport = &metrics.results[0]["cssVisualViewport"];
    let transform = viewport_transform(viewport)?;
    let region = match (args.get("region"), args.get("snapshot_id")) {
        (None, None) => None,
        (None, Some(_)) => return Err(invalid("region", "missing_field")),
        (Some(_), None) => return Err(invalid("snapshot_id", "missing_field")),
        (Some(region), Some(_)) => {
            let region = PixelRegion::parse(region)
                .ok_or_else(|| invalid("region", "wrong_type_or_range"))?;
            let source = context
                .target()
                .snapshot(context.route, tab, context.connection, args)?;
            let image = source
                .image
                .ok_or_else(|| refusal("snapshot_kind_mismatch"))?;
            if source.document != document.committed
                || source.interaction != document.interaction
                || source.observer_continuity != document.observer_continuity
            {
                return Err(read_again(false));
            }
            check_screenshot_viewport(&image.viewport, viewport)?;
            Some(
                region
                    .in_frame(image.frame, image.width as u32, image.height as u32)
                    .ok_or_else(|| invalid("region", "wrong_type_or_range"))?,
            )
        }
    };
    let frame = region.unwrap_or(transform);
    let device_scale = device_pixels_per_css_pixel(&metrics.results[0]).unwrap_or(1.0);
    let mut initial_scale = screenshot_clip_scale(
        frame.width_input_css,
        frame.height_input_css,
        device_scale,
        false,
    )
    .unwrap_or(1.0);
    let max_bytes = args["max_bytes"].as_u64().unwrap_or(262144) as usize;
    let mut attempted_step = 0;
    let mut inferred_scale = false;
    let (image, captured_scale, width, height) = loop {
        let Some(&step) = SCREENSHOT_SCALE_STEPS.get(attempted_step) else {
            let mut reply = refusal("image_too_large");
            reply["remedy"] = json!("The screenshot exceeded the image limits even at the smallest scale (1/16 of the initial linear size). Raise max_bytes, ask for a smaller region, or request a text snapshot.");
            return Err(reply);
        };
        let scale = initial_scale * step;
        let mut params = json!({"format":"png","fromSurface":true,"captureBeyondViewport":false});
        if region.is_some() || scale < 1.0 {
            let page_origin = (
                viewport["pageX"].as_f64().ok_or_else(|| {
                    protocol_field_error("Page.getLayoutMetrics", "cssVisualViewport.pageX")
                })?,
                viewport["pageY"].as_f64().ok_or_else(|| {
                    protocol_field_error("Page.getLayoutMetrics", "cssVisualViewport.pageY")
                })?,
            );
            params["clip"] = clip_params(page_origin, transform, frame, scale);
        }
        let capture = context
            .cdp(
                tab,
                Some(document.interaction),
                vec![
                    command("Page.getLayoutMetrics", json!({})),
                    command("Page.captureScreenshot", params),
                    command("Page.getLayoutMetrics", json!({})),
                ],
            )
            .await?;
        for read in [&capture.results[0], &capture.results[2]] {
            check_screenshot_viewport(viewport, &read["cssVisualViewport"])?;
        }
        let bitmap = capture.results[1]["data"]
            .as_str()
            .ok_or_else(|| protocol_field_error("Page.captureScreenshot", "data"))?;
        let decoded = crate::coordinate::validate_png_base64_dimensions(bitmap)
            .map_err(|_| refusal("screenshot_not_ready"))?;
        let (w, h) = (decoded.width_px(), decoded.height_px());
        let fits = fits_model(w, h);
        if fits && bitmap.len() <= max_bytes {
            break (bitmap.to_owned(), scale, u64::from(w), u64::from(h));
        }
        if !fits && !inferred_scale {
            // Legacy metrics can omit device-pixel dimensions. Use the actual
            // bitmap rather than assuming CSS pixels are device pixels.
            if let Some(adjust) = screenshot_clip_scale(f64::from(w), f64::from(h), 1.0, false) {
                initial_scale *= adjust;
            }
            inferred_scale = true;
        } else {
            attempted_step += 1;
        }
    };
    let confirmed = confirm(context, tab, document).await?;
    check_frame_peers(context, &confirmed, once)?;
    let id = opaque("ui");
    let mut snapshot = baseline(context, tab, document);
    snapshot.image = Some(Image {
        width,
        height,
        viewport: viewport.clone(),
        frame,
    });
    context.target().retain(id.clone(), snapshot);
    let mut reply = json!({"browser":"user","outcome":"ok","tab":tab,"snapshot_id":id,"connection_epoch":context.connection,"interaction_epoch":document.interaction,"image":{"mime":"image/png","data_b64":image,"width_px":width,"height_px":height},"image_width_px":width,"image_height_px":height,"input_dispatched":false});
    if captured_scale < 1.0 {
        reply["remedy"] = json!(format!(
            "Image scaled to {:.2}% of the native linear size ({width}×{height} pixels).",
            captured_scale * 100.0
        ));
    }
    Ok(reply)
}

fn check_frame_peers(
    context: &Context<'_>,
    document: &Document,
    grant: &InvocationGrant,
) -> Result<(), Value> {
    if context.restrict_frames(grant) {
        if !document.frame_coverage_complete {
            return Err(PeerScope::Unknown.refusal());
        }
        for frame in &document.frames {
            let site = if frame.parent_id.is_none() {
                origin(&document.committed.url)?
            } else {
                frame.origin.clone()
            };
            let peer = context.peer_scope(&site, frame.network);
            if peer != PeerScope::Eligible {
                return Err(peer.refusal());
            }
        }
    }
    Ok(())
}
