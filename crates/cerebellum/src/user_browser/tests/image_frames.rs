use super::*;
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
