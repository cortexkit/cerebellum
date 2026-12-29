//! `computer.wait`: poll one accessibility predicate of one application.

use super::*;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use cerebellum_computer::dispatch::{wait_until_predicate, PlatformPredicatePoller};

pub(crate) const MAX_WAIT_TIMEOUT_MS: u64 = 30_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ParsedWait {
    /// The bundle identity of the application the predicate's elements live
    /// in, and the one the admitting lease must be held for.
    pub(super) app: String,
    pub(super) predicate: PostCondition,
    pub(super) timeout_ms: u64,
}

/// Every field `computer.wait` accepts. All three are required.
pub(super) const WAIT_REQUEST_FIELDS: [&str; 3] = ["app", "predicate", "timeout_ms"];

impl<B, D> ComputerPlane<B, D>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    /// Poll one accessibility predicate until it settles, expires, or is cancelled.
    ///
    /// The request names the application its predicate's elements live in, and
    /// the app grant that admits the wait is the grant for that application: a
    /// wait never borrows whichever application some earlier call selected.
    pub(super) async fn serve_wait<C: MonotonicClock>(
        &self,
        arguments: &Value,
        context: ServeContext<'_, C>,
    ) -> Value {
        let parsed = match parse_wait_request(arguments) {
            Ok(parsed) => parsed,
            Err(refusal) => return refusal,
        };
        let ServeContext {
            cancel,
            grantee: _,
            identity,
            management,
            consent,
            clock: _,
            now_ms: _,
        } = context;
        let (grant, admission) = match self
            .admit_app(management, &parsed.app, &consent, &cancel)
            .await
        {
            Ok(admitted) => admitted,
            Err(AppRefusal::Consent(ConsentRefusal::Cancelled)) => {
                return cancelled_before_polling_reply(parsed.predicate)
            }
            Err(refusal) => return refusal.reply(&parsed.app),
        };
        let work = quarantine::CallWork::current();
        work.note_app(&grant.bundle_identity);
        if let Some(locked) = self.locked_after_wait(admission.waited, &admission) {
            return locked;
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            let predicate = parsed.predicate;
            // A wait places a reading badge as `read_state` does.
            self.badges(management.apps.application_name(&grant))
                .schedule(
                    cursor::Identity::current(identity.agent_project_id.clone()),
                    cerebellum_computer::cursor::CursorKind::Reading,
                    grant.clone(),
                    cursor::ReadAim {
                        preferred: None,
                        focused: None,
                    },
                    None,
                    cursor::WindowChoice::Frontmost,
                );
            let timeout_ms = parsed.timeout_ms;
            #[cfg(all(test, windows))]
            let windows_app_state = self.windows_app_state_for_test.clone();
            if let Some(busy) = work.bind(&self.serializer.quarantine, &grant).await {
                return busy;
            }
            #[cfg(target_os = "macos")]
            let check_permission = crate::grant_enforcement::commit_checker();
            match tokio::task::spawn_blocking(move || {
                let _ax = work.bound_ax();
                if !work.process_live(&grant) { return None; }
                let lock_work = work.clone();
                #[cfg(all(test, windows))]
                if let Some(source) = windows_app_state {
                    let mut poller = cerebellum_computer::platform::windows::app_state::WindowsAppStatePoller::new(source, grant, Box::new(move || lock_work.screen_locked()));
                    return Some(wait_until_predicate(&mut poller, predicate, timeout_ms, &|| cancel.is_cancelled()));
                }
                let driver = NativeComputerPlatformDriver::default();
                #[cfg(target_os = "macos")]
                let driver = {
                    let target = grant.clone();
                    let witness = identity.witness;
                    driver.with_wait_opt_in(move |pid| {
                        if let Some(leave) = work.may_act(Some(&target), &witness, check_permission) {
                            let effect = work.begin_effect();
                            prepare_wait_accessibility(leave, pid);
                            work.effect_returned(effect);
                        }
                    })
                };
                let mut poller = PlatformPredicatePoller::new(
                    driver,
                    grant,
                    Box::new(move || lock_work.screen_locked()),
                );
                Some(wait_until_predicate(&mut poller, predicate, timeout_ms, &|| {
                    cancel.is_cancelled()
                }))
            })
            .await
            {
                Ok(Some(result)) => {
                    let mut reply = wait_wire_reply(result);
                    crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                    reply
                }
                _ => {
                    wait_indeterminate_reply(None, json!({"reason": "polling_task_unavailable"}))
                }
            }
        }

        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            #[cfg(target_os = "linux")]
            if let Some(session) = self.linux_session.clone() {
                if let Some(busy) = work.bind(&self.serializer.quarantine, &grant).await {
                    return busy;
                }
                return linux::poll_wait(
                    session,
                    work,
                    grant,
                    parsed.predicate,
                    parsed.timeout_ms,
                    cancel,
                    admission,
                )
                .await;
            }
            let _ = (grant, cancel, identity);
            let mut reply = wait_indeterminate_reply(
                Some(parsed.predicate),
                json!({"reason": "scoped_accessibility_read_unsupported"}),
            );
            crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
            reply
        }
    }
}

