//! The applications no agent may use: the ones that confirm the person's own
//! actions.
//!
//! A request sent from the operator's desktop app, or from the phone paired with
//! it, counts as the operator's own action. That holds only while no agent
//! can drive those apps, so every `computer_use` action aimed at one is
//! refused outright: before any grant is looked up, before any question is
//! put to the person, and before anything is read or posted. Reads are
//! refused too (`read_state`, its screenshot, `wait`), because an agent that
//! cannot read the app cannot aim at it either. `list_apps` leaves these apps
//! out instead of refusing the whole list.
//!
//! macOS's own windows for permissions, passwords and Touch ID are refused in the
//! same way, and so is Notification Center. What the person allows there goes
//! further than any card of ours says. Windows has such a list as well, in
//! `cerebellum-computer`. The phone notice about an open permission window reads
//! that window by itself and doesn't ask here.
//!
//! The set is compiled in. No config file, setting or grant can widen or
//! narrow it.
//!
//! # Development builds
//!
//! A build can make one exception, for the one agent that develops the
//! desktop app ([`REVIEW_COPY_DRIVER`]). That agent may drive the app's
//! review copy: `dev.cortexkit.alfonso.review` and identifiers under it,
//! running the `alfonso-desktop` executable with a signature that can be read
//! and is not the released app's (Team ID [`RELEASE_TEAM_ID`]). For that agent
//! the review copy is admitted as if an "always" app grant were held for it: no
//! card is shown, no grant is stored, and every other check of the action
//! still runs. Every other agent is refused the review copy. The person's
//! daily app (`dev.cortexkit.alfonso`), the released app and iPhone Mirroring
//! are refused for every agent.
//!
//! The agent is named when the module is compiled, by the build variable
//! `CEREBELLUM_REVIEW_COPY_DRIVER`. A build without it names nobody, and then
//! the review copy is refused for every agent like the other apps. A public
//! release is always such a build: the release launcher
//! (`scripts/release/clean-env.sh`) drops the variable, and only
//! `scripts/stage.sh`, which builds for our own Macs, hands it over.
//!
//! The exemption keys on the caller's admitted head identity, the same
//! `agent_project_id` grants are held under, which the route's accepted bind
//! supplies. The running module reads no file, environment variable or setting
//! for it: an agent's shell can edit those, and an exemption it could edit
//! would let any agent grant itself the operator's apps.
//!
//! # How an application is recognised
//!
//! An application is refused when its bundle identity, or the file name of
//! the executable its process runs, is in [`OPERATOR_APPS`]. Both are read
//! from the same process identity the grant path reads: the [`ProcessGrant`]
//! that names a pid, its bundle identity and its start time. Bundle
//! identities are self-declared, so an exemption requires more than a bundle
//! match. The bundle identity must match the review entry, the executable
//! must be readable and match, and the signature must pass the release check.
//! The executable name alone never qualifies an app for the exemption.
//!
//! When the bundle identity or the executable cannot be read, the application
//! is refused only if one of its titles names Alfonso: the name the caller
//! gave, a name the application runs under, or the title of its focused
//! window. On macOS the application's own record and the window server can
//! report different names, so both are read and either one is enough. A title
//! names Alfonso when "Alfonso" is one of its words, ignoring case ("Alfonso",
//! "Alfonso Desktop", "alfonso-desktop"; not "Alfonsoville") and ignoring
//! invisible characters inside the word.
//!
//! A pointer action is also refused when the application in front, or the one
//! it names, cannot be resolved to a process and the window server's name for
//! it cannot be read: nothing then rules out that it is one of these apps. An
//! application in front that has no window in the window server's list is
//! decided by its bundle identity and running name, and refused when the
//! bundle identity cannot be read either, because an application can keep its
//! windows out of that list.
//!
//! Otherwise the call goes on as it would have without this check, and any
//! refusal the unreadable identity causes comes from the action itself. This
//! holds for [`REVIEW_COPY_DRIVER`] too, because an application that cannot be
//! identified could be the released app.

use std::sync::Arc;

use cerebellum_ability::label::{app_name_or_identity, is_invisible};
use cerebellum_computer::app_state::source::{AppStateSource, InstalledApp, RunningApp};
use cerebellum_computer::platform::ProcessGrant;
use serde_json::{json, Value};

use cerebellum_computer::app_state::session::ElementResolution;
use cerebellum_computer::capture::CaptureBackend;
use cerebellum_computer::platform::PlatformDriver;
use cerebellum_core::clock::MonotonicClock;
use cerebellum_core::journal::{JournalStorage, Redactor, SeverityTaxonomy};

use super::{Servable, ServeContext, Served};
use crate::agent_grants::GrantHolder;
use crate::computer_grants::{ConsentContext, GrantAdmission, GrantCaller, GrantNeed};
use crate::management::{AppRefusal, ManagementPlane};
use crate::CancelHandle;

/// The `reason` an operator-app refusal carries, beside the outcome
/// `authorization_denied`.
pub(crate) const OPERATOR_APP_BLOCKED: &str = "operator_app_blocked";

/// The agent id `build.rs` bound from `CEREBELLUM_REVIEW_COPY_DRIVER`, empty
/// when the build names no agent.
#[cfg(not(test))]
const BOUND_DRIVER: &str = env!("CEREBELLUM_BUILD_REVIEW_COPY_DRIVER");
/// The unit tests are built as if this made-up agent had been named, so they
/// can drive the exemption whatever the build variable says.
#[cfg(test)]
pub(super) const BOUND_DRIVER: &str = "agent_5ca1ab1e";

/// The one agent that may drive desktop review builds, identified by the same
/// agent identity used for grants, or `None` in a build that names no agent,
/// as every public release is.
pub(crate) const REVIEW_COPY_DRIVER: Option<&str> = driver_named_by(BOUND_DRIVER);

pub(super) const fn driver_named_by(bound: &'static str) -> Option<&'static str> {
    if bound.is_empty() {
        None
    } else {
        Some(bound)
    }
}

/// The agent this build lets drive the desktop app's review copy. The release
/// build reads it back to refuse a public build that names one.
#[doc(hidden)]
pub fn review_copy_driver() -> Option<&'static str> {
    REVIEW_COPY_DRIVER
}

/// The Apple Developer Team ID that signs the released desktop app.
/// A process carrying it is never taken for a development build, which is
/// signed ad hoc.
pub(crate) const RELEASE_TEAM_ID: &str = "5R5846NBPW";

