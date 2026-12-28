use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use base64::{engine::general_purpose, Engine as _};
use cortexkit_role_tool_provider::{call::SchemaPin, catalog::schema_digest};
use zeroize::Zeroizing;

use super::{assert_ok, element_ref, explicit_config, state_text, BrowserFixture, TestHome};
use crate::browser::fill::{
    Approval, LoginMaterial, LoginMaterialSource, SecretUseAnswer, SecretUseRequest, SourceFuture,
};
use crate::cingulate_client::{wire::CONSENT_AWAIT, Reply};
use crate::journal::call_records::{CallRecords, InMemoryCallRecordStorage};
use crate::tests::ScriptedConsent;
use crate::windows_launch::discovery::DiscoveryRoots;
use crate::{flat_tools, json, Arc, Flags, Frame, FrameType, Priority, Value};

const ORIGIN: &str = "https://127.0.0.1";
const USERNAME: &str = "windows-fixture@example.test";
const PASSWORD: &str = "ck-windows-fill-fixture-only-4f90baf5";
const LOGIN: &str = "fixture-login-with-approval";
const SIGN_IN_LOGIN: &str = "fixture-login-for-signing-in";
const DECLINED_LOGIN: &str = "fixture-login-declined";
const OTHER_ORIGIN_LOGIN: &str = "fixture-login-for-a-different-site";
const OTHER_ORIGIN: &str = "https://not-the-fixture.example.test";
const APPROVED_REQUEST: &str = "01HF7YAT000000000001";
const DECLINED_REQUEST: &str = "01HF7YAT000000000002";
const STATEMENT: &str = "eyJsb2dpbiI6IndvcmstbG9naW4ifQ";

#[derive(Default)]
struct Vault {
    requests: Mutex<Vec<Value>>,
    approved: AtomicBool,
}

impl LoginMaterialSource for Vault {
    fn secret_use(&self, request: &SecretUseRequest) -> SourceFuture<'_> {
        self.requests.lock().unwrap().push(request.params());
        let approval = |request_id: &str| {
            SecretUseAnswer::ApprovalRequired(Approval {
                request_id: request_id.into(),
                statement_b64url: STATEMENT.into(),
                expires_at_ms: 4_102_444_800_000,
            })
        };
        let answer = match (request.name.as_str(), request.origin.as_str()) {
            (LOGIN, ORIGIN) if self.approved.load(Ordering::SeqCst) => released(false),
            (SIGN_IN_LOGIN, ORIGIN) => released(true),
            (LOGIN, ORIGIN) => approval(APPROVED_REQUEST),
            (DECLINED_LOGIN, ORIGIN) => approval(DECLINED_REQUEST),
            (OTHER_ORIGIN_LOGIN, OTHER_ORIGIN) => released(false),
            _ => SecretUseAnswer::Refused { reason: None },
        };
        Box::pin(async move { Ok(answer) })
    }
}

fn released(sign_in: bool) -> SecretUseAnswer {
    SecretUseAnswer::Released(LoginMaterial {
        username: Zeroizing::new(USERNAME.into()),
        password: Zeroizing::new(PASSWORD.into()),
        totp: None,
        sign_in,
    })
}

fn answer(card_id: &str, request_id: &str, decision: &str) -> Value {
    let mut approval =
        json!({"decision": decision, "items": [{"request_id": request_id, "decision": decision}]});
    if decision == "allow" {
        approval["duration"] = json!("hour");
        approval["envelope_sha256"] =
            json!("7bcd68a3ec5698ad9c9d11e0efa1d67ef7e7aa6ee18c56d963d5f6b18014f180");
    }
    json!({"elicitation_id": card_id, "state": "answered", "secret_use_answer": approval})
}

fn assert_private(bytes: &[u8], surface: &str) {
    for (what, secret) in [("user name", USERNAME), ("password", PASSWORD)] {
        let contains_secret = |bytes: &[u8]| {
            bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
        };
        let unescaped = unescape_ascii(bytes);
        let encoded_leak = unescaped
            // Split at '=' so both padding and query-string key separators are skipped.
            .split(|byte| !byte.is_ascii_alphanumeric() && !b"+/-_".contains(byte))
            .filter(|token| token.len() >= USERNAME.len())
            .any(|token| {
                [
                    general_purpose::STANDARD_NO_PAD,
                    general_purpose::URL_SAFE_NO_PAD,
                ]
                .iter()
                .filter_map(|engine| engine.decode(token).ok())
                .any(|decoded| contains_secret(&decoded))
            });
        assert!(
            !contains_secret(bytes) && !contains_secret(&unescaped) && !encoded_leak,
            "the filled {what} escaped through {surface}"
        );
    }
}

