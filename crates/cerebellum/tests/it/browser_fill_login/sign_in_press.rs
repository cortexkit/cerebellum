//! One question for a sign-in: the approval of a saved login also covers one
//! press of the button that sends the filled form, and nothing else.
//!
//! The clicks go through the production driver, so the page double counts real
//! `Input.dispatchMouseEvent` commands. The fixture's site approval covers
//! ordinary clicks and typing but not sending a login, so a press that no login
//! allows puts a card before the person.

use super::*;
use crate::image_resolve_v2::{answer_scope_describe, live_scope, scope_of};
use subc_protocol::scope::{ParentState, ScopeAttributes, ScopeKind, ScopeStamp};

const BUTTON: u64 = 14;
const EXTRA: u64 = 30;
const COVERED: &str =
    "The person's approval of this login also covers pressing this form's sign-in button once.";

fn element(id: u64, parent: u64, tag: &'static str, attributes: &[&str]) -> Element {
    named(id, parent, tag, "", attributes)
}

fn named(
    id: u64,
    parent: u64,
    tag: &'static str,
    name: &'static str,
    attributes: &[&str],
) -> Element {
    Element {
        id,
        parent,
        tag,
        name,
        attributes: attributes.iter().map(|&text| text.into()).collect(),
    }
}

fn words(attributes: &[&str]) -> Vec<String> {
    attributes.iter().map(|&text| text.into()).collect()
}

/// A page with a sign-in form that is sent to its own site.
fn sign_in_page() -> Page {
    Page {
        form_attributes: words(&["method", "post", "action", "/session"]),
        more: vec![named(BUTTON, FORM, "button", "Sign in", &[])],
        real_clicks: true,
        typing_works: true,
        ..Page::default()
    }
}

fn page_with(change: impl FnOnce(&mut Page)) -> Page {
    let mut page = sign_in_page();
    change(&mut page);
    page
}

/// A vault whose permission was given for signing in.
fn vault() -> VaultState {
    VaultState {
        sign_in: Some(json!(true)),
        ..VaultState::default()
    }
}

/// Have a worker of the Fonso make the calls from here on.
async fn call_as_worker(fixture: &Fixture) {
    let mut facts = fixture
        .planes
        .routes
        .accepted_bind_for_test(CHANNEL, EPOCH)
        .unwrap();
    let head = facts.scope.clone().unwrap();
    let parent = scope_of(&head);
    facts.scope = Some(
        ScopeStamp::new(head.owner.clone(), "test-worker", 1, ScopeKind::Worker)
            .with_owner_authorized(true)
            .with_attributes(ScopeAttributes::new().with_on_behalf_of_agent(Some(AGENT.into())))
            .with_parent(Some(parent.clone()))
            .with_parent_state(Some(ParentState::Linked)),
    );
    fixture.planes.routes.insert_for_test(CHANNEL, EPOCH, facts);
    // Every call of a worker asks the daemon for its Fonso.
    let (writer, mut output) = mpsc::channel(8);
    assert!(fixture.planes.scopes.control.connect(&writer));
    let planes = fixture.planes.clone();
    tokio::spawn(async move {
        loop {
            answer_scope_describe(&planes, &writer, &mut output, &parent, live_scope(&head)).await;
        }
    });
}

/// A severity that names sending a login.
fn login() -> Value {
    json!({"tier": 4, "credential": true, "financial": false})
}

fn ordinary() -> Value {
    json!({"tier": 3, "credential": false, "financial": false})
}

impl Fixture {
    async fn click_named(&self, name: &str, severity: Value) -> Value {
        let snapshot = self.snapshot("ax").await;
        self.click_on(&snapshot, name, severity).await
    }

    async fn click_on(&self, snapshot: &Value, name: &str, severity: Value) -> Value {
        self.call(
            "browser.click",
            json!({
                "snapshot_id": snapshot["snapshot_id"],
                "ref": named_ref(snapshot, name),
                "intent": "sign in",
                "severity": severity,
            }),
        )
        .await
    }

