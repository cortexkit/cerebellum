use super::*;
use cerebellum_computer::app_state::source::{InstalledApps, RunningApp, RunningApps};
use serde_json::Map;

tokio::task_local! {
    pub(crate) static DISPLAY_TARGETS: Option<Arc<StdMutex<Map<String, Value>>>>;
}

pub(crate) fn display_app(app: &str) {
    if cortexkit_role_tool_display::schema::validate_app_id(app) {
        let _ = DISPLAY_TARGETS.try_with(|targets| {
            if let Some(targets) = targets {
                targets.lock().unwrap().insert("app".into(), json!(app));
            }
        });
    }
}

type Inventory = (RunningApps, InstalledApps);

pub(crate) const INCOMPLETE_APP_LIST_REMEDY: &str =
    "The list of running apps could not be read completely. Try again once.";

pub(super) async fn read_inventory(
    source: Arc<dyn AppStateSource>,
    #[cfg(windows)] scheduling_hint: Option<String>,
    filter: impl FnOnce(RunningApps, InstalledApps) -> Inventory + Send + 'static,
) -> Result<Inventory, AppStateReadError> {
    #[cfg(windows)]
    {
        let installed_source = source.clone();
        let (running, installed) = windows_source::list_apps(
            move || source.listed_running_apps(),
            move |timeout| {
                installed_source.installed_apps_for_list(timeout, scheduling_hint.as_deref())
            },
        )
        .await?;
        // The running-app filter can read the process executable.
        tokio::task::spawn_blocking(move || filter(running, installed))
            .await
            .map_err(|_| AppStateReadError::Unreadable)
    }
    #[cfg(not(windows))]
    tokio::task::spawn_blocking(move || {
        let start = std::time::Instant::now();
        let running = source.listed_running_apps()?;
        let installed = source
            .installed_apps(std::time::Duration::from_secs(2).saturating_sub(start.elapsed()));
        Ok(filter(running, installed))
    })
    .await
    .unwrap_or(Err(AppStateReadError::Unreadable))
}

impl<B, D> ComputerPlane<B, D>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    pub(super) fn uses_linux_semantics(&self) -> bool {
        #[cfg(target_os = "linux")]
        return self.linux_session.is_some();
        #[cfg(not(target_os = "linux"))]
        false
    }

    pub(super) fn target_syntax(&self) -> TargetSyntax {
        #[cfg(target_os = "linux")]
        if self.linux_session.is_some() {
            return TargetSyntax::LinuxSubject;
        }
        TargetSyntax::Bundle
    }

    /// The bundle identity a request's `target` names, which may be the
    /// application's display name, or the refusal for a name that matches
    /// no running application or several.
    ///
    /// A target already spelled as an app identity goes directly to process
    /// lookup. A display name is matched against running applications; if the
    /// list cannot be read, process lookup handles the original name.
    pub(crate) async fn resolve_target_name(&self, target: &str) -> Result<String, Value> {
        self.resolve_target_name_holding(target, None).await
    }

    pub(super) async fn resolve_expected_target_name(
        &self,
        target: &str,
        consent: &ConsentContext,
    ) -> Result<String, Value> {
        let name = self.resolve_target_name(target).await;
        if name.is_err() && consent.expects_process() {
            let _ = consent.check_process(None);
        }
        name
    }

    /// [`Self::resolve_target_name`] with the listing query holding `hold`, a
    /// blocking-worker permit, until the query really ends.
    pub(crate) async fn resolve_target_name_holding(
        &self,
        target: &str,
        hold: Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
    ) -> Result<String, Value> {
        #[cfg(windows)]
        if crate::computer_capability::apps::PlatformResolver::HAS_APP_IDENTITY_READER {
            // Resolve both forms against the same Windows principal inventory.
            return Ok(target.trim().to_owned());
        }
        let syntax = self.target_syntax();
        if syntax.is_identity(target) {
            display_app(target);
            return Ok(target.to_string());
        }
        #[cfg(target_os = "linux")]
        if let Some(session) = &self.linux_session {
            return session
                .select_visible_holding(target, hold)
                .await
                .map(|(grant, _)| {
                    display_app(&grant.bundle_identity);
                    grant.bundle_identity
                });
        }
        let source = self.app_state_source.clone();
        let listed = tokio::task::spawn_blocking(move || {
            let _permit = hold;
            source.listed_running_apps()
        })
        .await
        .unwrap_or(Err(AppStateReadError::Unreadable));
        match listed {
            Ok(apps) => match_target_name(syntax, target, &apps.apps)
                .inspect(|identity| display_app(identity))
                .map_err(|mut refusal| {
                    if !apps.complete && refusal["outcome"] == "no_running_app_named" {
                        refusal["remedy"] = json!(INCOMPLETE_APP_LIST_REMEDY);
                    }
                    refusal
                }),
            Err(_) => Ok(target.to_string()),
        }
    }
}

