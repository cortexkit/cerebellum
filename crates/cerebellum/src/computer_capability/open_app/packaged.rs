//! Tell the agent that a packaged Windows app can't be opened.
//!
//! The installed inventory lists Start-menu programs only. When it has no
//! match, a target that names a packaged app gets the approved refusal; any
//! other miss, and any lookup that fails or runs out of time, keeps the
//! inventory's own reply.

use super::super::target_resolution::names_in_part;
use cerebellum_computer::app_state::source::InstalledApp;
use cerebellum_computer::platform::windows_principal::Principal;
use serde_json::{json, Value};

/// The refusal shown when an open targets a packaged Windows app.
pub(super) const PACKAGED_REMEDY: &str = "Browser and Computer Use can't open packaged Windows apps such as Calculator. Ask the person to open it, then try again.";

/// How long the registration lookup may take after the inventory missed.
#[cfg(windows)]
pub(super) const LOOKUP_BOUND: std::time::Duration = std::time::Duration::from_millis(1500);

pub(super) fn packaged_refusal(target: &str) -> Value {
    json!({
        "outcome": "no_installed_app_named",
        "target": target,
        "remedy": PACKAGED_REMEDY,
    })
}

/// A name matches the way the installed inventory matches names: exactly,
/// ignoring case, or as a whole part of the name.
fn name_matches(name: &str, wanted: &str) -> bool {
    name.trim().eq_ignore_ascii_case(wanted) || names_in_part(name, wanted)
}

fn names_a_package(target: &str) -> bool {
    matches!(target.parse::<Principal>(), Ok(Principal::Packaged { .. }))
}

/// A refusal when an installed entry the source supplied is a package that
/// `target` names, by its package id or its name.
pub(super) fn packaged_entry(target: &str, apps: &[InstalledApp]) -> Option<Value> {
    let wanted = target.trim();
    apps.iter()
        .filter(|app| names_a_package(&app.bundle_identity))
        .any(|app| app.bundle_identity == wanted || name_matches(&app.name, wanted))
        .then(|| packaged_refusal(wanted))
}

/// After the installed inventory missed: refuse a target that is a package
/// id, or that names a registered package. `lookup` is asked only for a name,
/// and its failure keeps `miss`.
pub(super) fn after_installed_miss<E>(
    target: &str,
    miss: Value,
    lookup: impl FnOnce() -> Result<Vec<String>, E>,
) -> Value {
    let wanted = target.trim();
    if names_a_package(wanted) {
        return packaged_refusal(wanted);
    }
    if wanted.is_empty() {
        return miss;
    }
    match lookup() {
        Ok(names) if names.iter().any(|name| name_matches(name, wanted)) => {
            packaged_refusal(wanted)
        }
        _ => miss,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn miss(target: &str) -> Value {
        json!({"outcome":"no_installed_app_named", "target":target, "remedy":"list_apps shows installed applications; use an exact name or app identity"})
    }

    #[test]
    fn a_closed_packaged_app_named_after_a_miss_gets_the_approved_refusal() {
        for target in [
            "Calculator",
            "calculator",
            "Windows Calculator",
            " Calculator ",
        ] {
            let reply = after_installed_miss(target, miss(target), || {
                Ok::<_, ()>(vec!["Windows Calculator".into(), "Microsoft Photos".into()])
            });
            assert_eq!(reply["outcome"], "no_installed_app_named", "{target}");
            assert_eq!(reply["remedy"], PACKAGED_REMEDY, "{target}");
            assert_eq!(reply["target"], target.trim());
        }
    }

    #[test]
    fn several_matching_packages_still_get_the_packaged_refusal() {
        let reply = after_installed_miss("Photos", miss("Photos"), || {
            Ok::<_, ()>(vec!["Microsoft Photos".into(), "Photos Legacy".into()])
        });
        assert_eq!(reply["remedy"], PACKAGED_REMEDY);
    }

    #[test]
    fn a_failed_or_timed_out_lookup_keeps_the_inventory_reply() {
        let reply = after_installed_miss("Calculator", miss("Calculator"), || {
            Err::<Vec<String>, _>("timed out")
        });
        assert_eq!(reply, miss("Calculator"));
    }

    #[test]
    fn a_name_no_package_has_keeps_the_inventory_reply() {
        let reply = after_installed_miss("Calc", miss("Calc"), || {
            Ok::<_, ()>(vec!["Windows Calculator".into()])
        });
        assert_eq!(reply, miss("Calc"));
    }

    #[test]
    fn a_package_id_is_refused_without_a_lookup() {
        let target = "win-package:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App";
        let reply = after_installed_miss(target, miss(target), || -> Result<Vec<String>, ()> {
            panic!("a package id needs no registration lookup")
        });
        assert_eq!(reply["remedy"], PACKAGED_REMEDY);
    }

    #[test]
    fn a_supplied_package_entry_is_refused_by_name_or_id() {
        let package = Principal::Packaged {
            family: "Microsoft.WindowsCalculator_8wekyb3d8bbwe".into(),
            application: "App".into(),
        };
        let apps = [InstalledApp {
            name: "Calculator".into(),
            bundle_identity: package.to_string(),
            path: r"C:\fixtures\Calculator.lnk".into(),
            version: None,
            build_version: None,
            #[cfg(windows)]
            windows_entry: None,
        }];
        for target in ["Calculator", &package.to_string()] {
            assert_eq!(
                packaged_entry(target, &apps).unwrap()["remedy"],
                PACKAGED_REMEDY
            );
        }
        assert!(packaged_entry("Notepad", &apps).is_none());
    }
}
