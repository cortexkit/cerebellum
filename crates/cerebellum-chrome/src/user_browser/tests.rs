use super::*;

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
async fn user_revoke_matches_only_the_callers_holder_target_and_subject() {
    use cerebellum_permissions::agent_grants::{
        older_domains, BrowserTarget, GrantHolder, GrantSubject,
    };
    let store = older_domains::Case::UserRevokeDomain.isolated();
    let caller = GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: "one".into(),
    };
    let reply = agent_enforcement::revoke_access(
        &store,
        Some(caller.clone()),
        &RevokeTarget::Domain("example.com".into()),
    )
    .await;
    assert_eq!(reply["revoked"], 1);
    let remaining = store.live_rows(None, store.now_ms()).unwrap();
    assert_eq!(remaining.len(), 4);
    assert!(!remaining.iter().any(|row| row.holder == caller
        && row.browser_target == Some(BrowserTarget::UserBrowser)
        && row.subject == GrantSubject::Domain("example.com".into())));
}

#[test]
fn only_the_extensions_closed_cause_vocabulary_reaches_a_reply() {
    for code in [
        "input.keydown.main",
        "input.beforeinput.subframe",
        "navigation.main",
        "navigation.subframe",
    ] {
        assert_eq!(recognized_cause(Some(code.into())).as_deref(), Some(code));
    }
    for code in [
        "input.focus.main",
        "input.keydown.main.extra",
        "input.keydown.sidebar",
        "navigation.https://private.example/secret",
        "typed hunter2",
    ] {
        assert_eq!(
            recognized_cause(Some(code.into())).as_deref(),
            Some("unrecognized"),
            "{code}"
        );
    }
    assert_eq!(recognized_cause(None), None);
}

#[test]
fn cause_events_are_exactly_the_ones_the_extension_observes() {
    let source = include_str!("../../../../extension/sentinel.js");
    let declared = source
        .lines()
        .find_map(|line| line.trim().strip_prefix("const types = "))
        .and_then(|list| list.strip_suffix(';'))
        .expect("sentinel.js declares its observed event types");
    let declared: Vec<String> = serde_json::from_str(declared).unwrap();
    assert_eq!(declared, counted_input::OBSERVED_INPUT_EVENTS);
}

#[test]
fn a_command_the_extension_sent_itself_is_named_only_in_chromes_own_form() {
    let error = |method: &str, message: &str| {
        command_error(&json!({"method":method,"code":-32601,"message":message}))
    };
    assert_eq!(
        error("Fetch.enable", "'Fetch.enable' wasn't found"),
        Some(
            json!({"method":"Fetch.enable","code":-32601,"message":"'Fetch.enable' wasn't found"})
        )
    );
    assert_eq!(error("https://mail.example/private", "text"), None);
    assert_eq!(command_error(&Value::Null), None);
}

#[test]
fn only_giving_the_page_focus_counts_as_nothing_sent() {
    let plan = |commands: Value| json!({"action":"cdp","focus_hold":"begin","commands":commands});
    let focus = input::focus_emulation();
    assert!(!mutating_plan(&plan(json!([focus]))));
    assert!(mutating_plan(&plan(json!([
        focus,
        command("DOM.focus", json!({}))
    ]))));
    let mut last = plan(json!([focus]));
    last["focus_hold"] = json!("end");
    assert!(mutating_plan(&last));
    assert!(!mutating_plan(&json!({"action":"release_focus","tab":"t"})));
}

#[test]
fn dom_full_filter_refusal_names_the_mode_constraint() {
    let reply = validate(
        "snapshot",
        &json!({"tab":"t","mode":"dom_full","text_filter":"alfonso"}),
    )
    .unwrap_err();
    assert_eq!(reply["detail"]["field"], "text_filter");
    assert!(
        reply["remedy"]
            .as_str()
            .unwrap_or_default()
            .contains("not accepted in dom_full"),
        "{reply}"
    );
}