    async fn type_into_email(&self) -> Value {
        let snapshot = self.snapshot("ax").await;
        self.call(
            "browser.type",
            json!({
                "snapshot_id": snapshot["snapshot_id"],
                "ref": named_ref(&snapshot, "Email"),
                "text": "someone else",
            }),
        )
        .await
    }

    fn presses(&self) -> Vec<u64> {
        self.page.lock().pressed.clone()
    }

    fn questions(&self) -> usize {
        self.carrier().questions().len()
    }

    /// Fill, and check whether the reply says that the press is covered.
    async fn fill_covers(&self, covered: bool, case: &str) {
        let reply = self.fill(false).await;
        assert_eq!(reply["outcome"], "ok", "{case}: {reply}");
        assert_eq!(
            reply["note"],
            if covered { json!(COVERED) } else { Value::Null },
            "{case}: {reply}"
        );
    }

    /// A press that puts a card before the person and, on their no, does nothing.
    async fn press_asks(&self, case: &str) {
        self.click_asks("Sign in", case).await;
    }

    async fn click_asks(&self, name: &str, case: &str) {
        let (questions, presses) = (self.questions(), self.presses());
        self.carrier()
            .queue(ScriptedAnswer::Answered(json!({"decision": "deny"})));
        let reply = self.click_named(name, login()).await;
        assert_eq!(reply["detail"]["decision"], "declined", "{case}: {reply}");
        assert_eq!(self.questions(), questions + 1, "{case}: {reply}");
        assert_eq!(self.presses(), presses, "{case}: {reply}");
    }

    async fn press_goes_through(&self, case: &str) {
        let (questions, mut presses) = (self.questions(), self.presses());
        let reply = self.click_named("Sign in", login()).await;
        assert_eq!(reply["outcome"], "ok", "{case}: {reply}");
        assert_eq!(self.questions(), questions, "{case}: {reply}");
        presses.push(BUTTON);
        assert_eq!(self.presses(), presses, "{case}: {reply}");
    }
}

#[tokio::test]
async fn a_filled_form_is_sent_once_without_a_question_and_a_second_press_asks() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "a plain sign-in form").await;
    fixture.press_goes_through("the first press").await;

    let journal = fixture.planes.browser.journal_export_for_test().await;
    let press = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|entry| entry["capability"] == "browser.click")
        .unwrap();
    assert_eq!(
        press["grant_decision"],
        json!({"outcome": "allowed", "reason": "saved_login"}),
        "{press}"
    );
    assert!(!press.to_string().contains(USERNAME), "{press}");
    assert!(!press.to_string().contains(SECRET), "{press}");

    fixture.press_asks("the second press").await;
    assert!(fixture.planes.browser.result_schema_findings().is_empty());
}

#[tokio::test]
async fn a_form_in_a_frame_is_sent_once_for_the_frames_site() {
    let page = page_with(|page| {
        page.frame = Some(FrameSpec {
            url: format!("{FRAME_SITE}/login"),
            security_origin: Some(FRAME_SITE.into()),
        });
        page.form_in = Place::Frame;
        // The double has no geometry for a frame. It still counts each press.
        page.real_clicks = false;
    });
    let vault = VaultState {
        saved_origin: FRAME_SITE.into(),
        ..vault()
    };
    let fixture = fixture(page, vault).await;
    fixture.fill_covers(true, "a form in a frame").await;
    fixture.press_goes_through("in the frame").await;
    fixture.press_asks("the second press in the frame").await;
}

#[tokio::test]
async fn a_frame_that_loaded_again_asks() {
    let page = page_with(|page| {
        page.frame = Some(FrameSpec {
            url: format!("{SITE}/login"),
            security_origin: Some(SITE.into()),
        });
        page.form_in = Place::Frame;
        page.real_clicks = false;
    });
    let fixture = fixture(page, vault()).await;
    fixture.fill_covers(true, "a form in a frame").await;
    fixture.page.lock().frame_generation += 1;
    fixture.press_asks("another document in the frame").await;
}