/// The backend decides how to interpret a target. Tests that inject a macOS
/// application inventory still use bundle IDs on a Linux host.
#[derive(Clone, Copy)]
pub(super) enum TargetSyntax {
    Bundle,
    #[cfg(target_os = "linux")]
    LinuxSubject,
}

impl TargetSyntax {
    pub(super) fn is_identity(self, target: &str) -> bool {
        let target = target.trim();
        match self {
            Self::Bundle => target.contains('.') && !target.contains(char::is_whitespace),
            #[cfg(target_os = "linux")]
            Self::LinuxSubject => cerebellum_linux::identity::is_subject(target),
        }
    }

    pub(super) fn matches_identity(self, target: &str, identity: &str) -> bool {
        let target = target.trim();
        match self {
            Self::Bundle => identity.eq_ignore_ascii_case(target),
            #[cfg(target_os = "linux")]
            Self::LinuxSubject => self.is_identity(target) && identity == target,
        }
    }
}

/// A name as a person sees it. Some apps put invisible characters in theirs:
/// WhatsApp's begins with a text-direction mark, which nobody types.
fn visible(name: &str) -> String {
    let visible: String = name
        .chars()
        .filter(|&c| !cerebellum_ability::label::is_invisible(c))
        .collect();
    visible.trim().to_owned()
}

/// Whether `wanted` is an app's whole name, ignoring case and invisible
/// characters. Two apps that differ only in those look the same to a person,
/// so both match and the caller refuses to choose.
pub(super) fn same_name(name: &str, wanted: &str) -> bool {
    let wanted = visible(wanted);
    !wanted.is_empty() && visible(name).eq_ignore_ascii_case(&wanted)
}

/// A prefix or consecutive whole words, for refusals and suggestions only.
/// Even a unique match can be the wrong app: "Editor" fits "Registry Editor".
pub(super) fn names_in_part(name: &str, wanted: &str) -> bool {
    let name = visible(name).to_lowercase();
    let wanted = visible(wanted).to_lowercase();
    if wanted.is_empty() {
        return false;
    }
    if name.starts_with(&wanted) {
        return true;
    }
    let name_words: Vec<&str> = name.split_whitespace().collect();
    let wanted_words: Vec<&str> = wanted.split_whitespace().collect();
    name_words
        .windows(wanted_words.len())
        .any(|window| window == wanted_words.as_slice())
}

/// The candidates a refusal lists: each running application once per
/// process, as name, bundle identity and pid.
fn candidate_list(apps: &[&RunningApp]) -> Vec<Value> {
    apps.iter()
        .map(|app| {
            json!({
                "name": app.name,
                "bundle_identity": app.bundle_identity,
                "pid": app.pid,
            })
        })
        .collect()
}

/// On Linux a package can contain different apps, and a name can match
/// multiple processes of the same app. Do not collapse them to one match.
fn target_matches<'a>(syntax: TargetSyntax, apps: &[&'a RunningApp]) -> Vec<&'a str> {
    #[cfg(target_os = "linux")]
    if matches!(syntax, TargetSyntax::LinuxSubject) {
        let mut seen = std::collections::HashSet::new();
        return apps
            .iter()
            .filter(|app| seen.insert(app.pid))
            .map(|app| app.bundle_identity.as_str())
            .collect();
    }
    let _ = syntax;
    let mut identities: Vec<&str> = apps
        .iter()
        .map(|app| app.bundle_identity.as_str())
        .collect();
    identities.sort_unstable();
    identities.dedup();
    identities
}

