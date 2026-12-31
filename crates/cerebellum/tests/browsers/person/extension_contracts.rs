fn assert_outdated(reply: &Value, found: Value) {
    assert_outdated_for(reply, found, EXTENSION_REVISION);
}

/// The same for an operation that has a minimum of its own.
fn assert_outdated_for(reply: &Value, found: Value, required: u64) {
    assert_eq!(reply["outcome"], "refused", "{reply}");
    assert_eq!(reply["reason"], "extension_outdated", "{reply}");
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap()
            .contains("open chrome://extensions, turn on Developer mode and press Update"),
        "{reply}"
    );
    assert_eq!(reply["detail"]["extension_revision"], found, "{reply}");
    assert_eq!(reply["detail"]["required_revision"], required, "{reply}");
    assert!(crate::browser::validate_user_browser_result("snapshot", reply).is_ok());
}

#[tokio::test]
async fn an_old_revision_reply_is_extension_outdated_not_protocol_error() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    // Every field the reply types require is present, so only the revision
    // check can refuse this read.
    fixture.state.lock().unwrap().extension_revision = Some(Some(MINIMUM_EXTENSION_REVISION - 1));
    let (reply, cards) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_outdated(&reply, json!(MINIMUM_EXTENSION_REVISION - 1));
    assert!(cards.is_empty(), "no site card before a usable read");
    assert!(reply.get("state_text").is_none());
}

#[tokio::test]
async fn a_missing_revision_is_outdated_for_every_extension_action() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    {
        // The live failure: an extension copy from before the observer
        // fields omits them and sends no revision at all.
        let mut state = fixture.state.lock().unwrap();
        state.extension_revision = Some(None);
        state.drop_plan_reply_field = Some("observer_continuity");
    }
    let snapshot = json!({"browser":"user","action":"snapshot","tab":tab});
    let screenshot = json!({"browser":"user","action":"screenshot","tab":tab});
    let navigate = json!({"browser":"user","action":"navigate","tab":tab,"url":"https://example.com/","intent":"read","severity":{"tier":1,"credential":false,"financial":false}});
    let open = json!({"browser":"user","action":"open_tab"});
    // The double refuses this one; an unstamped refusal is outdated too.
    let claim_outside = json!({"browser":"user","action":"claim_tab","tab":"outside"});
    for args in [snapshot, screenshot, navigate, open, claim_outside] {
        let (reply, _) = fixture.call(1, args.clone(), "allow_30m").await;
        assert_outdated(&reply, Value::Null);
        assert_ne!(reply["reason"], "protocol_error", "{args}");
    }
}