#[tokio::test]
async fn only_a_vault_that_says_sign_in_lets_the_login_cover_the_press() {
    for (sign_in, covered) in [
        (Some(json!(true)), true),
        (None, false),
        (Some(json!(false)), false),
        (Some(json!("true")), false),
    ] {
        let case = format!("sign_in: {sign_in:?}");
        let vault = VaultState {
            sign_in,
            ..VaultState::default()
        };
        let fixture = fixture(sign_in_page(), vault).await;
        fixture.fill_covers(covered, &case).await;
        if covered {
            fixture.press_goes_through(&case).await;
        } else {
            fixture.press_asks(&case).await;
        }
    }
}

/// The vault says so only when the person's permission covers the worker as well.
#[tokio::test]
async fn a_worker_presses_without_a_question_only_if_the_vault_says_sign_in() {
    for sign_in in [Some(json!(true)), None, Some(json!(false))] {
        let case = format!("a worker, sign_in: {sign_in:?}");
        let covered = sign_in == Some(json!(true));
        let vault = VaultState {
            sign_in,
            ..VaultState::default()
        };
        let fixture = fixture(sign_in_page(), vault).await;
        call_as_worker(&fixture).await;
        fixture.fill_covers(covered, &case).await;
        if covered {
            fixture.press_goes_through(&case).await;
        }
        fixture.press_asks(&case).await;
    }
}

#[tokio::test]
async fn a_login_with_an_empty_username_leaves_the_question() {
    let vault = VaultState {
        username: String::new(),
        ..vault()
    };
    let fixture = fixture(sign_in_page(), vault).await;
    fixture.fill_covers(false, "an empty username").await;
    fixture.press_asks("an empty username").await;
}

/// A vault that names no username releases no login, so nothing is filled.
#[tokio::test]
async fn a_login_with_a_missing_username_fills_nothing_and_leaves_the_question() {
    struct NoUsername;
    impl LoginMaterialSource for NoUsername {
        fn secret_use(&self, _: &SecretUseRequest) -> SourceFuture<'_> {
            Box::pin(async {
                Ok(cerebellum::browser::fill::SecretUseAnswer::from_wire(
                    zeroize::Zeroizing::new(
                        serde_json::to_vec(&json!({"result": {
                            "status": "released", "kind": "site_login",
                            "password": PASSWORD, "sign_in": true,
                        }}))
                        .unwrap(),
                    ),
                ))
            })
        }
    }
    let fixture = fixture_with_source(
        sign_in_page(),
        VaultState::default(),
        Duration::from_secs(600),
        Some(Arc::new(NoUsername)),
    )
    .await;
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(fixture.page.insertions(), 0);
    fixture.press_asks("a missing username").await;
}

/// Without a form the press needs the ordinary approval of the site, which this
/// fixture leaves out.
#[tokio::test]
async fn a_page_without_a_form_element_leaves_the_question() {
    let mut page = sign_in_page();
    let mut nodes = page.dom()["nodes"].as_array().unwrap().clone();
    nodes.retain(|node| node["nodeId"] != FORM);
    for node in &mut nodes {
        if node["parentId"] == FORM {
            node["parentId"] = json!(1);
        }
    }
    page.dom_override = json!({ "nodes": nodes }).as_object().cloned();
    let fixture = fixture_with_grants(
        page,
        vault(),
        Duration::from_secs(600),
        None,
        Arc::default(),
        GrantStore::new([ActionGrant::new(
            "read",
            1,
            CONVERSATION,
            Severity::new(1, false, false),
            [SITE],
        )]),
    )
    .await;
    fixture.fill_covers(false, "no form element").await;
    fixture.press_asks("no form element").await;
}

#[tokio::test]
async fn something_typed_before_the_fill_leaves_the_question() {
    let fixture = fixture(sign_in_page(), vault()).await;
    assert_eq!(fixture.type_into_email().await["outcome"], "ok");
    fixture.fill_covers(false, "typed before").await;
    fixture.press_asks("typed before").await;
}

#[tokio::test]
async fn something_typed_into_an_earlier_page_doesnt_matter() {
    let fixture = fixture(sign_in_page(), vault()).await;
    assert_eq!(fixture.type_into_email().await["outcome"], "ok");
    fixture.page.lock().document += 1;
    fixture.fill_covers(true, "a new page").await;
    fixture.press_goes_through("a new page").await;
}