/// What part of an application's identity an entry names.
#[derive(Debug, Clone, Copy)]
enum Identity {
    /// A bundle identifier, which also covers every identifier under it
    /// (`dev.cortexkit.alfonso.helper` under `dev.cortexkit.alfonso`).
    BundleIdentity(&'static str),
    /// The file name of the executable a process runs.
    Executable(&'static str),
}

/// Who may use an application an entry names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// No agent: for example, the daily app, the released app and iPhone Mirroring.
    Always,
    /// An identity of the desktop review build, which only
    /// [`REVIEW_COPY_DRIVER`] may use, when both identities match and the build
    /// is not signed as the released app.
    DevelopmentBuild,
}

/// One application identity the operator-app rules cover, and the platform
/// its identity comes from.
#[derive(Debug, Clone, Copy)]
struct OperatorApp {
    identity: Identity,
    class: Class,
    /// Where this identity is used. Documentation only: every entry is
    /// checked on every platform. On macOS a target names a bundle identity
    /// and on Windows an executable file name, and an identity that belongs
    /// to the desktop app on one platform names nothing else on another.
    /// Checking all identities on every platform can only refuse more.
    #[allow(dead_code)]
    platform: &'static str,
}

/// One of macOS's own programs that no agent may use.
const fn macos_prompt(identity: Identity) -> OperatorApp {
    OperatorApp {
        identity,
        class: Class::Always,
        platform: "macos",
    }
}

/// The applications every `computer_use` action refuses, apart from the
/// review builds [`REVIEW_COPY_DRIVER`] may use. All comparisons ignore
/// ASCII case: bundle identifiers are case-insensitive to macOS's
/// LaunchServices and file names are case-insensitive on Windows, and a
/// lower-case spelling of one of these names is still that app on Linux.
///
/// Keep these entries in sync with the identities of the daily app, release
/// and review copy.
const OPERATOR_APPS: &[OperatorApp] = &[
    // The person's daily app, including builds signed ad hoc.
    OperatorApp {
        identity: Identity::BundleIdentity("dev.cortexkit.alfonso"),
        class: Class::Always,
        platform: "macos",
    },
    // Only the review copy and its children are exemptible.
    OperatorApp {
        identity: Identity::BundleIdentity("dev.cortexkit.alfonso.review"),
        class: Class::DevelopmentBuild,
        platform: "macos",
    },
    // The desktop app's release identifier.
    OperatorApp {
        identity: Identity::BundleIdentity("io.cortexkit.alfonso.desktop"),
        class: Class::Always,
        platform: "macos",
    },
    // iPhone Mirroring would let an agent drive the operator's phone app. Its
    // counterpart on Windows, Phone Link, is on the Windows protected list.
    OperatorApp {
        identity: Identity::BundleIdentity("com.apple.ScreenContinuity"),
        class: Class::Always,
        platform: "macos",
    },
    // Shared by the review and daily builds; never enough for exemption alone.
    OperatorApp {
        identity: Identity::Executable("alfonso-desktop"),
        class: Class::DevelopmentBuild,
        platform: "macos",
    },
    // The recommended release executable.
    OperatorApp {
        identity: Identity::Executable("Alfonso"),
        class: Class::Always,
        platform: "macos",
    },
    OperatorApp {
        identity: Identity::Executable("Alfonso.exe"),
        class: Class::Always,
        platform: "windows",
    },
    OperatorApp {
        identity: Identity::Executable("alfonso"),
        class: Class::Always,
        platform: "linux",
    },
    // The identifiers and program names were read from the programs of macOS 27.3,
    // except where a comment says otherwise. Each program is named twice, so that
    // it's refused also when one of the two can't be read, or when a caller names
    // the program.
    //
    // "Would like to access files in your Downloads folder."
    macos_prompt(Identity::BundleIdentity("com.apple.UserNotificationCenter")),
    macos_prompt(Identity::Executable("UserNotificationCenter")),
    macos_prompt(Identity::BundleIdentity(
        "com.apple.tcc.AuthorizationPromptService",
    )),
    macos_prompt(Identity::Executable("AuthorizationPromptService")),
    // The question about the location.
    macos_prompt(Identity::BundleIdentity("com.apple.CoreLocationAgent")),
    macos_prompt(Identity::Executable("CoreLocationAgent")),
    // The question about accessibility. The second identifier is the one that is
    // known from older versions of macOS.
    macos_prompt(Identity::BundleIdentity(
        "com.apple.accessibility.universalAccessAuthWarn",
    )),
    macos_prompt(Identity::BundleIdentity(
        "com.apple.universalaccessAuthWarn",
    )),
    macos_prompt(Identity::Executable("universalAccessAuthWarn")),
    // "Downloaded from the internet. Are you sure you want to open it?"
    macos_prompt(Identity::BundleIdentity("com.apple.coreservices.uiagent")),
    macos_prompt(Identity::Executable("CoreServicesUIAgent")),
    // An administrator's password and the keychain.
    macos_prompt(Identity::BundleIdentity("com.apple.SecurityAgent")),
    macos_prompt(Identity::Executable("SecurityAgent")),
    // Touch ID, or the password in its place.
    macos_prompt(Identity::BundleIdentity(
        "com.apple.LocalAuthentication.UIAgent",
    )),
    macos_prompt(Identity::Executable("coreautha")),
    macos_prompt(Identity::BundleIdentity(
        "com.apple.LocalAuthenticationRemoteService",
    )),
    macos_prompt(Identity::Executable("LocalAuthenticationRemoteService")),
    // The password of a file server, of a company account, and the approval of
    // another device for iCloud Keychain.
    macos_prompt(Identity::BundleIdentity("com.apple.NetAuthAgent")),
    macos_prompt(Identity::Executable("NetAuthAgent")),
    macos_prompt(Identity::BundleIdentity(
        "com.apple.PlatformSSO.PlatformSSOUIAgent",
    )),
    macos_prompt(Identity::Executable("PlatformSSOUIAgent")),
    macos_prompt(Identity::BundleIdentity(
        "com.apple.security.Keychain-Circle-Notification",
    )),
    macos_prompt(Identity::Executable("Keychain Circle Notification")),
    // A notification can have buttons, also one of ours.
    macos_prompt(Identity::BundleIdentity("com.apple.notificationcenterui")),
    macos_prompt(Identity::Executable("NotificationCenter")),
];

/// Which class of [`OPERATOR_APPS`] `identity`, a bundle identity or an
/// executable name or path, belongs to, or `None` when it is none of them.
/// The longest matching bundle identity wins, regardless of entry order.
/// A matching [`Class::Always`] executable still overrides a bundle match.
/// Both kinds are matched against every identity string, since a target on
/// Windows names an executable where a target on macOS names a bundle
/// identity.
fn identity_class(identity: &str) -> Option<Class> {
    if windows_protected_surface(identity) {
        return Some(Class::Always);
    }
    matching_operator_app(identity, OPERATOR_APPS).map(|app| app.class)
}

/// Whether `identity` names a Windows shell, sign-in, lock or protection
/// surface: a package principal or program from the Windows protected list, or
/// an executable name or path with one of the shell image names. Checked on
/// every platform, like the entries above; elsewhere these names name nothing.
fn windows_protected_surface(identity: &str) -> bool {
    use cerebellum_computer::platform::windows_principal::{
        protected_surface, shell_image, Principal,
    };
    let identity = identity.trim();
    match identity.parse::<Principal>() {
        Ok(principal) => protected_surface(&principal),
        Err(_) => shell_image(identity.rsplit(['/', '\\']).next().unwrap_or(identity)),
    }
}

fn matching_operator_app<'a>(identity: &str, apps: &'a [OperatorApp]) -> Option<&'a OperatorApp> {
    let identity = identity.trim();
    use cerebellum_computer::platform::windows_principal::Principal;
    let principal = identity.parse::<Principal>().ok();
    let file_name = match principal.as_ref() {
        Some(principal) => principal.executable().unwrap_or(""),
        None => identity.rsplit(['/', '\\']).next().unwrap_or(identity),
    };
    let bundle = apps
        .iter()
        .filter_map(|app| {
            let Identity::BundleIdentity(blocked) = app.identity else {
                return None;
            };
            (identity.eq_ignore_ascii_case(blocked)
                || (identity
                    .get(..blocked.len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case(blocked))
                    && identity.as_bytes().get(blocked.len()) == Some(&b'.')))
            .then_some((blocked.len(), app))
        })
        .max_by_key(|(length, _)| *length)
        .map(|(_, app)| app);
    let executable = apps
        .iter()
        .filter(|app| matches!(app.identity, Identity::Executable(blocked) if file_name.eq_ignore_ascii_case(blocked)))
        .max_by_key(|app| app.class == Class::Always);
    match executable {
        Some(app) if app.class == Class::Always => Some(app),
        _ => bundle.or(executable),
    }
}

/// Whether `identity`, a bundle identity or an executable name or path, is
/// one of [`OPERATOR_APPS`], development builds included.
pub(crate) fn identity_blocked(identity: &str) -> bool {
    identity_class(identity).is_some()
}

/// Whether `program`, the file name of an executable, is one of
/// [`OPERATOR_APPS`]. Unlike [`identity_blocked`] this leaves out the Windows
/// shell, which is in front whenever the person clicks the desktop.
#[cfg(any(windows, test))]
pub(crate) fn operator_program(program: &str) -> bool {
    matching_operator_app(program, OPERATOR_APPS).is_some()
}

