//! Sign-in pages whose fields stand outside any form, as on sites that send the
//! login by script. The document below is the one of
//! practicetestautomation.com/practice-test-login.

use super::*;

const BODY: u64 = 2;
const EXTRA: u64 = 30;
const TEXT_USERNAME: &[&str] = &["type", "text", "name", "username", "id", "username"];
const EMAIL_USERNAME: &[&str] = &["type", "email", "name", "contact"];

fn element(id: u64, parent: u64, name: &str, attributes: &[&str]) -> Value {
    json!({"nodeId":id,"backendNodeId":id,"parentId":parent,"nodeType":1,
        "localName":name,"nodeName":name.to_uppercase(),"attributes":attributes})
}

fn password_input(id: u64, parent: u64) -> Value {
    element(id, parent, "input", &["type", "password", "name", "other"])
}

fn formless_nodes(username: &[&str]) -> Vec<Value> {
    vec![
        json!({"nodeId":1,"backendNodeId":1,"nodeType":9,"localName":"","nodeName":"#document"}),
        element(BODY, 1, "body", &[]),
        element(20, BODY, "label", &["for", "username"]),
        element(USERNAME_NODE, BODY, "input", username),
        element(21, BODY, "label", &["for", "password"]),
        element(
            PASSWORD_NODE,
            BODY,
            "input",
            &["type", "password", "name", "password", "id", "password"],
        ),
        element(22, BODY, "button", &["id", "submit", "class", "btn"]),
        // The simulated page's snapshot always lists a one-time-code field,
        // so the document needs one, although the real page has none.
        element(
            OTP_NODE,
            BODY,
            "input",
            &["type", "text", "autocomplete", "one-time-code"],
        ),
    ]
}

fn dom(nodes: Vec<Value>) -> Map<String, Value> {
    json!({ "nodes": nodes }).as_object().unwrap().clone()
}

fn page(nodes: Vec<Value>) -> Page {
    Page {
        dom_override: Some(dom(nodes)),
        ..Page::default()
    }
}

fn index(nodes: &[Value], id: u64) -> usize {
    nodes.iter().position(|node| node["nodeId"] == id).unwrap()
}

/// Put one field into a form of its own at the end of the page.
fn move_into_form(nodes: &mut Vec<Value>, id: u64) {
    nodes.push(element(FORM, BODY, "form", &[]));
    let at = index(nodes, id);
    nodes[at]["parentId"] = json!(FORM);
}

fn add_password_between(nodes: &mut Vec<Value>) {
    let at = index(nodes, PASSWORD_NODE);
    nodes.insert(at, password_input(EXTRA, BODY));
}

#[tokio::test]
async fn a_sign_in_page_without_a_form_fills_and_stays_protected() {
    for username in [
        TEXT_USERNAME,
        EMAIL_USERNAME,
        &["autocomplete", "section-a username"],
        &["type", "text", "autocomplete", "email"],
        &["type", "text", "id", "user_id"],
    ] {
        let fixture = fixture(page(formless_nodes(username)), VaultState::default()).await;
        let reply = fixture.fill(false).await;
        assert_eq!(reply["outcome"], "ok", "{username:?}: {reply}");
        assert_eq!(reply["filled"], json!(["username", "password"]));
        assert_eq!(fixture.page.value(USERNAME_NODE), USERNAME);
        assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
        let sent = fixture.page.lock().pair_arguments.clone();
        assert_eq!(
            sent,
            [
                (USERNAME_NODE, Some(PASSWORD_NODE), true),
                (PASSWORD_NODE, Some(USERNAME_NODE), true),
            ]
            .repeat(2),
            "the page has to check the pair for both fields, before the vault and at insertion"
        );

        assert_eq!(
            reason_code(&fixture.screenshot().await),
            "filled_password_on_page"
        );
        fixture.page.lock().copied_text = Some(format!("Signed in with {PASSWORD}"));
        for mode in ["actionable", "ax", "dom_full"] {
            let snapshot = fixture.snapshot(mode).await;
            assert!(!contains_password(&snapshot), "{mode}: {snapshot}");
        }
        let ax = fixture.snapshot("ax").await;
        assert!(
            !ax["state_text"].as_str().unwrap().contains("Value:"),
            "{ax}"
        );
        fixture.page.lock().real_dom_capture = true;
        let full = fixture.snapshot("dom_full").await;
        assert!(!full.to_string().contains("IDENTITY-MASK-CANARY"), "{full}");
    }
}

#[tokio::test]
async fn a_page_with_a_form_keeps_the_form_checks() {
    let fixture = fixture(Page::default(), VaultState::default()).await;
    assert_eq!(fixture.fill(false).await["outcome"], "ok");
    let sent = fixture.page.lock().pair_arguments.clone();
    assert_eq!(
        sent,
        [
            (USERNAME_NODE, Some(PASSWORD_NODE), false),
            (PASSWORD_NODE, None, false),
        ]
        .repeat(2)
    );
}

