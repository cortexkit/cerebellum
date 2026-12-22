use super::*;

const REMEDY: &str = "This page needs the person to sign in or confirm. Tell them, and use present to bring the tab to them; don't fill it in or navigate away.";
pub(super) const CLICK_HINT: &str = "Chrome or the system may be asking the person to confirm (for example a passkey or Touch ID). Tell them and wait; use present to bring the tab to them.";

#[derive(Default)]
pub(super) struct TabPrompts {
    seen: Option<Seen>,
    handoff: Option<Handoff>,
}

struct Seen {
    document: CommittedDocument,
    site: String,
    signed_in: bool,
    prompt: bool,
}

struct Handoff {
    until: tokio::time::Instant,
    document: Option<CommittedDocument>,
    saw_prompt: bool,
}

const HANDOFF_DURATION: Duration =
    Duration::from_millis(crate::browser_session::HANDOFF_DURATION_MS);

impl TabPrompts {
    fn active(&mut self) -> Option<&mut Handoff> {
        if self
            .handoff
            .as_ref()
            .is_some_and(|handoff| handoff.until <= tokio::time::Instant::now())
        {
            self.handoff = None;
        }
        self.handoff.as_mut()
    }

    fn open(&mut self) {
        self.handoff = Some(Handoff {
            until: tokio::time::Instant::now() + HANDOFF_DURATION,
            document: self.seen.as_ref().map(|seen| seen.document.clone()),
            saw_prompt: self.seen.as_ref().is_some_and(|seen| seen.prompt),
        });
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Presented {
    tab: String,
    connection_epoch: u64,
}

pub(super) async fn control(context: &Context<'_>, tab: &str) -> Result<Value, Value> {
    let target = context.target();
    target.owned(context.route, tab, context.connection)?;
    {
        let mut state = target.state();
        let prompts = state.prompts.entry(tab.into()).or_default();
        if context.action == "resume" {
            return Ok(if prompts.active().is_some() {
                prompts.handoff = None;
                json!({"browser":"user","tab":tab,"outcome":"resumed","handoff":"closed_by_caller","input_dispatched":false})
            } else {
                json!({"browser":"user","tab":tab,"outcome":"no_handoff","remedy":"No tab is with the person now, so there is nothing to resume. Go on, or call present to bring a tab to them.","input_dispatched":false})
            });
        }
        if prompts.active().is_some() {
            return Ok(
                json!({"browser":"user","tab":tab,"outcome":"handoff_open","remedy":"The person already has this tab after an earlier present. Wait until they are done, then call resume.","input_dispatched":false}),
            );
        }
    }
    revision::require_revision(context, revision::PRESENT_MIN_REVISION).await?;
    context
        .planes
        .browser
        .journal_user_browser(
            &context.facts.identity,
            "present",
            None,
            "dispatch_committed",
            None,
            None,
        )
        .await
        .map_err(|_| refusal("journal_unavailable"))?;
    if !crate::grant_enforcement::commit_current() {
        return Err(refusal("grant_revoked"));
    }
    // Reserve the handoff before sending the focus command. If the caller
    // times out after Chrome activates the tab, the person still has control.
    {
        let mut state = target.state();
        if state.connection != Some(context.connection)
            || state.claim_owner(tab) != Some(context.route)
        {
            return Err(read_again(false));
        }
        state.prompts.entry(tab.into()).or_default().open();
    }
    let result = invoke(
        context.bridge(),
        context.route,
        &context.cancel,
        "present",
        json!({"tab":tab}),
        Some(context.connection),
    )
    .await;
    let (raw, _) = result.map_err(|mut reply| {
        if reply["input_dispatched"] == false {
            let mut state = target.state();
            if state.connection == Some(context.connection)
                && state.claim_owner(tab) == Some(context.route)
            {
                state.prompts.entry(tab.into()).or_default().handoff = None;
            }
        }
        if reply["reason"] == "present_failed" {
            reply["outcome"] = json!("present_failed");
            if reply["input_dispatched"] != false {
                reply["remedy"] = json!("The tab may already be in front of the person. Don't call present again. Ask them, then call resume.");
            }
        }
        reply
    })?;
    let response: Presented =
        decode("present_reply", raw).map_err(|reply| prior_input(reply, true))?;
    if response.tab != tab
        || response.connection_epoch != context.connection
        || context.bridge().connected_epoch() != Some(context.connection)
    {
        return Err(read_again(true));
    }
    if let Some(handoff) = target
        .state()
        .prompts
        .get_mut(tab)
        .and_then(TabPrompts::active)
    {
        handoff.until = tokio::time::Instant::now() + HANDOFF_DURATION;
    }
    Ok(
        json!({"browser":"user","tab":tab,"outcome":"presented","expires_in_ms":crate::browser_session::HANDOFF_DURATION_MS,"input_dispatched":true}),
    )
}

/// A presented tab can be inspected with an existing site grant, never by
/// raising another consent card while the person is at the keyboard.
pub(super) async fn guard_action(
    context: &Context<'_>,
    tab: &str,
    document: &Document,
) -> Result<(), Value> {
    if remaining(context, tab).is_none() {
        return Ok(());
    }
    let observation = probe(context, tab, document, None).await;
    let Some(expires_in_ms) = remaining(context, tab) else {
        return Ok(());
    };
    Err(handoff_refusal(tab, expires_in_ms, observation))
}

/// Consent or a checked read may have waited while another call presented the
/// tab. Recheck without a Chrome round trip before sending a mutating plan.
pub(super) fn guard_dispatch(context: &Context<'_>, tab: &str) -> Result<(), Value> {
    match remaining(context, tab) {
        Some(expires_in_ms) => Err(handoff_refusal(tab, expires_in_ms, None)),
        None => Ok(()),
    }
}

fn handoff_refusal(tab: &str, expires_in_ms: u64, observation: Option<Value>) -> Value {
    let mut reply = refusal("human_in_control");
    reply["tab"] = json!(tab);
    reply["expires_in_ms"] = json!(expires_in_ms);
    if let Some(needs_person) = observation {
        add(&mut reply, needs_person);
    } else {
        reply["remedy"] = json!("The person is using this tab after you called present. Wait until they are done, then call resume before you act on it.");
    }
    reply
}

fn remaining(context: &Context<'_>, tab: &str) -> Option<u64> {
    let mut state = context.target().state();
    let handoff = state.prompts.get_mut(tab)?.active()?;
    Some(
        handoff
            .until
            .saturating_duration_since(tokio::time::Instant::now())
            .as_millis() as u64,
    )
}

pub(super) fn commands(frame: &FrameDocument) -> Vec<Value> {
    vec![
        command("Accessibility.enable", json!({})),
        command(
            "Accessibility.getFullAXTree",
            json!({"frameId":frame.frame_id}),
        ),
        command("DOM.enable", json!({})),
        command(
            "DOM.getFlattenedDocument",
            json!({"depth":-1,"pierce":true}),
        ),
    ]
}

pub(super) async fn probe(
    context: &Context<'_>,
    tab: &str,
    document: &Document,
    once: Option<&InvocationGrant>,
) -> Option<Value> {
    document.check_observer(None).ok()?;
    let site = origin(&document.committed.url).ok()?;
    // The page is read here before the refused action's own site check runs, so
    // its connected address has not been checked by anything else yet.
    let peer = context.peer_scope(&site, document.root_network());
    if !context.granted_with_peer(
        &site,
        Severity::new(1, false, false),
        &BTreeSet::new(),
        once,
        peer,
    ) {
        return None;
    }
    bind_observer_continuity(document.observer_continuity);
    let frame = document
        .frames
        .iter()
        .find(|frame| frame.parent_id.is_none())?;
    let result = context
        .cdp_frame(tab, Some(document.interaction), frame, commands(frame))
        .await
        .ok()?;
    let nodes = result.results[1]["nodes"].as_array()?;
    let dom = result.results[3].as_object()?;
    let capture = snapshot_from_capture(
        nodes,
        dom,
        tab,
        &frame.frame_id,
        document.interaction,
        &frame.url,
        &frame.origin,
    )
    .ok()?;
    let facts = Page::from_capture(&capture, dom, frame);
    observe(context, tab, document, facts)
}

pub(super) struct Page {
    prompt: bool,
    signed_in: bool,
    complete: bool,
}

impl Page {
    pub(super) fn from_capture(
        capture: &crate::browser::navigation::BrowserSnapshotObservation,
        dom: &serde_json::Map<String, Value>,
        frame: &FrameDocument,
    ) -> Self {
        let mut page = Self {
            prompt: false,
            signed_in: false,
            complete: !capture.ax_truncated
                && !capture.refs_truncated
                && dom
                    .get("nodes")
                    .and_then(Value::as_array)
                    .is_some_and(|nodes| !nodes.is_empty()),
        };
        // The accessibility traversal omits hidden nodes and stops at iframe
        // boundaries. Check the visible refs before zoom or output filtering.
        for reference in &capture.refs {
            if reference
                .backend_identity
                .as_ref()
                .is_none_or(|id| id.frame_id != frame.frame_id)
            {
                continue;
            }
            let control = reference
                .raw_name
                .as_deref()
                .filter(|_| reference.raw_role.as_deref().is_some_and(control_role));
            page.signed_in |= control.is_some_and(sign_out);
            // A page can wait for a passkey alone and show no field at all.
            if control.is_some_and(|name| passkey_way_in(&control_label(name))) {
                let disabled = capture
                    .facts
                    .get(&reference.captured.reference)
                    .is_some_and(|facts| facts.states.iter().any(|state| state == "disabled"));
                if disabled {
                    // A page may disable the button while Chrome asks for the
                    // passkey. That is no request, but doesn't end one either.
                    page.complete = false;
                } else {
                    page.prompt = true;
                }
            }
            if let Ok(record) = &reference.classification {
                page.prompt |= record.is_credential_field()
                    || record
                        .target_autocomplete_tokens
                        .iter()
                        .any(|token| token == "webauthn")
                    || (record.activation_invokes_form_submit && record.credential);
            } else if reference.raw_role.as_deref().is_some_and(|role| {
                control_role(role)
                    || matches!(role, "textbox" | "searchbox" | "spinbutton" | "combobox")
            }) {
                // A failed classification cannot establish the prompt is gone.
                page.complete = false;
            }
        }
        page
    }
}

pub(super) fn observe(
    context: &Context<'_>,
    tab: &str,
    document: &Document,
    page: Page,
) -> Option<Value> {
    let site = origin(&document.committed.url).ok()?;
    let mut state = context.target().state();
    if state.connection != Some(context.connection) || state.claim_owner(tab) != Some(context.route)
    {
        return None;
    }
    let prompts = state.prompts.entry(tab.into()).or_default();
    let seen = document.committed.clone();
    let signed_in = page.signed_in
        || (page.prompt
            && prompts
                .seen
                .as_ref()
                .is_some_and(|prior| prior.site == site && prior.signed_in));
    if let Some(handoff) = prompts.active() {
        let original = handoff.document.get_or_insert_with(|| seen.clone());
        if !page.prompt && page.complete && (handoff.saw_prompt || *original != seen) {
            prompts.handoff = None;
        } else {
            handoff.saw_prompt |= page.prompt;
        }
    }
    if page.complete || page.prompt || page.signed_in {
        prompts.seen = Some(Seen {
            document: seen,
            site: site.clone(),
            signed_in,
            prompt: page.prompt,
        });
    }
    page.prompt
        .then(|| json!({"kind":if signed_in { "confirm" } else { "sign_in" }, "site":site}))
}

pub(super) fn add(reply: &mut Value, needs_person: Value) {
    if !needs_person.is_null() {
        reply["needs_person"] = needs_person;
        reply["remedy"] = json!(match reply["remedy"].as_str() {
            Some(prior) if prior != REMEDY => format!("{REMEDY} {prior}"),
            _ => REMEDY.to_owned(),
        });
    }
}

fn control_role(role: &str) -> bool {
    matches!(role, "button" | "link" | "menuitem")
}

fn sign_out(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "sign out" | "sign-out" | "log out" | "logout" | "log off"
    )
}

/// A control's name in lower case, with single spaces in place of hyphens.
fn control_label(name: &str) -> String {
    let name = name.to_lowercase().replace('-', " ");
    let label = name.split_whitespace().collect::<Vec<_>>().join(" ");
    label.replace("pass key", "passkey")
}

/// Whether a control with this label asks for a passkey or a security key to
/// get in. The whole label has to match: pages that manage passkeys name them
/// too, and have nothing to ask of the person.
fn passkey_way_in(label: &str) -> bool {
    [
        "use ",
        "sign in with ",
        "log in with ",
        "continue with ",
        "verify with ",
    ]
    .iter()
    .filter_map(|ask| label.strip_prefix(ask))
    .any(|key| {
        let key = ["a ", "your "]
            .iter()
            .find_map(|article| key.strip_prefix(article))
            .unwrap_or(key);
        matches!(key, "passkey" | "security key")
    })
}

pub(super) fn sign_in_control(role_name: &(String, String)) -> bool {
    let (role, name) = role_name;
    if !control_role(role) {
        return false;
    }
    let label = control_label(name);
    passkey_way_in(&label)
        || matches!(label.as_str(), "sign in" | "log in" | "login" | "passkey")
        || label.starts_with("sign in with ")
        || label.starts_with("log in with ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_request_for_a_passkey_or_security_key_is_a_way_in() {
        for name in [
            "Use passkey",
            "Use a passkey",
            "Use your passkey",
            "Sign in with a passkey",
            "Sign-in with a passkey",
            "Log in with your passkey",
            "Continue with passkey",
            "Verify with your passkey",
            "Use security key",
            "Use a security key",
            "USE A SECURITY-KEY",
            "Use pass-key",
            "  use\u{a0}your\n passkey ",
        ] {
            assert!(passkey_way_in(&control_label(name)), "{name}");
            for role in ["button", "link", "menuitem"] {
                assert!(
                    sign_in_control(&(role.into(), name.into())),
                    "{role} {name}"
                );
            }
            assert!(!sign_in_control(&("heading".into(), name.into())), "{name}");
        }
        for name in [
            "",
            "Passkey",
            "Passkeys",
            "Use passkeys",
            "Add a passkey",
            "Add passkey",
            "Create a passkey",
            "Register a passkey",
            "Register",
            "Register new security key",
            "Delete passkey",
            "Remove your passkey",
            "Rename passkey",
            "Manage passkeys",
            "Learn more about passkeys",
            "Use a passkey to sign in faster next time",
            "Don't use a passkey",
            "Sign in",
            "Sign in with Google",
            "Continue with Google",
            "Use your password",
        ] {
            assert!(!passkey_way_in(&control_label(name)), "{name}");
        }
        // These don't say that a page waits for the person, but a click on
        // them that changes nothing can still have opened Chrome's own dialog.
        for name in [
            "Sign in",
            "Log-in",
            "Login",
            "Passkey",
            "Sign in with Google",
        ] {
            assert!(sign_in_control(&("button".into(), name.into())), "{name}");
        }
        for name in ["Continue with Google", "Passkeys", "Add a passkey"] {
            assert!(!sign_in_control(&("button".into(), name.into())), "{name}");
        }
    }
}