/// Whether a title names Alfonso: "Alfonso" is one of its words, ignoring
/// case, where words are separated by anything that is not a letter or digit.
/// The title is also read without its invisible and control characters, so one
/// hidden inside the word does not hide the name.
pub(crate) fn title_names_operator_app(title: &str) -> bool {
    let named = |title: &str| {
        title
            .split(|character: char| !character.is_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("alfonso"))
    };
    let visible: String = title
        .chars()
        .filter(|&character| !character.is_control() && !is_invisible(character))
        .collect();
    named(title) || named(&visible)
}

/// Whether `caller` is [`REVIEW_COPY_DRIVER`].
///
/// Only an admitted head counts: the route's accepted bind named the agent,
/// the daemon attested it, and the grant holder resolved from it is that
/// agent's head. A codemode run its head admitted counts as that head, since
/// it acts as the head. A worker does not: its holder is a worker even when
/// it works for the driver, and attribution to an agent is not that agent's
/// authority.
pub(crate) fn drives_development_builds(caller: &GrantCaller) -> bool {
    if cfg!(windows) {
        return false;
    }
    caller.durable_identity_attested
        && matches!(
            &caller.holder,
            Some(GrantHolder::Head { agent_id })
                if *agent_id == caller.agent_project_id
                    && REVIEW_COPY_DRIVER == Some(agent_id.as_str())
        )
}

/// Whether a resolved process carries a signature that can be read and is
/// not the released app's, read through the same code-signing reader the
/// grant path checks app grants against.
///
/// Any sign of the release team refuses: the Team ID the signature claims,
/// the team its designated requirement names, or satisfying the release
/// signing requirement. An unsigned process, or one whose signature cannot
/// be read, is refused too, since it might be the released app.
fn signed_as_development_build(management: &ManagementPlane, grant: &ProcessGrant) -> bool {
    development_signature_check(management, grant).is_ok()
}

fn failed_check(condition: &str) -> Value {
    json!({ "condition": condition })
}

fn signature_error(error: crate::computer_grants::AppIdentityUnreadable) -> Value {
    use crate::computer_grants::AppIdentityUnreadable;
    let (kind, message) = match error {
        AppIdentityUnreadable::NoReader => ("NoReader", "no code-signing reader".to_string()),
        AppIdentityUnreadable::Unsigned => (
            "Unsigned",
            "no signature or designated requirement".to_string(),
        ),
        AppIdentityUnreadable::Failed { detail } => ("Failed", detail),
    };
    json!({
        "condition": "signature_unreadable",
        "error_kind": kind,
        "error": short_error(&message),
    })
}

fn short_error(error: &str) -> String {
    error.chars().take(240).collect()
}

fn development_signature_check(
    management: &ManagementPlane,
    grant: &ProcessGrant,
) -> Result<(), Value> {
    let GrantNeed::App { code, .. } =
        management.app_need(&grant.bundle_identity, grant, String::new())
    else {
        return Err(signature_error(
            crate::computer_grants::AppIdentityUnreadable::NoReader,
        ));
    };
    let identity = code.identity().map_err(signature_error)?;
    let release = RELEASE_TEAM_ID.to_ascii_lowercase();
    if identity
        .team_id
        .as_deref()
        .is_some_and(|team| team.trim().eq_ignore_ascii_case(RELEASE_TEAM_ID))
        || identity
            .designated_requirement
            .to_ascii_lowercase()
            .contains(&release)
    {
        return Err(failed_check("release_signed"));
    }
    let release_requirement =
        format!("anchor apple generic and certificate leaf[subject.OU] = \"{RELEASE_TEAM_ID}\"");
    match code.satisfies(&release_requirement) {
        Ok(false) => Ok(()),
        Ok(true) => Err(failed_check("release_signed")),
        Err(error) => Err(signature_error(error)),
    }
}

/// Read the review-build checks without admitting an action or storing a grant.
///
/// This diagnostic deliberately reads both signature results, even if identity
/// reading fails, so a host probe can distinguish the failing checks. It does not
/// attest a caller or establish that the caller may drive development builds.
#[doc(hidden)]
pub fn development_build_snapshot(management: &ManagementPlane, grant: &ProcessGrant) -> Value {
    use crate::computer_grants::AppIdentityUnreadable;

    fn error(error: AppIdentityUnreadable) -> Value {
        let detail = match &error {
            AppIdentityUnreadable::Failed { detail } => Some(detail.as_str()),
            _ => None,
        };
        json!({ "error": format!("{error:?}"), "detail": detail })
    }

    let executable = native_executable(grant).ok();
    let sighting = Sighting {
        bundle_identity: readable(&grant.bundle_identity),
        executable: executable.clone(),
        titles: Vec::new(),
    };
    let release_requirement =
        format!("anchor apple generic and certificate leaf[subject.OU] = \"{RELEASE_TEAM_ID}\"");
    let mut snapshot = json!({
        "pid": grant.pid,
        "process_generation_evidence": grant.process_generation_evidence,
        "bundle_identity": grant.bundle_identity,
        "executable": executable,
        "sighting_verdict": format!("{:?}", sighting.verdict()),
        "release_requirement": release_requirement,
    });
    let GrantNeed::App { code, .. } =
        management.app_need(&grant.bundle_identity, grant, String::new())
    else {
        snapshot["app_need_is_app"] = json!(false);
        return snapshot;
    };
    snapshot["app_need_is_app"] = json!(true);
    snapshot["identity"] = match code.identity() {
        Ok(identity) => json!({ "ok": {
            "team_id": identity.team_id,
            "designated_requirement": identity.designated_requirement,
            "ad_hoc": identity.ad_hoc,
            "apple_anchored": identity.apple_anchored,
        }}),
        Err(unreadable) => error(unreadable),
    };
    snapshot["satisfies_release_requirement"] = match code.satisfies(&release_requirement) {
        Ok(satisfies) => json!({ "ok": satisfies }),
        Err(unreadable) => error(unreadable),
    };
    snapshot
}

/// What [`OPERATOR_APPS`] says about one sighted application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// None of them: the call goes on.
    Ordinary,
    /// Refused for every agent.
    Blocked,
    /// A development build, fully identified; whether it is refused depends
    /// on the caller and on the process's signature.
    DevelopmentBuild,
}

/// What a lookup learned about one application: its bundle identity and
/// executable, each `None` when it could not be read, and the titles it is
/// known by.
struct Sighting {
    bundle_identity: Option<String>,
    executable: Option<String>,
    titles: Vec<String>,
}

impl Sighting {
    fn failed_development_check(&self) -> Value {
        let bundle_class = self.bundle_identity.as_deref().and_then(identity_class);
        let executable_class = self.executable.as_deref().and_then(identity_class);
        let classes = [bundle_class, executable_class];
        if !classes.contains(&Some(Class::Always))
            && classes.contains(&Some(Class::DevelopmentBuild))
        {
            if self.bundle_identity.is_none() {
                return failed_check("identity_unreadable");
            }
            if self.executable.is_none() {
                return failed_check("executable_unreadable");
            }
        }
        let class_name = |class: Option<Class>| match class {
            Some(Class::Always) => "always",
            Some(Class::DevelopmentBuild) => "development_build",
            None => "unmatched",
        };
        json!({
            "condition": if classes.iter().all(Option::is_none) && self.blocked() {
                "title_fallback"
            } else {
                "not_a_development_build"
            },
            "bundle_identity_present": self.bundle_identity.is_some(),
            "executable_present": self.executable.is_some(),
            "classes": {
                "bundle_identity": class_name(bundle_class),
                "executable": class_name(executable_class),
            },
        })
    }