/// What a `target` given as a name resolves to among the running
/// applications: the one bundle identity carrying that name, or the refusal
/// that says why there is not exactly one.
///
/// Only a full name or identity selects an app. A grant can cover the
/// wrong app too, so checking permissions later can't correct a guess here.
pub(super) fn match_target_name(
    syntax: TargetSyntax,
    target: &str,
    apps: &[RunningApp],
) -> Result<String, Value> {
    let wanted = target.trim();
    #[cfg(target_os = "linux")]
    if matches!(syntax, TargetSyntax::LinuxSubject) && syntax.is_identity(wanted) {
        let matching: Vec<_> = apps
            .iter()
            .filter(|app| app.bundle_identity == wanted)
            .collect();
        return match target_matches(syntax, &matching).as_slice() {
            [only] => Ok((*only).to_owned()),
            [] => Err(not_named(wanted)),
            _ => Err(json!({
                "outcome": "ambiguous_app",
                "target": wanted,
                "candidates": candidate_list(&matching),
                "remedy": "several running applications have this identity; retry with the name of the one you mean",
            })),
        };
    }
    if let Some(app) = apps
        .iter()
        .find(|app| syntax.matches_identity(wanted, &app.bundle_identity))
    {
        return Ok(app.bundle_identity.clone());
    }
    let named: Vec<&RunningApp> = apps
        .iter()
        .filter(|app| same_name(&app.name, wanted))
        .collect();
    match target_matches(syntax, &named).as_slice() {
        [only] => return Ok((*only).to_owned()),
        [] => {}
        _ => {
            return Err(json!({
                "outcome": "ambiguous_app",
                "target": wanted,
                "candidates": candidate_list(&named),
                // Named rather than chosen between: picking one would act on an
                // application the caller did not single out.
                "remedy": "several running applications have this name; retry with the app \
                           identity (a bundle id on macOS) of the one you mean",
            }));
        }
    }
    let partly: Vec<&RunningApp> = apps
        .iter()
        .filter(|app| names_in_part(&app.name, wanted))
        .collect();
    if target_matches(syntax, &partly).len() > 1 {
        return Err(json!({
            "outcome": "ambiguous_app",
            "target": wanted,
            "candidates": candidate_list(&partly),
            "remedy": "this name fits several running applications; retry with the full name or \
                       the app identity (a bundle id on macOS) of the one you mean",
        }));
    }
    Err(not_named(wanted))
}

pub(crate) fn not_named(wanted: &str) -> Value {
    json!({
            "outcome": "no_running_app_named",
            "target": wanted,
            "remedy": "no running application has this name or app identity; list_apps shows \
                       the running applications, and any of their names or app identities \
                       (bundle ids on macOS) is a target",
    })
}

#[cfg(test)]
mod name_match_tests {
    use super::*;

    fn app(name: &str, bundle_identity: &str, pid: u32) -> RunningApp {
        RunningApp {
            name: name.into(),
            bundle_identity: bundle_identity.into(),
            pid,
            frontmost: false,
        }
    }

