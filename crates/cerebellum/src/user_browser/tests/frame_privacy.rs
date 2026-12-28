use super::*;
use crate::agent_grants::{BrowserTarget, GrantSubject};
use base64::Engine as _;

pub(super) const CHILD_URL: &str = "https://ungranted.example/secret";
const MARKER: &str = "[Embedded content from ungranted.example — not approved]";

pub(super) fn seed_child(fixture: &Fixture, level: u8) {
    agent_enforcement::seed_level(
        fixture
            .planes
            .management
            .websites
            .unified_agent_grants()
            .unwrap(),
        BrowserTarget::UserBrowser,
        GrantSubject::Origin("https://ungranted.example".into()),
        level,
    );
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum FrameChange {
    #[default]
    Stable,
    OwnerMoved,
    DocumentChanged,
}

impl FrameChange {
    pub(super) fn document_changed(self) -> bool {
        self == Self::DocumentChanged
    }
}

pub(super) fn picture_rects(command: &Value, change: FrameChange, result_index: usize) -> Value {
    let rects: Vec<_> = command["params"]["hidden"]
        .as_array()
        .unwrap()
        .iter()
        .map(|frame| {
            assert_eq!(frame, "foreign");
            if change == FrameChange::OwnerMoved && result_index > 1 {
                json!("full_capture")
            } else {
                json!([20, 20, 70, 70])
            }
        })
        .collect();
    json!({"rects": rects, "mappings":[{"frame_id":"foreign","loader_id":"child"}]})
}

#[tokio::test]
async fn old_revision_refuses_before_reading_hidden_frame_rectangles() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().child_url_override = Some(CHILD_URL.into());
    let tab = fixture.claim(1).await;
    fixture.state.lock().unwrap().extension_revision = Some(Some(17));

    let (reply, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["reason"], "extension_outdated", "{reply}");
    assert_eq!(reply["detail"]["extension_revision"], 17, "{reply}");
    assert_eq!(reply["detail"]["required_revision"], 18, "{reply}");
    assert_eq!(reply["input_dispatched"], false, "{reply}");
    assert!(
        reply["remedy"].as_str().unwrap().contains("reload"),
        "{reply}"
    );
    let state = fixture.state.lock().unwrap();
    assert_eq!(
        state
            .commands
            .iter()
            .filter(|plan| plan["action"] == "status")
            .count(),
        3
    );
    assert!(state.commands.iter().all(|plan| {
        plan["commands"]
            .as_array()
            .into_iter()
            .flatten()
            .all(|step| step["method"] != "Extension.frameRects")
    }));
}

#[tokio::test]
async fn frame_rects_terminal_reply_needs_the_new_revision() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    fixture.state.lock().unwrap().frame_change = FrameChange::OwnerMoved;
    let plan = json!({"tab":tab,"commands":[
        {"method":"Page.getLayoutMetrics","params":{}},
        {"method":"Page.getLayoutMetrics","params":{}},
        {"method":"Extension.frameRects","params":{"frames":[],"hidden":["foreign"]}}
    ]});
    let cancel = CancelHandle::pending();
    let execute = || {
        invoke(
            &fixture.planes.user_browser,
            Route {
                channel: 1,
                epoch: 1,
            },
            &cancel,
            "cdp",
            plan.clone(),
            Some(fixture.epoch),
        )
    };
    let (reply, _) = execute().await.unwrap();
    assert_eq!(
        reply["results"][2]["result"]["rects"],
        json!(["full_capture"])
    );
    fixture.state.lock().unwrap().extension_revision = Some(Some(17));
    let refused = execute().await.unwrap_err();
    assert_eq!(refused["reason"], "extension_outdated", "{refused}");
    assert_eq!(refused["detail"]["required_revision"], 18, "{refused}");
}

#[test]
fn hidden_frame_paint_covers_both_endpoint_rectangles() {
    let before = json!({"rects":[[0, 0, 3, 3]], "mappings":[]});
    let after = json!({"rects":[[4, 4, 7, 7]], "mappings":[]});
    assert_eq!(
        screenshot::screenshot_mask(&before, &after, 1).unwrap(),
        screenshot::Mask::Rectangles(vec![[0., 0., 3., 3.], [4., 4., 7., 7.]])
    );
}

