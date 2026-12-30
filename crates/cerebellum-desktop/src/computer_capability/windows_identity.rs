use super::{
    operator_apps,
    target_resolution::{names_in_part, same_name},
    windows_identity_card::{
        package_card_name, package_provenance, program_card_name, program_provenance,
        publisher_by_machine_root,
    },
};
use crate::computer_capability::apps::RunningName;
use cerebellum_computer::platform::{
    windows::{
        identity::{
            exact_process_identity, identity_inventory, live_identity, package_requirement,
            packaged::{PackageRefusal, SIGNATURE_KIND_SYSTEM},
            resolve_principal, shared_runtime, shell_image, unsigned_script_host, IdentityError,
            IdentityInventory, LiveIdentity, Principal, RunningIdentity, IDENTITY_BOUND,
        },
        launch::script_host,
    },
    ProcessGrant, TargetResolution,
};
use cerebellum_permissions::computer_grants::{
    AppCode, AppIdentity, AppIdentityUnreadable, AppProvenance, ProcessApprovalReason,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, time::Instant};

fn shell_target(target: &str) -> bool {
    shell_image(target.rsplit(['/', '\\']).next().unwrap_or(target))
        || ["Start", "Taskbar", "Run dialog"]
            .iter()
            .any(|name| target.eq_ignore_ascii_case(name))
}

/// Whether an approval of this program counts only for the running process: other
/// programs can change its files, or many apps share it, so neither its files
/// nor its signature say which app it will be the next time.
fn bound_to_process(identity: &LiveIdentity) -> bool {
    identity.session_writable || runs_other_apps(identity)
}

fn runs_other_apps(identity: &LiveIdentity) -> bool {
    shared_runtime(&identity.principal, identity.original_filename.as_deref())
}

pub fn blocked(identity: &LiveIdentity) -> bool {
    shell_image(&identity.image_name)
        // A running command or script host is refused like a launch of one:
        // agents have their own shell tools.
        || script_host(&identity.image_path, &identity.principal)
        || unsigned_script_host(&identity.principal, identity.original_filename.as_deref())
        || operator_apps::identity_blocked(&identity.image_name)
        || identity
            .image_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(operator_apps::identity_blocked)
        || identity
            .original_filename
            .as_deref()
            .is_some_and(|program| shell_image(program) || operator_apps::identity_blocked(program))
        || operator_apps::identity_blocked(&identity.principal.to_string())
}

/// The refusal of an app whose identity can't be confirmed. The agent isn't
/// told what stood in the way; `_cause` puts it in the desk check's trace.
pub fn unreadable(_cause: impl std::fmt::Debug) -> Value {
    cerebellum_windows::desk_note!("target.identity_unreadable", "{_cause:?}");
    json!({
        "outcome": "consent_unavailable",
        "detail": { "reason": "app_identity_unreadable" },
        "remedy": "It couldn't be confirmed which app this is, so nothing was done. Call list_apps, then try once more. If it's refused again, tell the person."
    })
}

/// A running packaged app that failed the package check: nothing was read,
/// asked or done, and the reason says which check failed.
pub(crate) fn package_refused(refusal: PackageRefusal) -> Value {
    json!({
        "outcome": "consent_unavailable",
        "detail": { "reason": refusal.reason() },
        "remedy": refusal.remedy(),
    })
}

/// The refusal of a refused package that `target` names, by its claimed
/// package id or by one of its window titles or image name.
fn refused_package(target: &str, inventory: &IdentityInventory) -> Option<Value> {
    let principal = target.parse::<Principal>().ok();
    inventory
        .refused
        .iter()
        .find(|refused| match &principal {
            Some(principal) => refused.claimed.as_ref() == Some(principal),
            None => refused
                .names
                .iter()
                .any(|name| same_name(name, target) || names_in_part(name, target)),
        })
        .map(|refused| package_refused(refused.refusal))
}

/// A translated display name can be unrelated to the program name. Only the
/// final .exe is optional: don't guess from part of a filename or package id.
fn program_matches(name: &str, target: &str) -> bool {
    if name.eq_ignore_ascii_case(target) {
        return true;
    }
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    extension.eq_ignore_ascii_case("exe")
        && !target.is_empty()
        && stem.eq_ignore_ascii_case(target)
        && !stem.contains(['/', '\\', ':'])
        && !stem
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
}

fn matching_names(app: &RunningIdentity, target: &str) -> bool {
    same_name(&app.identity.display_name, target)
        || program_matches(&app.identity.image_name, target)
        || app
            .identity
            .principal
            .executable()
            .is_some_and(|name| program_matches(name, target))
}