#[tokio::test]
async fn fields_without_a_form_that_do_not_belong_together_refuse() {
    let not_a_name = "not_a_username_field";
    let apart = "not_in_the_password_form";
    for (case, username, expected) in [
        (
            "only_before_the_password",
            &["type", "text", "name", "company"][..],
            not_a_name,
        ),
        (
            "search_type",
            &["type", "search", "name", "username"],
            not_a_name,
        ),
        (
            "search_role",
            &["type", "email", "role", "searchbox"],
            not_a_name,
        ),
        (
            "hidden",
            &["type", "text", "name", "username", "hidden", ""],
            not_a_name,
        ),
        (
            "credential",
            &[
                "type",
                "text",
                "name",
                "user",
                "autocomplete",
                "one-time-code",
            ],
            not_a_name,
        ),
        ("after_the_password", TEXT_USERNAME, apart),
        ("after_the_password", EMAIL_USERNAME, apart),
        ("password_between", TEXT_USERNAME, apart),
        ("password_between", EMAIL_USERNAME, apart),
        ("password_between_in_a_shadow_root", TEXT_USERNAME, apart),
        ("two_frames", TEXT_USERNAME, apart),
        ("two_frames", EMAIL_USERNAME, apart),
        ("only_the_username_in_a_form", TEXT_USERNAME, not_a_name),
        ("only_the_username_in_a_form", EMAIL_USERNAME, apart),
        ("only_the_password_in_a_form", TEXT_USERNAME, not_a_name),
        ("only_the_password_in_a_form", EMAIL_USERNAME, apart),
    ] {
        let mut nodes = formless_nodes(username);
        match case {
            "after_the_password" => {
                let at = index(&nodes, USERNAME_NODE);
                let field = nodes.remove(at);
                nodes.push(field);
            }
            "password_between" => add_password_between(&mut nodes),
            "password_between_in_a_shadow_root" => {
                let mut host = element(EXTRA, BODY, "x-field", &[]);
                host["shadowRoots"] = json!([{"nodeId": EXTRA + 1}]);
                let root = json!({"nodeId":EXTRA + 1,"backendNodeId":EXTRA + 1,"nodeType":11,
                    "localName":"","nodeName":"#document-fragment"});
                let at = index(&nodes, PASSWORD_NODE);
                nodes.splice(at..at, [host, root, password_input(EXTRA + 2, EXTRA + 1)]);
            }
            "only_the_username_in_a_form" => {
                // Before the password, so that only the missing form differs.
                let at = index(&nodes, USERNAME_NODE);
                nodes.insert(at, element(FORM, BODY, "form", &[]));
                nodes[at + 1]["parentId"] = json!(FORM);
            }
            "only_the_password_in_a_form" => move_into_form(&mut nodes, PASSWORD_NODE),
            _ => {}
        }
        let mut page = page(nodes);
        if case == "two_frames" {
            // One origin, so that nothing but the frame tells the fields apart.
            page.frame = Some(FrameSpec {
                url: format!("{SITE}/embedded"),
                security_origin: Some(SITE.into()),
            });
            page.password_in = Some(Place::Frame);
        }
        let fixture = fixture(page, VaultState::default()).await;
        let reply = fixture.fill(false).await;
        let case = format!("{case} {username:?}: {reply}");
        assert_eq!(reply["outcome"], "invalid_request", "{case}");
        assert_eq!(reply["detail"]["field"], "username_ref", "{case}");
        assert_eq!(reason_code(&reply), expected, "{case}");
        assert!(fixture.vault.requests().is_empty(), "{case}");
        assert_eq!(fixture.page.insertions(), 0, "{case}");
    }
}

#[tokio::test]
async fn a_page_that_splits_the_pair_after_the_snapshot_receives_nothing() {
    for username in [TEXT_USERNAME, EMAIL_USERNAME] {
        for (case, expected) in [
            ("password_into_a_form", "classification_changed"),
            ("username_into_a_form", "classification_changed"),
            ("password_between", "not_in_the_password_form"),
        ] {
            let mut nodes = formless_nodes(username);
            match case {
                "password_into_a_form" => move_into_form(&mut nodes, PASSWORD_NODE),
                "username_into_a_form" => move_into_form(&mut nodes, USERNAME_NODE),
                _ => add_password_between(&mut nodes),
            }
            let changed = dom(nodes);
            for while_the_vault_is_asked in [false, true] {
                let fixture = fixture(page(formless_nodes(username)), VaultState::default()).await;
                let arguments = fixture.fill_arguments(false).await;
                let (live, changed) = (fixture.page.clone(), changed.clone());
                let change = move || live.lock().dom_override = Some(changed.clone());
                if while_the_vault_is_asked {
                    fixture.vault.0.lock().unwrap().during_request = Some(Box::new(change));
                } else {
                    change();
                }
                let reply = fixture.call("browser.fill_login", arguments).await;
                let case = format!("{case} {username:?} {while_the_vault_is_asked}: {reply}");
                assert_eq!(reply["outcome"], "stale_snapshot", "{case}");
                assert_eq!(reason_code(&reply), expected, "{case}");
                assert_eq!(fixture.page.insertions(), 0, "{case}");
                assert_eq!(
                    fixture.vault.requests().len(),
                    usize::from(while_the_vault_is_asked),
                    "{case}"
                );
            }
        }
    }
}

/// Page script runs when the username is filled. If it adds another password
/// field in front of the password, the password must not be filled any more.
#[tokio::test]
async fn a_pair_split_by_the_username_insertion_never_gets_the_password() {
    let mut nodes = formless_nodes(TEXT_USERNAME);
    add_password_between(&mut nodes);
    let mut page = page(formless_nodes(TEXT_USERNAME));
    page.dom_after_first_insert = Some(dom(nodes));
    let fixture = fixture(page, VaultState::default()).await;
    let reply = fixture.fill(false).await;
    assert_eq!(reply["outcome"], "stale_snapshot", "{reply}");
    assert_eq!(reason_code(&reply), "not_in_the_password_form");
    assert_eq!(fixture.page.lock().inserted, vec![USERNAME_NODE]);
    assert_eq!(
        fixture.page.value(USERNAME_NODE),
        "",
        "the username was not cleared"
    );
    assert_eq!(fixture.page.value(PASSWORD_NODE), "");
}