    fn verdict(&self) -> Verdict {
        let matches = [&self.bundle_identity, &self.executable].map(|identity| {
            identity
                .as_deref()
                .and_then(|identity| matching_operator_app(identity, OPERATOR_APPS))
        });
        let classes = matches.map(|app| app.map(|app| app.class));
        if classes.contains(&Some(Class::Always)) {
            return Verdict::Blocked;
        }
        let partly_unreadable = self.bundle_identity.is_none() || self.executable.is_none();
        if partly_unreadable
            && self
                .titles
                .iter()
                .any(|title| title_names_operator_app(title))
        {
            return Verdict::Blocked;
        }
        if matches!(
            matches,
            [
                Some(OperatorApp {
                    identity: Identity::BundleIdentity(_),
                    class: Class::DevelopmentBuild,
                    ..
                }),
                Some(OperatorApp {
                    identity: Identity::Executable(_),
                    class: Class::DevelopmentBuild,
                    ..
                }),
            ]
        ) {
            return Verdict::DevelopmentBuild;
        }
        if classes.contains(&Some(Class::DevelopmentBuild)) {
            return Verdict::Blocked;
        }
        Verdict::Ordinary
    }

    /// Whether the application is refused to an agent that may not drive
    /// development builds.
    fn blocked(&self) -> bool {
        self.verdict() != Verdict::Ordinary
    }
}

fn readable(identity: &str) -> Option<String> {
    Some(identity.trim().to_string()).filter(|identity| !identity.is_empty())
}

/// Whether `caller` may use the resolved process as a development build:
/// the caller is [`REVIEW_COPY_DRIVER`], the process's bundle identity
/// and executable are both read and name a development build and nothing
/// refused to every agent, and its signature is not the released app's.
///
/// The grant path asks this of the process it is about to admit, so the
/// process acted on is the one checked, whatever was checked when the call
/// arrived.
pub(super) fn admits_development_build(
    management: &ManagementPlane,
    caller: &GrantCaller,
    executable: &ExecutableReader,
    grant: &ProcessGrant,
) -> bool {
    drives_development_builds(caller)
        && Sighting {
            bundle_identity: readable(&grant.bundle_identity),
            executable: executable(grant).ok(),
            titles: Vec::new(),
        }
        .verdict()
            == Verdict::DevelopmentBuild
        && signed_as_development_build(management, grant)
}

const OPERATOR_APP_REMEDY: &str =
    "The Fonso may not use this app, because it confirms the person's own \
    actions; nothing was read or done in it, and nobody was asked. No Fonso may \
    use it, so ask the person to act in the app themselves.";

const UNREAD_NAME_REMEDY: &str =
    "Cerebellum couldn't read this app's process or the name the system lists \
    for it, so it can't rule out that the app confirms the person's own \
    actions; nothing was read or done in it, and nobody was asked. Retry; if \
    this repeats, bring a different app to the front or aim at another app.";

/// The refusal every action answers for an operator app.
pub(crate) fn refusal() -> Value {
    json!({
        "outcome": "authorization_denied",
        "reason": OPERATOR_APP_BLOCKED,
        "remedy": OPERATOR_APP_REMEDY,
    })
}

fn development_remedy(
    check: &Value,
    running_app: bool,
    failed_read: Option<&str>,
) -> Option<String> {
    let remedy = match check["condition"].as_str()? {
        "process_unresolved" => "Cerebellum couldn't identify this app's running process to confirm it's a development build. Make sure the development build is running, then retry.",
        "identity_unreadable" => "Cerebellum couldn't read this app's identity to confirm it's a development build, so it treats the app as the released one. Restart the development build, then retry.",
        "executable_unreadable" if running_app => {
            let location = check["path"].as_str().map_or_else(String::new, |path| {
                format!(" at {}", cerebellum_computer::app_state::render::one_line(path))
            });
            let (read, recovery) = failed_read.map_or(
                (
                    "read the running app's program location",
                    "Run the development build from a location Cerebellum can read (an internal disk), then retry.",
                ),
                |read| (read, "Restart the development build, then retry."),
            );
            return Some(format!("Cerebellum couldn't {read}{location} to confirm it's a development build, so it treats the app as the released one. {recovery}"));
        }
        "executable_unreadable" => "Cerebellum can't confirm this is a development build from the installed app entry, so it won't open the app. Target the running development build, or start it yourself first if it isn't running.",
        "signature_unreadable" => "Cerebellum couldn't verify this app's signature to confirm it's a development build, so it treats the app as the released one. Run a signed development build, then retry.",
        "title_fallback" => "Cerebellum couldn't read this app's full identity, and its name suggests it may be the released app. Make sure the intended development build is running, then retry with its app identifier.",
        // A release identity or signature still gets the permanent refusal.
        _ => return None,
    };
    Some(remedy.to_string())
}

fn refusal_with_development_check(
    check: Value,
    running_app: bool,
    failed_read: Option<&str>,
) -> Value {
    let mut reply = refusal();
    if let Some(remedy) = development_remedy(&check, running_app, failed_read) {
        reply["remedy"] = json!(remedy);
    }
    reply["detail"] = json!({ "development_build_check": check });
    reply
}

fn name_checked_app(reply: &mut Value, source: &str, name: &str) {
    let check = &reply["detail"]["development_build_check"];
    if matches!(check["condition"].as_str(), Some(condition) if !matches!(condition, "caller" | "not_a_development_build" | "release_signed"))
    {
        let name = cerebellum_computer::app_state::render::one_line(name);
        let app = if name.is_empty() {
            source.to_owned()
        } else {
            format!("{source} ({name})")
        };
        if let Some(remedy) = reply["remedy"].as_str() {
            reply["remedy"] = json!(format!("{remedy} Cerebellum checked {app}."));
        }
    }
}

/// Whether `reply` is the operator-app refusal.
pub(crate) fn is_refusal(reply: &Value) -> bool {
    reply["outcome"] == "authorization_denied" && reply["reason"] == OPERATOR_APP_BLOCKED
}

/// Why a running process's program name could not be established. A path
/// is only kept if it is known to belong to the process that was checked.
#[derive(Default)]
pub struct ProgramLocationUnreadable {
    pub(super) path: Option<std::path::PathBuf>,
    pub(super) error: Option<std::io::ErrorKind>,
    pub(super) failed_read: Option<&'static str>,
}

impl ProgramLocationUnreadable {
    fn add_detail(&self, check: &mut Value) {
        if let Some(path) = self.path.as_deref().and_then(std::path::Path::to_str) {
            check["path"] = json!(path);
        }
        if let Some(error) = self.error {
            check["error"] = json!(error.to_string());
        }
    }
}

/// Reads the file name of the executable a resolved process runs.
pub type ExecutableReader =
    Arc<dyn Fn(&ProcessGrant) -> Result<String, ProgramLocationUnreadable> + Send + Sync>;

/// The platform's reading of a process's executable file name.
///
/// On macOS the path is read by pid, and the process's start time is then
/// compared with the grant's, so a pid handed to another process meanwhile
/// reads as unreadable rather than as that other process. A grant without
/// start-time evidence, as `list_apps` builds one from a running-app entry,
/// skips that comparison. On Windows the current image filename is read
/// separately from the canonical principal. Elsewhere nothing can be read.
pub(crate) fn native_executable(grant: &ProcessGrant) -> Result<String, ProgramLocationUnreadable> {
    #[cfg(target_os = "macos")]
    {
        let path = cerebellum_macos::process_executable_path(grant.pid)
            .map_err(|errno| ProgramLocationUnreadable {
                path: None,
                error: (errno != 0).then(|| std::io::Error::from_raw_os_error(errno).kind()),
                failed_read: None,
            })?
            .ok_or(ProgramLocationUnreadable {
                path: None,
                error: Some(std::io::ErrorKind::NotFound),
                failed_read: Some("find the running process to read its program location"),
            })?;
        if !grant.process_generation_evidence.is_empty()
            && !cerebellum_macos::process_start_time_micros(grant.pid)
                .is_some_and(|started| started.to_string() == grant.process_generation_evidence)
        {
            return Err(ProgramLocationUnreadable {
                failed_read: Some(
                    "confirm the program location still belonged to the same running process",
                ),
                ..ProgramLocationUnreadable::default()
            });
        }
        path.file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
            .ok_or(ProgramLocationUnreadable {
                path: Some(path),
                error: None,
                failed_read: Some("read the program name from the running app's location"),
            })
    }
    #[cfg(target_os = "windows")]
    {
        use cerebellum_computer::platform::windows::identity::{
            live_identity, Principal, IDENTITY_BOUND,
        };
        if grant.bundle_identity.parse::<Principal>().is_err() {
            // The legacy resolver still returns image basenames.
            return readable(&grant.bundle_identity).ok_or_else(ProgramLocationUnreadable::default);
        }
        let identity = live_identity(grant.pid, std::time::Instant::now() + IDENTITY_BOUND)
            .map_err(|_| ProgramLocationUnreadable::default())?;
        if !grant.process_generation_evidence.is_empty() && !identity.matches_grant(grant) {
            return Err(ProgramLocationUnreadable::default());
        }
        Ok(identity.image_name)
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = grant;
        Err(ProgramLocationUnreadable::default())
    }
}