#[tokio::test]
async fn something_typed_after_the_fill_brings_the_question_back() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "typed after").await;
    assert_eq!(fixture.type_into_email().await["outcome"], "ok");
    fixture.press_asks("typed after").await;
}

#[tokio::test]
async fn a_key_pressed_after_the_fill_brings_the_question_back() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "a key").await;
    let snapshot = fixture.snapshot("ax").await;
    let questions = fixture.questions();
    // The double presses no key, but the input was committed.
    let key = fixture
        .call(
            "browser_use",
            json!({"action": "press_key", "key": "tab", "snapshot_id": snapshot["snapshot_id"],
                "ref": named_ref(&snapshot, "Email")}),
        )
        .await;
    assert_eq!(key["outcome"], "stale_snapshot", "{key}");
    assert_eq!(fixture.questions(), questions);
    fixture.press_asks("a key").await;
}

#[tokio::test]
async fn enter_in_the_form_is_not_the_press_that_the_login_covers() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "enter").await;
    let snapshot = fixture.snapshot("ax").await;
    fixture
        .carrier()
        .queue(ScriptedAnswer::Answered(json!({"decision": "deny"})));
    let reply = fixture
        .call(
            "browser_use",
            json!({"action": "press_key", "key": "enter", "snapshot_id": snapshot["snapshot_id"],
                "ref": named_ref(&snapshot, "Email")}),
        )
        .await;
    assert_eq!(fixture.questions(), 1, "{reply}");
}

#[tokio::test]
async fn a_click_at_a_point_after_the_fill_brings_the_question_back() {
    let fixture = fixture(sign_in_page(), vault()).await;
    let picture = fixture.screenshot().await;
    fixture.fill_covers(true, "a point").await;
    let reply = fixture
        .call(
            "browser.click_point",
            json!({"snapshot_id": picture["snapshot_id"], "x_px": 0, "y_px": 0,
                "image_width_px": 1, "image_height_px": 1, "intent": "use the page",
                "severity": ordinary()}),
        )
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    fixture.press_asks("a point").await;
}

/// A page whose cookie notice lies over the sign-in form.
fn page_with_cookie_notice() -> Page {
    page_with(|page| {
        page.more.extend([
            element(EXTRA, 1, "form", &["id", "cookies"]),
            named(EXTRA + 1, EXTRA, "button", "Accept", &["type", "button"]),
            named(EXTRA + 2, 1, "button", "Open sign-in", &[]),
        ])
    })
}

#[tokio::test]
async fn closing_a_cookie_notice_or_opening_the_sign_in_box_doesnt_matter() {
    let fixture = fixture(page_with_cookie_notice(), vault()).await;
    for name in ["Accept", "Open sign-in"] {
        let reply = fixture.click_named(name, ordinary()).await;
        assert_eq!(reply["outcome"], "ok", "{name}: {reply}");
    }
    fixture.fill_covers(true, "clicked before").await;
    for name in ["Accept", "Open sign-in"] {
        let reply = fixture.click_named(name, ordinary()).await;
        assert_eq!(reply["outcome"], "ok", "{name}: {reply}");
    }
    fixture.press_goes_through("clicked before and after").await;
}

#[tokio::test]
async fn a_click_into_the_form_brings_the_question_back() {
    type Extra = fn() -> Vec<Element>;
    let extras: [(&str, Extra); 5] = [
        ("a checkbox", || {
            vec![named(EXTRA, FORM, "input", "Extra", &["type", "checkbox"])]
        }),
        ("a button that shows the password", || {
            vec![named(EXTRA, FORM, "button", "Extra", &["type", "button"])]
        }),
        ("a field that names the form", || {
            vec![named(EXTRA, 1, "input", "Extra", &["form", "in"])]
        }),
        ("a label outside the form for a field in it", || {
            vec![
                named(EXTRA, 1, "label", "Extra", &["for", "keep"]),
                element(
                    EXTRA + 1,
                    FORM,
                    "input",
                    &["type", "checkbox", "id", "keep"],
                ),
            ]
        }),
        ("a drawn checkbox", || {
            vec![named(EXTRA, FORM, "div", "Extra", &["role", "checkbox"])]
        }),
    ];
    for (case, extra) in extras {
        for before in [true, false] {
            let page = page_with(|page| {
                page.form_attributes.extend(words(&["id", "in"]));
                page.more.extend(extra());
            });
            let fixture = fixture(page, vault()).await;
            if !before {
                fixture.fill_covers(true, case).await;
            }
            let reply = fixture.click_named("Extra", ordinary()).await;
            assert_eq!(reply["outcome"], "ok", "{case}: {reply}");
            if before {
                fixture.fill_covers(false, case).await;
            }
            fixture.press_asks(case).await;
        }
    }
}

