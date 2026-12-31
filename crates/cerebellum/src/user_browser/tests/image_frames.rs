use super::*;
use cerebellum_browser::for_tests::webp_fixture::{claiming, heavy, is_lossless, LOSSLESS, LOSSY};
use std::collections::VecDeque;

const NATIVE: &str = "iVBORw0KGgoAAAANSUhEUgAAB9AAAAPoAQAAAACuJVgHAAABCklEQVR42u3BAQ0AAADCoPdPbQ8HFAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAwLcB1KUAAeq0Fz8AAAAASUVORK5CYII=";
const SCALED: &str = "iVBORw0KGgoAAAANSUhEUgAABdwAAALuAQAAAACcW+nhAAAAoElEQVR42u3BMQEAAADCoPVPbQsvoAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA+Bkp1AABPcSbcQAAAABJRU5ErkJggg==";
const REGION: &str =
    "iVBORw0KGgoAAAANSUhEUgAAACgAAAAoAQAAAACkhYXAAAAADElEQVR42mNgGFkAAADwAAE4aVpRAAAAAElFTkSuQmCC";

pub(super) fn screenshot_metrics(width: u32, height: u32) -> Value {
    json!({"cssVisualViewport":{"offsetX":0,"offsetY":0,"pageX":0,"pageY":0,"clientWidth":width,"clientHeight":height,"scale":1},
        "cssLayoutViewport":{"clientWidth":width,"clientHeight":height},
        "layoutViewport":{"clientWidth":width * 2,"clientHeight":height * 2}})
}