#[test]
fn hidden_frame_paint_refuses_a_document_change_between_geometry_reads() {
    let before =
        json!({"rects":[[0, 0, 3, 3]], "mappings":[{"frame_id":"foreign","loader_id":"first"}]});
    let after =
        json!({"rects":[[0, 0, 7, 7]], "mappings":[{"frame_id":"foreign","loader_id":"second"}]});
    let refused = screenshot::screenshot_mask(&before, &after, 1).unwrap_err();
    assert_eq!(refused["reason"], "screenshot_not_ready", "{refused}");
}

#[test]
fn full_capture_marker_does_not_skip_validation_of_either_sample() {
    let full = json!({"rects":["full_capture"], "mappings":[]});
    let rect = json!({"rects":[[0, 0, 3, 3]], "mappings":[]});
    for (before, after) in [(&full, &rect), (&rect, &full)] {
        assert_eq!(
            screenshot::screenshot_mask(before, after, 1).unwrap(),
            screenshot::Mask::FullCapture
        );
    }
    for invalid in [
        json!({"rects":["full_capture"]}),
        json!({"rects":["full_capture"], "mappings":[{"frame_id":"changed"}]}),
        json!({"rects":[], "mappings":[]}),
        json!({"rects":[null], "mappings":[]}),
        json!({"rects":[{"full_capture":true}], "mappings":[]}),
        json!({"rects":[[0,0,3]], "mappings":[]}),
        json!({"rects":[[0,0,0,3]], "mappings":[]}),
    ] {
        let refused = screenshot::screenshot_mask(&full, &invalid, 1).unwrap_err();
        assert_eq!(refused["reason"], "screenshot_not_ready", "{invalid}");
    }
}

#[tokio::test]
async fn unapproved_frame_is_hidden_across_text_modes_and_filters() {
    let fixture = Fixture::new();
    {
        let mut state = fixture.state.lock().unwrap();
        state.child_url_override = Some(CHILD_URL.into());
        state.outer_html.insert(("main".into(), 1), (
            "<main>top markup<iframe srcdoc='inline private child'>fallback private child</iframe></main>"
        ).into());
    }
    let tab = fixture.claim(1).await;
    for mode in ["actionable", "ax", "dom_full"] {
        let (reply, _) = fixture
            .call(
                1,
                json!({"browser":"user","action":"snapshot","tab":tab,"mode":mode}),
                "allow_30m",
            )
            .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.contains(MARKER), "{mode}: {text}");
        assert!(!text.contains("Child message"), "{mode}: {text}");
        assert!(!text.contains("child field value"), "{mode}: {text}");
        assert!(!text.contains("private child"), "{mode}: {text}");
    }
    let (filtered, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"snapshot","tab":tab,"text_filter":"Child message"}),
            "allow_30m",
        )
        .await;
    assert_eq!(filtered["outcome"], "ok", "{filtered}");
    let text = filtered["state_text"].as_str().unwrap();
    assert!(text.contains(MARKER), "{text}");
    assert!(!fixture
        .state
        .lock()
        .unwrap()
        .captures
        .contains(&"foreign".into()));
}

#[tokio::test]
async fn action_readback_never_repeats_a_frame_whose_approval_was_revoked() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().child_url_override = Some(CHILD_URL.into());
    let store = fixture
        .planes
        .management
        .websites
        .unified_agent_grants()
        .unwrap();
    let child = agent_enforcement::seed_level(
        store,
        BrowserTarget::UserBrowser,
        GrantSubject::Origin("https://ungranted.example".into()),
        authorization::OBSERVE,
    );
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert!(snapshot["state_text"]
        .as_str()
        .unwrap()
        .contains("Child message"));
    store.revoke(&child, store.now_ms()).unwrap();
    let (reply, cards) = fixture
        .call(
            1,
            click(&tab, &snapshot, &reference(&snapshot, "Go")),
            "deny",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert!(cards.is_empty());
    let text = reply["state_text"].as_str().unwrap();
    assert!(text.contains(MARKER), "{text}");
    assert!(!text.contains("Child message"), "{text}");
}