/// Nobody can say which form these clicks reach, so they count as clicks into
/// the sign-in form.
#[tokio::test]
async fn a_click_whose_form_cant_be_told_brings_the_question_back() {
    type Extra = fn() -> Vec<Element>;
    let extras: [(&str, Extra); 3] = [
        ("a form attribute that fits two elements", || {
            vec![
                element(EXTRA, 1, "form", &["id", "twice"]),
                element(EXTRA + 1, 1, "div", &["id", "twice"]),
                named(EXTRA + 2, 1, "input", "Extra", &["form", "twice"]),
            ]
        }),
        ("an element with a form inside it", || {
            vec![
                named(EXTRA, 1, "section", "Extra", &[]),
                element(EXTRA + 1, EXTRA, "form", &[]),
            ]
        }),
        ("an element with an embedded page inside it", || {
            vec![
                named(EXTRA, 1, "section", "Extra", &[]),
                element(EXTRA + 1, EXTRA, "iframe", &[]),
            ]
        }),
    ];
    for (case, extra) in extras {
        let fixture = fixture(page_with(|page| page.more.extend(extra())), vault()).await;
        fixture.fill_covers(true, case).await;
        let reply = fixture.click_named("Extra", ordinary()).await;
        assert_eq!(reply["outcome"], "ok", "{case}: {reply}");
        fixture.press_asks(case).await;
    }
}

#[tokio::test]
async fn a_button_of_another_form_asks() {
    let page = page_with(|page| {
        page.more.extend([
            element(EXTRA, 1, "form", &["method", "post"]),
            element(EXTRA + 1, EXTRA, "input", &["type", "password"]),
            named(EXTRA + 2, EXTRA, "button", "Change password", &[]),
        ]);
    });
    let fixture = fixture(page, vault()).await;
    fixture.fill_covers(true, "two forms").await;
    fixture.click_asks("Change password", "another form").await;
}

/// The button stands outside the form and belongs to it by its `form` attribute.
#[tokio::test]
async fn a_button_with_a_form_attribute_counts_only_if_it_names_one_form() {
    for doubled in [false, true] {
        let page = page_with(|page| {
            page.form_attributes = words(&["method", "post", "id", "in"]);
            page.more = vec![named(BUTTON, 1, "button", "Sign in", &["form", "in"])];
            if doubled {
                page.more.push(element(EXTRA, 1, "form", &["id", "in"]));
            }
        });
        let fixture = fixture(page, vault()).await;
        fixture.fill_covers(true, "a form attribute").await;
        if doubled {
            fixture.press_asks("two forms with one id").await;
        } else {
            fixture.press_goes_through("one form with that id").await;
        }
    }
}

#[tokio::test]
async fn a_form_with_two_submit_buttons_asks_for_each() {
    for name in ["Sign in", "Create account"] {
        let page = page_with(|page| {
            page.more
                .push(named(EXTRA, FORM, "button", "Create account", &[]))
        });
        let fixture = fixture(page, vault()).await;
        fixture.fill_covers(true, name).await;
        fixture.click_asks(name, name).await;
    }
}

#[tokio::test]
async fn a_payment_field_in_the_form_asks() {
    for attributes in [
        &["autocomplete", "cc-number"][..],
        &["name", "cardNumber"],
        &["id", "cvv"],
    ] {
        let page = page_with(|page| page.more.push(element(EXTRA, FORM, "input", attributes)));
        let fixture = fixture(page, vault()).await;
        let case = format!("{attributes:?}");
        fixture.fill_covers(true, &case).await;
        fixture.press_asks(&case).await;
    }
}