#[tokio::test]
async fn oversized_user_frame_and_a_region_both_hit_the_same_css_point() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    {
        let mut state = fixture.state.lock().unwrap();
        state.screenshot_metrics = Some(screenshot_metrics(1000, 500));
        // Even when Chrome returns a full native bitmap despite the requested
        // clip, no image above the delivered limits leaves the tool.
        state.screenshot_images = [NATIVE.into(), SCALED.into(), REGION.into()].into();
    }
    let (image, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    assert_eq!(image["image_width_px"], 1500, "{image}");
    assert_eq!(image["image_height_px"], 750, "{image}");
    let click = |image: &Value, x, y| json!({"browser":"user","action":"click_point","tab":tab,"snapshot_id":image["snapshot_id"],"image_width_px":image["image_width_px"],"image_height_px":image["image_height_px"],"point":{"x":x,"y":y},"intent":"click target at CSS (50,50)","severity":{"tier":2,"credential":false,"financial":false}});
    let (clicked, _) = fixture.call(1, click(&image, 75, 75), "allow_30m").await;
    assert_eq!(clicked["input_dispatched"], true, "{clicked}");
    let (region, _) = fixture.call(1, json!({"browser":"user","action":"screenshot","tab":tab,"snapshot_id":image["snapshot_id"],"region":{"x":60,"y":60,"width":30,"height":30}}), "allow_30m").await;
    assert_eq!(region["image_width_px"], 40, "{region}");
    assert_eq!(region["image_height_px"], 40, "{region}");
    let (clicked, _) = fixture.call(1, click(&region, 20, 20), "allow_30m").await;
    assert_eq!(clicked["input_dispatched"], true, "{clicked}");
    let state = fixture.state.lock().unwrap();
    let steps = state
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .collect::<Vec<_>>();
    let crop = steps
        .iter()
        .rfind(|step| step["method"] == "Page.captureScreenshot")
        .unwrap();
    assert_eq!(
        crop["params"]["clip"],
        json!({"x":40.0,"y":40.0,"width":20.0,"height":20.0,"scale":1.0})
    );
    let presses: Vec<_> = steps
        .iter()
        .filter(|step| step["params"]["type"] == "mousePressed")
        .collect();
    assert_eq!(presses.len(), 2);
    for (press, expected) in presses.into_iter().zip([50.328125, 50.25]) {
        assert_eq!(press["params"]["x"], expected);
        assert_eq!(press["params"]["y"], expected);
    }
    let hits: Vec<_> = steps
        .iter()
        .filter(|step| step["method"] == "DOM.getNodeForLocation")
        .map(|step| {
            (
                step["params"]["x"].as_f64().unwrap(),
                step["params"]["y"].as_f64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        hits,
        [
            (50.328125, 50.328125),
            (50.328125, 50.328125),
            (50.25, 50.25),
            (50.25, 50.25)
        ]
    );
}

/// The format, quality and scale of every picture Chrome was asked for.
pub(super) fn attempts(fixture: &Fixture) -> Vec<(String, Option<u64>, f64)> {
    let state = fixture.state.lock().unwrap();
    state
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .filter(|step| step["method"] == "Page.captureScreenshot")
        .map(|step| {
            let params = &step["params"];
            (
                params["format"].as_str().unwrap().to_owned(),
                params["quality"].as_u64(),
                params["clip"]["scale"].as_f64().unwrap_or(1.0),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_picture_is_lossless_then_quality_90_and_only_then_smaller() {
    let photos = heavy(300_000);
    let largest = photos.len();
    assert!(largest > 256 * 1024);
    let webp = |quality, scale| ("webp".to_owned(), Some(quality), scale);
    // What brings 3,000 by 1,500 pixels down to the model's limits.
    let fitted =
        crate::browser::navigation::screenshot_clip_scale(3000.0, 1500.0, 1.0, false).unwrap();
    for (pictures, max_bytes, asked) in [
        (vec![LOSSLESS], None, vec![webp(100, 1.0)]),
        (
            vec![&photos, LOSSY],
            None,
            vec![webp(100, 1.0), webp(90, 1.0)],
        ),
        (
            vec![&photos, &photos, LOSSY],
            None,
            vec![webp(100, 1.0), webp(90, 1.0), webp(90, 0.5)],
        ),
        (vec![&photos], Some(largest), vec![webp(100, 1.0)]),
        (
            vec![&photos, LOSSY],
            Some(largest - 1),
            vec![webp(100, 1.0), webp(90, 1.0)],
        ),
        // Too many pixels say nothing about the weight, so both corrections
        // ask for a lossless picture again.
        (
            vec![&claiming(3000, 1500), &claiming(2000, 1000), LOSSLESS],
            None,
            vec![webp(100, 1.0), webp(100, fitted), webp(100, fitted * 0.5)],
        ),
    ] {
        let fixture = Fixture::new();
        fixture.state.lock().unwrap().screenshot_images =
            pictures.iter().map(ToString::to_string).collect();
        let tab = fixture.claim(1).await;
        let mut args = json!({"browser":"user","action":"screenshot","tab":tab});
        if let Some(max_bytes) = max_bytes {
            args["max_bytes"] = json!(max_bytes);
        }
        let (reply, _) = fixture.call(1, args, "allow_30m").await;
        assert_eq!(reply["outcome"], "ok", "{max_bytes:?}");
        assert_eq!(attempts(&fixture), asked, "{max_bytes:?}");
        assert_eq!(reply["image"]["mime"], "image/webp");
        assert!(reply["image"]["data_b64"] == **pictures.last().unwrap());
        assert_eq!(reply["image"]["width_px"], 24);
        assert_eq!(reply["image"]["height_px"], 16);
        assert!(crate::browser::validate_user_browser_result("screenshot", &reply).is_ok());
    }
}

/// The real-browser jobs name a file with pictures that a headless Chrome took.
/// Anywhere else, libwebp's own lossless picture stands in for Chrome's.
#[tokio::test]
async fn chromes_webp_at_quality_100_is_lossless_and_leaves_as_it_is() {
    let (picture, size) = match std::env::var_os("CK_FRAME_MASK_FIXTURE") {
        Some(path) => {
            let pictures: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            (pictures["webp"].as_str().unwrap().to_owned(), (100, 100))
        }
        None => (LOSSLESS.to_owned(), (24, 16)),
    };
    assert!(is_lossless(
        &cerebellum_core::serde_base64::decode(&picture).unwrap()
    ));
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().screenshot_images = [picture.clone()].into();
    let tab = fixture.claim(1).await;
    let (reply, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(attempts(&fixture), [("webp".to_owned(), Some(100), 1.0)]);
    assert_eq!(
        reply["image"],
        json!({"mime":"image/webp","data_b64":picture,"width_px":size.0,"height_px":size.1})
    );
}

pub(super) fn screenshot_reply(images: &mut VecDeque<String>, command: &Value) -> Value {
    let mismatch = images
        .front()
        .is_some_and(|image| image == "mismatching-clip");
    let mut reply = json!({"data":images.pop_front().unwrap_or_else(|| "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==".into())});
    if mismatch {
        reply["data"] = json!(REGION);
        reply["clip"] = command["params"]["clip"].clone();
        reply["clip"]["x"] = json!(reply["clip"]["x"].as_f64().unwrap() + 0.25);
    }
    reply
}

#[tokio::test]
async fn a_displaced_clip_echo_does_not_issue_a_screenshot_stamp() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (image, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    fixture
        .state
        .lock()
        .unwrap()
        .screenshot_images
        .push_back("mismatching-clip".into());
    let (region, _) = fixture.call(1, json!({"browser":"user","action":"screenshot","tab":tab,"snapshot_id":image["snapshot_id"],"region":{"x":0,"y":0,"width":1,"height":1}}), "allow_30m").await;
    assert_eq!(region["reason"], "screenshot_not_ready", "{region}");
    assert!(region.get("snapshot_id").is_none());
}