#[tokio::test]
async fn a_ref_in_an_embedded_page_scrolls_only_while_that_page_is_approved() {
    for revoked in [false, true] {
        let fixture = Fixture::new();
        fixture.state.lock().unwrap().child_url_override = Some(CHILD_URL.into());
        let store = fixture
            .planes
            .management
            .websites
            .unified_agent_grants()
            .unwrap();
        let child = agent_enforcement::seed_level(
            store,
            BrowserTarget::UserBrowser,
            GrantSubject::Origin("https://ungranted.example".into()),
            authorization::OBSERVE,
        );
        let tab = fixture.claim(1).await;
        let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
        let target = reference(&snapshot, "Child go");
        if revoked {
            store.revoke(&child, store.now_ms()).unwrap();
        }
        let args = json!({"browser":"user","action":"scroll","tab":tab,"ref":target});
        let (reply, cards) = fixture.call(1, args, "deny").await;
        assert!(cards.is_empty(), "{cards:?}");
        assert_eq!(scroll_steps(&fixture).is_empty(), revoked, "{reply}");
        if revoked {
            assert_eq!(reply["outcome"], "refused", "{reply}");
            assert_eq!(reply["reason"], "landing_site_not_authorized", "{reply}");
            assert_eq!(reply["input_dispatched"], false, "{reply}");
            assert!(!reply.to_string().contains("ungranted.example"), "{reply}");
        } else {
            assert_eq!(reply["outcome"], "ok", "{reply}");
        }
    }
}

#[tokio::test]
async fn separately_approved_cross_origin_fields_are_readable_and_zoomable() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().child_url_override = Some(CHILD_URL.into());
    seed_child(&fixture, authorization::OBSERVE);
    let tab = fixture.claim(1).await;
    let (snapshot, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
    assert!(snapshot["omitted_frames"].is_null());
    let text = snapshot["state_text"].as_str().unwrap();
    assert!(text.contains("Child message"));
    assert!(text.contains("child field value"));
    assert!(!text.contains("FOREIGN"));
    for label in ["Child message", "Embedded page"] {
        let (zoom, cards) = fixture.call(1, json!({"browser":"user","action":"snapshot","tab":tab,"zoom":reference(&snapshot,label)}), "deny").await;
        assert_eq!(zoom["outcome"], "ok", "{zoom}");
        assert!(cards.is_empty());
        assert!(zoom["state_text"]
            .as_str()
            .unwrap()
            .contains("Child message"));
    }
    let state = fixture.planes.user_browser.target().state();
    let retained = &state.snapshots[snapshot["snapshot_id"].as_str().unwrap()];
    assert!(retained
        .refs
        .values()
        .any(
            |reference| reference.frame.parent_id.as_deref() == Some("main")
                && reference.frame.frame_id == "foreign"
                && reference.frame.session_id == "child-target"
        ));
}