/// Health says when and why a Goodbye last cost an agent its tabs, and stays
/// silent about routes that held none.
#[cfg(unix)]
#[tokio::test]
async fn health_counts_only_the_goodbyes_that_released_a_claim() {
    use crate::user_browser_bridge::{ConnectionGauges, MessageBody};
    const HEAD: Route = Route {
        channel: 1,
        epoch: 1,
    };
    for claims in [true, false] {
        let gauges: &'static ConnectionGauges = Box::leak(Box::new(ConnectionGauges::new()));
        let bridge = UserBrowserBridge::with_gauges_for_test(gauges);
        let (epoch, mut outgoing) = bridge.connect_for_policy_test();
        bridge.target().synchronize(epoch);
        let calling = bridge.clone();
        let call = tokio::spawn(async move {
            let status = json!({"version":2,"action":"status"});
            calling
                .invoke(HEAD, status, crate::CancelHandle::pending())
                .await
        });
        let attach = outgoing.recv().await.unwrap();
        assert!(matches!(attach.body, MessageBody::Attach { .. }));
        if claims {
            let claim = Arc::new(HEAD);
            bridge.target().state().claims.insert("tab".into(), claim);
        }
        bridge.goodbye(HEAD, ClaimRelease::SessionEnded);
        let goodbye = outgoing.recv().await.unwrap();
        assert_eq!(goodbye.body, MessageBody::Goodbye { route: HEAD });
        call.abort();
        let mut metrics = serde_json::Map::new();
        gauges.insert_into(&mut metrics);
        assert_eq!(metrics["userBrowserClaimReleases"], u64::from(claims));
        let reason = if claims {
            json!("session_ended")
        } else {
            Value::Null
        };
        assert_eq!(metrics["userBrowserLastClaimReleaseReason"], reason);
        assert_eq!(metrics["userBrowserClaimReleasedAtMs"].is_u64(), claims);
    }
}

#[test]
fn an_action_that_never_began_does_not_end_an_unproven_one() {
    let target = UserBrowser::new(Arc::new(StandingBrowserGrants::in_memory()));
    let route = Route {
        channel: 1,
        epoch: 1,
    };
    let budget = super::budgets::user_browser_call("click", &json!({})).unwrap();
    let execution = target.execution(route, "click", &json!({"tab":"t"}), budget);
    let busy = || target.quarantine(route, Some("t")).is_some();
    execution.begin(true);
    execution.leave_unproven();
    assert!(busy());
    execution.finish(false, true);
    assert!(busy(), "a call that only waited freed the tab");
    execution.finish(true, true);
    assert!(!busy());
}

#[test]
fn only_a_claim_that_ended_with_its_connection_is_explained_by_it() {
    let target = UserBrowser::new(Arc::new(StandingBrowserGrants::in_memory()));
    let route = |channel| Route { channel, epoch: 1 };
    let claim = |tab: &str, opened: bool| {
        let mut state = target.state();
        state.claims.insert(tab.into(), Arc::new(route(1)));
        if opened {
            state.opened.insert(tab.into());
        }
    };
    let remedy = |channel, tab: &str| {
        let reply = target.owned(route(channel), tab, 8).unwrap_err();
        reply["remedy"].as_str().map(str::to_owned)
    };
    target.synchronize(7);
    claim("handed", false);
    claim("opened", true);
    target.disconnect();
    target.synchronize(8);

    let handed = remedy(1, "handed").unwrap();
    assert!(
        handed.ends_with("Call claim_tab for this tab again."),
        "{handed}"
    );
    let opened = remedy(1, "opened").unwrap();
    // claim_tab refuses a tab that an agent opened.
    assert!(opened.ends_with("so claims have ended."), "{opened}");
    assert_eq!(
        remedy(2, "handed"),
        None,
        "another agent never had this claim"
    );
    assert_eq!(remedy(1, "never claimed"), None);

    // Claimed again and given back: the old connection explains nothing now.
    claim("handed", false);
    target.release(route(1));
    assert_eq!(remedy(1, "handed"), None);
}