fn unescape_ascii(mut bytes: &[u8]) -> Vec<u8> {
    // Wire frames include binary headers, so decode JSON and percent escapes
    // without requiring the entire buffer to be valid UTF-8 or JSON.
    let mut decoded = Vec::with_capacity(bytes.len());
    while let Some((&byte, rest)) = bytes.split_first() {
        let escaped = bytes
            .strip_prefix(b"\\u00")
            .or_else(|| bytes.strip_prefix(b"%"));
        if let Some((hex, tail)) = escaped.and_then(|part| part.split_at_checked(2)) {
            if hex.iter().all(u8::is_ascii_hexdigit) {
                let value = u8::from_str_radix(std::str::from_utf8(hex).unwrap(), 16).unwrap();
                decoded.push(value);
                bytes = tail;
                continue;
            }
        }
        decoded.push(byte);
        bytes = rest;
    }
    decoded
}

#[test]
fn windows_browser_bound_fill_scanner_detects_planted_credentials() {
    assert_private(b"\xff\0{\"outcome\":\"ok\"}", "clean control");
    for secret in [USERNAME, PASSWORD] {
        let escaped = format!(r#""\u{:04x}{}""#, secret.as_bytes()[0], &secret[1..]);
        assert_eq!(serde_json::from_str::<String>(&escaped).unwrap(), secret);
        let percent = format!(
            "%{:02X}%{:02x}{}",
            secret.as_bytes()[0],
            secret.as_bytes()[1],
            &secret[2..]
        );
        let standard = general_purpose::STANDARD.encode(secret);
        let url_safe = general_purpose::URL_SAFE_NO_PAD.encode(format!("\u{ffff}:{secret}"));
        for (form, planted) in [
            ("verbatim", secret.to_owned()),
            ("JSON unicode escape", escaped),
            ("percent escape", percent),
            ("base64", standard),
            ("base64url", url_safe),
        ] {
            let mut wire = b"\xff\0".to_vec();
            wire.extend_from_slice(planted.as_bytes());
            let Err(panic) = std::panic::catch_unwind(|| assert_private(&wire, form)) else {
                panic!("the leak scanner missed the planted {form} credential");
            };
            let what = if secret == USERNAME {
                "user name"
            } else {
                "password"
            };
            assert_eq!(
                panic.downcast_ref::<String>(),
                Some(&format!("the filled {what} escaped through {form}"))
            );
        }
    }
}

fn schema_pin() -> String {
    let names = crate::tool_provider::browser_tools()
        .into_iter()
        .map(|tool| tool.name)
        .collect::<Vec<_>>();
    let tool = flat_tools::browser_tool(&names).unwrap();
    SchemaPin::new(tool.name, schema_digest(&tool.schema).unwrap(), 1)
        .encode()
        .unwrap()
}

fn call_key(corr: u64) -> String {
    format!("pf:windows-fixture-{corr}")
}

async fn call(fixture: &mut BrowserFixture, pin: &str, action: &str, mut args: Value) -> Value {
    fixture.corr += 1;
    args["browser"] = json!("own");
    args["action"] = json!(action);
    let frame = Frame::build(
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        10,
        1,
        fixture.corr,
        serde_json::to_vec(&json!({
            "name": flat_tools::BROWSER_USE,
            "arguments": args,
            "call_key": call_key(fixture.corr),
            "schema_pin": pin,
        }))
        .unwrap(),
    )
    .unwrap();
    // Each call opens its own writer. Keep the fixture's browser and route
    // state, but don't reuse the egress state closed by the previous writer.
    let mut planes = fixture.planes.clone();
    planes.egress_deadlines = Arc::default();
    planes
        .egress_deadlines
        .install_display(Arc::clone(&planes.routes.display));
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    let mut bytes = Vec::new();
    let write = crate::egress::drain_writer(&mut bytes, rx, Arc::clone(&planes.egress_deadlines));
    assert!(Box::pin(crate::handle_frame(frame, &tx, &planes))
        .await
        .unwrap());
    drop(tx);
    tokio::time::timeout(Duration::from_secs(45), write)
        .await
        .expect("fixture call and reply flush finish")
        .unwrap();
    assert_private(&bytes, action);
    let mut wire = bytes.as_slice();
    let reply = subc_transport::read_frame(&mut wire)
        .await
        .unwrap()
        .unwrap_or_else(|| {
            panic!(
                "missing terminal reply for {action} (corr {})",
                fixture.corr
            )
        });
    assert!(wire.is_empty(), "one terminal reply for {action}");
    assert_eq!(reply.header.corr, fixture.corr);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply.header.ty, FrameType::Response, "{action}: {body}");
    body.get("structuredContent")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or(body)
}

