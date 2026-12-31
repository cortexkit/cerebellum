//! Read the applied agent browser choice without entering a conversation.

use serde_json::{json, Map, Value};
use subc_protocol::Frame;
use tokio::sync::mpsc;

use super::ability_access;
use crate::{
    browser_choice::{
        detection::{Detection, DetectionChoice},
        BrowserChoice,
    },
    AcceptedBindFacts, ModuleError, Planes, TerminalArbiter,
};

#[cfg(any(test, all(module_fixtures, windows, windows_agent_browser_reviewed)))]
type TestResolve = dyn Fn(
        crate::browser_choice::BrowserProduct,
        cerebellum_browser::for_tests::resolution::ResolutionBudget,
    ) -> Result<(), cerebellum_browser::for_tests::resolution::ResolutionFailure>
    + Send
    + Sync;

#[cfg(any(test, all(module_fixtures, windows, windows_agent_browser_reviewed)))]
#[derive(Clone)]
pub(crate) struct TestDetector {
    pub(crate) hooks: cerebellum_browser::for_tests::resolution::DetectionHooks,
    pub(crate) resolve: std::sync::Arc<TestResolve>,
}

pub(super) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    request: &Map<String, Value>,
) -> Result<(), ModuleError> {
    let gate = TerminalArbiter::current();
    let stopped = || gate.as_ref().is_some_and(|gate| gate.gate.stopped());
    if stopped() {
        return Ok(());
    }
    let reply = if facts.scope.is_some() || !ability_access::desktop_operator(facts) {
        ability_access::refusal("operator_authority_required")
    } else if let Err(reply) = empty_params(request) {
        reply
    } else {
        let result = match detect(planes).await {
            Detection::Detected { name } => json!({"status": "detected", "product": name.as_str()}),
            Detection::NotInstalled => json!({"status": "not_installed"}),
            Detection::Unverified => json!({"status": "unverified"}),
            Detection::Off => json!({"status": "off"}),
            Detection::Unsupported => json!({"status": "unsupported"}),
        };
        json!({"result": result})
    };
    if !stopped() {
        let h = &frame.header;
        crate::send_tool_response(writer, h.ver, h.channel, h.epoch, h.corr, reply).await?;
    }
    Ok(())
}

fn empty_params(request: &Map<String, Value>) -> Result<(), Value> {
    let params = ability_access::member(request, "params", "/params", Value::as_object)?;
    match params.keys().min() {
        None => Ok(()),
        Some(key) => Err(ability_access::invalid(
            ability_access::pointer("", key),
            "unknown_field",
        )),
    }
}

async fn detect(planes: &Planes) -> Detection {
    let choice = match &planes.browser_choice {
        // An explicit launch fixture does not represent managed Automatic settings.
        BrowserChoice::Disabled | BrowserChoice::Explicit(_) => DetectionChoice::Disabled,
        BrowserChoice::Automatic { product } => DetectionChoice::Automatic {
            product: product.clone(),
        },
    };
    let config = planes.browser_timing.into_pathless_config();
    #[cfg(any(test, all(module_fixtures, windows, windows_agent_browser_reviewed)))]
    if let Some(detector) = &planes.browser_detection_for_test {
        let resolve = detector.resolve.clone();
        return cerebellum_browser::for_tests::resolution::detect(
            choice,
            &config,
            move |product, budget| resolve(product, budget),
            Some(detector.hooks),
        )
        .await;
    }
    #[cfg(target_os = "linux")]
    return crate::browser_choice::detection::detect_linux(choice, &config).await;
    #[cfg(target_os = "macos")]
    return crate::browser_choice::detection::detect_macos(choice, &config).await;
    #[cfg(windows)]
    return crate::browser_choice::detection::detect_windows(choice, &config).await;
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = config;
        match choice {
            DetectionChoice::Disabled => Detection::Off,
            DetectionChoice::Automatic { .. } => Detection::Unsupported,
        }
    }
}

#[cfg(any(test, all(module_fixtures, windows, windows_agent_browser_reviewed)))]
pub(crate) mod fixture;
#[cfg(test)]
pub(crate) mod tests;