#[tokio::test]
async fn a_form_that_goes_to_another_site_asks() {
    for (form, button) in [
        (
            &["method", "post"][..],
            &["formaction", "https://auth.other.example/in"][..],
        ),
        (
            &["method", "post", "action", "https://auth.other.example/in"],
            &[],
        ),
        // Chrome reads the first as another site and the second as the base's.
        (
            &["method", "post", "action", "\\\\auth.other.example/in"],
            &[],
        ),
        (&["method", "post", "action", "session"], &[]),
    ] {
        let page = page_with(|page| {
            page.form_attributes = words(form);
            page.more = vec![
                named(BUTTON, FORM, "button", "Sign in", button),
                element(EXTRA, 1, "base", &["href", "https:/auth.other.example/"]),
            ];
        });
        let fixture = fixture(page, vault()).await;
        let case = format!("{form:?} {button:?}");
        fixture.fill_covers(true, &case).await;
        fixture.press_asks(&case).await;
    }
}

#[tokio::test]
async fn a_form_sent_with_get_asks() {
    for (form, button) in [
        (&["method", "get"][..], &[][..]),
        (&[], &[]),
        (&["method", "post"], &["formmethod", "get"]),
        (&["method", "dialog"], &[]),
    ] {
        let page = page_with(|page| {
            page.form_attributes = words(form);
            page.more = vec![named(BUTTON, FORM, "button", "Sign in", button)];
        });
        let fixture = fixture(page, vault()).await;
        let case = format!("{form:?} {button:?}");
        fixture.fill_covers(true, &case).await;
        fixture.press_asks(&case).await;
    }
}

#[tokio::test]
async fn a_form_whose_secret_fields_changed_after_the_fill_asks() {
    type Change = fn(&mut Page);
    let changes: [(&str, bool, Change); 4] = [
        ("a second password field", false, |page| {
            page.more
                .push(element(EXTRA, FORM, "input", &["type", "password"]))
        }),
        ("a code field", false, |page| {
            page.more.push(element(
                EXTRA,
                FORM,
                "input",
                &["autocomplete", "one-time-code"],
            ))
        }),
        ("the password is shown as text", false, |page| {
            page.password_type = "text".into();
            page.more
                .push(element(EXTRA, FORM, "input", &["type", "password"]));
        }),
        ("a button that shows the password", true, |page| {
            page.more
                .push(element(EXTRA, FORM, "button", &["type", "button"]))
        }),
    ];
    for (case, covered, change) in changes {
        let fixture = fixture(sign_in_page(), vault()).await;
        fixture.fill_covers(true, case).await;
        change(&mut fixture.page.lock());
        if covered {
            fixture.press_goes_through(case).await;
        } else {
            fixture.press_asks(case).await;
        }
    }
}

/// The form still sends a login to the same site, but it isn't the form any more
/// that the login was filled into.
#[tokio::test]
async fn a_form_that_the_page_changed_after_the_fill_asks() {
    type Change = fn(&mut Page);
    let changes: [(&str, Change); 4] = [
        ("another address on the same site", |page| {
            page.form_attributes = words(&["method", "post", "action", "/close-account"])
        }),
        ("an address on the button", |page| {
            page.more[0].attributes = words(&["formaction", "/close-account"])
        }),
        ("another visible field", |page| {
            page.more
                .push(element(EXTRA, FORM, "input", &["type", "text"]))
        }),
        ("another button", |page| {
            page.more = vec![named(EXTRA, FORM, "button", "Sign in", &[])]
        }),
    ];
    for (case, change) in changes {
        let fixture = fixture(sign_in_page(), vault()).await;
        fixture.fill_covers(true, case).await;
        change(&mut fixture.page.lock());
        fixture.press_asks(case).await;
    }
}