#[tokio::test]
async fn public_and_domain_grants_cover_only_their_approved_frame_origins() {
    for (subject, origin, visible) in [
        (
            GrantSubject::Domain("example.com".into()),
            "https://child.example.com",
            true,
        ),
        (GrantSubject::AllSites, "https://example.net", true),
        (GrantSubject::AllSites, "https://192.168.1.1", false),
        (GrantSubject::AllSites, "https://example.net:8443", false),
    ] {
        let fixture = Fixture::new();
        {
            let mut state = fixture.state.lock().unwrap();
            state.child_url_override = Some(origin.into());
            state.main_peer = Some("8.8.8.8");
            state.child_peer = Some("8.8.4.4");
        }
        agent_enforcement::seed_level(
            fixture
                .planes
                .management
                .websites
                .unified_agent_grants()
                .unwrap(),
            BrowserTarget::UserBrowser,
            subject,
            authorization::OBSERVE,
        );
        let tab = fixture.claim(1).await;
        let (snapshot, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert!(cards.is_empty());
        assert_eq!(snapshot["outcome"], "ok", "{snapshot}");
        assert_eq!(
            snapshot["state_text"]
                .as_str()
                .unwrap()
                .contains("Child message"),
            visible,
            "{origin}: {snapshot}"
        );
    }
}

const MIXED_CHILD_ORIGIN: &str = "https://example.org";

fn mixed_site_fixture() -> Fixture {
    let fixture = Fixture::new();
    let store = fixture
        .planes
        .management
        .websites
        .unified_agent_grants()
        .unwrap();
    for subject in [
        GrantSubject::Origin("https://example.com".into()),
        GrantSubject::AllSites,
    ] {
        agent_enforcement::seed_level(store, BrowserTarget::UserBrowser, subject, 1);
    }
    {
        let mut state = fixture.state.lock().unwrap();
        state.child_url_override = Some(format!("{MIXED_CHILD_ORIGIN}/secret"));
        state.main_peer = Some("8.8.8.8");
    }
    fixture
}

fn approve_mixed_child(fixture: &Fixture) {
    agent_enforcement::seed_level(
        fixture
            .planes
            .management
            .websites
            .unified_agent_grants()
            .unwrap(),
        BrowserTarget::UserBrowser,
        GrantSubject::Origin(MIXED_CHILD_ORIGIN.into()),
        authorization::OBSERVE,
    );
}

#[tokio::test]
async fn mixed_site_grants_filter_child_snapshot_text_by_its_own_peer() {
    for (peer, explicit, visible) in [
        (Some("10.0.0.4"), false, false),
        (None, false, false),
        (Some("8.8.4.4"), false, true),
        (Some("10.0.0.4"), true, true),
        (None, true, true),
    ] {
        let fixture = mixed_site_fixture();
        if explicit {
            approve_mixed_child(&fixture);
        }
        fixture.state.lock().unwrap().child_peer = peer;
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert!(cards.is_empty(), "{peer:?}: {cards:?}");
        assert_eq!(reply["outcome"], "ok", "{peer:?}: {reply}");
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.contains("Go"), "{peer:?}: {text}");
        assert_eq!(text.contains("Child message"), visible, "{peer:?}: {text}");
        assert_eq!(
            text.contains("child field value"),
            visible,
            "{peer:?}: {text}"
        );
        if !visible {
            assert_eq!(reply["omitted_frames"], 1, "{peer:?}: {reply}");
            assert!(
                text.contains("[Embedded content from example.org — not approved]"),
                "{text}"
            );
        }
    }
}

const LANDED_ORIGIN: &str = "https://example.net";

#[derive(Clone, Copy, Debug)]
enum Arrival {
    /// The first document read after the click finds the new page before its
    /// interaction observer is ready.
    ObserverMissing,
    /// The page navigates after the landing check has passed, just before the
    /// read that fills the reply.
    AfterTheLandingCheck,
}

/// Click on a page with its own approval while "all public sites" is also
/// approved, and land on another public name connected to `peer`.
async fn land_after_a_click(
    arrival: Arrival,
    peer: Option<&'static str>,
    approve_landing: bool,
) -> (Value, Vec<String>) {
    let fixture = Fixture::new();
    let store = fixture
        .planes
        .management
        .websites
        .unified_agent_grants()
        .unwrap();
    let mut subjects = vec![
        (GrantSubject::Origin("https://example.com".into()), 2),
        (GrantSubject::AllSites, 1),
    ];
    if approve_landing {
        subjects.push((GrantSubject::Origin(LANDED_ORIGIN.into()), 1));
    }
    for (subject, level) in subjects {
        agent_enforcement::seed_level(store, BrowserTarget::UserBrowser, subject, level);
    }
    {
        let mut state = fixture.state.lock().unwrap();
        state.top_level_only = true;
        state.main_peer = peer;
    }
    let tab = fixture.claim(1).await;
    let (page, cards) = fixture.snapshot(1, &tab, "deny").await;
    assert_eq!(page["outcome"], "ok", "{page}");
    assert!(cards.is_empty(), "{cards:?}");
    {
        let mut state = fixture.state.lock().unwrap();
        let url = format!("{LANDED_ORIGIN}/landed");
        match arrival {
            Arrival::ObserverMissing => {
                state.landing_before_read = Some((1, url));
                state.observer_missing_after_click = 1;
            }
            Arrival::AfterTheLandingCheck => state.landing_before_read = Some((2, url)),
        }
        let mut landed = ax();
        landed["nodes"][1]["name"]["value"] = json!("Landed secret");
        state.ax_override = Some(landed);
        state.captures.clear();
    }
    let request = click(&tab, &page, &reference(&page, "Go"));
    let (reply, cards) = fixture.call(1, request, "deny").await;
    assert_eq!(reply["input_dispatched"], true, "{reply}");
    assert!(cards.is_empty(), "{cards:?}");
    let state = fixture.state.lock().unwrap();
    assert!(state.landing_before_read.is_none(), "the page never landed");
    assert!(state.tabs[&tab].url.starts_with(LANDED_ORIGIN));
    (reply, state.captures.clone())
}