#[tokio::test]
async fn status_reports_an_outdated_or_newer_extension_before_any_action() {
    let fixture = Fixture::new();
    let status = json!({"browser":"user","action":"status"});
    fixture.state.lock().unwrap().extension_revision = Some(None);
    let (reply, _) = fixture.call(1, status.clone(), "allow_30m").await;
    assert_outdated(&reply, Value::Null);
    fixture.state.lock().unwrap().extension_revision = Some(Some(EXTENSION_REVISION + 1));
    let (reply, _) = fixture.call(1, status.clone(), "allow_30m").await;
    assert_eq!(reply["reason"], "extension_newer", "{reply}");
    assert!(reply["remedy"]
        .as_str()
        .unwrap()
        .contains("newer than Browser and Computer Use"));
    assert_eq!(
        reply["detail"]["extension_revision"],
        EXTENSION_REVISION + 1
    );
    fixture.state.lock().unwrap().extension_revision = None;
    let (reply, _) = fixture.call(1, status, "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(reply["connected"], true);
    // Status names the revision of the extension copy Chrome is running.
    assert_eq!(reply["extension_revision"], EXTENSION_REVISION, "{reply}");
    assert!(crate::browser::validate_user_browser_result("status", &reply).is_ok());
}

#[tokio::test]
async fn status_shows_the_installed_revision_but_checks_use_the_stamped_one() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (page, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let status = json!({"browser":"user","action":"status"});
    let click = click(&tab, &page, &reference(&page, "Go"));

    // A newer extension stamps this service's revision and works as before.
    fixture.state.lock().unwrap().installed_revision = Some(EXTENSION_REVISION + 5);
    let (reply, _) = fixture.call(1, status.clone(), "allow_30m").await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(
        reply["extension_revision"],
        EXTENSION_REVISION + 5,
        "{reply}"
    );
    assert!(reply.get("installed_revision").is_none(), "{reply}");
    assert!(crate::browser::validate_user_browser_result("status", &reply).is_ok());

    // One that stamps a revision below what a click needs gets no click, however
    // new it says it is.
    fixture.state.lock().unwrap().extension_revision =
        Some(Some(NAVIGATION_GUARD_MIN_REVISION - 1));
    let (reply, _) = fixture.call(1, click, "allow_30m").await;
    assert_eq!(reply["reason"], "extension_outdated", "{reply}");
    assert_eq!(
        reply["detail"]["extension_revision"],
        NAVIGATION_GUARD_MIN_REVISION - 1,
        "{reply}"
    );
    assert!(fixture.state.lock().unwrap().inputs.is_empty());

    // Some operations ask for a status first, whose reply carries both numbers.
    fixture.state.lock().unwrap().extension_revision =
        Some(Some(revision::PRESENT_MIN_REVISION - 1));
    let present = json!({"browser":"user","action":"present","tab":tab});
    let (reply, _) = fixture.call(1, present, "allow_30m").await;
    assert_eq!(reply["reason"], "extension_outdated", "{reply}");
}

#[tokio::test]
async fn an_undecodable_current_reply_names_the_step_and_missing_field() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    fixture.state.lock().unwrap().drop_plan_reply_field = Some("observer_available");
    let (reply, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert_eq!(reply["reason"], "protocol_error", "{reply}");
    assert_eq!(
        reply["detail"],
        json!({"step":"cdp_reply","field":"observer_available","problem":"missing_field"})
    );
    assert!(crate::browser::validate_user_browser_result("snapshot", &reply).is_ok());
}

#[tokio::test]
async fn open_tab_with_a_url_asks_for_the_site_then_opens_blank_and_navigates() {
    let fixture = Fixture::new();
    let before = fixture.state.lock().unwrap().tabs.len();
    let (refused, cards) = fixture
        .call(
            1,
            json!({"browser":"user","action":"open_tab","url":"https://example.com/start"}),
            "deny",
        )
        .await;
    assert_ne!(refused["outcome"], "ok", "{refused}");
    assert_eq!(cards.len(), 1, "the site is asked about before opening");
    assert_eq!(fixture.state.lock().unwrap().tabs.len(), before);
    assert!(
        sent(&fixture, "open_tab").is_empty(),
        "a denied site opens no tab"
    );

    let (opened, cards) = fixture
        .call(
            1,
            json!({"browser":"user","action":"open_tab","url":"https://example.com/start"}),
            "allow_30m",
        )
        .await;
    assert_eq!(opened["outcome"], "ok", "{opened}");
    assert_eq!(cards.len(), 1);
    assert_eq!(
        cards[0]["scope"]["origins"],
        json!(["https://example.com"]),
        "{cards:?}"
    );
    let tab = opened["tab"].as_str().unwrap();
    assert_eq!(opened["settled"], false);
    let opens = sent(&fixture, "open_tab");
    assert_eq!(opens.len(), 1);
    assert!(
        opens[0].get("url").is_none(),
        "the tab opens blank: {}",
        opens[0]
    );
    let state = fixture.state.lock().unwrap();
    assert_eq!(state.tabs[tab].url, "https://example.com/start");
    assert_eq!(
        state.tabs[tab].owner,
        Some(Route {
            channel: 1,
            epoch: 1
        })
    );
    assert!(state.commands.iter().any(|plan| plan["commands"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|step| step["method"] == "Page.navigate"
            && step["params"]["url"] == "https://example.com/start")));
}

#[tokio::test]
async fn open_tab_with_a_url_checks_the_landing_site_and_names_the_opened_tab() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().redirect = Some("https://ungranted.example/private".into());
    let (reply, cards) = fixture
        .call(
            1,
            json!({"browser":"user","action":"open_tab","url":"https://example.com/go"}),
            "allow_30m",
        )
        .await;
    assert_eq!(reply["reason"], "landing_site_not_authorized", "{reply}");
    assert_eq!(cards.len(), 1);
    let tab = reply["tab"]
        .as_str()
        .expect("the refusal names the opened tab");
    assert!(fixture.state.lock().unwrap().tabs.contains_key(tab));
    assert!(fixture.state.lock().unwrap().captures.is_empty());
}

