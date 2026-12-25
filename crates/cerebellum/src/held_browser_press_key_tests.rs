use super::*;

async fn read_input(
    planes: &Planes,
    field_attributes: &[&str],
    override_action: Option<&str>,
) -> Value {
    read_input_at(
        planes,
        "https://example.com",
        field_attributes,
        override_action,
    )
    .await
}

async fn read_input_at(
    planes: &Planes,
    origin: &str,
    field_attributes: &[&str],
    override_action: Option<&str>,
) -> Value {
    read_control_at(planes, origin, "input", field_attributes, override_action).await
}

pub(crate) async fn read_control_at(
    planes: &Planes,
    origin: &str,
    tag: &str,
    field_attributes: &[&str],
    override_action: Option<&str>,
) -> Value {
    let identity = &planes.routes.get(8, 3).unwrap().identity;
    let field = BackendNodeIdentity::new("target", "frame", 42).unwrap();
    let mut button = json!(["type", "submit"]);
    if let Some(url) = override_action {
        button = json!(["type", "submit", "formaction", url, "formmethod", "get"]);
    }
    let dom = json!({"nodes":[
        {"nodeId":1,"backendNodeId":1,"nodeType":9,"nodeName":"#document","localName":"","nodeValue":""},
        {"nodeId":2,"backendNodeId":2,"parentId":1,"nodeType":1,"nodeName":"FORM","localName":"form","attributes":["action","/submit","method","post"]},
        {"nodeId":42,"backendNodeId":42,"parentId":2,"nodeType":1,"nodeName":tag.to_ascii_uppercase(),"localName":tag,"attributes":field_attributes},
        {"nodeId":43,"backendNodeId":43,"parentId":2,"nodeType":1,"nodeName":"BUTTON","localName":"button","attributes":button}
    ]});
    let classification = crate::browser::navigation::classify_flattened_document(
        dom.as_object().unwrap(),
        &field,
        0,
        origin,
    )
    .unwrap();
    let submit = BackendNodeIdentity::new("target", "frame", 43).unwrap();
    let submit_classification = crate::browser::navigation::classify_flattened_document(
        dom.as_object().unwrap(),
        &submit,
        0,
        origin,
    )
    .unwrap();
    let refs = [
        (field, classification, "e1", "textbox"),
        (submit, submit_classification, "e2", "button"),
    ];
    let ax = refs
        .iter()
        .map(|(_, _, reference, role)| AxRecord {
            depth: 0,
            role: (*role).into(),
            name: (*role).into(),
            value: None,
            reference: Some((*reference).into()),
        })
        .collect::<Vec<_>>();
    let refs = refs
        .into_iter()
        .map(|(node, classification, reference, role)| RefRecord {
            frame_document: None,
            captured: SnapshotRef::new(reference, role, role, 0).unwrap(),
            frame_path: vec!["frame".into()],
            backend_identity: Some(node),
            raw_role: None,
            raw_name: None,
            classification: Ok(Box::new(classification)),
        })
        .collect();
    planes
        .browser
        .retain_text_snapshot(
            identity,
            SnapshotKind::Ax,
            &ax,
            None,
            refs,
            4096,
            Some(CommittedDocument::new(origin, 1, "loader")),
        )
        .await
        .unwrap()
}

pub(crate) fn key(read: &Value, reference: &str, key: &str, call: &str) -> Value {
    json!({"name":"browser_use","call_key":call,"arguments":{"action":"press_key","ref":reference,"snapshot_id":read["snapshot_id"],"key":key}})
}

pub(crate) fn model_body(reply: &Value) -> &Value {
    reply.get("structuredContent").unwrap_or(reply)
}