async fn check_landing(arrival: Arrival) {
    for (peer, approve_landing, readable) in [
        (Some("10.0.0.4"), false, false),
        (None, false, false),
        (Some("8.8.8.8"), false, true),
        // An approval of the site itself doesn't depend on its address.
        (Some("10.0.0.4"), true, true),
        (None, true, true),
    ] {
        let case = format!("{arrival:?}, peer {peer:?}, site approved {approve_landing}");
        let (reply, captures) = land_after_a_click(arrival, peer, approve_landing).await;
        let text = reply.to_string();
        assert_eq!(text.contains("Landed secret"), readable, "{case}: {reply}");
        // The landing check names the site it refuses. A page that comes after
        // the check is refused by the read, which names nothing.
        let named = readable || matches!(arrival, Arrival::ObserverMissing);
        assert_eq!(text.contains("example.net"), named, "{case}: {reply}");
        assert!(readable || !text.contains("/landed"), "{case}: {reply}");
        assert_eq!(!captures.is_empty(), readable, "{case}: {captures:?}");
        assert_eq!(
            reply.get("snapshot_id").is_some(),
            readable,
            "{case}: {reply}"
        );
    }
}

#[tokio::test]
async fn a_landed_page_without_an_observer_is_read_only_if_its_own_peer_allows_it() {
    check_landing(Arrival::ObserverMissing).await;
}

#[tokio::test]
async fn a_second_navigation_after_the_landing_check_is_read_only_if_its_own_peer_allows_it() {
    check_landing(Arrival::AfterTheLandingCheck).await;
}

/// The page's text is read between two document reads. The second one can
/// report a different connected address for the same document.
#[tokio::test]
async fn a_landed_page_whose_peer_changes_while_it_is_read_is_left_out_of_the_reply() {
    for (peer, readable) in [
        (Some("10.0.0.4"), false),
        (None, false),
        (Some("8.8.4.4"), true),
    ] {
        let fixture = mixed_site_fixture();
        let tab = fixture.claim(1).await;
        {
            let mut state = fixture.state.lock().unwrap();
            state.top_level_only = true;
            state.tabs.get_mut(&tab).unwrap().url = format!("{LANDED_ORIGIN}/landed");
            state.main_peer_after_capture = Some(peer);
        }
        let facts = fixture.planes.routes.get(1, 1).unwrap();
        let route = Route {
            channel: 1,
            epoch: 1,
        };
        let services = fixture.planes.chrome_services();
        let context = Context {
            waited_for_revoke_drain: Default::default(),
            planes: &services,
            facts: &facts,
            route,
            inbound: route,
            cancel: CancelHandle::pending(),
            connection: fixture.epoch,
            action: "snapshot",
            key: None,
        };
        // The reply is built under the approval of the page that was clicked,
        // which is not the page the tab shows now.
        let result = crate::grant_enforcement::scope(CancelHandle::pending(), async {
            let clicked = context
                .authorize(
                    "https://example.com",
                    Severity::new(1, false, false),
                    Default::default(),
                )
                .await
                .unwrap();
            assert!(!clicked.is_all_sites());
            let document = context.observed_document(&tab).await.unwrap();
            capture(
                &context,
                &tab,
                &json!({}),
                &document,
                (&clicked).into(),
                None,
            )
            .await
        })
        .await;
        if readable {
            let page = result.unwrap();
            assert!(page["state_text"].as_str().unwrap().contains("Go"));
        } else {
            let refused = result.unwrap_err();
            assert_eq!(
                refused["reason"], "landing_site_not_authorized",
                "{refused}"
            );
        }
    }
}