#[tokio::test]
async fn a_hidden_input_may_be_added_but_an_original_hidden_input_cannot_disappear() {
    let hidden = || element(EXTRA, FORM, "input", &["type", "hidden"]);
    let added = fixture(sign_in_page(), vault()).await;
    added
        .fill_covers(true, "before adding a challenge token")
        .await;
    added.page.lock().more.push(hidden());
    // Let an unexpected question end promptly rather than wait for a person.
    added
        .carrier()
        .queue(ScriptedAnswer::Answered(json!({"decision": "deny"})));
    added
        .press_goes_through("a new hidden challenge token")
        .await;

    let removed = fixture(page_with(|page| page.more.push(hidden())), vault()).await;
    removed.fill_covers(true, "before removing a field").await;
    removed
        .page
        .lock()
        .more
        .retain(|element| element.id != EXTRA);
    removed
        .press_asks("an original hidden field is missing")
        .await;
}

/// The page changes its form after the Fonso has read it. Nobody could be asked
/// about what the button does now, so the press is refused.
#[tokio::test]
async fn a_form_changed_between_the_read_and_the_press_is_not_sent() {
    type Change = fn(&mut Page);
    let changes: [(&str, Change); 3] = [
        ("another method", |page| {
            page.form_attributes = words(&["method", "get", "action", "/session"])
        }),
        (
            "a destination that only Chrome reads as another site",
            |page| page.form_attributes = words(&["method", "post", "action", "/\\evil.example"]),
        ),
        ("a second submit button outside the snapshot", |page| {
            page.more
                .push(element(EXTRA, FORM, "input", &["type", "image"]))
        }),
    ];
    for (case, change) in changes {
        let fixture = fixture(sign_in_page(), vault()).await;
        fixture.fill_covers(true, case).await;
        let snapshot = fixture.snapshot("ax").await;
        change(&mut fixture.page.lock());
        let reply = fixture.click_on(&snapshot, "Sign in", login()).await;
        assert_eq!(reply["outcome"], "stale_snapshot", "{case}: {reply}");
        assert!(fixture.presses().is_empty(), "{case}");
        fixture.press_asks(case).await;
    }
}

#[tokio::test]
async fn a_new_document_asks() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "a new document").await;
    fixture.page.lock().document += 1;
    fixture.press_asks("a new document").await;
}

/// The page goes elsewhere and comes back between two calls. Its loader is the
/// same as before; only the tab's history tells.
#[tokio::test]
async fn a_page_that_left_and_came_back_asks() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "came back").await;
    fixture.page.lock().history = Some(vec![1, 2]);
    fixture.press_asks("came back").await;
}

#[tokio::test]
async fn a_login_filled_too_long_ago_isnt_sent() {
    let fixture = fixture_with_window(sign_in_page(), vault(), Duration::from_millis(1_500)).await;
    fixture.fill_covers(true, "time").await;
    // Once the time is up, every reply about the page says only that it can't be
    // read any more, and so does the refusal of this press.
    let snapshot = fixture.snapshot("ax").await;
    tokio::time::sleep(Duration::from_millis(1_600)).await;
    let reply = fixture.click_on(&snapshot, "Sign in", login()).await;
    assert_eq!(reason_code(&reply), "filled_login_expired", "{reply}");
    assert!(fixture.presses().is_empty());
}

/// The person says no to something else on the site after the login was filled.
/// Without that no, the same refused action leaves the press covered.
#[tokio::test]
async fn a_site_that_the_person_said_no_to_asks() {
    for declined in [false, true] {
        let page = page_with(|page| {
            page.more.extend([
                element(EXTRA, 1, "form", &["method", "post"]),
                element(EXTRA + 1, EXTRA, "input", &["type", "password"]),
                named(EXTRA + 2, EXTRA, "button", "Change password", &[]),
            ]);
        });
        let fixture = fixture(page, vault()).await;
        fixture.fill_covers(true, "before the no").await;
        fixture.carrier().queue(if declined {
            ScriptedAnswer::Answered(json!({"decision": "deny"}))
        } else {
            ScriptedAnswer::NoAnswer
        });
        fixture.click_named("Change password", login()).await;
        assert_eq!(fixture.questions(), 1);
        if !declined {
            fixture.press_goes_through("nobody said no").await;
            continue;
        }
        fixture.press_asks("after the no").await;
        // The no outlasts another fill of a login that was allowed for good.
        fixture.page.lock().document += 1;
        fixture.fill_covers(false, "filled after the no").await;
        fixture.press_asks("filled after the no").await;
    }
}