/// The running app that `target` names, by its app identity or by a name.
///
/// A name only selects an app; only the approval decides whether that app may
/// be used. A package's display name can be forged by another program of the
/// signed-in person, so a name may lead to another package than the one it
/// seems to mean. The approval is then looked up for the package that was
/// found, by its family, application id and publisher, and a missing approval
/// raises a question that names that package.
pub fn resolve_in_inventory(
    target: &str,
    inventory: &IdentityInventory,
) -> Result<TargetResolution, Value> {
    let target = target.trim();
    if shell_target(target) || operator_apps::identity_blocked(target) {
        return Err(operator_apps::refusal());
    }
    if let Ok(principal) = target.parse::<Principal>() {
        if inventory
            .apps
            .iter()
            .any(|app| app.identity.principal == principal && blocked(&app.identity))
        {
            return Err(operator_apps::refusal());
        }
        let resolution = resolve_principal(&principal, inventory);
        if matches!(resolution, TargetResolution::NotRunning) {
            if let Some(refusal) = refused_package(target, inventory) {
                return Err(refusal);
            }
        }
        return match resolution {
            TargetResolution::Unreadable(cause) => Err(unreadable(cause)),
            resolution => Ok(resolution),
        };
    }
    let matches: Vec<_> = inventory
        .apps
        .iter()
        .filter(|app| matching_names(app, target))
        .collect();
    let has_exact_match = !matches.is_empty();
    // A partial name can explain a refusal, but it never selects an app or
    // hides an exact match to an unrelated app.
    let named_for_refusal = |name: &str| {
        program_matches(name, target) || (!has_exact_match && names_in_part(name, target))
    };
    if inventory
        .blocked
        .iter()
        .any(|name| program_matches(name, target))
        || matches.iter().any(|app| blocked(&app.identity))
    {
        return Err(operator_apps::refusal());
    }
    if !has_exact_match {
        if inventory
            .blocked
            .iter()
            .any(|name| names_in_part(name, target))
            || inventory.apps.iter().any(|app| {
                names_in_part(&app.identity.display_name, target) && blocked(&app.identity)
            })
        {
            // “Settings” in “Alfonso - Settings” does not mean that Windows
            // Settings itself is blocked.
            let mut reply = operator_apps::refusal();
            reply["remedy"] = json!("No exact match was found. Part of a protected app’s name or window title matched. Use list_apps to find the full name or ID of the app you meant.");
            return Err(reply);
        }
        if let Some(refusal) = refused_package(target, inventory) {
            return Err(refusal);
        }
    }
    let mut unread = inventory
        .unreadable
        .iter()
        .filter(|name| named_for_refusal(name))
        .peekable();
    if unread.peek().is_some() {
        return if operator_apps::title_names_operator_app(target)
            || unread.any(|name| operator_apps::title_names_operator_app(name))
        {
            Err(operator_apps::refusal())
        } else {
            Err(unreadable("an app with this name could not be identified"))
        };
    }
    if !has_exact_match {
        inventory.require_complete().map_err(unreadable)?;
    }
    let principals: BTreeSet<_> = matches
        .iter()
        .map(|app| app.identity.principal.to_string())
        .collect();
    match principals.len() {
        0 => Ok(TargetResolution::NotRunning),
        1 => {
            let principal = &matches[0].identity.principal;
            if inventory
                .apps
                .iter()
                .any(|app| &app.identity.principal == principal && blocked(&app.identity))
            {
                return Err(operator_apps::refusal());
            }
            Ok(resolve_principal(principal, inventory))
        }
        _ => Err(json!({
            "outcome": "ambiguous_app",
            "target": target,
            "candidates": matches.iter().map(|app| json!({
                "pid": app.pid,
                "bundle_identity": app.identity.principal.to_string(),
                "name": app.identity.display_name,
            })).collect::<Vec<_>>(),
            "remedy": "several running applications have this name; retry with the canonical app identity of the one you mean"
        })),
    }
}

pub fn resolve_target(target: &str) -> Result<TargetResolution, Value> {
    if shell_target(target) || operator_apps::identity_blocked(target) {
        return Err(operator_apps::refusal());
    }
    let inventory = match identity_inventory(Instant::now() + IDENTITY_BOUND) {
        Ok(inventory) => inventory,
        Err(_) if operator_apps::title_names_operator_app(target) => {
            return Err(operator_apps::refusal())
        }
        Err(cause) => return Err(unreadable(cause)),
    };
    resolve_in_inventory(target, &inventory)
}

pub(crate) fn prove_exact_process(grant: &ProcessGrant) -> Result<(), Value> {
    if shell_target(&grant.bundle_identity)
        || operator_apps::identity_blocked(&grant.bundle_identity)
    {
        return Err(operator_apps::refusal());
    }
    let identity =
        exact_process_identity(grant, Instant::now() + IDENTITY_BOUND).map_err(unreadable)?;
    if blocked(&identity) {
        return Err(operator_apps::refusal());
    }
    if !bound_to_process(&identity) {
        return Err(unreadable(
            "only an app whose approval ends with its process is used this way",
        ));
    }
    Ok(())
}

fn read(grant: &ProcessGrant) -> Result<LiveIdentity, AppIdentityUnreadable> {
    let identity = live_identity(grant.pid, Instant::now() + IDENTITY_BOUND).map_err(|error| {
        let detail = match error {
            IdentityError::ImageMappingStatus(status) => {
                format!("process image mapping returned NT status {status:#010x}")
            }
            IdentityError::AuthenticodeStatus(status) => {
                format!("Authenticode returned {status:#010x}")
            }
            other => format!("Windows app identity: {other:?}"),
        };
        AppIdentityUnreadable::Failed { detail }
    })?;
    if !identity.matches_grant(grant) || blocked(&identity) {
        return Err(AppIdentityUnreadable::Failed {
            detail: "the resolved application changed or is blocked".into(),
        });
    }
    Ok(identity)
}

pub fn grant_for_pid(pid: u32) -> Option<ProcessGrant> {
    let identity = live_identity(pid, Instant::now() + IDENTITY_BOUND).ok()?;
    (!blocked(&identity)).then(|| identity.grant(pid))
}

/// Whether the process runs an app in which the person confirms their own
/// actions. If its identity can't be read, its file name decides: such an app may
/// be starting, or its signature check may take too long.
pub(crate) fn is_operator_app(pid: u32) -> bool {
    match live_identity(pid, Instant::now() + IDENTITY_BOUND) {
        Ok(identity) => runs_operator_program(&identity),
        Err(_) => cerebellum_windows::retain_process_handle_for_image(pid)
            .ok()
            .and_then(|process| process.image_path().ok())
            .is_some_and(|path| file_name_is_operator_program(&path)),
    }
}

fn file_name_is_operator_program(path: &std::path::Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(operator_apps::operator_program)
}