/// Chrome's renderer reports a child frame's origin. A report that doesn't
/// match the frame's URL must hide the frame without failing the page read.
#[tokio::test]
async fn a_child_frame_cannot_claim_an_origin_its_url_does_not_have() {
    for (url, reported, visible) in [
        (CHILD_URL, "https://example.com", false),
        (CHILD_URL, "https://approved.example", false),
        (
            "https://approved.example/frame",
            "https://example.com",
            false,
        ),
        (
            "https://approved.example/frame",
            "https://approved.example",
            true,
        ),
        // A sandboxed document has no origin that a site approval can name.
        ("https://approved.example/frame", "null", false),
        ("about:srcdoc", "https://example.com", true),
        ("about:blank", "https://example.com", true),
        ("about:srcdoc", "https://approved.example", false),
        ("about:blank", "https://approved.example", false),
        ("data:text/html,hello", "https://approved.example", false),
    ] {
        let case = format!("{url} reported as {reported}");
        let fixture = Fixture::new();
        let store = fixture
            .planes
            .management
            .websites
            .unified_agent_grants()
            .unwrap();
        for origin in ["https://example.com", "https://approved.example"] {
            agent_enforcement::seed_level(
                store,
                BrowserTarget::UserBrowser,
                GrantSubject::Origin(origin.into()),
                authorization::OBSERVE,
            );
        }
        {
            let mut state = fixture.state.lock().unwrap();
            state.child_url_override = Some(url.into());
            state.child_security_origin = Some(reported);
        }
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture.snapshot(1, &tab, "deny").await;
        assert!(cards.is_empty(), "{case}: {cards:?}");
        assert_eq!(reply["outcome"], "ok", "{case}: {reply}");
        let text = reply["state_text"].as_str().unwrap();
        assert!(text.contains("Go"), "{case}: {text}");
        assert_eq!(text.contains("Child message"), visible, "{case}: {text}");
        assert_eq!(text.contains("— not approved]"), !visible, "{case}: {text}");
    }
}

pub(super) fn red_png(size: u32) -> String {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, size, size);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&[255, 0, 0].repeat((size * size) as usize))
        .unwrap();
    writer.finish().unwrap();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The colours of a JPEG, as rows of RGB pixels.
fn jpeg_rows(jpeg: Vec<u8>) -> Vec<Vec<[u8; 3]>> {
    use cerebellum_computer::app_state::image::{jpeg_dimensions, ImageMapping, ReleasedImage};
    let (width, height) = jpeg_dimensions(&jpeg).unwrap();
    let window = (f64::from(width), f64::from(height));
    let picture = ReleasedImage {
        window_id: "picture".into(),
        window_frame: [0.0, 0.0, window.0, window.1],
        jpeg,
        width_px: width,
        height_px: height,
        mapping: ImageMapping::for_window((0.0, 0.0), window, (width, height), (width, height))
            .unwrap(),
    };
    let decoded =
        cerebellum_computer::app_state::picture_text::PictureTextInput::from_released(&picture)
            .unwrap()
            .decode()
            .unwrap();
    decoded
        .bgra
        .chunks_exact(width as usize * 4)
        .map(|row| {
            row.as_chunks::<4>()
                .0
                .iter()
                .map(|bgra| [bgra[2], bgra[1], bgra[0]])
                .collect()
        })
        .collect()
}

pub(super) fn pixel(reply: &Value, x: usize, y: usize) -> [u8; 3] {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(reply["image"]["data_b64"].as_str().unwrap())
        .unwrap();
    if bytes.starts_with(&[0xff, 0xd8]) {
        // JPEG rounds: pure red comes back as [254, 0, 0].
        return jpeg_rows(bytes)[y][x].map(|channel| match channel {
            0..=8 => 0,
            247.. => 255,
            between => between,
        });
    }
    let mut reader = png::Decoder::new(bytes.as_slice()).read_info().unwrap();
    let mut bytes = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut bytes).unwrap();
    let channels = info.color_type.samples();
    assert!(matches!(channels, 3 | 4));
    bytes[y * info.line_size + channels * x..][..3]
        .try_into()
        .unwrap()
}

