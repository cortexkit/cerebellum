//! Navigating out of a page that another extension has a frame in.
//!
//! Chrome then keeps our debugger out of the whole tab, so the page can't be
//! read, and not even be left the ordinary way. The extension can leave it
//! through about:blank, which removes the frame and also whatever was typed
//! into the page. Only `navigate` does that, because it replaces the page
//! anyway. The refused read brings the counters that say whether the person has
//! used the page since, so the navigation is checked against the moment the
//! call began, like any other.

use super::*;

/// What the extension knows about a page it can't read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Counters {
    interaction_epoch: u64,
    observer_continuity: u64,
}

#[derive(Default)]
pub(super) struct ExtensionFrame {
    /// The counters that came with the last refusal, until someone takes them.
    page: Option<Counters>,
    /// The next plan may leave the page.
    leave: bool,
    /// The call has left the page, and its navigation was not sent.
    page_left: bool,
}

const TAB_EMPTY: &str = "This call had to leave the page that was open, so the tab is empty now and what was typed into that page is gone. Call navigate again with the address. If that is refused too, open the page in a new tab with open_tab.";

fn with<T: Default>(change: impl FnOnce(&mut ExtensionFrame) -> T) -> T {
    EXECUTION
        .try_with(|execution| {
            change(
                &mut execution
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extension_frame,
            )
        })
        .unwrap_or_default()
}

/// Remember what a refusal says about such a page.
pub(super) fn note(detail: &Value) {
    let page = (detail["reason"] == "debugger_busy"
        && detail["attach_reason"] == "extension_frame")
        .then(|| Counters::deserialize(&detail["page_counters"]).ok())
        .flatten();
    with(|frame| {
        frame.page = page;
        frame.page_left |= detail["page_left"] == true;
    });
}

/// Whether an extension must know how to leave a page to run `command`.
pub(crate) fn needed(command: &Value) -> bool {
    command.get("leave_extension_frame").is_some()
}

/// Let this plan leave the page if the call has decided on that.
pub(super) fn mark(command: &mut Value) {
    if with(|frame| std::mem::take(&mut frame.leave)) {
        command["leave_extension_frame"] = json!(true);
    }
}

/// Navigate although `refused`, the read at the call's start, found another
/// extension's frame. Any other refusal is returned as it is.
pub(super) async fn navigate(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    refused: Value,
) -> Result<Value, Value> {
    let Some(page) = with(|frame| frame.page.take()) else {
        return Err(refused);
    };
    prompts::guard_dispatch(context, tab)?;
    // The site is asked about while the page is still there.
    let site = origin(args["url"].as_str().expect("validated url"))?;
    let severity =
        authorization::effective_severity(Action::Navigate, declared_severity(args)?, None)
            .map_err(|_| refusal("severity_below_floor"))?;
    let once = context
        .authorize(&site, severity, BTreeSet::new())
        .await
        .map_err(static_refusal)?;
    let policy = context.navigation_policy(once.severity, &once.hazards, [&once]);
    leave(context, tab, args, page, &once, policy).await
}

/// Go on with a navigation whose second read, after the person's answer, found
/// another extension's frame in the page that the first one could read.
pub(super) async fn navigate_from(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    current: &Document,
    refused: Value,
    once: &InvocationGrant,
    policy: navigation_guard::Policy,
) -> Result<Value, Value> {
    let page = with(|frame| frame.page.take());
    let Some(page) = page.filter(|_| current.error_page.is_none()) else {
        return Err(refused);
    };
    current.check_observer(Some(page.observer_continuity))?;
    if current.interaction != page.interaction_epoch {
        return Err(read_again(false));
    }
    leave(context, tab, args, page, once, policy).await
}

async fn leave(
    context: &Context<'_>,
    tab: &str,
    args: &Value,
    page: Counters,
    once: &InvocationGrant,
    policy: navigation_guard::Policy,
) -> Result<Value, Value> {
    bind_observer_continuity(page.observer_continuity);
    // If the tab stays empty, the next `navigate` may leave the blank page
    // without an observer. The extension checks that the blank page is its own.
    context.target().state().unobserved_blank.insert(tab.into());
    with(|frame| frame.leave = true);
    let sent = Sent {
        interaction: Some(page.interaction_epoch),
        left_url: None,
    };
    send_navigation(context, tab, args, sent, once, policy)
        .await
        .map_err(|mut reply| {
            if with(|frame| frame.page_left) {
                let said = match reply["remedy"].as_str() {
                    Some(remedy) => Some(remedy.to_owned()),
                    None => reply.as_object().and_then(refusal_text::text),
                };
                reply["remedy"] = json!(said.map_or_else(
                    || TAB_EMPTY.to_owned(),
                    |said| format!("{said} {TAB_EMPTY}")
                ));
            }
            reply
        })
}