fn runs_operator_program(identity: &LiveIdentity) -> bool {
    file_name_is_operator_program(&identity.image_path)
        || operator_apps::operator_program(&identity.image_name)
        || identity
            .original_filename
            .as_deref()
            .is_some_and(operator_apps::operator_program)
}

/// The application's name as shown to the person.
pub(crate) fn consent_name(grant: &ProcessGrant) -> Option<String> {
    Some(card_name(&read(grant).ok()?))
}

/// The names of these applications as cards show them, from one inventory, which
/// has also read who signed each. An application that this module can't use now
/// has none.
pub(crate) fn running_names(
    identities: &BTreeSet<String>,
    deadline: Instant,
) -> (BTreeMap<String, RunningName>, BTreeSet<String>) {
    let Ok(inventory) = identity_inventory(deadline) else {
        return (BTreeMap::new(), BTreeSet::new());
    };
    let mut closed = BTreeSet::new();
    let names = identities
        .iter()
        .filter_map(|identity| {
            let grant = match resolve_in_inventory(identity, &inventory) {
                Ok(TargetResolution::Resolved(grant)) => grant,
                Ok(TargetResolution::NotRunning)
                    if inventory.refused.iter().all(|app| app.claimed.is_some()) =>
                {
                    // A package excluded from the inventory without an ID could
                    // still be this app.
                    closed.insert(identity.clone());
                    return None;
                }
                _ => return None,
            };
            let mut apps = inventory.apps.iter().map(|app| &app.identity);
            let app = apps.find(|app| app.matches_grant(&grant))?;
            let code = Arc::new(InventoriedCode(app.clone()));
            let name = card_name(app);
            Some((identity.clone(), RunningName { name, code }))
        })
        .collect();
    (names, closed)
}

/// The name exactly as the application gives it, with its publisher and
/// program. A check that must recognise a name would miss one in the part that
/// is cut for showing.
pub(crate) fn name_to_check(grant: &ProcessGrant) -> Option<String> {
    Some(checked_name(&read(grant).ok()?))
}

fn checked_name(identity: &LiveIdentity) -> String {
    let name = &identity.display_name;
    match (&identity.package, &identity.principal) {
        (Some(package), Principal::Packaged { family, .. }) => {
            format!("{name} ({family}, {})", package.publisher)
        }
        (
            _,
            Principal::Signed {
                cn,
                organization,
                program,
                ..
            },
        ) => format!("{name} ({cn}, {organization}, {program})"),
        _ => name.clone(),
    }
}

/// The name a person sees for an app: on consent cards, in the list of
/// permissions and beside the agent's cursor.
pub fn card_name(identity: &LiveIdentity) -> String {
    if let (Some(_), Principal::Packaged { family, .. }) = (&identity.package, &identity.principal)
    {
        return package_card_name(&identity.display_name, family);
    }
    program_card_name(&identity.display_name, &identity.principal)
}

/// The publisher and the program that an approval binds, for the app's card.
pub fn provenance(identity: &LiveIdentity) -> AppProvenance {
    if let (Some(package), Principal::Packaged { family, .. }) =
        (&identity.package, &identity.principal)
    {
        return package_provenance(
            family,
            &package.publisher,
            package.signature_kind == SIGNATURE_KIND_SYSTEM,
        );
    }
    let shown = program_provenance(
        &identity.principal,
        Some(&identity.image_path.to_string_lossy()),
        identity.session_writable,
    );
    known_publisher(shown, &identity.principal)
}

/// [`publisher_by_machine_root`] with this computer's root certificates. When
/// they can't be read, the publisher is unknown.
pub(super) fn known_publisher(shown: AppProvenance, principal: &Principal) -> AppProvenance {
    let roots = cerebellum_windows::machine_root_certificates().unwrap_or_default();
    publisher_by_machine_root(shown, principal, &roots)
}

/// Whether a program with this identity satisfies a stored requirement. One whose
/// approval counts only for the running process satisfies none.
fn meets(identity: &LiveIdentity, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
    Ok(
        !bound_to_process(identity)
            && app_identity(identity)?.designated_requirement == requirement,
    )
}

/// The process that an approval of this program is limited to, if it is.
fn process_approval(identity: &LiveIdentity, pid: u32) -> Option<ProcessGrant> {
    bound_to_process(identity).then(|| identity.grant(pid))
}

/// Why [`process_approval`] limits the approval. Files that can change are the
/// graver reason and come first.
fn approval_reason(identity: &LiveIdentity) -> ProcessApprovalReason {
    if !identity.session_writable && runs_other_apps(identity) {
        ProcessApprovalReason::SharedRuntime
    } else {
        ProcessApprovalReason::FilesCanChange
    }
}

/// The code of a process as an inventory has just read it, so that naming many
/// applications verifies no signature twice.
struct InventoriedCode(LiveIdentity);

impl AppCode for InventoriedCode {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        app_identity(&self.0)
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        meets(&self.0, requirement)
    }

    fn program_name(&self) -> Result<Option<String>, AppIdentityUnreadable> {
        Ok(self.0.original_filename.clone())
    }
}

pub(crate) struct RunningCode(pub(crate) ProcessGrant);