#[tokio::test]
async fn a_no_that_comes_late_counts_as_well() {
    let page = page_with(|page| {
        page.more.extend([
            element(EXTRA, 1, "form", &["method", "post"]),
            element(EXTRA + 1, EXTRA, "input", &["type", "password"]),
            named(EXTRA + 2, EXTRA, "button", "Change password", &[]),
        ]);
    });
    let fixture = fixture(page, vault()).await;
    fixture.fill_covers(true, "before the no").await;
    let snapshot = fixture.snapshot("ax").await;
    let pending = reply_body(
        &fixture
            .send(
                json!({"name": "browser.click", "arguments": {
                    "snapshot_id": snapshot["snapshot_id"],
                    "ref": named_ref(&snapshot, "Change password"),
                    "intent": "change it", "severity": login(),
                }}),
                Some(Duration::from_millis(200)),
            )
            .await,
    );
    assert_eq!(pending["outcome"], "consent_pending", "{pending}");
    assert!(fixture.carrier().answer_id(
        pending["ask_id"].as_str().unwrap(),
        ScriptedAnswer::Answered(json!({"decision": "deny"})),
    ));
    // A later call takes the answer in.
    tokio::time::timeout(HANG_GUARD, async {
        while !fixture
            .carrier()
            .calls()
            .iter()
            .any(|(method, _)| method == "consent.ack")
        {
            fixture.snapshot("ax").await;
        }
    })
    .await
    .expect("the late answer is taken in");
    fixture.press_asks("after the late no").await;
}

#[tokio::test]
async fn handing_the_browser_to_the_person_brings_the_question_back() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "presented").await;
    let presented = fixture
        .call("browser_use", json!({"action": "present", "origin": SITE}))
        .await;
    assert_eq!(presented["outcome"], "presented", "{presented}");
    fixture
        .call("browser_use", json!({"action": "resume"}))
        .await;
    fixture.press_asks("presented").await;
}

#[tokio::test]
async fn a_severity_below_the_floor_is_refused_as_before_and_uses_nothing_up() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "severity").await;
    let reply = fixture
        .click_named(
            "Sign in",
            json!({"tier": 1, "credential": false, "financial": false}),
        )
        .await;
    assert_eq!(reason_code(&reply), "severity_below_floor", "{reply}");
    assert_eq!(fixture.questions(), 0);
    assert!(fixture.presses().is_empty());
    fixture.press_goes_through("the right severity").await;
}

#[tokio::test]
async fn a_severity_that_names_more_than_a_login_asks() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "severity").await;
    fixture
        .carrier()
        .queue(ScriptedAnswer::Answered(json!({"decision": "deny"})));
    let reply = fixture
        .click_named(
            "Sign in",
            json!({"tier": 4, "credential": true, "financial": true}),
        )
        .await;
    assert_eq!(fixture.questions(), 1, "{reply}");
    assert!(fixture.presses().is_empty());
}

#[tokio::test]
async fn an_approval_of_the_site_works_and_is_written_down_as_before() {
    let fixture = fixture_with_grants(
        sign_in_page(),
        vault(),
        Duration::from_secs(600),
        None,
        Arc::default(),
        GrantStore::new([ActionGrant::new(
            "all",
            1,
            CONVERSATION,
            Severity::new(4, true, false),
            [SITE],
        )
        .with_disclosed_hazards([cerebellum::authorization::HazardClass::CredentialFormSubmit])]),
    )
    .await;
    fixture.fill_covers(true, "an approved site").await;
    for _ in 0..2 {
        fixture.press_goes_through("an approved site").await;
    }
    let journal = fixture.planes.browser.journal_export_for_test().await;
    assert!(!journal.contains("saved_login"), "{journal}");
}

#[tokio::test]
async fn a_second_fill_leaves_a_new_press() {
    let fixture = fixture(sign_in_page(), vault()).await;
    fixture.fill_covers(true, "the first fill").await;
    fixture.fill_covers(true, "the second fill").await;
    fixture.press_goes_through("after two fills").await;
    fixture.press_asks("after two fills").await;
}
