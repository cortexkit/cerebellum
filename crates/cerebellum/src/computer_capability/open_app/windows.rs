use super::{AppStateSource, InstalledApp, InstalledApps, ResolvedInstalled, Value};
use crate::computer_capability::{fronting::Fronting, target_resolution::names_in_part};
use cerebellum_computer::platform::windows::{fronting::BackgroundForeground, identity::Principal};
use serde_json::json;
use std::borrow::Cow;
use std::time::Instant;

pub(super) fn consent_name(app: &InstalledApp) -> String {
    match app.bundle_identity.parse::<Principal>() {
        Ok(Principal::Signed {
            cn,
            organization,
            program,
            ..
        }) => {
            let subject = [cn, organization]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{} (any program this publisher, {}, signs as {})",
                app.name, subject, program
            )
        }
        _ => app.name.clone(),
    }
}

pub(super) fn sample() -> BackgroundForeground {
    BackgroundForeground::sample()
}

pub(super) fn foreground_change(
    before: BackgroundForeground,
    admitted: bool,
    process: Option<(u32, u64)>,
    principal: &str,
    deadline: Instant,
    may_restore: impl Fn() -> bool,
) -> Option<Fronting> {
    before
        .after_launch(
            admitted,
            process,
            principal,
            crate::computer_capability::windows_identity::blocked,
            deadline,
            may_restore,
        )
        .map(Fronting::windows_background)
}

pub(super) fn without_packages(apps: &[InstalledApp]) -> Cow<'_, [InstalledApp]> {
    let packaged =
        |app: &InstalledApp| matches!(app.bundle_identity.parse(), Ok(Principal::Packaged { .. }));
    if apps.iter().any(packaged) {
        Cow::Owned(apps.iter().filter(|app| !packaged(app)).cloned().collect())
    } else {
        Cow::Borrowed(apps)
    }
}

pub(super) fn resolve(
    target: &str,
    apps: &[InstalledApp],
    listed: &InstalledApps,
    source: &dyn AppStateSource,
) -> Result<ResolvedInstalled, Value> {
    let wanted = target.trim();
    let canonical = wanted.parse::<Principal>().ok();
    let mut matches: Vec<_> = apps
        .iter()
        .filter(|app| {
            let Some(entry) = &app.windows_entry else {
                return false;
            };
            let Ok(principal) = app.bundle_identity.parse::<Principal>() else {
                return false;
            };
            if let Some(canonical) = &canonical {
                return canonical == &principal;
            }
            app.name.trim().eq_ignore_ascii_case(wanted)
                || entry
                    .executable_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
                || principal
                    .executable()
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
        })
        .collect();
    let title_fallback = canonical.is_none() && matches.is_empty();
    if listed.windows_may_shadow(wanted, canonical.as_ref(), |title| {
        title_fallback && names_in_part(title, wanted)
    }) {
        return Err(super::no_installed_app(wanted));
    }
    if title_fallback {
        matches = apps
            .iter()
            .filter(|app| app.windows_entry.is_some() && names_in_part(&app.name, wanted))
            .collect();
    }
    match matches.as_slice() {
        [] => Err(
            json!({"outcome":"no_installed_app_named", "target":wanted, "remedy":"list_apps shows installed applications; use an exact name or app identity"}),
        ),
        [app] => {
            let instances = source.running_app_instances(&app.bundle_identity)
                .map_err(|_| json!({"outcome":"launch_failed", "remedy":"Running applications could not be checked; use list_apps before retrying."}))?;
            match instances.as_slice() {
                [] => Ok(ResolvedInstalled {
                    app: (*app).clone(),
                    running: None,
                }),
                [instance] => Ok(ResolvedInstalled {
                    app: (*app).clone(),
                    running: Some(instance.process.clone()),
                }),
                _ => Err(
                    json!({"outcome":"ambiguous_app", "target":wanted, "candidates":[{"name":app.name,"bundle_identity":app.bundle_identity}], "remedy":"Multiple instances are running. Ask the person to close extra instances, then retry."}),
                ),
            }
        }
        _ => Err(
            json!({"outcome":"ambiguous_app", "target":wanted, "candidates":matches.iter().map(|app| json!({"name":app.name,"bundle_identity":app.bundle_identity})).collect::<Vec<_>>(), "remedy":"Several installed applications match. Use a unique app identity or ask the person which to open."}),
        ),
    }
}