/// Everything a lookup needs, owned so it can run on a blocking worker.
#[derive(Clone)]
pub(super) struct Lookup {
    pub(super) management: Arc<ManagementPlane>,
    pub(super) source: Arc<dyn AppStateSource>,
    pub(super) executable: ExecutableReader,
    target_syntax: super::TargetSyntax,
    /// Whether the caller is [`REVIEW_COPY_DRIVER`].
    pub(super) drives_development_builds: bool,
}

fn unresolved_process_facts(pid: u32) -> Value {
    #[cfg(all(target_os = "macos", not(test)))]
    {
        use cerebellum_macos::{process_owner, process_window_counts, ProcessOwner};
        let alive = match process_owner(pid) {
            ProcessOwner::Running { zombie, .. } => Some(u8::from(!zombie)),
            ProcessOwner::NoSuchProcess => Some(0),
            ProcessOwner::NotPermitted | ProcessOwner::Unreadable(_) => None,
        };
        let windows = process_window_counts(pid);
        let mut facts = json!({"pid": pid});
        for (name, count) in [
            ("pid_alive", alive.map(usize::from)),
            ("total_windows", windows.total_windows),
            ("on_screen_windows", windows.on_screen_windows),
            (
                "windows_on_active_display",
                windows.windows_on_active_display,
            ),
            ("windows_on_awake_display", windows.windows_on_awake_display),
        ] {
            if let Some(count) = count {
                facts[name] = json!(count);
            }
        }
        facts
    }
    // Unit-test PIDs are fixtures, not processes on the operator's machine.
    #[cfg(any(not(target_os = "macos"), test))]
    json!({ "pid": pid })
}

impl Lookup {
    fn refusal(&self, check: Value) -> Value {
        if self.drives_development_builds {
            refusal_with_development_check(check, true, None)
        } else {
            refusal()
        }
    }

    fn unresolved(&self, bundle_identity: &str, pid: Option<u32>, error: &str) -> Value {
        let mut check = json!({
            "condition": "process_unresolved",
            "error": short_error(error),
        });
        if self.drives_development_builds {
            let pids = match pid {
                Some(pid) => Some(vec![pid]),
                None => self.source.running_apps().ok().map(|apps| {
                    let mut pids = apps
                        .into_iter()
                        .filter(|app| app.bundle_identity.eq_ignore_ascii_case(bundle_identity))
                        .map(|app| app.pid)
                        .collect::<Vec<_>>();
                    pids.sort_unstable();
                    pids.dedup();
                    pids
                }),
            };
            if let Some(pids) = pids {
                check["processes"] = json!(pids
                    .into_iter()
                    .map(unresolved_process_facts)
                    .collect::<Vec<_>>());
            }
        }
        self.refusal(check)
    }

    /// Whether an identity the request named is refused before it is
    /// resolved: anything in [`OPERATOR_APPS`], except that a development
    /// build named by a driver is resolved and checked as a process.
    fn identity_refused(&self, identity: &str) -> bool {
        match identity_class(identity) {
            Some(Class::Always) => true,
            Some(Class::DevelopmentBuild) => !self.drives_development_builds,
            None => false,
        }
    }

    /// The refusal for a resolved operator app. `titles` are names the
    /// caller already knows it by; the application's running names and its
    /// focused window's title are added only when its identity is partly
    /// unreadable, the one case titles decide.
    /// Read new evidence regardless of where the process grant came from:
    /// an element or image can outlive the evidence that allowed its read.
    /// A `pointer` action is also refused when names decide but the list that
    /// holds one of them could not be read, since that name could be the one that
    /// tells it is an operator app.
    pub(super) fn process_refusal(
        &self,
        grant: &ProcessGrant,
        mut titles: Vec<String>,
        pointer: bool,
    ) -> Option<Value> {
        let (executable, unreadable) = match (self.executable)(grant) {
            Ok(name) => (Some(name), None),
            Err(error) => (None, Some(error)),
        };
        let mut sighting = Sighting {
            bundle_identity: readable(&grant.bundle_identity),
            executable,
            titles: Vec::new(),
        };
        let mut name_unread = false;
        if sighting.bundle_identity.is_none() || sighting.executable.is_none() {
            let names = self.management.names_to_check(grant);
            name_unread = names.listed_unreadable;
            titles.extend(names.names);
            if let Ok(Some(window)) = self.source.focused_window(grant) {
                titles.extend(window.title);
            }
            sighting.titles = titles;
        }
        match sighting.verdict() {
            Verdict::Ordinary => (pointer && name_unread).then(|| {
                self.unread_name_refusal(
                    &grant.bundle_identity,
                    Some(grant.pid),
                    "the list of window names could not be read",
                )
            }),
            Verdict::Blocked => {
                let mut check = sighting.failed_development_check();
                if self.drives_development_builds && check["condition"] == "executable_unreadable" {
                    if let Some(unreadable) = unreadable {
                        unreadable.add_detail(&mut check);
                        return Some(refusal_with_development_check(
                            check,
                            true,
                            unreadable.failed_read,
                        ));
                    }
                }
                Some(self.refusal(check))
            }
            Verdict::DevelopmentBuild => {
                if !self.drives_development_builds {
                    return Some(self.refusal(failed_check("caller")));
                }
                development_signature_check(&self.management, grant)
                    .err()
                    .map(|check| self.refusal(check))
            }
        }
    }

    pub(super) fn process_blocked(&self, grant: &ProcessGrant, titles: Vec<String>) -> bool {
        self.process_refusal(grant, titles, false).is_some()
    }

    pub(super) fn pointer_refusal(&self, grant: &ProcessGrant, source: &str) -> Option<Value> {
        let mut reply = self.process_refusal(grant, Vec::new(), true)?;
        if reply["remedy"] != OPERATOR_APP_REMEDY {
            name_checked_app(&mut reply, source, &grant.bundle_identity);
            return Some(reply);
        }
        let name = self
            .source
            .running_apps()
            .ok()
            .and_then(|apps| {
                apps.into_iter().find(|app| {
                    app.pid == grant.pid
                        && !app.name.trim().is_empty()
                        && !app.name.eq_ignore_ascii_case(&grant.bundle_identity)
                })
            })
            .map(|app| app_name_or_identity(&app.name, &app.bundle_identity))
            .unwrap_or_else(|| self.management.application_name(grant));
        reply["remedy"] = json!(format!(
            "The pointer is over {name}, which agents may not use because it confirms the person's own actions. Nothing was read or done in it, and nobody was asked. Move the pointer to the intended application's window, then retry; to use {name}, ask the person to act in the app themselves."
        ));
        Some(reply)
    }

    fn pointer_location_refusal(&self) -> Option<Value> {
        let point = self.source.cursor_position()?;
        let (_, Some(pid)) = self
            .source
            .element_at(
                cerebellum_computer::app_state::source::HitScope::SystemWide,
                point,
            )
            .ok()
            .flatten()?
        else {
            return None;
        };
        let grant = self.management.process_for_pid(pid)?;
        self.pointer_refusal(&grant, "the app under the pointer")
    }

