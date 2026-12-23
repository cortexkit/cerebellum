use super::*;
use crate::browser::navigation::{screenshot_clip_scale, SCREENSHOT_SCALE_STEPS};
use crate::browser::screenshot_frame::{clip_params, fits_model, PixelRegion};
use base64::Engine as _;

pub(super) const FRAME_RECTS: &str = "Extension.frameRects";
const GEOMETRY_REMEDY: &str =
    "The page has embedded content that isn't approved, and Chrome couldn't say exactly where it is, so no screenshot was sent. Take a text snapshot instead.";

fn geometry_unavailable() -> Value {
    let mut reply = refusal("screenshot_not_ready");
    reply["remedy"] = json!(GEOMETRY_REMEDY);
    reply
}

pub(super) async fn capture(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    document: &Document,
    once: &InvocationGrant,
) -> Result<Value, Value> {
    let grants = frame_privacy::ReadGrants::from(once);
    let top_origin = origin(&document.committed.url)?;
    let top_peer = context.peer_scope(&top_origin, document.root_network());
    if !grants.covers_with_peer(context, &top_origin, top_peer) {
        return Err(top_peer.refusal());
    }
    check_frame_peers(context, document, once)?;
    let hidden = frame_privacy::hidden(context, document, grants);
    let roots: Vec<_> = hidden
        .iter()
        .filter_map(|(id, name)| name.as_ref().map(|_| id))
        .collect();
    revision::require_revision(context, revision::FRAME_RECTS_MIN_REVISION).await?;
    let rect_params = json!({
        "frames":document.frames.iter().map(|frame| (&frame.frame_id, &frame.loader_id)).collect::<Vec<_>>(),
        "hidden":roots,
    });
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
    let (image, captured_scale, width, height, required_cover) = loop {
        let Some(&step) = SCREENSHOT_SCALE_STEPS.get(attempted_step) else {
            let mut reply = refusal("image_too_large");
            reply["remedy"] = json!("The screenshot exceeded the image limits even at the smallest scale (1/16 of the initial linear size). Raise max_bytes, ask for a smaller region, or request a text snapshot.");
            return Err(reply);
        };
        let scale = initial_scale * step;
        let mut params = json!({"format":"png","fromSurface":true,"captureBeyondViewport":false});
        // An unclipped surface can include scrollbars outside the CSS viewport.
        // Pin the bitmap to the same CSS bounds whenever we have to paint it.
        if region.is_some() || scale < 1.0 || !roots.is_empty() {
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
        let requested_clip = params.get("clip").cloned();
        let capture = context
            .cdp(
                tab,
                Some(document.interaction),
                vec![
                    command("Page.getLayoutMetrics", json!({})),
                    command(FRAME_RECTS, rect_params.clone()),
                    command("Page.captureScreenshot", params),
                    command(FRAME_RECTS, rect_params.clone()),
                    command("Page.getLayoutMetrics", json!({})),
                ],
            )
            .await?;
        for read in [&capture.results[0], &capture.results[4]] {
            check_screenshot_viewport(viewport, &read["cssVisualViewport"])?;
        }
        let mask = screenshot_mask(&capture.results[1], &capture.results[3], roots.len())?;
        // Chrome normally returns PNG data without a CSS rectangle; the bitmap
        // alone cannot prove its offset. If a rectangle is supplied it must
        // describe the requested clip, independent of the PNG's resolution.
        if let (Some(requested), Some(actual)) = (&requested_clip, capture.results[2].get("clip")) {
            if ["x", "y", "width", "height"]
                .into_iter()
                .any(|key| requested[key].as_f64() != actual[key].as_f64())
            {
                return Err(refusal("screenshot_not_ready"));
            }
        }
        let bitmap = capture.results[2]["data"]
            .as_str()
            .ok_or_else(|| protocol_field_error("Page.captureScreenshot", "data"))?;
        let decoded = crate::coordinate::validate_png_base64_dimensions(bitmap)
            .map_err(|_| refusal("screenshot_not_ready"))?;
        let (w, h) = (decoded.width_px(), decoded.height_px());
        let fits = fits_model(w, h);
        if fits {
            // Cover is a property of the capture decision, even if a rectangle
            // falls outside the requested crop and leaves every pixel unchanged.
            let required_cover = !matches!(&mask, Mask::Rectangles(rects) if rects.is_empty());
            let bitmap = if required_cover {
                let painted = paint_png(&decoded, frame, &mask).ok_or_else(geometry_unavailable)?;
                base64::engine::general_purpose::STANDARD.encode(painted)
            } else {
                bitmap.to_owned()
            };
            if bitmap.len() <= max_bytes {
                break (bitmap, scale, u64::from(w), u64::from(h), required_cover);
            }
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
    let top_peer = context.peer_scope(&top_origin, confirmed.root_network());
    if !grants.covers_with_peer(context, &top_origin, top_peer) {
        return Err(top_peer.refusal());
    }
    if frame_privacy::hidden(context, &confirmed, grants)
        .keys()
        .ne(hidden.keys())
    {
        return Err(geometry_unavailable());
    }
    check_frame_peers(context, &confirmed, once)?;
    if required_cover {
        crate::grant_enforcement::reply_release::covered_picture();
    }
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

#[derive(Debug, PartialEq)]
pub(super) enum Mask {
    Rectangles(Vec<[f64; 4]>),
    FullCapture,
}

pub(super) fn screenshot_mask(before: &Value, after: &Value, count: usize) -> Result<Mask, Value> {
    if !before["mappings"].is_array() || before["mappings"] != after["mappings"] {
        return Err(geometry_unavailable());
    }
    let mut full_capture = false;
    let mut rectangles = Vec::new();
    // Both samples may cover different pixels. Validate both even if one
    // already asks to black out the entire image.
    for reply in [before, after] {
        let entries = reply["rects"]
            .as_array()
            .filter(|entries| entries.len() == count)
            .ok_or_else(geometry_unavailable)?;
        for entry in entries {
            if entry.as_str() == Some("full_capture") {
                full_capture = true;
            } else {
                let [left, top, right, bottom]: [f64; 4] =
                    serde_json::from_value(entry.clone()).map_err(|_| geometry_unavailable())?;
                if ![left, top, right, bottom].into_iter().all(f64::is_finite)
                    || left >= right
                    || top >= bottom
                {
                    return Err(geometry_unavailable());
                }
                rectangles.push([left, top, right, bottom]);
            }
        }
    }
    Ok(if full_capture {
        Mask::FullCapture
    } else {
        Mask::Rectangles(rectangles)
    })
}

fn paint_png(
    png: &crate::coordinate::ValidatedPng,
    frame: crate::coordinate::TransformInputs,
    mask: &Mask,
) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(png.as_bytes());
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().ok()?;
    let mut pixels = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut pixels).ok()?;
    if info.width != png.width_px() || info.height != png.height_px() {
        return None;
    }
    let color: &[u8] = match info.color_type {
        png::ColorType::Grayscale => &[0],
        png::ColorType::GrayscaleAlpha => &[0, 255],
        png::ColorType::Rgb => &[0, 0, 0],
        png::ColorType::Rgba => &[0, 0, 0, 255],
        png::ColorType::Indexed => return None,
    };
    let pixels = &mut pixels[..info.buffer_size()];
    let rects = match mask {
        Mask::Rectangles(rects) => rects.as_slice(),
        Mask::FullCapture => {
            // A whole-capture mask is already in bitmap space, regardless of
            // the CSS clip's origin, page scale or requested subregion.
            for pixel in pixels.chunks_exact_mut(color.len()) {
                pixel.copy_from_slice(color);
            }
            &[]
        }
    };
    for &[left, top, right, bottom] in rects {
        let x = |p| (p - frame.x_input_css) * f64::from(info.width) / frame.width_input_css;
        let y = |p| (p - frame.y_input_css) * f64::from(info.height) / frame.height_input_css;
        // Round outward and include the shared edge pixel where Chrome's clip
        // and compositor may round CSS coordinates differently.
        let bounds = |start: f64, end: f64, limit: u32| {
            let limit = f64::from(limit);
            let start = (start.floor() - 1.0).clamp(0.0, limit) as usize;
            let end = (end.ceil() + 1.0).clamp(0.0, limit) as usize;
            start..end
        };
        let columns = bounds(x(left), x(right), info.width);
        for row in bounds(y(top), y(bottom), info.height) {
            let offset = row * info.line_size;
            for pixel in pixels
                [offset + columns.start * color.len()..offset + columns.end * color.len()]
                .chunks_exact_mut(color.len())
            {
                pixel.copy_from_slice(color);
            }
        }
    }
    let mut output = Vec::new();
    let mut encoder = png::Encoder::new(&mut output, info.width, info.height);
    encoder.set_color(info.color_type);
    encoder.set_depth(info.bit_depth);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(pixels).ok()?;
    writer.finish().ok()?;
    Some(output)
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