#[test]
fn user_actions_require_explicit_tabs_and_closed_arguments() {
    for action in [
        "snapshot",
        "screenshot",
        "navigate",
        "click",
        "type",
        "click_point",
    ] {
        assert!(validate(action, &json!({})).is_err(), "{action}");
    }
    assert!(validate("open_tab", &json!({})).is_ok());
    assert!(validate("claim_tab", &json!({"tab":"t"})).is_ok());
    assert!(validate("close", &json!({})).is_ok());
    assert!(validate("snapshot", &json!({"tab":"t","unexpected":true})).is_err());
}

#[test]
fn snapshot_and_ref_reuse_is_scoped_to_route_tab_and_connection() {
    let target = UserBrowser::new(Arc::new(StandingBrowserGrants::in_memory()));
    let route = Route {
        channel: 1,
        epoch: 1,
    };
    let other = Route {
        channel: 2,
        epoch: 1,
    };
    let snapshot = Snapshot {
        route,
        tab: "tab1".into(),
        connection: 7,
        interaction: 2,
        observer_continuity: 0,
        document: CommittedDocument::new("https://example.com/", 1, "loader"),
        refs: BTreeMap::new(),
        outline: None,
        outline_refs: Default::default(),
        image: None,
    };
    target.synchronize(7);
    target.retain("us1".into(), snapshot);
    assert!(target
        .snapshot(route, "tab1", 7, &json!({"snapshot_id":"us1"}))
        .is_ok());
    assert!(target
        .snapshot(other, "tab1", 7, &json!({"snapshot_id":"us1"}))
        .is_err());
    assert!(target
        .snapshot(route, "tab2", 7, &json!({"snapshot_id":"us1"}))
        .is_err());
    assert!(target
        .snapshot(route, "tab1", 8, &json!({"snapshot_id":"us1"}))
        .is_err());
    assert!(target
        .snapshot(route, "tab1", 7, &json!({"snapshot_id":"own-snapshot"}))
        .is_err());
}

#[test]
fn a_post_dispatch_refusal_is_unknown_without_discarding_the_reason() {
    let reply = dispatched_outcome(prior_input(observer::unavailable(None), true));
    assert_eq!(reply["outcome"], "outcome_unknown");
    assert_eq!(reply["reason"], "observer_unavailable");
    assert_eq!(reply["input_dispatched"], true);
    assert_eq!(
        dispatched_outcome(observer::unavailable(None))["outcome"],
        "refused"
    );
    // Without the field nothing says that a plan ran.
    assert_eq!(
        dispatched_outcome(json!({"outcome":"refused"}))["outcome"],
        "refused"
    );
    assert_eq!(
        dispatched_outcome(json!({"outcome":"refused","input_dispatched":null}))["outcome"],
        "outcome_unknown"
    );
}

#[test]
fn screenshot_point_approval_result_schema_is_closed_and_never_dispatches() {
    let approved = json!({"browser":"user","outcome":"not_started",
        "detail":{"consent":"approved","ask_id":"opaque-approval"},
        "input_dispatched":false,"remedy":"Approved; call again to run it."});
    assert!(
        cerebellum_browser::browser::validate_user_browser_result("click_point", &approved).is_ok()
    );
    for (pointer, value) in [
        ("/input_dispatched", json!(true)),
        ("/input_dispatched", Value::Null),
        ("/detail/consent", json!("denied")),
        ("/detail/unreviewed", json!("page text")),
        ("/unreviewed", json!("page text")),
    ] {
        let mut invalid = approved.clone();
        if let Some(slot) = invalid.pointer_mut(pointer) {
            *slot = value;
        } else if pointer == "/detail/unreviewed" {
            invalid["detail"]["unreviewed"] = value;
        } else {
            invalid["unreviewed"] = value;
        }
        assert!(
            cerebellum_browser::browser::validate_user_browser_result("click_point", &invalid)
                .is_err(),
            "{invalid}"
        );
    }
    for required in ["detail", "input_dispatched"] {
        let mut invalid = approved.clone();
        invalid.as_object_mut().unwrap().remove(required);
        assert!(
            cerebellum_browser::browser::validate_user_browser_result("click_point", &invalid)
                .is_err(),
            "{invalid}"
        );
    }
    let mut invalid = approved;
    invalid["detail"].as_object_mut().unwrap().remove("ask_id");
    assert!(
        cerebellum_browser::browser::validate_user_browser_result("click_point", &invalid).is_err()
    );
}