    /// The refusal for a target given by name or app identity, if it is an operator app.
    ///
    /// The target as given is checked first, so naming an operator app is
    /// refused even while it is not running. A name is then matched against
    /// the running applications the way the action itself matches it, and
    /// the bundle identity it leads to is resolved to its process, whose
    /// executable is read. A target that resolves to no process, or to
    /// several, is left to the action, which refuses it as not running or
    /// ambiguous. When the process cannot be identified, or its executable
    /// cannot be read, a `pointer` action is refused unless every name the
    /// application goes by could be read.
    pub(super) fn named_refusal(&self, target: &str, pointer: bool) -> Option<Value> {
        if self.identity_refused(target) {
            return Some(
                self.refusal(
                    Sighting {
                        bundle_identity: readable(target),
                        executable: None,
                        titles: Vec::new(),
                    }
                    .failed_development_check(),
                ),
            );
        }
        let mut titles = vec![target.to_string()];
        let bundle_identity = if self.target_syntax.is_identity(target) {
            target.trim().to_string()
        } else {
            let apps = match self.source.running_apps() {
                Ok(apps) => apps,
                Err(error) => {
                    // The running applications could not be listed, so the name
                    // leads to no identity at all.
                    let error = short_error(&format!("{error:?}"));
                    if title_names_operator_app(target) {
                        return Some(self.refusal(json!({
                            "condition": "title_fallback",
                            "bundle_identity_present": false,
                            "executable_present": false,
                            "error": error,
                        })));
                    }
                    return (pointer && self.management.has_listed_names())
                        .then(|| self.unread_name_refusal("", None, &error));
                }
            };
            let Ok(matched) = super::match_target_name(self.target_syntax, target, &apps) else {
                return None;
            };
            titles.extend(
                apps.iter()
                    .filter(|app| app.bundle_identity == matched.bundle_identity)
                    .map(|app| app.name.clone()),
            );
            matched.bundle_identity
        };
        if self.identity_refused(&bundle_identity) {
            return Some(
                self.refusal(
                    Sighting {
                        bundle_identity: readable(&bundle_identity),
                        executable: None,
                        titles: Vec::new(),
                    }
                    .failed_development_check(),
                ),
            );
        }
        match self.management.resolve_process(&bundle_identity) {
            Ok(grant) => self.process_refusal(&grant, titles, pointer),
            // The process could not be identified, so its executable cannot
            // be read.
            Err(reply) if reply["outcome"] == "targets_unreadable" => {
                let running: Vec<_> = self
                    .source
                    .running_apps()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|app| app.bundle_identity.eq_ignore_ascii_case(&bundle_identity))
                    .collect();
                // With no process to ask about, the listed name is unread too.
                let mut unread = running.is_empty() && self.management.has_listed_names();
                for app in &running {
                    let names = self.management.names_to_check(&entry_process(app));
                    titles.push(app.name.clone());
                    titles.extend(names.names);
                    unread |= names.listed_unreadable || names.no_listed_window;
                }
                let error = reply.to_string();
                if titles.iter().any(|title| title_names_operator_app(title)) {
                    Some(self.unresolved(&bundle_identity, None, &error))
                } else {
                    (pointer && unread)
                        .then(|| self.unread_name_refusal(&bundle_identity, None, &error))
                }
            }
            Err(_) => None,
        }
    }

    /// The refusal for a pointer action on an application that cannot be fully
    /// identified and whose listed name could not be read either. The
    /// words differ from the operator-app remedy, because it may be any
    /// application and trying again can work.
    fn unread_name_refusal(&self, bundle_identity: &str, pid: Option<u32>, error: &str) -> Value {
        let mut reply = self.unresolved(bundle_identity, pid, error);
        if !self.drives_development_builds {
            reply["remedy"] = json!(UNREAD_NAME_REMEDY);
        }
        reply
    }

    /// The refusal for the frontmost operator app. Where the window server
    /// lists application names, a frontmost application without a readable
    /// process is also refused when that list cannot be read, or when it holds
    /// no window of an application whose bundle identity is unreadable too.
    pub(super) fn frontmost_refusal(&self) -> Option<Value> {
        let pid = self.source.frontmost_pid()?;
        if let Some(grant) = self.management.process_for_pid(pid) {
            let mut reply = self.process_refusal(&grant, Vec::new(), true)?;
            name_checked_app(&mut reply, "the frontmost app", &grant.bundle_identity);
            return Some(reply);
        }
        if self.management.is_operator_app(pid) {
            return Some(self.refusal(failed_check("not_a_development_build")));
        }
        // The process could not be identified by its start time; its entry in
        // the running-application list and the names its pid goes by are all
        // there is.
        let app = self
            .source
            .running_apps()
            .ok()
            .and_then(|apps| apps.into_iter().find(|app| app.pid == pid))
            .unwrap_or(RunningApp {
                name: String::new(),
                bundle_identity: String::new(),
                pid,
                frontmost: true,
            });
        let error = "process_for_pid returned None";
        let mut reply = if identity_blocked(&app.bundle_identity) {
            self.unresolved("", Some(pid), error)
        } else {
            let names = self.management.names_to_check(&entry_process(&app));
            if std::iter::once(&app.name)
                .chain(&names.names)
                .any(|name| title_names_operator_app(name))
            {
                self.unresolved("", Some(pid), error)
            } else if names.listed_unreadable
                || (names.no_listed_window && readable(&app.bundle_identity).is_none())
            {
                self.unread_name_refusal("", Some(pid), error)
            } else {
                return None;
            }
        };
        name_checked_app(&mut reply, "the frontmost app", &app.bundle_identity);
        Some(reply)
    }
}

/// The process a running-application entry names. The entry carries no start
/// time, so this identifies nothing: it only says which pid to read.
fn entry_process(app: &RunningApp) -> ProcessGrant {
    ProcessGrant {
        pid: app.pid,
        bundle_identity: app.bundle_identity.clone(),
        process_generation_evidence: String::new(),
    }
}