impl AppCode for RunningCode {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        app_identity(&read(&self.0)?)
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        meets(&read(&self.0)?, requirement)
    }

    fn provenance(&self) -> AppProvenance {
        read(&self.0)
            .map(|live| provenance(&live))
            .unwrap_or_default()
    }

    fn process_approval(&self) -> Result<Option<ProcessGrant>, AppIdentityUnreadable> {
        let live = read(&self.0)?;
        Ok(process_approval(&live, self.0.pid))
    }

    fn process_approval_reason(&self) -> ProcessApprovalReason {
        read(&self.0)
            .map(|live| approval_reason(&live))
            .unwrap_or_default()
    }

    fn program_name(&self) -> Result<Option<String>, AppIdentityUnreadable> {
        Ok(read(&self.0)?.original_filename)
    }

    fn has_console_window(&self) -> bool {
        // If the windows can't be listed, it may be one.
        cerebellum_windows::has_console_window(self.0.pid).unwrap_or(true)
    }

    fn approved_process_alive(&self, expected: &ProcessGrant) -> bool {
        use cerebellum_windows::{retain_image_process, ProcessStartTime};

        // The admission already re-read the identity. At dispatch, check
        // the live process generation without running WinTrust in the poller.
        self.0 == *expected
            && retain_image_process(expected.pid).is_ok_and(|process| {
                process.process_wait_pending()
                    && matches!(process.creation_time(), ProcessStartTime::Started(start)
                    if expected.process_generation_evidence.parse::<u64>() == Ok(start))
            })
    }
}

pub fn app_identity(identity: &LiveIdentity) -> Result<AppIdentity, AppIdentityUnreadable> {
    if let Some(package) = &identity.package {
        let requirement =
            package_requirement(&identity.principal, &package.publisher).ok_or_else(|| {
                AppIdentityUnreadable::Failed {
                    detail: "the verified package has no publisher to bind".into(),
                }
            })?;
        return Ok(AppIdentity {
            team_id: None,
            designated_requirement: requirement,
            ad_hoc: bound_to_process(identity),
            apple_anchored: false,
        });
    }
    let mut requirement = identity.principal.to_string();
    let unsigned = matches!(identity.principal, Principal::Unsigned { .. });
    if unsigned {
        // The canonical name contains the digest, but only this exact path
        // has the person's approval. Paths are not part of durable grants.
        let path = identity
            .image_path
            .to_str()
            .ok_or_else(|| AppIdentityUnreadable::Failed {
                detail: "the unsigned image path cannot be recorded losslessly".into(),
            })?;
        requirement.push('\n');
        requirement.push_str(path);
    }
    Ok(AppIdentity {
        team_id: None,
        designated_requirement: requirement,
        ad_hoc: unsigned || bound_to_process(identity),
        apple_anchored: false,
    })
}

#[cfg(any(test, desktop_fixtures))]
pub fn running_code(grant: &ProcessGrant) -> Arc<dyn AppCode> {
    Arc::new(RunningCode(grant.clone()))
}