#[tokio::test]
async fn mixed_site_grants_filter_child_screenshot_pixels_by_its_own_peer() {
    for (peer, explicit, child_pixel) in [
        (Some("10.0.0.4"), false, [0, 0, 0]),
        (None, false, [0, 0, 0]),
        (Some("8.8.4.4"), false, [255, 0, 0]),
        (Some("10.0.0.4"), true, [255, 0, 0]),
        (None, true, [255, 0, 0]),
    ] {
        let fixture = mixed_site_fixture();
        if explicit {
            approve_mixed_child(&fixture);
        }
        {
            let mut state = fixture.state.lock().unwrap();
            state.screenshot_metrics = Some(image_frames::screenshot_metrics(100, 100));
            state.child_peer = peer;
            state.screenshot_images.push_back(red_png(100));
        }
        let tab = fixture.claim(1).await;
        let (reply, cards) = fixture
            .call(
                1,
                json!({"browser":"user","action":"screenshot","tab":tab}),
                "deny",
            )
            .await;
        assert!(cards.is_empty(), "{peer:?}: {cards:?}");
        assert_eq!(reply["outcome"], "ok", "{peer:?}: {reply}");
        assert_eq!(pixel(&reply, 10, 10), [255, 0, 0], "{peer:?}");
        assert_eq!(pixel(&reply, 40, 35), child_pixel, "{peer:?}");
    }
}

#[tokio::test]
async fn unapproved_frame_pixels_are_blank_in_the_viewport_and_region() {
    let fixture = Fixture::new();
    let inputs = std::env::var_os("CK_FRAME_MASK_FIXTURE")
        .map(|path| serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap());
    let whole_png = inputs
        .as_ref()
        .map_or_else(|| red_png(100), |v| v["whole"].as_str().unwrap().into());
    let region_png = inputs
        .as_ref()
        .map_or_else(|| red_png(50), |v| v["region"].as_str().unwrap().into());
    if inputs.is_some() {
        assert_eq!(
            pixel(&json!({"image":{"data_b64":whole_png}}), 40, 35),
            [0, 255, 0],
            "the real capture must contain the child pixel before painting"
        );
    }
    {
        let mut state = fixture.state.lock().unwrap();
        state.child_url_override = Some(CHILD_URL.into());
        state.screenshot_metrics = Some(image_frames::screenshot_metrics(100, 100));
        state.screenshot_images = [whole_png, region_png, red_png(100)].into();
    }
    let tab = fixture.claim(1).await;
    let whole = json!({"browser":"user","action":"screenshot","tab":tab});
    let (image, _) = fixture.call(1, whole.clone(), "allow_30m").await;
    assert_eq!(image["outcome"], "ok", "{image}");
    assert_eq!(pixel(&image, 40, 35), [0, 0, 0]);
    assert_eq!(pixel(&image, 10, 10), [255, 0, 0]);
    let clip = fixture
        .state
        .lock()
        .unwrap()
        .commands
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .find(|step| step["method"] == "Page.captureScreenshot")
        .unwrap()["params"]["clip"]
        .clone();
    assert_eq!(
        clip,
        json!({"x":0.0,"y":0.0,"width":100.0,"height":100.0,"scale":1.0})
    );
    let (region, _) = fixture.call(1, json!({"browser":"user","action":"screenshot","tab":tab,"snapshot_id":image["snapshot_id"],"region":{"x":45,"y":45,"width":50,"height":50}}), "deny").await;
    assert_eq!(region["outcome"], "ok", "{region}");
    assert_eq!(pixel(&region, 0, 0), [0, 0, 0]);
    assert_eq!(pixel(&region, 30, 30), [255, 0, 0]);
    fixture.state.lock().unwrap().frame_change = FrameChange::OwnerMoved;
    let (masked, _) = fixture.call(1, whole, "deny").await;
    assert_eq!(masked["outcome"], "ok", "{masked}");
    assert_eq!(pixel(&masked, 40, 35), [0, 0, 0]);
    assert_eq!(pixel(&masked, 10, 10), [0, 0, 0]);

    // Replay the real retry through the tool, not just the rectangle decoder.
    // Both the private green child and the public red background must go.
    if let Some(inputs) = inputs {
        let expired = &inputs["expired"];
        let raw = json!({"image":{"data_b64":expired["image"]}});
        assert_eq!(pixel(&raw, 5, 5), [0, 255, 0]);
        assert_eq!(pixel(&raw, 35, 35), [255, 0, 0]);
        {
            let mut state = fixture.state.lock().unwrap();
            state.frame_change = FrameChange::Stable;
            state.screenshot_samples = [expired["before"].clone(), expired["after"].clone()].into();
            state.screenshot_images = [expired["image"].as_str().unwrap().into()].into();
        }
        let (reply, _) = fixture
            .call(
                1,
                json!({"browser":"user", "action":"screenshot", "tab":tab,
                    "snapshot_id":masked["snapshot_id"], "region":{"x":45,"y":45,"width":50,"height":50}}),
                "deny",
            )
            .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        let state = fixture.state.lock().unwrap();
        assert!(state.screenshot_samples.is_empty() && state.screenshot_images.is_empty());
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(reply["image"]["data_b64"].as_str().unwrap())
            .unwrap();
        assert_eq!(jpeg_rows(bytes), vec![vec![[0, 0, 0]; 50]; 50]);
    }
}