impl<B, R, T, S, D> super::ComputerPlane<B, R, T, S, D>
where
    B: CaptureBackend + Send + 'static,
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
    D: PlatformDriver + 'static,
{
    pub(super) fn operator_lookup(
        &self,
        management: &Arc<ManagementPlane>,
        caller: &GrantCaller,
    ) -> Lookup {
        Lookup {
            management: Arc::clone(management),
            source: Arc::clone(&self.app_state_source),
            executable: Arc::clone(&self.process_executable),
            target_syntax: self.target_syntax(),
            drives_development_builds: drives_development_builds(caller),
        }
    }

    /// Resolve an application and hold its app grant, as
    /// [`ManagementPlane::admit_app`] does, except that a development build
    /// the caller may drive is admitted at once: as if an "always" app grant
    /// were held, so nobody is asked and nothing is stored.
    pub(super) async fn admit_app(
        &self,
        management: &ManagementPlane,
        bundle_identity: &str,
        consent: &ConsentContext,
        cancel: &CancelHandle,
    ) -> Result<(ProcessGrant, GrantAdmission), AppRefusal> {
        #[cfg(target_os = "linux")]
        if let Some(session) = &self.linux_session {
            return session
                .admit_named(management, bundle_identity, consent, cancel)
                .await;
        }
        if drives_development_builds(&consent.caller) {
            if let Ok(grant) = management.resolve_process(bundle_identity) {
                if admits_development_build(
                    management,
                    &consent.caller,
                    &self.process_executable,
                    &grant,
                ) {
                    consent
                        .check_process(Some(&grant))
                        .map_err(AppRefusal::Consent)?;
                    return Ok((grant, GrantAdmission::default()));
                }
            }
        }
        Box::pin(management.admit_app(bundle_identity, consent, cancel)).await
    }

    /// The refusal for a call aimed at an operator app, or `None` when the
    /// call may go on. Run once for every action, before the action looks
    /// up a grant, asks anyone or touches the application.
    ///
    /// Every application the request names is checked: a target given by
    /// name or app identity, the application an element id or image id was
    /// read from, and, for the pointer takeover actions, the frontmost
    /// application, which receives the real pointer. The application under
    /// a takeover point, which only the placement's hit test finds, is
    /// checked there, and the installed application `open_app` resolves is
    /// checked where it is resolved; both before any grant is consulted.
    pub(super) async fn operator_app_refusal<C: MonotonicClock>(
        &self,
        capability: Servable,
        arguments: &Value,
        context: &ServeContext<'_, C>,
    ) -> Option<Value> {
        let conversation = &context.identity.conversation_key;
        let sessions = context.management.app_state_sessions();
        let text = |field: &str| {
            arguments
                .get(field)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let mut named: Vec<String> = Vec::new();
        let mut processes: Vec<(String, ProcessGrant)> = Vec::new();
        let mut frontmost = false;
        match capability.0 {
            Served::ListApps => return None,
            Served::ReadState | Served::Type | Served::Keys | Served::OpenApp => {
                named.extend(text("target"));
            }
            Served::TakeoverScroll => {
                named.extend(text("target"));
                frontmost = true;
            }
            Served::Wait => named.extend(text("app")),
            Served::PressElement | Served::WriteText => {
                named.extend(text("target"));
                let listed = arguments
                    .get("element_ids")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned);
                for id in text("element_id").into_iter().chain(listed) {
                    if let ElementResolution::Live {
                        bundle_identity,
                        pid,
                        process_generation,
                        ..
                    } = sessions.resolve(conversation, &id)
                    {
                        processes.push((
                            id,
                            ProcessGrant {
                                pid,
                                bundle_identity,
                                process_generation_evidence: process_generation,
                            },
                        ));
                    }
                }
            }
            Served::PressPoint
            | Served::TakeoverMove
            | Served::TakeoverClick
            | Served::TakeoverDrag => {
                named.extend(text("target"));
                if let Some(id) = text("image_id") {
                    if let Some(image) = sessions.resolve_image(conversation, &id) {
                        processes.push((
                            id,
                            ProcessGrant {
                                pid: image.pid,
                                bundle_identity: image.bundle_identity,
                                process_generation_evidence: image.process_generation,
                            },
                        ));
                    }
                }
                frontmost = !matches!(capability.0, Served::PressPoint);
            }
        }
        // The frontmost application matters only to a pointer takeover that
        // would post. A malformed one is refused by the action itself, and
        // must say what is wrong with it whatever happens to be in front.
        if frontmost {
            frontmost = super::takeover::parse_request(capability.capability(), arguments).is_ok();
        }
        // A click at a point in a named application aims a pointer too, though
        // it does not move the real one.
        let pointer = frontmost || matches!(capability.0, Served::PressPoint);
        let process_source = if matches!(capability.0, Served::PressElement | Served::WriteText) {
            "the element's app"
        } else {
            "the image's app"
        };
        let lookup = self.operator_lookup(context.management, &context.consent.caller);
        let (claimed, reply) = tokio::task::spawn_blocking(move || {
            if let Some(refused) = named.iter().find_map(|target| {
                let mut reply = lookup.named_refusal(target, pointer)?;
                name_checked_app(&mut reply, "the named app", target);
                Some((target.clone(), reply))
            }) {
                return Some(refused);
            }
            if let Some(refused) = processes.iter().find_map(|(id, grant)| {
                let mut reply = lookup.process_refusal(grant, Vec::new(), pointer)?;
                name_checked_app(&mut reply, process_source, &grant.bundle_identity);
                Some((id.clone(), reply))
            }) {
                return Some(refused);
            }
            frontmost
                .then(|| {
                    lookup
                        .pointer_location_refusal()
                        .or_else(|| lookup.frontmost_refusal())
                })
                .flatten()
                .map(|reply| ("frontmost application".to_string(), reply))
        })
        .await
        .unwrap_or_else(|error| std::panic::resume_unwind(error.into_panic()))?;
        if !matches!(capability.0, Served::OpenApp) {
            self.operator_app_refused(context.grantee, &claimed).await;
        }
        Some(reply)
    }

    /// Record an operator-app refusal in the refusal ring under `caller`,
    /// addressed as the request named it, and return the refusal.
    pub(super) async fn operator_app_refused(&self, caller: &str, claimed: &str) -> Value {
        let _ = self.refusal_ring.lock().await.record_refusal(
            caller,
            claimed,
            super::ComputerRefusalReason {
                chord: String::new(),
                reason: OPERATOR_APP_BLOCKED.to_string(),
            },
        );
        refusal()
    }
}

impl Lookup {
    /// Whether `list_apps` leaves a running application out. Its executable
    /// is read by pid; the entry carries no start time to compare.
    ///
    /// A development build is listed only to a caller that may drive it, and
    /// only once its process is identified by its start time and passes the
    /// same check an action on it would.
    pub(super) fn running_app_hidden(&self, app: &RunningApp) -> bool {
        let entry = entry_process(app);
        let mut sighting = Sighting {
            bundle_identity: readable(&app.bundle_identity),
            executable: (self.executable)(&entry).ok(),
            titles: vec![app.name.clone()],
        };
        // Names decide only here, so only here is the window listing read.
        if sighting.bundle_identity.is_none() || sighting.executable.is_none() {
            sighting
                .titles
                .extend(self.management.listed_name_to_check(&entry));
        }
        match sighting.verdict() {
            Verdict::Ordinary => false,
            Verdict::Blocked => true,
            Verdict::DevelopmentBuild => {
                !(self.drives_development_builds
                    && self
                        .management
                        .process_for_pid(app.pid)
                        .filter(|process| process.bundle_identity == app.bundle_identity)
                        .is_some_and(|process| {
                            !self.process_blocked(&process, vec![app.name.clone()])
                        }))
            }
        }
    }
}

/// Whether an installed application is an operator app. No executable is
/// read from an installed bundle, so its name decides when its bundle
/// identity is not one of [`OPERATOR_APPS`].
pub(super) fn installed_app_blocked(app: &InstalledApp) -> bool {
    Sighting {
        bundle_identity: readable(&app.bundle_identity),
        executable: None,
        titles: vec![app.name.clone()],
    }
    .blocked()
}