#[tokio::test]
async fn user_browser_settle_waits_before_taking_a_snapshot_or_screenshot() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (read, _) = fixture
        .call(
            1,
            json!({"browser":"user","action":"snapshot","tab":tab,"wait":"none"}),
            "allow_30m",
        )
        .await;
    assert_eq!(read["outcome"], "ok", "{read}");
    fixture.state.lock().unwrap().settled = true;
    let before = fixture.state.lock().unwrap().commands.len();
    for action in ["snapshot", "screenshot"] {
        let (reply, cards) = fixture
            .call(
                1,
                json!({"browser":"user","action":action,"tab":tab,"wait":"settle"}),
                "allow_30m",
            )
            .await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(reply["settled"], true, "{reply}");
        assert!(cards.is_empty());
    }
    let state = fixture.state.lock().unwrap();
    let observes = state.commands[before..]
        .iter()
        .flat_map(|plan| plan["commands"].as_array().into_iter().flatten())
        .filter(|command| command["method"] == settle::METHOD)
        .collect::<Vec<_>>();
    assert_eq!(observes.len(), 2);
    assert!(observes
        .iter()
        .all(|command| command["params"]["quiet_ms"] == crate::browser::QUIET_MS));
}

/// The settlement note in a person's-browser read's text projection.
const SETTLEMENT_NOTE: &str = "Page settlement was not confirmed.";

/// Make channel 1's reader declare tool-result/v1, so its replies arrive as the
/// model reads them: text parts plus the structured reply.
fn read_tool_result_v1(fixture: &Fixture) {
    let mut facts = fixture.planes.test_routes().get(1, 1).unwrap();
    facts.consumer_capabilities =
        vec![cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()];
    fixture.planes.test_routes().insert(1, 1, facts);
}