#[tokio::test]
async fn agent_native_multiline_enter_needs_edit() {
    use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject};
    use crate::authorization::{COMPOSE, MUTATE_REVERSIBLE};

    // The browser does not allow unapproved public input on a non-default port.
    // This isolates the permissions granted by the Browse and Edit site choices.
    const ORIGIN: &str = "https://example.com:8443";
    for level in [COMPOSE, MUTATE_REVERSIBLE] {
        let (planes, consent, page, _) = fixture().await;
        *page.url.lock().unwrap() = ORIGIN.into();
        let route = planes.routes.get(8, 3).unwrap();
        let holder = crate::permission_scope::authorizing_holder(&route).unwrap();
        let store = planes.management.agent_grants();
        let now = store.now_ms();
        store
            .upsert(
                AgentGrant {
                    id: String::new(),
                    holder,
                    subject: GrantSubject::Origin(ORIGIN.into()),
                    browser_target: Some(BrowserTarget::AgentProfile),
                    machine_uuid: store.machine_uuid().unwrap().into(),
                    granted_at_ms: now,
                    expires_at_ms: None,
                    card_ref: Some("previous-answer".into()),
                    max_level: level,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: None,
                },
                now,
            )
            .unwrap();
        let live = store.live_rows(None, now).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].max_level, level);
        let read = read_control_at(&planes, ORIGIN, "textarea", &[], None).await;
        let reply =
            decode(exchange(&planes, 9, 3, key(&read, "e1", "enter", "textarea-enter")).await);
        if level == COMPOSE {
            assert_eq!(
                page.inputs.load(Ordering::SeqCst),
                0,
                "Browse dispatched Enter: {reply}"
            );
            assert_held(&reply, "consent");
            consent.feed(json!([answered("browser-card", "deny")]));
            let refused = late_key(&planes, 9, "textarea-enter").await;
            assert_eq!(
                refused["entries"][0]["detail"]["consent"], "denied",
                "{refused}"
            );
            assert_eq!(page.inputs.load(Ordering::SeqCst), 0);
        } else {
            assert_eq!(model_body(&reply)["outcome"], "ok", "{reply}");
            assert_eq!(page.inputs.load(Ordering::SeqCst), 1);
        }
    }
}