#[tokio::test]
async fn windows_browser_bound_fill_fixture_replies_to_two_calls() {
    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        crate::Planes::short_test_browser_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    let pin = schema_pin();
    for _ in 0..2 {
        let reply = call(&mut fixture, &pin, "status", json!({})).await;
        assert_eq!(reply["outcome"], "no_session", "{reply}");
    }
}

fn arguments(snapshot: &Value, username: &str, secret: &str) -> Value {
    json!({
        "snapshot_id": snapshot["snapshot_id"],
        "username_ref": element_ref(snapshot, "textbox", username),
        "password_ref": element_ref(snapshot, "textbox", "Owner password"),
        "secret": secret,
    })
}

async fn inspect_fields(fixture: &mut BrowserFixture, pin: &str, expected: &str) -> Value {
    let snapshot = call(fixture, pin, "snapshot", json!({})).await;
    let clicked = call(
        fixture,
        pin,
        "click",
        json!({
            "ref": element_ref(&snapshot, "button", "Inspect fixture fields"),
            "snapshot_id": snapshot["snapshot_id"],
            "intent": "read the synthetic fixture's field check",
            "severity": {"tier":2, "credential":false, "financial":false},
        }),
    )
    .await;
    assert_ok(&clicked);
    // The positive check waits for Web Crypto to hash the entered password.
    let end = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let snapshot = call(fixture, pin, "snapshot", json!({})).await;
        let text = state_text(&snapshot);
        if text.contains(expected) {
            return snapshot;
        }
        assert!(
            tokio::time::Instant::now() < end,
            "missing {expected}: {text}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires native Chrome and the hosted Windows HTTPS fixture"]
async fn windows_browser_headful_fill_login_uses_only_the_approved_owner_frame() {
    assert!(crate::test_browser::windows_headful_ci());
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    let sign_in = std::path::PathBuf::from(std::env::var_os("CK_WINDOWS_CAPTURE_SIGN_IN").unwrap());
    assert!(sign_in.with_file_name("ready").is_file());

    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    assert!(fixture.planes.enforce_windows_browser_refusals());
    let vault = Arc::new(Vault::default());
    fixture.planes.browser = Arc::new(
        Arc::try_unwrap(fixture.planes.browser)
            .ok()
            .expect("the fixture owns the browser plane")
            .with_login_material_source(Some(vault.clone())),
    );
    let cingulate = ScriptedConsent::new();
    fixture.planes = fixture.planes.with_cingulate(
        Arc::new(Arc::clone(&cingulate.script)),
        Arc::new(cingulate.store()),
    );
    let calls = InMemoryCallRecordStorage::new();
    fixture.planes.calls = Arc::new(CallRecords::open(Box::new(calls.clone()), 0));
    assert!(fixture
        .planes
        .calls
        .display
        .set(Arc::downgrade(&fixture.planes.routes.display))
        .is_ok());
    let pin = schema_pin();

    let launched = call(&mut fixture, &pin, "launch", json!({})).await;
    assert_eq!(
        launched["outcome"],
        "launched",
        "{}",
        fixture.trace.startup.report(&launched)
    );
    fixture.allow_page(ORIGIN).await;
    let navigated = call(
        &mut fixture,
        &pin,
        "navigate",
        json!({
            "url": format!("{ORIGIN}/fill"), "wait": "settle",
            "intent": "open the synthetic login fixture",
            "severity": {"tier":1, "credential":false, "financial":false},
        }),
    )
    .await;
    assert_ok(&navigated);

    let snapshot = inspect_fields(&mut fixture, &pin, "Fixture fields empty 1").await;
    let mismatch = call(
        &mut fixture,
        &pin,
        "fill_login",
        arguments(&snapshot, "Outer username", LOGIN),
    )
    .await;
    assert_eq!(
        mismatch["detail"]["reason_code"], "not_in_the_password_form",
        "{mismatch}"
    );
    assert!(vault.requests.lock().unwrap().is_empty());

    let snapshot = inspect_fields(&mut fixture, &pin, "Fixture fields empty 2").await;
    let mismatch = call(
        &mut fixture,
        &pin,
        "fill_login",
        arguments(&snapshot, "Owner username", OTHER_ORIGIN_LOGIN),
    )
    .await;
    assert_eq!(
        mismatch["detail"]["reason_code"], "login_unavailable",
        "{mismatch}"
    );
    assert!(cingulate.cards().is_empty());

    let snapshot = inspect_fields(&mut fixture, &pin, "Fixture fields empty 3").await;
    cingulate.raises("el_windows_fill_declined").script.then(
        CONSENT_AWAIT,
        Reply::Result(answer(
            "el_windows_fill_declined",
            DECLINED_REQUEST,
            "decline",
        )),
    );
    let declined = call(
        &mut fixture,
        &pin,
        "fill_login",
        arguments(&snapshot, "Owner username", DECLINED_LOGIN),
    )
    .await;
    assert_eq!(declined["outcome"], "authorization_denied", "{declined}");
    assert_eq!(declined["detail"]["decision"], "declined", "{declined}");

    let snapshot = inspect_fields(&mut fixture, &pin, "Fixture fields empty 4").await;
    let (called, waiting) = tokio::sync::oneshot::channel();
    let (approve, reply) = tokio::sync::oneshot::channel();
    cingulate
        .raises("el_windows_fill_approved")
        .script
        .then(CONSENT_AWAIT, Reply::Controlled { called, reply });
    let (filled, ()) = tokio::join!(
        call(
            &mut fixture,
            &pin,
            "fill_login",
            arguments(&snapshot, "Owner username", LOGIN),
        ),
        async {
            tokio::time::timeout(Duration::from_secs(30), waiting)
                .await
                .expect("the approved call asks the person")
                .unwrap();
            vault.approved.store(true, Ordering::SeqCst);
            approve
                .send(answer(
                    "el_windows_fill_approved",
                    APPROVED_REQUEST,
                    "allow",
                ))
                .unwrap();
        },
    );
    let successful_key = call_key(fixture.corr);
    assert_ok(&filled);
    assert_eq!(filled["origin"], ORIGIN);
    assert_eq!(filled["filled"], json!(["username", "password"]));

    let snapshot = inspect_fields(&mut fixture, &pin, "Fixture owner fields only 5").await;
    assert!(state_text(&snapshot).contains("Fixture echo: [filled password]"));
    let closed = call(
        &mut fixture,
        &pin,
        "close",
        json!({"browser_session_id": launched["browser_session_id"]}),
    )
    .await;
    assert_eq!(closed["outcome"], "closed", "{closed}");

    assert_approval_requests(&vault, &cingulate);
    assert_test_records(&fixture, &calls, &successful_key).await;
}

/// A sign-in page that sends its login by script has no form around the fields.
/// The check that runs inside the page has to accept such a pair in real Chrome.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires native Chrome and the hosted Windows HTTPS fixture"]
async fn windows_browser_headful_fill_login_fills_fields_outside_any_form() {
    assert!(crate::test_browser::windows_headful_ci());
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    let sign_in = std::path::PathBuf::from(std::env::var_os("CK_WINDOWS_CAPTURE_SIGN_IN").unwrap());
    assert!(sign_in.with_file_name("ready").is_file());

    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    assert!(fixture.planes.enforce_windows_browser_refusals());
    let vault = Arc::new(Vault::default());
    vault.approved.store(true, Ordering::SeqCst);
    fixture.planes.browser = Arc::new(
        Arc::try_unwrap(fixture.planes.browser)
            .ok()
            .expect("the fixture owns the browser plane")
            .with_login_material_source(Some(vault.clone())),
    );
    let pin = schema_pin();
    let launched = call(&mut fixture, &pin, "launch", json!({})).await;
    assert_eq!(
        launched["outcome"],
        "launched",
        "{}",
        fixture.trace.startup.report(&launched)
    );
    fixture.allow_page(ORIGIN).await;
    let navigated = call(
        &mut fixture,
        &pin,
        "navigate",
        json!({
            "url": format!("{ORIGIN}/fill-formless"), "wait": "settle",
            "intent": "open the synthetic login fixture without a form",
            "severity": {"tier":1, "credential":false, "financial":false},
        }),
    )
    .await;
    assert_ok(&navigated);

    let fields = |snapshot: &Value, username: &str| {
        json!({
            "snapshot_id": snapshot["snapshot_id"],
            "username_ref": element_ref(snapshot, "textbox", username),
            "password_ref": element_ref(snapshot, "textbox", "Formless password"),
            "secret": LOGIN,
        })
    };
    let snapshot = inspect_fields(&mut fixture, &pin, "Formless fields empty 1").await;
    let refused = call(
        &mut fixture,
        &pin,
        "fill_login",
        fields(&snapshot, "Visitor name"),
    )
    .await;
    assert_eq!(
        refused["detail"]["reason_code"], "not_a_username_field",
        "{refused}"
    );
    assert!(vault.requests.lock().unwrap().is_empty());

    let snapshot = inspect_fields(&mut fixture, &pin, "Formless fields empty 2").await;
    let filled = call(
        &mut fixture,
        &pin,
        "fill_login",
        fields(&snapshot, "Formless username"),
    )
    .await;
    assert_ok(&filled);
    assert_eq!(filled["filled"], json!(["username", "password"]));
    let screenshot = call(&mut fixture, &pin, "screenshot", json!({})).await;
    assert_eq!(
        screenshot["detail"]["reason_code"], "filled_password_on_page",
        "{screenshot}"
    );
    inspect_fields(&mut fixture, &pin, "Formless fields filled 3").await;
    let closed = call(
        &mut fixture,
        &pin,
        "close",
        json!({"browser_session_id": launched["browser_session_id"]}),
    )
    .await;
    assert_eq!(closed["outcome"], "closed", "{closed}");
}

/// The approval of a login for signing in covers one press of the form's button. A
/// real form in a real Chrome arrives once, and the second press asks the person.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires native Chrome and the hosted Windows HTTPS fixture"]
async fn windows_browser_headful_fill_login_sends_the_filled_form_once() {
    assert!(crate::test_browser::windows_headful_ci());
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    let sign_in = std::path::PathBuf::from(std::env::var_os("CK_WINDOWS_CAPTURE_SIGN_IN").unwrap());
    assert!(sign_in.with_file_name("ready").is_file());

    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    assert!(fixture.planes.enforce_windows_browser_refusals());
    fixture.planes.browser = Arc::new(
        Arc::try_unwrap(fixture.planes.browser)
            .ok()
            .expect("the fixture owns the browser plane")
            .with_login_material_source(Some(Arc::new(Vault::default()))),
    );
    let pin = schema_pin();
    let launched = call(&mut fixture, &pin, "launch", json!({})).await;
    assert_eq!(
        launched["outcome"],
        "launched",
        "{}",
        fixture.trace.startup.report(&launched)
    );
    fixture.allow_page(ORIGIN).await;
    let navigated = call(
        &mut fixture,
        &pin,
        "navigate",
        json!({
            "url": format!("{ORIGIN}/fill-sign-in"), "wait": "settle",
            "intent": "open the synthetic sign-in form",
            "severity": {"tier":1, "credential":false, "financial":false},
        }),
    )
    .await;
    assert_ok(&navigated);
    let snapshot = call(&mut fixture, &pin, "snapshot", json!({})).await;
    let filled = call(
        &mut fixture,
        &pin,
        "fill_login",
        json!({
            "snapshot_id": snapshot["snapshot_id"],
            "username_ref": element_ref(&snapshot, "textbox", "Sign-in username"),
            "password_ref": element_ref(&snapshot, "textbox", "Sign-in password"),
            "secret": SIGN_IN_LOGIN,
        }),
    )
    .await;
    assert_ok(&filled);
    assert_eq!(
        filled["note"],
        crate::browser::login_press::COVERS_ONE_PRESS,
        "{filled}"
    );

    for (press, allowed) in [("first", true), ("second", false)] {
        let snapshot = call(&mut fixture, &pin, "snapshot", json!({})).await;
        let pressed = call(
            &mut fixture,
            &pin,
            "click",
            json!({
                "ref": element_ref(&snapshot, "button", "Sign in to the fixture"),
                "snapshot_id": snapshot["snapshot_id"],
                "intent": "sign in to the synthetic fixture",
                "severity": {"tier":4, "credential":true, "financial":false},
            }),
        )
        .await;
        if allowed {
            assert_ok(&pressed);
        } else {
            assert!(
                pressed.pointer("/detail/grant_request").is_some(),
                "the {press} press needs an approval: {pressed}"
            );
        }
        page_saying(&mut fixture, &pin, press, "Fixture forms received: 1").await;
    }
    let closed = call(
        &mut fixture,
        &pin,
        "close",
        json!({"browser_session_id": launched["browser_session_id"]}),
    )
    .await;
    assert_eq!(closed["outcome"], "closed", "{closed}");
}

/// Chrome keeps a page that the tab leaves, and going back shows that same page again
/// with what its fields held, instead of loading it. It is expected to do so here: the
/// page allows storing, uses nothing that rules this out, and the tab goes to another page
/// of its site and back within seconds. The page has the loader it had before, and that is
/// how it is recognized.
///
/// Chrome decides by itself whether it keeps a page. If it loaded the page anew, reading it
/// is allowed (the next test shows that its password is empty then), and nothing was tried
/// here. The page says so, and the visit is repeated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires native Chrome and the hosted Windows HTTPS fixture"]
async fn windows_browser_headful_fill_login_page_that_comes_back_is_not_read() {
    assert!(crate::test_browser::windows_headful_ci());
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    let sign_in = std::path::PathBuf::from(std::env::var_os("CK_WINDOWS_CAPTURE_SIGN_IN").unwrap());
    assert!(sign_in.with_file_name("ready").is_file());

    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    assert!(fixture.planes.enforce_windows_browser_refusals());
    let vault = Arc::new(Vault::default());
    vault.approved.store(true, Ordering::SeqCst);
    fixture.planes.browser = Arc::new(
        Arc::try_unwrap(fixture.planes.browser)
            .ok()
            .expect("the fixture owns the browser plane")
            .with_login_material_source(Some(vault)),
    );
    let pin = schema_pin();
    let launched = call(&mut fixture, &pin, "launch", json!({})).await;
    assert_eq!(
        launched["outcome"],
        "launched",
        "{}",
        fixture.trace.startup.report(&launched)
    );
    fixture.allow_page(ORIGIN).await;
    let open = |path: &str| {
        json!({
            "url": format!("{ORIGIN}/{path}"), "wait": "settle",
            "intent": "open a page of the synthetic login fixture",
            "severity": {"tier":1, "credential":false, "financial":false},
        })
    };
    let mut loaded_anew = Vec::new();
    let (read, clicked) = loop {
        assert_ok(&call(&mut fixture, &pin, "navigate", open("fill-kept")).await);
        let snapshot = inspect_fields(&mut fixture, &pin, "Formless fields empty 1").await;
        let fields = json!({
            "snapshot_id": snapshot["snapshot_id"],
            "username_ref": element_ref(&snapshot, "textbox", "Formless username"),
            "password_ref": element_ref(&snapshot, "textbox", "Formless password"),
            "secret": LOGIN,
        });
        assert_ok(&call(&mut fixture, &pin, "fill_login", fields).await);

        assert_ok(&call(&mut fixture, &pin, "navigate", open("away")).await);
        let away = call(&mut fixture, &pin, "snapshot", json!({})).await;
        assert_ok(&away);
        // The reply to this click can already be a refusal to read the page that came back.
        let clicked = call(
            &mut fixture,
            &pin,
            "click",
            json!({
                "ref": element_ref(&away, "button", "Go back"),
                "snapshot_id": away["snapshot_id"],
                "intent": "go back to the filled page",
                "severity": {"tier":2, "credential":false, "financial":false},
            }),
        )
        .await;

        let end = tokio::time::Instant::now() + Duration::from_secs(10);
        // The page in between stays readable until Chrome has gone back.
        let (read, anew) = loop {
            let read = call(&mut fixture, &pin, "snapshot", json!({})).await;
            assert!(
                !read["state_text"]
                    .as_str()
                    .is_some_and(|text| text.contains("Fixture password restored")),
                "the reloaded page reported a nonempty password"
            );
            let anew = read["state_text"].as_str().and_then(|text| {
                text.lines()
                    .find(|line| line.contains("Fixture page loaded anew"))
                    .map(str::to_owned)
            });
            if anew.is_some()
                || read["detail"]["reason_code"] == "filled_login_expired"
                || tokio::time::Instant::now() >= end
            {
                break (read, anew);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        };
        match anew {
            Some(why) if loaded_anew.len() < 4 => loaded_anew.push(why),
            _ => break (read, clicked),
        }
    };
    assert_eq!(
        read["detail"]["reason_code"], "filled_login_expired",
        "Chrome loaded the page anew each time, or the filled page was read: {read}, after {clicked}; \
         earlier visits: {loaded_anew:?}"
    );
    let picture = call(&mut fixture, &pin, "screenshot", json!({})).await;
    assert_eq!(
        picture["detail"]["reason_code"], "filled_login_expired",
        "{picture}"
    );

    // Opened anew, the page has empty fields and can be read again.
    assert_ok(&call(&mut fixture, &pin, "navigate", open("fill-kept")).await);
    inspect_fields(&mut fixture, &pin, "Formless fields empty 1").await;
    let picture = call(&mut fixture, &pin, "screenshot", json!({})).await;
    assert_ok(&picture);
    let closed = call(
        &mut fixture,
        &pin,
        "close",
        json!({"browser_session_id": launched["browser_session_id"]}),
    )
    .await;
    assert_eq!(closed["outcome"], "closed", "{closed}");
}

/// Going back to a page that Chrome kept no copy of loads it anew, with a new loader, so
/// nothing recognizes it as the filled one and it can be read. That is safe because Chrome
/// puts back the user name then, but not the password. A real Chrome on Windows did so in
/// December 2026 with all four pages below, also with a password that the page showed as
/// plain text when the tab left it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "ci: requires native Chrome and the hosted Windows HTTPS fixture"]
async fn windows_browser_headful_fill_login_fields_after_going_back_to_a_reloaded_page() {
    assert!(crate::test_browser::windows_headful_ci());
    assert_eq!(std::env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    let sign_in = std::path::PathBuf::from(std::env::var_os("CK_WINDOWS_CAPTURE_SIGN_IN").unwrap());
    assert!(sign_in.with_file_name("ready").is_file());

    let mut fixture = BrowserFixture::new(
        TestHome::new(),
        explicit_config(),
        DiscoveryRoots::new(None, None, None),
        "primary",
    );
    assert!(fixture.planes.enforce_windows_browser_refusals());
    let vault = Arc::new(Vault::default());
    vault.approved.store(true, Ordering::SeqCst);
    fixture.planes.browser = Arc::new(
        Arc::try_unwrap(fixture.planes.browser)
            .ok()
            .expect("the fixture owns the browser plane")
            .with_login_material_source(Some(vault)),
    );
    let pin = schema_pin();
    let launched = call(&mut fixture, &pin, "launch", json!({})).await;
    assert_eq!(
        launched["outcome"],
        "launched",
        "{}",
        fixture.trace.startup.report(&launched)
    );
    fixture.allow_page(ORIGIN).await;
    let open = |path: &str| {
        json!({
            "url": format!("{ORIGIN}/{path}"), "wait": "settle",
            "intent": "open a page of the synthetic login fixture",
            "severity": {"tier":1, "credential":false, "financial":false},
        })
    };

    // How many pages the tab goes on, which is more than Chrome keeps copies of.
    const ONWARD: usize = 8;
    let mut seen = Vec::new();
    for page in ["password", "unstored", "shown", "plain-text"] {
        let assert_step = |reply: &Value, step: &str| {
            assert_eq!(reply["outcome"], "ok", "{page}, {step}: {reply}");
        };
        let path = format!("fill-restored-{page}");
        let opened = call(&mut fixture, &pin, "navigate", open(&path)).await;
        assert_step(&opened, "open");
        let snapshot = page_saying(&mut fixture, &pin, page, "Fixture load navigate anew").await;
        assert!(
            state_text(&snapshot).contains("username empty, password empty."),
            "{page}: {snapshot}"
        );
        let fields = json!({
            "snapshot_id": snapshot["snapshot_id"],
            "username_ref": element_ref(&snapshot, "textbox", "Restored username"),
            "password_ref": element_ref(&snapshot, "textbox", "Restored password"),
            "secret": LOGIN,
        });
        let filled = call(&mut fixture, &pin, "fill_login", fields).await;
        assert_step(&filled, "fill");
        if matches!(page, "shown" | "plain-text") {
            page_saying(&mut fixture, &pin, page, "Fixture password shown").await;
        }
        for step in 1..=ONWARD {
            let onward = open(&format!("onward?{step}"));
            let onward = call(&mut fixture, &pin, "navigate", onward).await;
            assert_step(&onward, "go on");
        }
        let away = call(&mut fixture, &pin, "snapshot", json!({})).await;
        assert_step(&away, "read the last page");
        let back = json!({
            "ref": element_ref(&away, "button", "Go back"),
            "snapshot_id": away["snapshot_id"],
            "intent": "go back to the page with the login fields",
            "severity": {"tier":2, "credential":false, "financial":false},
        });
        let clicked = call(&mut fixture, &pin, "click", back).await;
        // The page says below how it was shown, so the click needn't have waited for it.
        assert!(
            matches!(clicked["outcome"].as_str(), Some("ok" | "not_settled")),
            "{page}, go back: {clicked}"
        );
        let shown = how_it_came_back(&mut fixture, &pin).await;
        seen.push(format!("{page}: {shown}"));
    }
    let user = USERNAME.len();
    assert_eq!(
        seen,
        [
            format!("password: anew, username {user} characters, password empty"),
            format!("unstored: anew, username {user} characters, password empty"),
            format!("shown: anew, username {user} characters, password empty"),
            format!("plain-text: anew, username {user} characters, password empty"),
        ]
    );
    let closed = call(
        &mut fixture,
        &pin,
        "close",
        json!({"browser_session_id": launched["browser_session_id"]}),
    )
    .await;
    assert_eq!(closed["outcome"], "closed", "{closed}");
}

/// Read this variant of the page until it says this, for a page that needs a moment for it.
async fn page_saying(fixture: &mut BrowserFixture, pin: &str, page: &str, expected: &str) -> Value {
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = call(fixture, pin, "snapshot", json!({})).await;
        if snapshot["state_text"]
            .as_str()
            .is_some_and(|text| text.contains(expected))
        {
            return snapshot;
        }
        assert!(
            tokio::time::Instant::now() < end,
            "{page}: missing {expected}: {snapshot}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// What the page says about itself after the tab went back to it. It never panics, so that
/// one variant that behaves differently doesn't hide what the others do.
async fn how_it_came_back(fixture: &mut BrowserFixture, pin: &str) -> String {
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let read = call(fixture, pin, "snapshot", json!({})).await;
        let text = read["state_text"].as_str().unwrap_or_default();
        if let Some((_, said)) = text.split_once("Fixture load back_forward ") {
            return said.split('.').next().unwrap_or_default().to_owned();
        }
        // Only a page that kept its loader is refused for the login filled into it.
        if read["detail"]["reason_code"] == "filled_login_expired" {
            return "shown from the copy that Chrome kept".into();
        }
        if tokio::time::Instant::now() >= end {
            return format!("said nothing about its load: {read}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn assert_approval_requests(vault: &Vault, cingulate: &ScriptedConsent) {
    let requests = vault.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    for (request, login) in requests
        .iter()
        .zip([OTHER_ORIGIN_LOGIN, DECLINED_LOGIN, LOGIN, LOGIN])
    {
        assert_eq!(request["name"], login);
        assert_eq!(request["target"], json!({"origin": ORIGIN}));
        assert_eq!(request["coverage"], "scope");
        assert!(request["stamp"].is_object());
    }
    let cards = cingulate.cards();
    assert_eq!(cards.len(), 2);
    for (card, request_id) in cards.iter().zip([DECLINED_REQUEST, APPROVED_REQUEST]) {
        assert_eq!(card["kind"], "secret_use");
        assert_eq!(
            card["secret_use"]["items"],
            json!([{"request_id": request_id, "statement_b64url": STATEMENT}]),
        );
        assert_private(card.to_string().as_bytes(), "consent card");
    }
}

async fn assert_test_records(
    fixture: &BrowserFixture,
    calls: &InMemoryCallRecordStorage,
    successful_key: &str,
) {
    // The journal export joins the original serialized record lines.
    let journal = fixture.planes.browser.journal_export_for_test().await;
    assert_private(journal.as_bytes(), "browser journal");
    let fills: Vec<Value> = journal
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["capability"] == "browser.fill_login")
        .collect();
    assert_eq!(fills.len(), 4);
    assert_eq!(
        fills.last().unwrap()["payload"],
        json!({"outcome": "ok", "origin": ORIGIN, "filled": ["username", "password"]}),
    );

    let records = calls.contents().expect("the calls wrote records");
    assert_private(&records, "call records");
    assert!(String::from_utf8(records).unwrap().contains(successful_key));

    // This hook clones the production DisplayWrite before the event publisher
    // serializes it. Scan the same body value, not the stored record envelope.
    let display = fixture.planes.routes.display.recorded();
    assert!(display.iter().any(|entry| {
        entry.call_key == successful_key
            && entry.body["plane"] == "browser"
            && entry.body["action"] == "fill_login"
            && entry.body["outcome"] == "success"
    }));
    for entry in display.iter() {
        assert_private(&serde_json::to_vec(&entry.body).unwrap(), "display record");
    }
}