#[cfg(target_os = "macos")]
fn prepare_wait_accessibility(_leave: cerebellum_computer::dispatch::MayAct, pid: u32) {
    cerebellum_macos::prepare_manual_accessibility(pid);
}

pub(super) fn parse_wait_request(arguments: &Value) -> Result<ParsedWait, Value> {
    let Some(object) = arguments.as_object() else {
        return Err(invalid_wait_request("$", "wrong_type"));
    };
    if let Some(field) = object
        .keys()
        .filter(|field| !WAIT_REQUEST_FIELDS.contains(&field.as_str()))
        .min()
    {
        return Err(invalid_wait_request(field, "unknown_field"));
    }
    let app = match object.get("app") {
        Some(Value::String(app)) if !app.trim().is_empty() => app.clone(),
        Some(Value::String(_)) => return Err(invalid_wait_request("app", "empty_value")),
        Some(_) => return Err(invalid_wait_request("app", "wrong_type")),
        None => return Err(invalid_wait_request("app", "missing_field")),
    };
    let Some(predicate) = object.get("predicate") else {
        return Err(invalid_wait_request("predicate", "missing_field"));
    };
    let predicate = parse_wait_predicate(predicate).ok_or_else(invalid_wait_predicate_request)?;
    if !predicate.element().is_usable() {
        return Err(invalid_wait_request("predicate", "unusable_element_name"));
    }
    let Some(timeout_ms) = object.get("timeout_ms").and_then(Value::as_u64) else {
        return Err(invalid_wait_request(
            "timeout_ms",
            if object.contains_key("timeout_ms") {
                "wrong_type"
            } else {
                "missing_field"
            },
        ));
    };
    if timeout_ms > MAX_WAIT_TIMEOUT_MS {
        return Err(invalid_wait_request("timeout_ms", "exceeds_maximum"));
    }
    Ok(ParsedWait {
        app,
        predicate,
        timeout_ms,
    })
}

/// Flat calls may send readable text or a JSON string; first-party callers
/// can continue sending the typed object.
fn parse_wait_predicate(value: &Value) -> Option<PostCondition> {
    match value {
        Value::String(text) => serde_json::from_str::<PostCondition>(text)
            .ok()
            .or_else(|| parse_text_wait_predicate(text)),
        _ => serde_json::from_value::<PostCondition>(value.clone()).ok(),
    }
}

/// Map each readable spelling directly to the closed predicate vocabulary.
fn parse_text_wait_predicate(text: &str) -> Option<PostCondition> {
    let (kind, body) = text.split_once(' ')?;
    match kind {
        "element_present" => Some(PostCondition::ElementPresent {
            element: parse_wait_element(body)?,
        }),
        "element_absent" => Some(PostCondition::ElementAbsent {
            element: parse_wait_element(body)?,
        }),
        "element_focused" => Some(PostCondition::ElementFocused {
            element: parse_wait_element(body)?,
        }),
        "element_enabled_is" => {
            let (expected, element) = body.split_once(' ')?;
            let expected = match expected {
                "true" => true,
                "false" => false,
                _ => return None,
            };
            Some(PostCondition::ElementEnabledIs {
                element: parse_wait_element(element)?,
                expected,
            })
        }
        "element_value_equals" => {
            let (element, expected) = body.split_once(" => ")?;
            Some(PostCondition::ElementValueEquals {
                element: parse_wait_element(element)?,
                expected: expected.to_owned(),
            })
        }
        _ => None,
    }
}

/// A selector is either an accessibility identifier or an exact role/title
/// pair, the two element keys the wait engine can resolve without guessing.
fn parse_wait_element(selector: &str) -> Option<AccessibilityElementName> {
    let (form, value) = selector.split_once('=')?;
    match form {
        "Identifier" => Some(AccessibilityElementName::Identifier(value.to_owned())),
        "Role:Title" => {
            let (role, title) = value.split_once(':')?;
            Some(AccessibilityElementName::role_and_title(role, title))
        }
        _ => None,
    }
}

fn invalid_wait_predicate_request() -> Value {
    json!({
        "outcome": "invalid_request",
        "field": "predicate",
        "reason": "invalid_predicate",
        "remedy": "Use <kind> Identifier=<identifier> (for example, element_present Identifier=ready) or <kind> Role:Title=<role>:<title> (for example, element_present Role:Title=AXButton:Save on macOS). For element_enabled_is, put true or false before the selector; for element_value_equals, append => <expected text>. JSON strings containing the existing predicate object are also accepted.",
    })
}

/// A wait request that could not be parsed, refused as `invalid_request`
/// naming the field and why, like every other row that parses input.
fn invalid_wait_request(field: &str, reason: &str) -> Value {
    json!({
        "outcome": "invalid_request",
        "field": field,
        "reason": reason,
    })
}