/// The digest of a root certificate that this computer trusts, for a fixture
/// whose publisher is known.
#[cfg(test)]
pub(super) fn machine_root_digest() -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let roots = cerebellum_windows::machine_root_certificates().unwrap();
    Sha256::digest(roots.first().expect("a trusted root certificate")).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(pid: u32, root: u8, original: &str, display: &str) -> RunningIdentity {
        RunningIdentity {
            pid,
            window_count: 2,
            identity: LiveIdentity {
                principal: Principal::Signed {
                    root: [root; 32],
                    cn: "Publisher".into(),
                    organization: "CortexKit".into(),
                    program: original.into(),
                },
                image_path: r"C:\test\renamed.exe".into(),
                image_name: "renamed.exe".into(),
                original_filename: Some(original.into()),
                display_name: display.into(),
                generation: 100 + u64::from(pid),
                session_writable: false,
                package: None,
            },
        }
    }

    #[test]
    fn a_card_shows_the_name_alone_and_the_publisher_and_program_apart() {
        let long = format!("{} Alfonso", "x".repeat(300));
        let mut app = fixture(1, 1, "one.exe", &long).identity;
        let Principal::Signed { root, .. } = &mut app.principal else {
            unreachable!()
        };
        *root = machine_root_digest();
        let shown = |app: &LiveIdentity| provenance(app).shown("win-fixture");
        assert_eq!(card_name(&app), format!("{}…", "x".repeat(117)));
        assert_eq!(
            shown(&app),
            [
                "Publisher, CortexKit",
                "any program this publisher signs as one.exe"
            ]
        );
        // The check for the person's own apps still reads the whole name.
        assert!(operator_apps::title_names_operator_app(&checked_name(&app)));
        app.session_writable = true;
        assert_eq!(
            shown(&app),
            ["Publisher, CortexKit", r"C:\test\renamed.exe"]
        );
        // An unsigned program that copies the card of a Store app.
        app.principal = Principal::Unsigned {
            sha256: [1; 32],
            image_name: "calc.exe".into(),
        };
        app.image_path = r"C:\Tools\calc.exe".into();
        app.display_name =
            "Windows Calculator (Microsoft.WindowsCalculator, signed by Microsoft Corporation)"
                .into();
        assert_eq!(
            card_name(&app),
            "Windows Calculator Microsoft.WindowsCalculator, signed by Microsoft Corporation"
        );
        assert_eq!(shown(&app), ["unknown", r"C:\Tools\calc.exe"]);
    }

    #[test]
    fn canonical_target_never_resolves_a_matching_display_name() {
        let one = fixture(1, 1, "one.exe", "Ordinary");
        let canonical = one.identity.principal.to_string();
        let two = fixture(2, 2, "two.exe", &canonical);
        let mut inventory = IdentityInventory {
            apps: vec![two, one],
            ..Default::default()
        };
        assert!(
            matches!(resolve_in_inventory(&canonical, &inventory), Ok(TargetResolution::Resolved(grant)) if grant.pid == 1)
        );
        inventory.apps.pop();
        assert!(matches!(
            resolve_in_inventory(&canonical, &inventory),
            Ok(TargetResolution::NotRunning)
        ));
    }

    #[test]
    fn ambiguous_names_and_instances_are_distinct() {
        let first = fixture(41, 1, "one.exe", "Shared");
        let second = fixture(42, 2, "two.exe", "Shared");
        let expected = [
            first.identity.principal.to_string(),
            second.identity.principal.to_string(),
        ];
        let mut inventory = IdentityInventory {
            apps: vec![first, second],
            ..Default::default()
        };
        let result = resolve_in_inventory("shared", &inventory).unwrap_err();
        assert_eq!(result["outcome"], "ambiguous_app");
        assert_eq!(result["candidates"][0]["bundle_identity"], expected[0]);
        assert_eq!(result["candidates"][1]["bundle_identity"], expected[1]);
        inventory.apps[1] = fixture(42, 1, "one.exe", "Shared");
        let TargetResolution::Ambiguous(instances) =
            resolve_in_inventory("ONE.EXE", &inventory).unwrap()
        else {
            panic!("expected two instances");
        };
        assert_eq!(
            instances
                .iter()
                .map(|app| (app.pid, app.window_count))
                .collect::<Vec<_>>(),
            [(41, 2), (42, 2)]
        );
    }

    #[test]
    fn windows_an_app_found_by_its_full_name_is_used_beside_an_unread_window() {
        let visible = fixture(2, 1, "viewer.exe", "Ordinary Viewer");
        let canonical = visible.identity.principal.to_string();
        let mut inventory = IdentityInventory {
            apps: vec![visible],
            unreadable: vec!["Task Manager".into(), "Taskmgr.exe".into()],
            unattributed_windows: 1,
            ..Default::default()
        };
        for target in [canonical.as_str(), "Ordinary Viewer", "viewer.exe"] {
            assert!(
                matches!(
                    resolve_in_inventory(target, &inventory),
                    Ok(TargetResolution::Resolved(grant)) if grant.pid == 2
                ),
                "{target}"
            );
        }
        // Part of a name, an app that wasn't found, and the unread program itself.
        for target in ["Ordinary", "Other App", "Task Manager", "Taskmgr.exe"] {
            assert_eq!(
                resolve_in_inventory(target, &inventory).unwrap_err()["detail"]["reason"],
                "app_identity_unreadable",
                "{target}"
            );
        }
        inventory.unattributed_windows = 0;
        assert!(matches!(
            resolve_in_inventory("Ordinary", &inventory),
            Ok(TargetResolution::NotRunning)
        ));
        assert_eq!(
            resolve_in_inventory("Task", &inventory).unwrap_err()["detail"]["reason"],
            "app_identity_unreadable"
        );
    }

    #[test]
    fn windows_the_desktop_app_stays_blocked_and_hides_no_other_app() {
        let inventory = IdentityInventory {
            apps: vec![
                fixture(2, 1, "SystemSettings.exe", "Settings Center"),
                fixture(3, 1, "Alfonso.exe", "Operator Workspace"),
            ],
            blocked: vec!["Alfonso - Settings".into(), "Alfonso.exe".into()],
            ..Default::default()
        };
        for target in ["Settings Center", "SystemSettings.exe"] {
            assert!(
                matches!(
                    resolve_in_inventory(target, &inventory),
                    Ok(TargetResolution::Resolved(grant)) if grant.pid == 2
                ),
                "{target}"
            );
        }
        let alone = IdentityInventory {
            blocked: inventory.blocked.clone(),
            ..Default::default()
        };
        for (target, inventory) in [
            ("Alfonso", &inventory),
            ("alfonso.exe", &inventory),
            ("Alfonso - Settings", &inventory),
            ("Workspace", &inventory),
            ("Settings", &inventory),
            ("Settings", &alone),
        ] {
            let refusal = resolve_in_inventory(target, inventory).unwrap_err();
            assert_eq!(refusal["reason"], "operator_app_blocked", "{target}");
            if matches!(target, "Workspace" | "Settings") {
                let remedy = refusal["remedy"].as_str().unwrap();
                assert!(remedy.contains("No exact match"), "{refusal}");
                assert!(remedy.contains("list_apps"), "{refusal}");
            } else {
                assert_eq!(refusal, operator_apps::refusal(), "{target}");
            }
        }
        assert!(matches!(
            resolve_in_inventory("Notepad", &alone),
            Ok(TargetResolution::NotRunning)
        ));
    }

    #[test]
    fn windows_target_blocks_the_operator_final_basename_through_an_alias() {
        let mut live = fixture(9, 1, "Other.exe", "Ordinary");
        live.identity.image_path = r"C:\test\Alfonso.exe".into();
        let canonical = live.identity.principal.to_string();
        let inventory = IdentityInventory {
            apps: vec![live],
            ..Default::default()
        };
        assert_eq!(
            resolve_in_inventory(&canonical, &inventory).unwrap_err()["reason"],
            "operator_app_blocked"
        );
    }

    #[test]
    fn shell_operator_and_unreadable_identity_return_named_refusals() {
        let mut inventory = IdentityInventory {
            unreadable: vec!["Alfonso Project".into(), "Other App".into()],
            ..Default::default()
        };
        for target in [
            "explorer.exe",
            "Start",
            "Taskbar",
            "Run dialog",
            "ApplicationFrameHost.exe",
            "Alfonso Project",
            "alfonso-desktop",
        ] {
            assert_eq!(
                resolve_in_inventory(target, &inventory).unwrap_err()["reason"],
                "operator_app_blocked",
                "{target}"
            );
        }
        let mut signed = fixture(9, 1, "Other.exe", "Ordinary");
        signed.identity.image_name = "Alfonso.exe".into();
        inventory.apps.push(signed);
        assert_eq!(
            resolve_in_inventory("Ordinary", &inventory).unwrap_err()["reason"],
            "operator_app_blocked"
        );
        assert_eq!(
            resolve_in_inventory("Other App", &inventory).unwrap_err()["detail"]["reason"],
            "app_identity_unreadable"
        );
    }

    #[test]
    fn windows_only_the_persons_confirmation_app_counts_as_one_in_front() {
        let mut alfonso = fixture(8, 1, "Alfonso.exe", "Alfonso").identity;
        assert!(runs_operator_program(&alfonso));
        alfonso.original_filename = None;
        assert!(!runs_operator_program(&alfonso));
        alfonso.image_path = r"C:\Program Files\Alfonso\Alfonso.exe".into();
        assert!(runs_operator_program(&alfonso));
        // The shell is protected too, but it's in front whenever the person
        // clicks the desktop, which must not stop a pointer action.
        let shell = fixture(9, 1, "explorer.exe", "Windows Explorer").identity;
        assert!(blocked(&shell));
        assert!(!runs_operator_program(&shell));
        assert!(!is_operator_app(std::process::id()));
    }

    #[test]
    fn windows_the_publisher_of_a_program_that_windows_signed_is_known() {
        let mut windows = fixture(10, 1, "app.exe", "App").identity;
        let Principal::Signed { root, .. } = &mut windows.principal else {
            unreachable!()
        };
        *root = machine_root_digest();
        assert_eq!(
            provenance(&windows).publisher.as_deref(),
            Some("Publisher, CortexKit")
        );
        // The fixture's own root is in no store.
        let forged = fixture(11, 1, "app.exe", "App").identity;
        assert_eq!(provenance(&forged).publisher, None);
    }

    #[test]
    fn windows_an_already_running_script_host_is_never_a_target() {
        let windows = cerebellum_windows::system_windows_directory().unwrap();
        for (program, display) in [
            ("cmd.exe", "Command Prompt"),
            ("powershell.exe", "Windows PowerShell"),
        ] {
            let mut host = fixture(30, 1, program, display);
            host.identity.image_path = windows.join("System32").join(program);
            host.identity.image_name = program.into();
            let canonical = host.identity.principal.to_string();
            assert!(blocked(&host.identity), "{program}");
            let inventory = IdentityInventory {
                apps: vec![host],
                ..Default::default()
            };
            for target in [display, program, canonical.as_str()] {
                assert_eq!(
                    resolve_in_inventory(target, &inventory).unwrap_err()["reason"],
                    "operator_app_blocked",
                    "{target}"
                );
            }
        }
        // The same name outside the Windows folder is an ordinary program.
        let mut lookalike = fixture(31, 2, "cmd.exe", "Some Tool");
        lookalike.identity.image_path = r"C:\Tools\cmd.exe".into();
        assert!(!blocked(&lookalike.identity));
    }

    #[test]
    fn windows_a_script_host_under_its_second_name_or_a_copy_is_never_a_target() {
        let windows = cerebellum_windows::system_windows_directory().unwrap();
        for (path, original) in [
            (
                windows.join(r"WinSxS\amd64_microsoft-windows-commandprompt\cmd.exe"),
                "Cmd.Exe",
            ),
            (r"C:\Tools\renamed.exe".into(), "PowerShell.EXE"),
        ] {
            let mut host = fixture(32, 1, original, "Some Tool");
            host.identity.image_name = path.file_name().unwrap().to_str().unwrap().into();
            host.identity.image_path = path;
            assert!(!blocked(&host.identity), "another publisher's {original}");
            let Principal::Signed { organization, .. } = &mut host.identity.principal else {
                unreachable!()
            };
            *organization = "Microsoft Corporation".into();
            let inventory = IdentityInventory {
                apps: vec![host],
                ..Default::default()
            };
            assert_eq!(
                resolve_in_inventory("Some Tool", &inventory).unwrap_err()["reason"],
                "operator_app_blocked",
                "{original}"
            );
        }
    }

    #[test]
    fn windows_a_changed_copy_of_a_script_host_is_never_a_target() {
        let mut copy = fixture(33, 1, "Cmd.Exe", "Some Tool").identity;
        copy.principal = Principal::Unsigned {
            sha256: [1; 32],
            image_name: "renamed.exe".into(),
        };
        assert!(blocked(&copy));
        copy.original_filename = None;
        assert!(!blocked(&copy));
    }

    #[test]
    fn windows_an_unsigned_terminal_is_known_by_the_original_name_it_states() {
        use cerebellum_permissions::computer_grants::terminal_apps::is_terminal;
        let mut app = fixture(34, 1, "mintty.exe", "Editor").identity;
        app.principal = Principal::Unsigned {
            sha256: [1; 32],
            image_name: "editor.exe".into(),
        };
        let terminal = |app: &LiveIdentity| {
            is_terminal(&app.principal.to_string(), &InventoriedCode(app.clone()))
        };
        assert!(terminal(&app));
        app.original_filename = None;
        assert!(!terminal(&app));
    }

    #[test]
    fn windows_approval_of_a_shared_runtime_ends_with_its_process() {
        let ordinary = fixture(5, 1, "editor.exe", "Editor").identity;
        let requirement = app_identity(&ordinary).unwrap().designated_requirement;
        assert!(meets(&ordinary, &requirement).unwrap());
        assert_eq!(process_approval(&ordinary, 5), None);

        let java = fixture(6, 1, "javaw.exe", "OpenJDK Platform binary").identity;
        let mut python = packaged(6, "CN=Python").identity;
        python.principal = Principal::Packaged {
            family: "PythonSoftwareFoundation.Python.3.12_qbz5n2kfra8p0".into(),
            application: "Python".into(),
        };
        // An unsigned perl under another name still states its own.
        let mut perl = fixture(6, 1, "perl.exe", "Editor").identity;
        perl.principal = Principal::Unsigned {
            sha256: [1; 32],
            image_name: "editor.exe".into(),
        };
        for mut runtime in [java, python, perl] {
            assert!(!runtime.session_writable);
            assert_eq!(process_approval(&runtime, 6), Some(runtime.grant(6)));
            let identity = app_identity(&runtime).unwrap();
            assert!(!meets(&runtime, &identity.designated_requirement).unwrap());
            assert!(!identity.names_a_lasting_signer());
            assert_eq!(
                approval_reason(&runtime),
                ProcessApprovalReason::SharedRuntime
            );
            runtime.session_writable = true;
            assert_eq!(
                approval_reason(&runtime),
                ProcessApprovalReason::FilesCanChange
            );
        }
        assert_eq!(
            approval_reason(&ordinary),
            ProcessApprovalReason::FilesCanChange
        );
    }

    fn packaged(pid: u32, publisher: &str) -> RunningIdentity {
        let mut app = fixture(pid, 1, "CalculatorApp.exe", "Windows Calculator");
        app.identity.principal = Principal::Packaged {
            family: "Microsoft.WindowsCalculator_8wekyb3d8bbwe".into(),
            application: "App".into(),
        };
        app.identity.original_filename = None;
        app.identity.package = Some(
            cerebellum_computer::platform::windows::identity::PackagePublisher {
                publisher: publisher.into(),
                signature_kind: 3,
            },
        );
        app
    }

    fn german_editor() -> RunningIdentity {
        let mut app = packaged(41, "CN=Microsoft Windows");
        app.identity.principal = Principal::Packaged {
            family: "Microsoft.WindowsNotepad_8wekyb3d8bbwe".into(),
            application: "App".into(),
        };
        app.identity.image_name = "Notepad.ExE".into();
        app.identity.image_path = r"C:\test\Notepad.ExE".into();
        app.identity.display_name = "Windows-Editor".into();
        app
    }

    #[test]
    fn windows_program_name_finds_a_translated_app_without_changing_its_identity() {
        assert!(!program_matches("notepad.exe.exe", "Notepad.exe"));
        assert!(!program_matches("notepad.com", "Notepad"));
        assert!(!program_matches(".exe", ""));
        let editor = german_editor();
        let expected = editor.identity.grant(editor.pid);
        let inventory = IdentityInventory {
            apps: vec![editor, fixture(42, 2, "Paint.Tools.exe", "Zeichnen")],
            ..Default::default()
        };
        for name in ["Notepad", " NOTEPAD ", "Notepad.exe", "Windows-Editor"] {
            assert!(
                matches!(
                    resolve_in_inventory(name, &inventory),
                    Ok(TargetResolution::Resolved(grant)) if grant == expected
                ),
                "{name}"
            );
        }
        for name in ["Paint.Tools", "renamed"] {
            assert!(
                matches!(
                    resolve_in_inventory(name, &inventory),
                    Ok(TargetResolution::Resolved(grant)) if grant.pid == 42
                ),
                "{name}"
            );
        }
        for name in [
            "Note",
            "Paint",
            "Notepad.ex",
            "Microsoft.WindowsNotepad",
            r"C:\test\Notepad",
        ] {
            assert!(
                matches!(
                    resolve_in_inventory(name, &inventory),
                    Ok(TargetResolution::NotRunning)
                ),
                "{name}"
            );
        }
    }

    #[test]
    fn windows_program_name_never_picks_between_matching_apps() {
        let mut inventory = IdentityInventory {
            apps: vec![german_editor()],
            ..Default::default()
        };
        for other in [
            fixture(42, 2, "other.exe", "Notepad"),
            fixture(42, 2, "Notepad.exe", "Other"),
        ] {
            inventory.apps.push(other);
            let reply = resolve_in_inventory("Notepad", &inventory).unwrap_err();
            assert_eq!(reply["outcome"], "ambiguous_app");
            assert_eq!(reply["candidates"][0]["name"], "Windows-Editor");
            assert_eq!(reply["candidates"][1]["pid"], 42);
            inventory.apps.pop();
        }
        inventory
            .apps
            .push(fixture(42, 2, "other.exe", "Notepad++"));
        assert!(matches!(
            resolve_in_inventory("Notepad", &inventory),
            Ok(TargetResolution::Resolved(grant)) if grant.pid == 41
        ));
        inventory.apps.pop();
        inventory.unreadable.push("NOTEPAD.exe".into());
        assert_eq!(
            resolve_in_inventory("Notepad", &inventory).unwrap_err()["detail"]["reason"],
            "app_identity_unreadable"
        );
        inventory.blocked = std::mem::take(&mut inventory.unreadable);
        assert_eq!(
            resolve_in_inventory("Notepad", &inventory).unwrap_err()["reason"],
            "operator_app_blocked"
        );
    }

    #[test]
    fn windows_refused_package_gets_its_reason_and_no_grant_is_offered() {
        use cerebellum_computer::platform::windows::identity::RefusedPackage;
        for refusal in [
            PackageRefusal::NotStoreSigned,
            PackageRefusal::ExternalLocation,
            PackageRefusal::FilesWritable,
            PackageRefusal::StatusBad,
            PackageRefusal::ImageOutsidePackage,
        ] {
            let inventory = IdentityInventory {
                apps: vec![fixture(1, 1, "other.exe", "Other")],
                refused: vec![RefusedPackage {
                    pid: 7,
                    names: vec!["Calculator".into(), "CalculatorApp.exe".into()],
                    claimed: Some(packaged(7, "CN=x").identity.principal),
                    refusal,
                }],
                ..Default::default()
            };
            for target in [
                "Calculator",
                "calculatorapp.exe",
                "win-package:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            ] {
                // An Err reply is returned before any target resolves, so no
                // approval is asked and no action can be dispatched.
                let reply = resolve_in_inventory(target, &inventory).unwrap_err();
                assert_eq!(reply["outcome"], "consent_unavailable", "{target}");
                assert_eq!(reply["detail"]["reason"], refusal.reason(), "{target}");
                assert_eq!(reply["remedy"], refusal.remedy(), "{target}");
            }
            // An unrelated running app still resolves.
            assert!(matches!(
                resolve_in_inventory("Other", &inventory),
                Ok(TargetResolution::Resolved(grant)) if grant.pid == 1
            ));
        }
    }

    #[test]
    fn windows_verified_protected_surfaces_are_blocked_and_settings_resolves() {
        let package = |pid, family: &str, display: &str| {
            let mut app = packaged(pid, "CN=Microsoft Windows");
            app.identity.principal = Principal::Packaged {
                family: family.into(),
                application: "App".into(),
            };
            app.identity.display_name = display.into();
            app
        };
        for (family, display) in [
            ("Microsoft.LockApp_cw5n1h2txyewy", "Lock screen"),
            (
                "Microsoft.AAD.BrokerPlugin_cw5n1h2txyewy",
                "Work or school account",
            ),
            (
                "Microsoft.Windows.CloudExperienceHost_cw5n1h2txyewy",
                "Setup",
            ),
            (
                "Microsoft.CredDialogHost_cw5n1h2txyewy",
                "Credential dialog",
            ),
            (
                "Microsoft.AccountsControl_cw5n1h2txyewy",
                "Email and accounts",
            ),
            (
                "Microsoft.Windows.SecHealthUI_cw5n1h2txyewy",
                "Windows Security",
            ),
            ("Microsoft.SecHealthUI_8wekyb3d8bbwe", "Windows Security"),
        ] {
            let inventory = IdentityInventory {
                apps: vec![package(20, family, display)],
                ..Default::default()
            };
            let canonical = inventory.apps[0].identity.principal.to_string();
            for target in [display, canonical.as_str()] {
                assert_eq!(
                    resolve_in_inventory(target, &inventory).unwrap_err()["reason"],
                    "operator_app_blocked",
                    "{target}"
                );
            }
            assert!(blocked(&inventory.apps[0].identity));
        }
        let inventory = IdentityInventory {
            apps: vec![package(
                21,
                "windows.immersivecontrolpanel_cw5n1h2txyewy",
                "Settings",
            )],
            ..Default::default()
        };
        assert!(matches!(
            resolve_in_inventory("Settings", &inventory),
            Ok(TargetResolution::Resolved(grant)) if grant.pid == 21
        ));
    }

    #[test]
    fn windows_verified_package_resolves_and_binds_family_application_and_publisher() {
        let app = packaged(9, "CN=Microsoft Corporation");
        let inventory = IdentityInventory {
            apps: vec![app],
            ..Default::default()
        };
        assert!(matches!(
            resolve_in_inventory("Calculator", &inventory),
            Ok(TargetResolution::NotRunning)
        ));
        let grant = match resolve_in_inventory("Windows Calculator", &inventory) {
            Ok(TargetResolution::Resolved(grant)) => grant,
            other => panic!("a verified package must resolve: {other:?}"),
        };
        assert_eq!(
            grant.bundle_identity,
            "win-package:Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        );
        let identity = &inventory.apps[0].identity;
        let requirement = app_identity(identity).unwrap();
        assert!(requirement.names_a_lasting_signer());
        assert!(requirement
            .designated_requirement
            .ends_with("\npublisher=CN=Microsoft Corporation"));
        // The same family and application from another publisher does not
        // satisfy an approval stored for the first.
        let other = packaged(10, "CN=Someone Else").identity;
        assert_ne!(
            app_identity(&other).unwrap().designated_requirement,
            requirement.designated_requirement
        );
        // Nor does another family with the same display name and publisher:
        // the display name is never what an approval is matched on.
        let mut lookalike = packaged(12, "CN=Microsoft Corporation").identity;
        lookalike.principal = Principal::Packaged {
            family: "Microsoft.WindowsCalculator_abcdefghjkmnp".into(),
            application: "App".into(),
        };
        assert_eq!(lookalike.display_name, identity.display_name);
        lookalike.generation = identity.generation;
        assert_ne!(
            app_identity(&lookalike).unwrap().designated_requirement,
            requirement.designated_requirement
        );
        assert!(!lookalike.matches_grant(&identity.grant(12)));
        // A classic signed program stays without a lasting signer.
        assert!(!app_identity(&fixture(11, 1, "one.exe", "One").identity)
            .unwrap()
            .names_a_lasting_signer());
    }

    #[test]
    fn requirements_distinguish_publisher_program_and_unsigned_path() {
        let initial = fixture(1, 1, "first.exe", "First").identity;
        let update = fixture(2, 1, "first.exe", "New First").identity;
        let different_root = fixture(3, 2, "first.exe", "First").identity;
        let different_program = fixture(4, 1, "other.exe", "First").identity;
        let signed = app_identity(&initial).unwrap();
        assert_eq!(signed.designated_requirement, initial.principal.to_string());
        assert!(!signed.ad_hoc);
        assert_eq!(app_identity(&update).unwrap(), signed);
        assert_ne!(app_identity(&initial), app_identity(&different_root));
        assert_ne!(app_identity(&initial), app_identity(&different_program));
        let mut unsigned = initial;
        unsigned.principal = Principal::Unsigned {
            sha256: [7; 32],
            image_name: "renamed.exe".into(),
        };
        let requirement = app_identity(&unsigned).unwrap();
        assert!(requirement.ad_hoc);
        assert!(!requirement.names_a_lasting_signer());
        assert!(requirement
            .designated_requirement
            .ends_with(r"C:\test\renamed.exe"));
        unsigned.image_path = r"C:\different\renamed.exe".into();
        assert_ne!(app_identity(&unsigned).unwrap(), requirement);
    }
}