    fn desk() -> Vec<RunningApp> {
        vec![
            app("Magic Context Dashboard", "com.example.dashboard", 1),
            app("Magic Mouse Utility", "com.example.mouse", 2),
            app("Mail", "com.apple.mail", 3),
            app("Mailspring", "com.example.mailspring", 4),
        ]
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_subject_prefix_and_instance_ambiguity() {
        let syntax = TargetSyntax::LinuxSubject;
        for scheme in ["dpkg:fixture", "rpm:Fixture", "snap:fixture", "sha256:cafe"] {
            assert!(syntax.is_identity(scheme));
        }
        assert!(!syntax.is_identity("org.example.Fixture"));
        assert!(!syntax.is_identity("flatpak:org.example.Fixture"));
        let first = app("org.example.Fixture", "dpkg:fixture", 17);
        let repeated = [first.clone(), first.clone()];
        assert_eq!(
            match_target_name(syntax, "org.example.Fixture", &repeated).unwrap(),
            "dpkg:fixture"
        );
        let distinct = [first, app("org.example.Fixture", "dpkg:fixture", 42)];
        for target in ["org.example.Fixture", "dpkg:fixture"] {
            let refusal = match_target_name(syntax, target, &distinct).unwrap_err();
            assert_eq!(refusal["outcome"], "ambiguous_app");
            assert_eq!(refusal["candidates"].as_array().unwrap().len(), 2);
        }
    }

    #[test]
    fn a_bundle_backend_matches_dotted_identifiers_independently_of_the_build_host() {
        let syntax = TargetSyntax::Bundle;
        assert!(syntax.is_identity("com.apple.Mail"));
        assert!(!syntax.is_identity("dpkg:mail"));
        assert_eq!(
            match_target_name(syntax, "com.apple.MAIL", &desk()).unwrap(),
            "com.apple.mail"
        );
    }

    #[test]
    fn a_partial_name_never_selects_an_app_even_if_it_only_fits_one() {
        for wanted in [
            "Magic Context",
            "magic context dash",
            "Context Dashboard",
            "dashboard",
        ] {
            assert_eq!(
                match_target_name(TargetSyntax::Bundle, wanted, &desk()).unwrap_err()["outcome"],
                "no_running_app_named",
                "{wanted}"
            );
        }
        let apps = [app("Registry Editor", "com.example.registry", 5)];
        let refusal = match_target_name(TargetSyntax::Bundle, "Editor", &apps).unwrap_err();
        assert_eq!(refusal["outcome"], "no_running_app_named");
        assert_eq!(refusal["target"], "Editor");
        assert!(refusal["remedy"].as_str().unwrap().contains("list_apps"));
    }

    #[test]
    fn a_name_is_found_without_its_invisible_characters() {
        let whatsapp = app("\u{200e}WhatsApp", "net.whatsapp.WhatsApp", 5);
        for wanted in ["WhatsApp", "whatsapp ", "\u{200e}WhatsApp"] {
            assert_eq!(
                match_target_name(
                    TargetSyntax::Bundle,
                    wanted,
                    std::slice::from_ref(&whatsapp)
                )
                .unwrap(),
                "net.whatsapp.WhatsApp",
                "{wanted:?}"
            );
        }
        // An app that only looks like another one is never chosen for it.
        let twins = [whatsapp, app("WhatsApp", "com.example.lookalike", 6)];
        for wanted in ["WhatsApp", "\u{200e}WhatsApp"] {
            let refusal = match_target_name(TargetSyntax::Bundle, wanted, &twins).unwrap_err();
            assert_eq!(refusal["outcome"], "ambiguous_app", "{wanted:?}");
        }
        let blank = [app("\u{200e}", "com.example.blank", 7)];
        for wanted in ["", "\u{200e}", "\u{200f}"] {
            assert!(
                match_target_name(TargetSyntax::Bundle, wanted, &blank).is_err(),
                "{wanted:?}"
            );
        }
    }

    #[test]
    fn an_exact_name_wins_over_a_longer_one_it_prefixes() {
        assert_eq!(
            match_target_name(TargetSyntax::Bundle, "mail", &desk()).unwrap(),
            "com.apple.mail"
        );
    }

    #[test]
    fn a_partial_name_fitting_several_apps_refuses_listing_them() {
        let refusal = match_target_name(TargetSyntax::Bundle, "Magic", &desk()).unwrap_err();
        assert_eq!(refusal["outcome"], "ambiguous_app");
        assert_eq!(refusal["target"], "Magic");
        assert_eq!(refusal["remedy"], "this name fits several running applications; retry with the full name or the app identity (a bundle id on macOS) of the one you mean");
        let names: Vec<_> = refusal["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|candidate| candidate["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["Magic Context Dashboard", "Magic Mouse Utility"]);
    }

    #[test]
    fn a_word_inside_another_word_or_an_empty_name_matches_nothing() {
        for wanted in ["agic", "ontext Dash", "", "   "] {
            assert_eq!(
                match_target_name(TargetSyntax::Bundle, wanted, &desk()).unwrap_err()["outcome"],
                "no_running_app_named",
                "{wanted:?}"
            );
        }
    }

    #[test]
    fn an_accessibility_regrant_remedy_names_only_the_host_platform() {
        let reply = unreadable_application_reply(AppStateReadError::AccessibilityNotPermitted);
        let remedy = reply["remedy"].as_str().unwrap();
        #[cfg(target_os = "macos")]
        assert!(remedy.starts_with("On macOS, "), "{remedy}");
        #[cfg(target_os = "windows")]
        assert!(remedy.starts_with("On Windows, "), "{remedy}");
        #[cfg(target_os = "linux")]
        assert!(
            !remedy.contains("macOS") && !remedy.contains("Windows"),
            "{remedy}"
        );
    }

    #[test]
    fn list_apps_takes_only_an_optional_text_filter() {
        assert_eq!(parse_list_apps_request(&json!({})), Ok(None));
        assert_eq!(
            parse_list_apps_request(&json!({"text_filter":"  Mail "})),
            Ok(Some("Mail".into()))
        );
        assert_eq!(
            parse_list_apps_request(&json!({"text_filter":" "})),
            Ok(None)
        );
        assert_eq!(
            parse_list_apps_request(&json!({"text_filter":3})).unwrap_err()["field"],
            "text_filter"
        );
        assert_eq!(
            parse_list_apps_request(&json!({"zoom":"x"})).unwrap_err()["field"],
            "zoom"
        );
        assert!(listed_by_filter(
            Some("MAIL"),
            "Mailspring",
            "com.example.mailspring"
        ));
        assert!(listed_by_filter(Some("apple.ma"), "Mail", "com.apple.mail"));
        assert!(!listed_by_filter(
            Some("mail"),
            "Calendar",
            "com.apple.iCal"
        ));
        assert!(listed_by_filter(None, "Calendar", "com.apple.iCal"));
    }
}
