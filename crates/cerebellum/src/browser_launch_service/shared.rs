use std::{ffi::OsString, path::Path};

use cerebellum_core::identity::AcceptedBindFacts;
use serde_json::{json, Value};

use crate::browser_launch::AttestedLaunchError;
use crate::browser_launch_readiness::AttestedReadinessError;
use crate::profile::{BindFacts, StampedBindContext};

#[path = "cdp_delegation.rs"]
pub(crate) mod cdp_delegation;
#[path = "password_saving.rs"]
pub(crate) mod password_saving;

#[doc(hidden)]
pub fn browser_launch_arguments(
    profile_directory: &Path,
    crash_dumps_directory: &Path,
) -> Vec<OsString> {
    vec![
        OsString::from("--remote-debugging-pipe"),
        path_switch("--user-data-dir=", profile_directory),
        path_switch("--crash-dumps-dir=", crash_dumps_directory),
        OsString::from("--no-first-run"),
        OsString::from("--no-default-browser-check"),
        // Chrome's own startup window opens in the foreground and takes focus
        // from the user's frontmost application (measured on macOS 27 with
        // Chrome 153: at 3.7 s after launch). Without it the browser runs with
        // no window until navigation creates the route's page as a background
        // target, which opens a visible window without taking focus. The
        // readiness handshake is `Browser.getVersion` and needs no page. The
        // flag has the same meaning for Chromium on Linux.
        OsString::from("--no-startup-window"),
        // `--remote-debugging-pipe` alone turns on Blink's AutomationControlled
        // feature, which sets `navigator.webdriver` to true on every page, and
        // Cloudflare's human verification refuses such a browser. A person
        // signing in through `browser.capture_login` or `browser.present`
        // then cannot get past it. Measured on macOS with Chrome 154
        // (2026-10-01), on a real Cloudflare challenge page
        // (scrapingcourse.com/cloudflare-challenge), one change at a time:
        // without this flag `navigator.webdriver` was true and the page stayed
        // on "Just a moment..." in every run, with no polling, with
        // browser-level polling only, and with nothing attached to the page at
        // all. With it, `navigator.webdriver` was false and the page passed in
        // every run, including with the handoff's page-level polling and
        // with `Runtime.enable`. The flag changes only that feature;
        // `examples/turnstile_probe.rs` repeats the measurement.
        OsString::from("--disable-blink-features=AutomationControlled"),
    ]
}

/// Default capacity for durable browser-launch audit records.
///
/// Sized from a 1,000-launch audit horizon, against entries measured on a real
/// journal rather than a fixture. Twenty-six field-written v2 entries run 8,782
/// to 10,963 bytes with a median of 9,018 -- about 44% larger than the 6,266-byte
/// test fixture, because a real launch carries longer paths and fuller
/// attestations. 64 MiB therefore buys roughly 7,400 launches at the median and
/// 6,100 at the largest entry seen, both comfortably past the horizon.
///
/// Quote the field numbers when re-sizing this. The fixture is representative of
/// shape and not of size, and sizing against it would overstate capacity by that
/// 44% in the direction that runs out sooner than the comment promises.
const LAUNCH_JOURNAL_RETENTION_BYTES: u64 = 64 * 1024 * 1024;

/// Public for the restore drill, for the same reason as
/// `production_profile_lifecycle`: the drill opens the launch journal with the
/// bounds production uses, not a copy of them.
#[doc(hidden)]
pub fn launch_journal_config() -> cerebellum_core::journal::JournalConfig {
    cerebellum_core::journal::JournalConfig {
        journal_retention_bytes: LAUNCH_JOURNAL_RETENTION_BYTES,
        journal_max_entry_bytes: 1024 * 1024,
    }
}

fn path_switch(prefix: &str, directory: &Path) -> OsString {
    #[cfg(unix)]
    {
        format!("{prefix}{}", directory.to_string_lossy()).into()
    }
    #[cfg(windows)]
    {
        let mut argument = OsString::from(prefix);
        argument.push(directory);
        argument
    }
}

pub(crate) fn stamped_context(accepted: &AcceptedBindFacts) -> Result<StampedBindContext, ()> {
    StampedBindContext::validate(BindFacts {
        principal: accepted
            .principal
            .as_ref()
            .map(|principal| format!("{principal:?}"))
            .unwrap_or_default(),
        conversation_key: accepted.identity.conversation_key.clone(),
        agent_project_id: accepted.identity.agent_project_id.clone(),
        session_kind: Some(accepted.identity.session_kind.as_str().to_string()),
        session_kind_attested: accepted.session_kind_attested,
        profile_disposition: Some(accepted.identity.profile_disposition.as_str().to_string()),
        effective_capability_scope: accepted
            .effective_capability_scope
            .clone()
            .or(Some(vec!["*".to_string()])),
        provenance: if accepted.agent_project_id_attested {
            "daemon_attested_spec_a".to_string()
        } else {
            "compatibility_fallback".to_string()
        },
    })
    .map_err(|_| ())
}

pub(crate) fn map_readiness_error(error: AttestedReadinessError) -> Value {
    match error {
        // Preserve the startup failure as well as the journal error so callers know why
        // launch failed and that its record may remain open. Other cleanup stages keep
        // their existing generic payload, which does not include the primary failure.
        AttestedReadinessError::Readiness(
            crate::browser_launch_readiness::LaunchReadinessError::CleanupFailed {
                primary,
                stage: crate::browser_launch_readiness::ReadinessCleanupStage::JournalFinalization,
            },
        ) => {
            // Omitted rather than null when there is no startup failure to
            // carry: the launch schema declares `primary` as an object only.
            let mut refusal =
                json!({"outcome": "internal_failure", "stage": "journal_finalization"});
            if let Some(primary) = primary.and_then(|primary| serde_json::to_value(primary).ok()) {
                refusal["primary"] = primary;
            }
            refusal
        }
        AttestedReadinessError::AttestedLaunch(
            AttestedLaunchError::ExecutableIdentityMismatch {
                claim_kind,
                expected_identity,
                observed_identity,
            },
        ) => json!({
            "outcome": "executable_identity_mismatch",
            "claim_kind": claim_kind,
            "expected_identity": expected_identity,
            "observed_identity": observed_identity,
        }),
        AttestedReadinessError::AttestedLaunch(AttestedLaunchError::PlatformRefused { error }) => {
            error.refusal()
        }
        AttestedReadinessError::Readiness(
            crate::browser_launch_readiness::LaunchReadinessError::ProfileStartupIndeterminate(
                failure,
            ),
        ) => serde_json::to_value(failure).unwrap_or_else(|_| {
            json!({
                "outcome": "internal_failure",
                "stage": "readiness_error_serialization",
            })
        }),
        AttestedReadinessError::Readiness(
            crate::browser_launch_readiness::LaunchReadinessError::CleanupFailed { .. },
        )
        | AttestedReadinessError::CleanupFailed { .. }
        | AttestedReadinessError::AttestedLaunch(AttestedLaunchError::TerminationOrReapFailed) => {
            json!({"outcome":"cleanup_failure","stage":"reap"})
        }
        // The error's Debug text is internal state and may name launch paths;
        // the stage is what a caller can act on.
        _ => json!({
            "outcome": "internal_failure",
            "stage": "readiness_error_mapping",
        }),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn diagnose_readiness_error(error: AttestedReadinessError) -> Value {
    crate::browser_launch::diagnostics::Stage::from(&error).refusal(map_readiness_error(error))
}
