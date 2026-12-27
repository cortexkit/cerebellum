use super::{CdpPipeIo, NavigationDriveError};
use crate::browser_session::{DriveContext, HeldPress};
use serde_json::{Map, Value};

/// What one CDP command does to the page: read it, change it, press a key or
/// button, or release one. Changes and presses must pass the call's dispatch
/// gate; a release of a recorded press may pass a stopped gate.
#[derive(Debug, PartialEq)]
pub(super) enum CommandEffect {
    /// Reads and setup that change nothing a person would see.
    Read,
    PrepareFocus,
    /// An ordinary mutation: input, navigation, focus, or a change to the
    /// page's selection.
    Mutation,
    /// A key or button press. It may stay held, so it is recorded before it
    /// is sent, with the release that would end it.
    Press(HeldPress),
    /// The release that pairs with a press.
    Release {
        session_id: Option<String>,
        method: &'static str,
        control: String,
    },
}

pub(super) const MOUSE_EVENT: &str = "Input.dispatchMouseEvent";
pub(super) const KEY_EVENT: &str = "Input.dispatchKeyEvent";

/// Runtime helpers that change selection or the viewport must pass the
/// dispatch gate even though their command is not in CDP's Input domain.
fn runtime_function_mutating(function: &str) -> bool {
    if function == crate::user_browser::functions::LABELLED_CHOOSE_OPTION {
        return true;
    }
    [
        ".select()",
        "setSelectionRange",
        "removeAllRanges",
        "collapse(",
        ".scrollBy(",
    ]
    .iter()
    .any(|mutation| function.contains(mutation))
}

pub(super) fn command_effect(
    method: &str,
    params: Option<&Map<String, Value>>,
    session_id: Option<&str>,
) -> CommandEffect {
    let param = |name: &str| {
        params
            .and_then(|params| params.get(name))
            .and_then(Value::as_str)
    };
    let input = |method: &'static str, control: &str, release_type: Option<&str>| {
        let session_id = session_id.map(str::to_owned);
        let control = control.to_string();
        match release_type {
            Some(release_type) => {
                let mut release = params.cloned().unwrap_or_default();
                if method == KEY_EVENT {
                    release.remove("text");
                    release.remove("unmodifiedText");
                }
                release.insert("type".into(), Value::String(release_type.into()));
                CommandEffect::Press(HeldPress {
                    session_id,
                    method,
                    control,
                    release,
                })
            }
            None => CommandEffect::Release {
                session_id,
                method,
                control,
            },
        }
    };
    match method {
        MOUSE_EVENT => {
            let button = param("button").unwrap_or("none");
            match param("type") {
                Some("mousePressed") => input(MOUSE_EVENT, button, Some("mouseReleased")),
                Some("mouseReleased") => input(MOUSE_EVENT, button, None),
                _ => CommandEffect::Mutation,
            }
        }
        KEY_EVENT => {
            let key = param("key").or(param("code")).unwrap_or("");
            match param("type") {
                Some("keyDown" | "rawKeyDown") => input(KEY_EVENT, key, Some("keyUp")),
                Some("keyUp") => input(KEY_EVENT, key, None),
                _ => CommandEffect::Mutation,
            }
        }
        "Emulation.setFocusEmulationEnabled" => CommandEffect::PrepareFocus,
        "Page.navigate"
        | "DOM.focus"
        | "DOM.scrollIntoViewIfNeeded"
        | "Page.handleJavaScriptDialog"
        | "Page.bringToFront"
        | "Target.activateTarget"
        | "Browser.setWindowBounds"
        | "Target.createTarget"
        | "Target.closeTarget"
        | "Storage.setCookies"
        | "Network.setCookies" => CommandEffect::Mutation,
        "Runtime.callFunctionOn"
            if param("functionDeclaration").is_some_and(runtime_function_mutating) =>
        {
            CommandEffect::Mutation
        }
        _ if method.starts_with("Input.") => CommandEffect::Mutation,
        _ => CommandEffect::Read,
    }
}

/// A stopped call sends no further command, except the release of its own
/// recorded press. Withholding that release could leave the person's input held.
pub(super) fn admit_command(
    context: Option<&DriveContext>,
    method: &str,
    effect: &CommandEffect,
) -> Result<Option<cerebellum_computer::dispatch::MayAct>, NavigationDriveError> {
    let refused = || NavigationDriveError::CommandDeadline {
        method: method.to_string(),
        command_sent: false,
    };
    if let CommandEffect::Release {
        session_id,
        method,
        control,
    } = effect
    {
        if context
            .is_some_and(|context| context.watch.holds(session_id.as_deref(), method, control))
        {
            return Ok(None);
        }
    }
    let terminal = context.and_then(|context| context.terminal.as_deref());
    if matches!(effect, CommandEffect::Read | CommandEffect::PrepareFocus) {
        // Focus alone prepares the page; it must not claim that input was sent.
        let permission_revoked = matches!(effect, CommandEffect::PrepareFocus)
            && context
                .and_then(|context| context.grants.as_deref())
                .is_some_and(|grants| !grants.is_live());
        return if terminal.is_some_and(|terminal| terminal.gate.stopped()) || permission_revoked {
            Err(refused())
        } else {
            Ok(None)
        };
    }
    let background = cerebellum_core::dispatch_witness::DispatchWitness::outside_tool_calls();
    let admission = crate::browser::activity::admit(
        terminal,
        context.and_then(|context| context.grants.as_deref()),
        context.map_or(&background, |context| &context.witness),
        || true,
    )
    .map_err(|_| refused())?;
    if let (Some(context), CommandEffect::Press(press)) = (context, effect) {
        context.watch.hold(press.clone());
    }
    Ok(Some(admission))
}

pub(super) fn write_effect(
    pipe: &mut impl CdpPipeIo,
    bytes: &[u8],
    _admission: cerebellum_computer::dispatch::MayAct,
    context: Option<&DriveContext>,
) -> std::io::Result<()> {
    if let Some(context) = context {
        crate::browser::activity::begin(&context.activity);
    }
    pipe.write_frame(bytes)
}

/// Update the possibly held presses once Chrome answers a command. A release
/// it accepted ends its press; a press it refused never went down.
pub(super) fn settle_command(context: &DriveContext, effect: &CommandEffect, accepted: bool) {
    match effect {
        CommandEffect::Release {
            session_id,
            method,
            control,
        } if accepted => context
            .watch
            .released(session_id.as_deref(), method, control),
        CommandEffect::Press(press) if !accepted => {
            context
                .watch
                .released(press.session_id.as_deref(), press.method, &press.control)
        }
        _ => {}
    }
}