#[tokio::test]
async fn rollback_browse_dispatches_tab_but_a_held_editing_key_needs_edit() {
    use crate::cingulate_client::live_call::{CallHold, LiveCall};
    use crate::management::BrowserGrantChoice::SiteThirtyMinutes;
    use crate::website_access::WebsiteAccessOffer::{Browse, Edit};
    // The browser permits ordinary interaction without a grant on public
    // sites, but not on non-default ports. Both calls must use a site row here.
    const ORIGIN: &str = "https://example.com:8443";
    struct Held;
    impl CallHold for Held {
        fn held(&self) -> bool {
            true
        }
    }
    let (planes, consent, page, _) = fixture().await;
    detached(&consent, "browser-card");
    *page.url.lock().unwrap() = ORIGIN.into();
    let head = planes.routes.get(8, 3).unwrap();
    let identity = &head.identity;
    let holder = crate::permission_scope::minting_holder(&head).unwrap();
    let profile = crate::browser_signed_in::SignedInDomains::profile_name(identity);
    planes
        .signed_in
        .initialize_profile(holder.agent_id(), &profile, "rollback-profile", true)
        .unwrap();
    planes
        .signed_in
        .record(holder.agent_id(), &profile, ORIGIN)
        .unwrap();
    assert!(planes
        .signed_in
        .is_signed_in(holder.agent_id(), &profile, ORIGIN));
    let seen = |event: &browser::Operation| {
        matches!(
            event,
            browser::Operation::CdpInputPress | browser::Operation::CdpInputRelease
        )
    };
    let live = LiveCall::new(crate::permission_scope::card_stamp(&head), Arc::new(Held)).unwrap();
    let mut session = planes.consent.session(&live).await.unwrap();
    let store = planes.management.agent_grants();
    for (id, offer) in [("browser-card", Browse), ("edit-card", Edit)] {
        let (_, question) = planes
            .management
            .open_in_call_browser_grant(
                &identity.conversation_key,
                vec![ORIGIN.into()],
                vec![],
                Some(2),
                Some(holder.agent_id()),
            )
            .await
            .unwrap();
        let mut question = question.unwrap();
        question.bind_holder(Some(holder.clone())).unwrap();
        question.freeze_browser_fixture(offer, vec![SiteThirtyMinutes]);
        let (actual, _) = browser_consent::raise(
            &planes.management,
            &planes.consent,
            &live,
            &mut session,
            browser_consent::WebsiteTiming::InAdvance,
            &question,
            true,
            false,
        )
        .await
        .unwrap();
        assert_eq!(actual, id);
        let raised_at = planes
            .consent
            .raised(id)
            .unwrap()
            .lifecycle
            .raised_at_ms
            .unwrap();
        let answer_at = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
            loop {
                let now = store.now_ms();
                if now > raised_at {
                    break now;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let mut answer = answered_accepted(&planes, id, "allow_30m");
        answer["answered_at_ms"] = json!(answer_at);
        consent.feed(json!([answer]));
        crate::computer_grants::tests::drain_call(&planes, 8, 3).await;
        let rows = store.live_rows(None, store.now_ms()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].max_level, offer.severity().tier);

        let read = read_input_at(&planes, ORIGIN, &["type", "text"], None).await;
        if offer == Browse {
            let tab =
                decode(exchange(&planes, 9, 3, key(&read, "e1", "tab", "rollback-tab")).await);
            assert_eq!(model_body(&tab)["outcome"], "ok", "{tab}");
            consent.raises("edit-requested");
            let edit = decode(
                exchange(
                    &planes,
                    9,
                    3,
                    key(&read, "e1", "backspace", "rollback-browse"),
                )
                .await,
            );
            assert_held(&edit, "consent");
            assert_eq!(
                page.inputs.load(Ordering::SeqCst),
                1,
                "Browse only dispatched Tab"
            );
            let request = consent.cards().pop().unwrap();
            assert!(
                request["options"].as_array().unwrap().iter().any(|option| {
                    option["id"] == "allow_30m"
                        && option["detail"] == "Edit: Browse, type and change form fields. Ends early if Browser and Computer Use restarts."
                }),
                "{request}"
            );
            consent.feed(json!([answered("edit-requested", "deny")]));
            let refused = late_key(&planes, 9, "rollback-browse").await;
            assert_eq!(
                refused["entries"][0]["detail"]["consent"], "denied",
                "{refused}"
            );
            detach(&consent, "edit-card");
        } else {
            let before = planes.browser.operation_log().await.len();
            let edit = decode(
                exchange(
                    &planes,
                    9,
                    3,
                    key(&read, "e1", "backspace", "rollback-edit"),
                )
                .await,
            );
            assert_eq!(model_body(&edit)["outcome"], "ok", "{edit}");
            assert_eq!(page.inputs.load(Ordering::SeqCst), 2);
            let operations = planes.browser.operation_log().await;
            let events = operations[before..]
                .iter()
                .filter_map(|(_, event)| seen(event).then_some(event))
                .collect::<Vec<_>>();
            assert_eq!(
                events,
                [
                    &browser::Operation::CdpInputPress,
                    &browser::Operation::CdpInputRelease
                ]
            );
            assert!(planes
                .browser
                .journal_export_for_test()
                .await
                .contains("\"key\":\"backspace\""));
        }
    }
}

#[tokio::test]
async fn own_press_key_enter_submits_after_approval() {
    let (planes, consent, page, _) = fixture().await;
    let read = read_input(&planes, &["type", "search"], None).await;
    let call = key(&read, "e1", "enter", "enter-search");
    assert_held(&decode(exchange(&planes, 9, 3, call).await), "consent");
    assert_eq!(page.submits.load(Ordering::SeqCst), 0);
    consent.feed(json!([answered_accepted(
        &planes,
        "browser-card",
        "allow_30m"
    )]));
    let reply = late_key(&planes, 9, "enter-search").await;
    let result = &reply["entries"][0]["result"]["structuredContent"];
    assert_eq!(result["outcome"], "ok", "{reply}");
    assert_eq!(result["navigation"], "main_frame", "{reply}");
    assert_eq!(page.submits.load(Ordering::SeqCst), 1);
    let journal = planes.browser.journal_export_for_test().await;
    assert!(journal.contains("\"key\":\"enter\""));
    assert!(journal.contains("\"intent_redacted\":\"press enter\""));
    let line = journal
        .lines()
        .find(|line| line.contains("\"key\":\"enter\""))
        .unwrap();
    let old_entry = journal::assert_legacy_key_entry(line);
    assert_eq!(old_entry.capability, Some(journal::Capability::Click));
    assert_eq!(old_entry.intent_redacted.as_deref(), Some("press enter"));
}

#[tokio::test]
async fn own_press_key_enter_and_click_disclose_the_same_credential_hazard() {
    let mut cards = Vec::new();
    for enter in [false, true] {
        let (planes, consent, page, _) = fixture().await;
        let read = read_input(&planes, &["type", "password"], None).await;
        let call = if enter {
            key(&read, "e1", "enter", "sign-in")
        } else {
            json!({"name":"browser_use","call_key":"sign-in","arguments":{"action":"click","ref":"e2","snapshot_id":read["snapshot_id"],"intent":"submit","severity":{"tier":4,"credential":true,"financial":false}}})
        };
        assert_held(&decode(exchange(&planes, 9, 3, call).await), "consent");
        assert_eq!(page.inputs.load(Ordering::SeqCst), 0);
        cards.push(consent.cards().pop().unwrap());
    }
    assert!(cards[1].to_string().contains("sign-in"), "{:?}", cards[1]);
    assert_eq!(cards[0]["facts"], cards[1]["facts"]);
}

#[tokio::test]
async fn own_press_key_refuses_password_edits_invalid_keys_and_unread_pages() {
    let (planes, _, page, _) = fixture().await;
    let read = read_input(&planes, &["type", "password"], None).await;
    for name in ["backspace", "delete", "up", "down"] {
        let refused = decode(exchange(&planes, 9, 3, key(&read, "e1", name, name)).await);
        assert_eq!(
            model_body(&refused)["detail"]["reason_code"],
            "credential_field",
            "{refused}"
        );
    }
    let invalid = decode(exchange(&planes, 9, 3, key(&read, "e1", "f12", "bad-key")).await);
    assert_eq!(model_body(&invalid)["detail"]["field"], "key", "{invalid}");
    let stale = decode(exchange(&planes, 9, 3, key(&read, "e999", "tab", "old-ref")).await);
    assert_eq!(model_body(&stale)["outcome"], "ref_not_found", "{stale}");
    let tab = decode(exchange(&planes, 9, 3, key(&read, "e1", "tab", "tab")).await);
    assert_eq!(model_body(&tab)["outcome"], "ok", "{tab}");
    assert_eq!(page.inputs.load(Ordering::SeqCst), 1);
    *page.url.lock().unwrap() = "https://example.com/person-moved".into();
    page.document_replaced.store(1, Ordering::SeqCst);
    let moved = decode(exchange(&planes, 9, 3, key(&read, "e1", "tab", "page-moved")).await);
    assert_eq!(model_body(&moved)["outcome"], "stale_snapshot", "{moved}");
    assert_eq!(page.inputs.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn own_press_key_refuses_payment_month_edits_without_focusing() {
    let (planes, _, page, _) = fixture().await;
    let read = read_input(
        &planes,
        &["type", "number", "autocomplete", "cc-exp-month"],
        None,
    )
    .await;
    for name in [
        "up",
        "down",
        "left",
        "right",
        "page_up",
        "page_down",
        "home",
        "end",
        "backspace",
        "delete",
    ] {
        let reply = decode(exchange(&planes, 9, 3, key(&read, "e1", name, name)).await);
        assert_eq!(
            model_body(&reply)["detail"]["reason_code"],
            "payment_field",
            "{name}: {reply}"
        );
    }
    // The browser process handles both focus and dispatch; neither should start.
    assert_eq!(page.inputs.load(Ordering::SeqCst), 0);
    for (count, name) in [(1, "tab"), (2, "escape")] {
        let reply = decode(exchange(&planes, 9, 3, key(&read, "e1", name, name)).await);
        assert_eq!(model_body(&reply)["outcome"], "ok", "{name}: {reply}");
        assert_eq!(page.inputs.load(Ordering::SeqCst), count);
    }
}

/// The key was sent, so the reply mustn't read as if it had been refused, or the Fonso
/// presses it again.
#[tokio::test]
async fn own_press_key_on_a_filled_page_that_came_back_is_reported_as_sent() {
    let (planes, _, page, _) = fixture().await;
    let read = read_input(&planes, &["type", "text"], None).await;
    let identity = &planes.routes.get(8, 3).unwrap().identity;
    planes
        .browser
        .note_filled_page_for_test(identity, "loader")
        .await;
    let reply = decode(exchange(&planes, 9, 3, key(&read, "e1", "tab", "tab")).await);
    assert_eq!(page.inputs.load(Ordering::SeqCst), 1);
    let reply = model_body(&reply);
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(
        reply["state_text"],
        "Sent; no change on the page yet. Don't repeat the action; read the page again.\nThe page could not be read after input. Take a snapshot before acting again.\n",
        "{reply}"
    );
    assert!(!reply.to_string().contains(PAGE_TEXT), "{reply}");
}