pub(super) fn installed_app_refusal(app: &InstalledApp, caller: &GrantCaller) -> Value {
    if drives_development_builds(caller) {
        let sighting = Sighting {
            bundle_identity: readable(&app.bundle_identity),
            executable: None,
            titles: vec![app.name.clone()],
        };
        let mut reply =
            refusal_with_development_check(sighting.failed_development_check(), false, None);
        name_checked_app(&mut reply, "the installed app", &app.bundle_identity);
        reply
    } else {
        refusal()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn development_check_error_strings_are_bounded_without_splitting_unicode() {
        assert_eq!(short_error(&"é".repeat(241)), "é".repeat(240));
    }

    #[test]
    fn development_check_distinguishes_unreadable_identity_from_executable() {
        for (bundle_identity, executable, condition) in [
            (None, Some("alfonso-desktop"), "identity_unreadable"),
            (
                Some("dev.cortexkit.alfonso.review"),
                None,
                "executable_unreadable",
            ),
        ] {
            let sighting = Sighting {
                bundle_identity: bundle_identity.map(str::to_string),
                executable: executable.map(str::to_string),
                titles: vec!["Alfonso".into()],
            };
            assert_eq!(
                sighting.failed_development_check(),
                json!({"condition":condition})
            );
        }
    }

    #[test]
    fn a_release_class_wins_over_an_unreadable_identity_in_the_diagnostic_too() {
        let sighting = Sighting {
            bundle_identity: None,
            executable: Some("Alfonso".into()),
            titles: vec![],
        };
        let check = sighting.failed_development_check();
        assert_eq!(check["condition"], "not_a_development_build");
        assert_eq!(
            check["classes"],
            json!({"bundle_identity":"unmatched","executable":"always"})
        );
    }

    #[test]
    fn every_compiled_identity_and_its_children_are_blocked_in_any_case() {
        for identity in [
            "dev.cortexkit.alfonso",
            "dev.cortexkit.alfonso.helper",
            "DEV.CortexKit.Alfonso",
            "io.cortexkit.alfonso.desktop",
            "io.cortexkit.alfonso.desktop.widget",
            "com.apple.ScreenContinuity",
            "com.apple.screencontinuity",
            "alfonso-desktop",
            "/Applications/Alfonso.app/Contents/MacOS/alfonso-desktop",
            "Alfonso",
            "Alfonso.exe",
            "ALFONSO.EXE",
            r"C:\Program Files\Alfonso\Alfonso.exe",
            "alfonso",
            "com.apple.UserNotificationCenter",
            "com.apple.usernotificationcenter",
            "/System/Library/CoreServices/UserNotificationCenter.app/Contents/MacOS/UserNotificationCenter",
            "com.apple.tcc.AuthorizationPromptService",
            "com.apple.CoreLocationAgent",
            "com.apple.accessibility.universalAccessAuthWarn",
            "com.apple.universalaccessAuthWarn",
            "com.apple.coreservices.uiagent",
            "COM.APPLE.SECURITYAGENT",
            "SecurityAgent",
            "com.apple.LocalAuthentication.UIAgent",
            "coreautha",
            "com.apple.LocalAuthenticationRemoteService",
            "com.apple.NetAuthAgent",
            "com.apple.PlatformSSO.PlatformSSOUIAgent",
            "com.apple.security.Keychain-Circle-Notification",
            "com.apple.notificationcenterui",
            "NotificationCenter",
        ] {
            assert!(identity_blocked(identity), "{identity}");
        }
    }

    /// Not even the agent that develops the desktop app may use them.
    #[test]
    fn the_prompts_of_macos_are_refused_to_every_agent() {
        for prompt in OPERATOR_APPS.iter().filter(|app| {
            matches!(app.identity, Identity::BundleIdentity(id) if id.starts_with("com.apple."))
        }) {
            let Identity::BundleIdentity(identity) = prompt.identity else {
                unreachable!()
            };
            assert_eq!(identity_class(identity), Some(Class::Always), "{identity}");
            let sighting = Sighting {
                bundle_identity: Some(identity.to_ascii_uppercase()),
                executable: None,
                titles: Vec::new(),
            };
            assert_eq!(sighting.verdict(), Verdict::Blocked, "{identity}");
        }
    }

    #[test]
    fn windows_canonical_programs_keep_the_operator_floor() {
        use cerebellum_computer::platform::windows_principal::Principal;
        let signed = Principal::Signed {
            root: [0xab; 32],
            cn: "CortexKit/Operations".into(),
            organization: "CortexKit".into(),
            program: "Alfonso.exe".into(),
        };
        let unsigned = Principal::Unsigned {
            sha256: [0xcd; 32],
            image_name: "Alfonso.exe".into(),
        };
        let packaged = Principal::Packaged {
            family: "CortexKit.alfonso_abcdef".into(),
            application: "Alfonso.exe".into(),
        };
        assert_eq!(identity_class(&signed.to_string()), Some(Class::Always));
        assert_eq!(identity_class(&unsigned.to_string()), Some(Class::Always));
        assert_eq!(identity_class(&packaged.to_string()), None);
    }

    #[test]
    fn neighbouring_identities_are_not_blocked() {
        for identity in [
            "dev.cortexkit.alfonsox",
            "dev.cortexkit",
            "io.cortexkit.alfonso",
            "com.apple.ScreenContinuityX",
            "com.apple.Safari",
            "com.apple.UserNotificationCenterX",
            "com.apple.systempreferences",
            "com.apple.controlcenter",
            "com.apple.finder",
            "alfonso-desktop-helper",
            "notepad.exe",
            "",
        ] {
            assert!(!identity_blocked(identity), "{identity}");
        }
    }

    #[test]
    fn review_build_prefix_covers_only_the_identity_and_dot_delimited_children() {
        let identities = [
            "dev.cortexkit.alfonso.review",
            "DEV.CortexKit.Alfonso.Review.helper",
            "dev.cortexkit.alfonso.reviewer",
            "dev.cortexkit.alfonsox",
        ];
        assert_eq!(
            identities.map(identity_class),
            [
                Some(Class::DevelopmentBuild),
                Some(Class::DevelopmentBuild),
                Some(Class::Always),
                None,
            ]
        );
    }

    #[test]
    fn review_build_longest_matching_bundle_wins_in_either_entry_order() {
        // Exercise the same overlap even if the compiled set changes.
        let parent = OperatorApp {
            identity: Identity::BundleIdentity("dev.cortexkit.alfonso"),
            class: Class::Always,
            platform: "macos",
        };
        let child = OperatorApp {
            identity: Identity::BundleIdentity("dev.cortexkit.alfonso.review"),
            class: Class::DevelopmentBuild,
            platform: "macos",
        };
        let mut reversed: Vec<_> = OPERATOR_APPS.to_vec();
        reversed.reverse();
        for (identity, expected) in [
            ("dev.cortexkit.alfonso", Class::Always),
            (
                "dev.cortexkit.alfonso.review.helper",
                Class::DevelopmentBuild,
            ),
        ] {
            for entries in [[parent, child], [child, parent]] {
                assert_eq!(
                    matching_operator_app(identity, &entries).map(|app| app.class),
                    Some(expected),
                    "{identity} in {entries:?}"
                );
            }
            assert_eq!(
                identity_class(identity),
                matching_operator_app(identity, &reversed).map(|app| app.class),
                "{identity}"
            );
        }
    }

    #[test]
    fn review_build_executable_without_a_review_bundle_is_blocked() {
        for bundle in ["dev.cortexkit.alfonsox", "alfonso-desktop"] {
            let sighting = Sighting {
                bundle_identity: Some(bundle.into()),
                executable: Some("alfonso-desktop".into()),
                titles: Vec::new(),
            };
            assert_eq!(sighting.verdict(), Verdict::Blocked, "{bundle}");
        }
    }

    #[test]
    fn a_title_names_alfonso_only_as_a_whole_word() {
        for title in [
            "Alfonso",
            "alfonso desktop",
            "Alfonso — Approvals",
            "alfonso-desktop",
        ] {
            assert!(title_names_operator_app(title), "{title}");
        }
        for title in [
            "Alf\u{200b}onso",
            "\u{202e}A\u{ad}lfons\u{2060}o Desktop",
            "Alf\u{0}onso",
            // Read without the hidden character this is another word, but the
            // name as given still has "Alfonso" on its own.
            "Alfonso\u{200b}ville",
        ] {
            assert!(title_names_operator_app(title), "{title:?}");
        }
        for title in ["Alfonsoville", "Safari", "", "\u{200b}"] {
            assert!(!title_names_operator_app(title), "{title}");
        }
    }

    #[test]
    fn titles_decide_only_when_part_of_the_identity_is_unreadable() {
        let titled = |bundle: Option<&str>, executable: Option<&str>| Sighting {
            bundle_identity: bundle.map(str::to_owned),
            executable: executable.map(str::to_owned),
            titles: vec!["Alfonso".into()],
        };
        assert!(!titled(Some("com.example.Editor"), Some("Editor")).blocked());
        assert!(titled(Some("com.example.Editor"), None).blocked());
        assert!(titled(None, Some("Editor")).blocked());
        assert!(titled(Some("com.example.Editor"), Some("alfonso-desktop")).blocked());
    }

    #[test]
    fn the_refusal_is_recognised_as_itself() {
        assert!(is_refusal(&refusal()));
        assert!(!is_refusal(&json!({"outcome": "authorization_denied"})));
    }
}