#[test]
fn late_snapshot_results_cannot_restore_goodbye_handles_or_cross_connection_refs() {
    let target = UserBrowser::new(Arc::new(StandingBrowserGrants::in_memory()));
    let route = Route {
        channel: 1,
        epoch: 1,
    };
    target.synchronize(7);
    let snapshot = Snapshot {
        route,
        tab: "t".into(),
        connection: 7,
        interaction: 1,
        observer_continuity: 0,
        document: CommittedDocument::new("https://example.com/", 1, "l"),
        refs: BTreeMap::new(),
        outline: None,
        outline_refs: Default::default(),
        image: None,
    };
    // The late result belongs to work still in flight when its route ends,
    // as every published snapshot comes from inside its own call.
    let work = target.begin_work(route);
    target.end_route(route);
    target.retain("late".into(), snapshot.clone());
    assert!(target.state().snapshots.is_empty());
    target.synchronize(8);
    target.retain("old-connection".into(), snapshot);
    assert!(target.state().snapshots.is_empty());
    drop(work);
}

#[test]
fn user_result_envelopes_are_closed_and_target_tagged() {
    let valid = json!({"browser":"user","outcome":"ok","tab":"t","state_text":"page","snapshot_id":"s","interaction_epoch":1,"connection_epoch":7});
    assert!(cerebellum_browser::browser::validate_user_browser_result("snapshot", &valid).is_ok());
    let authorized = json!({"browser":"user","outcome":"ok","origin":"https://example.test","input_dispatched":false});
    assert!(
        cerebellum_browser::browser::validate_user_browser_result("open_grant", &authorized)
            .is_ok()
    );
    let mut unknown_origin = authorized.clone();
    unknown_origin["unexpected"] = json!(true);
    assert!(cerebellum_browser::browser::validate_user_browser_result(
        "open_grant",
        &unknown_origin
    )
    .is_err());

    let mut partial = valid.clone();
    partial["truncated"] = json!(true);
    partial["refs_truncated"] = json!(false);
    assert!(
        cerebellum_browser::browser::validate_user_browser_result("snapshot", &partial).is_ok()
    );
    partial["truncated"] = json!("true");
    assert!(
        cerebellum_browser::browser::validate_user_browser_result("snapshot", &partial).is_err()
    );
    let mut invalid = valid.clone();
    invalid["undeclared"] = json!(true);
    assert!(
        cerebellum_browser::browser::validate_user_browser_result("snapshot", &invalid).is_err()
    );
    let mut untagged = valid;
    untagged.as_object_mut().unwrap().remove("browser");
    assert!(
        cerebellum_browser::browser::validate_user_browser_result("snapshot", &untagged).is_err()
    );
    let cdp_error = json!({"browser":"user","outcome":"refused","reason":"cdp_error","input_dispatched":false,
        "detail":{"method":"DOM.getContentQuads","code":-32000,"message":"Could not compute content quads."}});
    assert!(cerebellum_browser::browser::validate_user_browser_result("click", &cdp_error).is_ok());
    let mut with_data = cdp_error;
    with_data["detail"]["data"] = json!("page text");
    assert!(
        cerebellum_browser::browser::validate_user_browser_result("click", &with_data).is_err()
    );
}