#[tokio::test]
async fn whole_capture_blackout_covers_a_panned_scaled_viewport_and_region() {
    let fixture = Fixture::new();
    let inputs = std::env::var_os("CK_FRAME_MASK_FIXTURE")
        .map(|path| serde_json::from_slice::<Value>(&std::fs::read(path).unwrap()).unwrap());
    let mut metrics = image_frames::screenshot_metrics(100, 100);
    metrics["cssVisualViewport"] = inputs.as_ref().map_or_else(
        || json!({"offsetX":25,"offsetY":30,"pageX":25,"pageY":30,"clientWidth":100,"clientHeight":100,"scale":2}),
        |v| v["pannedViewport"].clone(),
    );
    let whole_png = inputs.as_ref().map_or_else(
        || red_png(100),
        |v| {
            assert_eq!(v["pannedRects"], json!(["full_capture"]));
            let png = v["panned"].as_str().unwrap();
            assert_ne!(pixel(&json!({"image":{"data_b64":png}}), 20, 20), [0, 0, 0]);
            png.to_owned()
        },
    );
    {
        let mut state = fixture.state.lock().unwrap();
        state.child_url_override = Some(CHILD_URL.into());
        state.screenshot_metrics = Some(metrics);
        state.frame_change = FrameChange::OwnerMoved;
        state.screenshot_images = [whole_png, red_png(20)].into();
    }
    let tab = fixture.claim(1).await;
    let (whole, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    assert_eq!(whole["outcome"], "ok", "{whole}");
    let (w, h) = (
        whole["image_width_px"].as_u64().unwrap(),
        whole["image_height_px"].as_u64().unwrap(),
    );
    let (region, _) = fixture.call(1, json!({"browser":"user","action":"screenshot","tab":tab,"snapshot_id":whole["snapshot_id"],"region":{"x":w-20,"y":h-20,"width":20,"height":20}}), "deny").await;
    for image in [whole, region] {
        assert_eq!(image["outcome"], "ok", "{image}");
        let w = image["image_width_px"].as_u64().unwrap() as usize;
        let h = image["image_height_px"].as_u64().unwrap() as usize;
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_eq!(pixel(&image, x, y), [0, 0, 0], "pixel at {x},{y}");
        }
    }
}

#[tokio::test]
async fn a_picture_with_a_covered_part_leaves_as_a_jpeg_black_up_to_the_edge() {
    let fixture = Fixture::new();
    {
        let mut state = fixture.state.lock().unwrap();
        state.child_url_override = Some(CHILD_URL.into());
        state.screenshot_metrics = Some(image_frames::screenshot_metrics(100, 100));
        state.screenshot_images = [red_png(100)].into();
    }
    let tab = fixture.claim(1).await;
    let (reply, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["image"]["mime"], "image/jpeg");
    assert_eq!(
        image_frames::attempts(&fixture),
        [("png".to_owned(), None, 1.0)]
    );
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(reply["image"]["data_b64"].as_str().unwrap())
        .unwrap();
    // The extension reports the frame at 20 to 70 pixels. The cover reaches one
    // pixel further, and JPEG may shift colours a little next to that edge.
    for (y, row) in jpeg_rows(bytes).into_iter().enumerate() {
        for (x, [red, green, blue]) in row.into_iter().enumerate() {
            let (inside, near) = (20..70, 18..72);
            if inside.contains(&x) && inside.contains(&y) {
                assert!(red.max(green).max(blue) <= 40, "{x},{y} shows {red}");
            } else if !near.contains(&x) || !near.contains(&y) {
                assert!(red >= 215 && green.max(blue) <= 40, "{x},{y} lost its red");
            }
        }
    }
}