/// A tool-result/v1 reply's text parts, joined.
fn content_text(result: &Value) -> String {
    result["content"]
        .as_array()
        .unwrap_or_else(|| panic!("not a tool-result/v1 reply: {result}"))
        .iter()
        .filter(|part| part["type"] == "text")
        .map(|part| part["text"].as_str().unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A snapshot reply without the fields that differ between two reads of an
/// unchanged page: the snapshot's id and the text whose header names it.
fn without_snapshot_identity(reply: &Value) -> Value {
    let mut reply = reply.clone();
    let fields = reply.as_object_mut().unwrap();
    assert!(fields.remove("snapshot_id").is_some(), "{reply}");
    assert!(fields.remove("state_text").is_some());
    reply
}

#[tokio::test]
async fn the_settlement_note_prints_on_a_tabs_first_read_after_each_claim() {
    let fixture = Fixture::new();
    read_tool_result_v1(&fixture);
    let claim = json!({"browser":"user","action":"claim_tab","tab":"handed"});
    let (claimed, _) = fixture.call(1, claim.clone(), "allow_30m").await;
    let tab = claimed["structuredContent"]["tab"]
        .as_str()
        .unwrap_or_else(|| panic!("{claimed}"))
        .to_owned();
    let (first, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let (second, cards) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert!(cards.is_empty());
    let first_text = content_text(&first);
    let second_text = content_text(&second);
    assert!(first_text.contains(SETTLEMENT_NOTE), "{first_text}");
    assert!(
        first_text.contains("Page settlement is not observed on the person's browser."),
        "{first_text}"
    );
    assert!(!second_text.contains(SETTLEMENT_NOTE), "{second_text}");
    assert!(!second_text.contains("not observed"), "{second_text}");
    assert!(
        second_text.contains("Go"),
        "the page itself still prints: {second_text}"
    );
    // Only the settlement text lines go: neither structured reply repeats the
    // fixed note, and apart from the snapshot's identity they match.
    for reply in [&first, &second] {
        let structured = &reply["structuredContent"];
        assert_eq!(structured["outcome"], "ok", "{reply}");
        assert!(structured.get("settled").is_none(), "{reply}");
        assert!(structured.get("settlement_reason").is_none(), "{reply}");
        assert!(crate::browser::validate_user_browser_result("snapshot", structured).is_ok());
    }
    assert_eq!(
        without_snapshot_identity(&first["structuredContent"]),
        without_snapshot_identity(&second["structuredContent"])
    );

    // Claiming the tab again starts over: its next read prints the note.
    let (reclaimed, _) = fixture.call(1, claim, "allow_30m").await;
    assert_eq!(
        reclaimed["structuredContent"]["outcome"], "ok",
        "{reclaimed}"
    );
    let (third, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert!(content_text(&third).contains(SETTLEMENT_NOTE), "{third}");
}

/// A route whose reader takes the raw JSON reply gets the same reply on a
/// tab's first and later reads: leaving the note out never adds, drops or
/// changes a field.
#[tokio::test]
async fn a_legacy_reader_gets_the_same_raw_reply_on_every_read_of_a_tab() {
    let fixture = Fixture::new();
    let tab = fixture.claim(1).await;
    let (first, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    let (second, _) = fixture.snapshot(1, &tab, "allow_30m").await;
    assert!(first.get("content").is_none(), "{first}");
    assert_eq!(first["settled"], false, "{first}");
    assert_eq!(
        without_snapshot_identity(&first),
        without_snapshot_identity(&second)
    );
    assert!(crate::browser::validate_user_browser_result("snapshot", &second).is_ok());
}

/// Two reads in flight at once on different tabs: the read of a tab already
/// read once leaves the note out, and the first read of the other tab keeps
/// it, so one call's request to omit the note never reaches another call.
#[tokio::test]
async fn concurrent_reads_omit_the_note_only_on_a_tabs_second_read() {
    let fixture = Fixture::new();
    read_tool_result_v1(&fixture);
    fixture.state.lock().unwrap().tabs.insert(
        "handed-two".into(),
        DoubleTab {
            owner: None,
            handed: true,
            group: true,
            url: "https://example.com/two".into(),
            loader: 1,
            interaction: 1,
        },
    );
    let mut tabs = Vec::new();
    for handed in ["handed", "handed-two"] {
        let (claimed, _) = fixture
            .call(
                1,
                json!({"browser":"user","action":"claim_tab","tab":handed}),
                "allow_30m",
            )
            .await;
        tabs.push(
            claimed["structuredContent"]["tab"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let (read_once, _) = fixture.snapshot(1, &tabs[0], "allow_30m").await;
    assert!(
        content_text(&read_once).contains(SETTLEMENT_NOTE),
        "{read_once}"
    );
    // Delay every plan's reply so both reads are in flight together.
    fixture.state.lock().unwrap().plan_delay = Duration::from_millis(50);
    let again = fixture.start(1, snapshot_args(&tabs[0]), "allow_30m");
    let other = fixture.start(1, snapshot_args(&tabs[1]), "allow_30m");
    let other = fixture.finish(other).await;
    let again = fixture.finish(again).await;
    assert_eq!(again["structuredContent"]["outcome"], "ok", "{again}");
    assert_eq!(other["structuredContent"]["outcome"], "ok", "{other}");
    assert!(!content_text(&again).contains(SETTLEMENT_NOTE), "{again}");
    assert!(content_text(&other).contains(SETTLEMENT_NOTE), "{other}");
    assert!(again["structuredContent"].get("settled").is_none());
    assert!(other["structuredContent"].get("settled").is_none());
}

/// The person's-browser screenshot leaves with a handle whose bytes are exactly
/// the WebP the reply carried, and that handle resolves.
#[tokio::test]
async fn a_person_browser_screenshot_carries_a_resolvable_handle() {
    let fixture = Fixture::new();
    fixture.state.lock().unwrap().screenshot_images =
        [cerebellum_browser::for_tests::webp_fixture::LOSSLESS.to_owned()].into();
    let tab = fixture.claim(1).await;
    let frame = fixture
        .finish_frame(fixture.start(
            1,
            json!({"browser":"user","action":"screenshot","tab":tab}),
            "allow_30m",
        ))
        .await;
    let reply: Value = serde_json::from_slice(&frame.body).unwrap();
    // The route's reply may be a tool-result wrapper; the screenshot is its
    // structured content.
    let reply = reply.get("structuredContent").cloned().unwrap_or(reply);
    assert_eq!(reply["outcome"], "ok", "{reply}");
    let handle = reply["image_handle"]
        .as_str()
        .unwrap_or_else(|| panic!("no handle on the screenshot: {reply}"))
        .to_owned();
    let shown = cerebellum_core::serde_base64::decode(reply["image"]["data_b64"].as_str().unwrap())
        .unwrap();
    // The fixture binds its routes under this stamp's scope ref.
    let scope = crate::computer_grants::tests::stamp("test-project").scope_ref;
    let resolved = fixture
        .planes
        .image_handle_store()
        .resolve_for_test(&handle, &[scope.as_str()], crate::wall_clock_ms())
        .unwrap_or_else(|| panic!("the handle did not resolve"));
    let head_length = u32::from_be_bytes(resolved.body[..4].try_into().unwrap()) as usize;
    let head: Value = serde_json::from_slice(&resolved.body[4..4 + head_length]).unwrap();
    assert_eq!(head["content_type"], "image/webp");
    assert_eq!(reply["image"]["mime"], "image/webp");
    assert_eq!(&resolved.body[4 + head_length..], shown.as_slice());
}