#[test]
fn user_plan_mutation_classification_pins_every_admitted_method() {
    let methods = [
        ("Page.getNavigationHistory", false),
        ("Page.getFrameTree", false),
        ("Page.captureScreenshot", false),
        ("Page.getLayoutMetrics", false),
        ("Accessibility.enable", false),
        ("Accessibility.getFullAXTree", false),
        ("DOM.enable", false),
        ("DOM.getFlattenedDocument", false),
        ("DOM.getOuterHTML", false),
        ("DOM.getContentQuads", false),
        ("DOM.getNodeForLocation", false),
        ("DOM.getFrameOwner", false),
        ("DOM.resolveNode", false),
        ("Runtime.enable", false),
        ("Input.dispatchMouseEvent", true),
        ("Input.dispatchKeyEvent", true),
        ("Input.insertText", true),
        ("DOM.focus", true),
        ("Emulation.setFocusEmulationEnabled", true),
        ("Extension.wait", true),
        ("Extension.settle", false),
        (typing::HAS_FOCUS_METHOD, false),
        (typing::TYPE_CLEAR_STATE_METHOD, false),
        (typing::PREPARE_TYPE_CLEAR_METHOD, true),
        ("Page.navigate", true),
    ];
    for (method, expected) in methods {
        for child in [false, true] {
            let mut command = command(method, json!({}));
            if child {
                command["frame_id"] = json!("foreign");
                command["loader_id"] = json!("foreign-loader");
                command["session_id"] = json!("child-target");
            }
            assert_eq!(
                mutating_plan(&json!({"action":"cdp", "commands":[command]})),
                expected,
                "{method}, child={child}"
            );
        }
    }
    for declaration in [
        functions::SELECT,
        functions::APPEND_CARET,
        functions::HAS_FOCUS,
        "function() { return true; }",
    ] {
        assert!(
            mutating_plan(
                &json!({"action":"cdp", "commands":[command("Runtime.callFunctionOn", json!({"functionDeclaration":declaration}))]})
            ),
            "{declaration}"
        );
    }
    for method in ["DOM.getDocument", "DOM.describeNode", "DOM.getBoxModel"] {
        assert!(!mutating_plan(
            &json!({"action":"cdp", "commands":[command(method, json!({}))]})
        ));
    }
    assert!(!mutating_plan(&json!({"action":"status"})));
    for action in ["open_tab", "claim_tab", "close", "unknown"] {
        assert!(mutating_plan(&json!({"action":action})), "{action}");
    }
    for method in [
        "DOM.newReadMethod",
        "Runtime.evaluate",
        "Target.setAutoAttach",
        "Page.createIsolatedWorld",
        "",
    ] {
        for child in [false, true] {
            let mut command = command(method, json!({}));
            if child {
                command["frame_id"] = json!("foreign");
                command["loader_id"] = json!("foreign-loader");
                command["session_id"] = json!("child-target");
            }
            assert!(
                mutating_plan(&json!({"action":"cdp", "commands":[command]})),
                "{method}, child={child}"
            );
        }
    }
    assert!(mutating_plan(
        &json!({"action":"cdp","commands":[command("Page.getFrameTree", json!({})), command("Input.insertText", json!({}))]})
    ));
}

#[test]
fn required_extension_revision_matches_the_extension_source() {
    let source = include_str!("../../../../extension/revision.mjs");
    let declared = source
        .lines()
        .find_map(|line| {
            line.strip_prefix("export const EXTENSION_REVISION = ")?
                .strip_suffix(';')
        })
        .expect("revision.mjs declares EXTENSION_REVISION");
    assert_eq!(declared.parse::<u64>().unwrap(), EXTENSION_REVISION);
}

#[test]
fn decode_errors_never_quote_reply_values() {
    let Err(error) = serde_json::from_value::<Claimed>(
        json!({"tab":"t","interaction_epoch":"page secret","connection_epoch":1}),
    ) else {
        panic!("a string epoch must not decode");
    };
    let reply = protocol_error("tab_reply", Some(&error));
    assert_eq!(
        reply["detail"],
        json!({"step":"tab_reply","problem":"wrong_type"})
    );
    assert!(!reply.to_string().contains("page secret"));
}
