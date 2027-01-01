//! Capability manifest for ck-cerebellum.
//!
//! Spec A advertises exactly one application capability, `browser.status`, with
//! `execution_mode: pure`. Standard wire-v2 health, discovery, and control
//! surfaces (route.bind, route.status, health.check) are NOT application
//! capabilities — they are advertised in the HELLO `control_ops` grant, not in
//! the manifest's `provides` list.

use serde_json::{json, Value};
use std::collections::BTreeMap;

pub mod connector_evidence {
    pub use crate::connector_evidence::*;
}
pub mod custody {
    pub use crate::custody::*;
}

pub use connector_evidence::{
    connector_evidence_eligibility, verify_connector_evidence, ConnectorEvidence,
    ConnectorTestPlan, EvidenceCaseResult, EvidenceEligibility, EvidenceSelection, TestPlanCase,
    REQUIREMENTS as CONNECTOR_REQUIREMENTS,
};
pub use custody::{
    arguments_are_quarantinable, canonical_json_bytes, sha256_file, sha256_hex,
    verify_registration, verify_registration_in_profile_directory, verify_registration_path,
    CustodyArtifact, CustodyArtifactError, RegistrationError, RegistrationObservation,
};

use crate::browser_type::{
    browser_type_registration_eligible, EvidenceEligibilityInput,
    BROWSER_EVIDENCE_ELIGIBILITY_SHA256, BROWSER_TYPE_TOOL,
};
#[cfg(mail_source_reviewed)]
use crate::management_dispatch::mail_source as mail;
use subc_protocol::manifest::CapabilityDeclarations;
use subc_protocol::manifest::{
    BuildGitShaAbsenceReason, Concurrency, ExecutionMode, IdentityScope, ManagementOperation,
    ManagementOperationKind, ModuleManifest, OperationDelivery, ProviderRole, Tool,
};
use subc_protocol::manifest::{
    ManifestProvenance, SelfSignalDeclaration, SelfSignalEffect, SelfSignalKind, SignalAnchor,
    SignalCadence,
};
use subc_protocol::provider_declarations::ProviderDeclarations;

/// The single application capability this module advertises.
pub const BROWSER_STATUS: &str = "browser.status";

/// Declares daemon-stamped scope admission support so route openers can discover it.
pub const SCOPE_ADMISSION_CAPABILITY: &str = "cerebellum-scope-admission/v1";

/// Lets route openers discover that keyed calls can settle after their reply.
pub const LATE_RESULTS_CAPABILITY: &str = "late-results/v1";
/// This module serves `session.turn_ended`, so the supervising module can tell it a
/// head session's turn ended and that session's cursor badge should go.
pub const SESSION_TURN_ENDED_CAPABILITY: &str = "session-turn-ended/v1";
/// This module understands a vault that asks the person about a saved login
/// itself. The vault starts doing so on its own only when every installed
/// module that uses saved secrets declares this.
pub const SECRET_USE_FLEET_CAPABILITY: &str = "secret-use-fleet/v1";

/// The vault says `sign_in: true` in its answer, and shows a card that covers the
/// press of the sign-in button, only to a module that declares this. An older
/// module refuses an answer with a member that it doesn't know.
pub const SAVED_LOGIN_SIGN_IN_CAPABILITY: &str = "saved-login-sign-in/v1";

pub(super) fn declare_permission_setup(manifest: &mut ModuleManifest, computer_admitted: bool) {
    if !crate::permission_setup::SETUP_BACKEND_AVAILABLE {
        return;
    }
    let provides = crate::permission_setup::provides(
        cfg!(target_os = "macos"),
        computer_admitted,
        cfg!(macos_ability_readers_reviewed),
    );
    if let Some(capabilities) = &mut manifest.capabilities {
        capabilities.provides.extend(provides);
    }
}

pub fn browser_wire_tools() -> Vec<Tool> {
    crate::browser::tool_definitions()
        .into_iter()
        .filter(|(name, _, _)| crate::browser::has_wire_dispatch_route(name))
        .map(|(name, description, schema)| Tool {
            name: name.to_string(),
            description: Some(description.to_string()),
            execution_mode: if name == crate::browser::SNAPSHOT {
                ExecutionMode::Pure
            } else {
                ExecutionMode::Unfenceable
            },
            schema,
        })
        .collect()
}

pub fn browser_control_tools() -> Vec<Tool> {
    use crate::browser_session::{BROWSER_CLOSE, BROWSER_LAUNCH};
    vec![
        Tool {
            name: BROWSER_LAUNCH.to_string(),
            description: Some("Launch the route-owned browser session.".to_string()),
            execution_mode: ExecutionMode::Unfenceable,
            schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        },
        Tool {
            name: BROWSER_STATUS.to_string(),
            description: Some("Report the route-owned browser session state.".to_string()),
            execution_mode: ExecutionMode::Pure,
            schema: json!({"type":"object","properties":{},"additionalProperties":false}),
        },
        Tool {
            name: BROWSER_CLOSE.to_string(),
            description: Some("Close and reap the route-owned browser session.".to_string()),
            execution_mode: ExecutionMode::Unfenceable,
            schema: json!({"type":"object","properties":{"browser_session_id":{"type":"string","minLength":1}},"required":["browser_session_id"],"additionalProperties":false}),
        },
    ]
}

/// Build the browser-free cerebellum capability manifest.
///
/// The default manifest declares exactly one `ToolProvider` role with the
/// browser.status tool (`execution_mode: pure`). Minted browser routes are added
/// only by `build_with_browser_plane_pins` after their independent release gates
/// pass; this builder never adds the legacy type route.
/// The management operations this module serves.
///
/// Built from the same names the dispatcher matches on, so an operation cannot
/// be advertised without being routable: the list and the routing read one
/// constant rather than two that agree until someone edits one.
///
/// Separate from the tool surface because the two differ in kind, not only in
/// envelope. A tool call acts; a management operation arranges the authority
/// under which acting is possible. Keeping them apart also means an operation
/// never appears in a tool listing, so an agent enumerating its capabilities
/// does not find one it could mistake for an action.
fn management_surface() -> ProviderRole {
    ProviderRole::ManagementSurface {
        // subc may deliver management calls concurrently across channels while
        // preserving FIFO submission within each; this module then schedules
        // them itself. That is what it already does -- the wire loop reads
        // frames in order and spawns each request, and the ordering this
        // module genuinely needs (one dispatch at a time per browser context)
        // is enforced internally by its own lane rather than by subc.
        // Serial would understate what the module can accept and needlessly
        // serialise unrelated conversations; StatelessParallel would overstate
        // it by claiming no ordering matters, which is false for that lane.
        concurrency: Concurrency::ModuleManaged,
        operations: [
            (cortexkit_role_tool_display::DISPLAY_READ, "Read recent call-time display arguments by record id. Only the single attested tool-display module may read them."),
            (crate::management_dispatch::ability_access::CHOICES, "List the choices the operator can grant for one agent and ability."),
            (crate::management_dispatch::ability_access::GRANT, "Grant one agent the selected ability access after the operator confirms."),
            (crate::management_dispatch::ability_access::REVOKE, "Remove one agent's access to an ability without asking for confirmation."),
            (crate::management_dispatch::ability_access::GET, "Read whether an agent's grant covers the current version of one ability."),
            (crate::management_dispatch::ability_access::LIST, "List the installed built-in abilities and their grant states for an agent."),
            (crate::management_dispatch::ability_access::GUIDES, "Read the guide for each ability turned on for an agent: built-in guide text, or an installed guide's catalog path and digest."),
            (crate::management_dispatch::ability_access::AUTOMATIONS, "List the automations that belong to abilities turned on here, for every agent. Prefrontal core only."),
            (
                crate::management::WOULD_ASK,
                "Check standing per-agent grants for flow installation without asking or touching targets. Prefrontal core only.",
            ),
            (
                crate::management::OPEN_TARGET,
                "Settle an application's app grant ahead of any computer action: \
                 asks the person if the grant is not held and waits for the \
                 answer, replying granted once it is.",
            ),
            (
                crate::management::OPEN_GRANT,
                "Ask the person to authorise browser actions on an origin, \
                 disclosing the hazards the page carries. Returns once the \
                 request is pending; the grant exists only if they agree.",
            ),
            (
                crate::management::IMPORT_LOGIN,
                "With the person's approval, copy persistent encrypted login rows from the \
                 same configured Chromium binary into the route's closed durable profile.",
            ),
            (
                crate::management::PRESENT,
                "Front the route-owned browser and hand control to the person for login. \
                 Refuses when no session exists, the page is off-origin, or a handoff is open.",
            ),
            (
                crate::management::RESUME,
                "Take control back from a browser login handoff and report whether login was \
                 observed, expired, or closed by the caller. Refuses when no handoff exists.",
            ),
            (
                crate::management::REBIND_PROFILE_ROOT,
                "Ask the person to re-identify a moved or restored browser profile root. \
                 Refuses rather than adopts any profile directory the registry did not mint.",
            ),
            (
                crate::management::CAPTURE_LOGIN,
                "With the person's approval, have them log in to credential_domain in a fresh \
                 throwaway browser and store the request Cookie header for fetch_url in the \
                 vault for insula as cookie:<credential_domain>:<account>. Replies with the \
                 vault's outcome; no cookie value is returned.",
            ),
            (
                crate::management::CLEAR_LAUNCH_RECOVERY,
                "Operator-only. Ask the person to clear a browser launch record that startup \
                 recovery kept because it could not prove a browser from before a restart gone. \
                 Refuses unless no running process names the profile and Chrome's lock names no \
                 running browser; both are read again before anything is cleared.",
            ),
            (
                crate::management::DETECT_BROWSER,
                "Check whether the applied agent browser setting can find and verify Google Chrome \
                 without launching it. Local Desktop operator only.",
            ),
            (
                crate::management::RESTORE_HERE,
                "Report whether this computer is ready to restore without losing call records.",
            ),
            (
                crate::management::REVOKE_ACCESS,
                "Remove the calling agent's own standing browser access: every standing grant, \
                 or the one for origin. Only narrows, so it asks nobody.",
            ),
            (crate::permissions::LIST, "List live agent and worker permissions. Cingulate aggregator only."),
            (crate::permissions::REVOKE, "Revoke a permission by id and stop work using it. Cingulate aggregator only."),
            (crate::permissions::RECORD, "Return the signed record behind a permission or a \"Don't allow\" that counts on several computers. Cingulate aggregator only."),
            (crate::fleet_permissions::operations::DELIVER, "Take in one signed permission, removal, \"Don't allow\" or its lift that counts on several computers. Connected Devices only."),
            (crate::fleet_permissions::operations::HELD, "Return the signed permissions, removals, \"Don't allow\" answers and their lifts that this computer holds. Connected Devices only."),
            (crate::fleet_permissions::operations::RECOVERY_INVENTORY, "Read a consistent inventory of signed records and the number still awaiting signature during a recovery hold. Connected Devices only."),
            (crate::fleet_permissions::operations::CAUGHT_UP, "Note that every signed removal and \"Don't allow\" has been delivered. Connected Devices only."),
            (crate::private_content::QUERY, "Query scope and parent-head private-content provenance. Broca only."),
            (
                crate::management::SESSION_TURN_ENDED,
                "Report that a head session's turn ended, so its agent cursor badge leaves the \
                 screen at once. Always acknowledges. Prefrontal core only; interim until the \
                 harness publishes turn-ended events.",
            ),
            #[cfg(mail_source_reviewed)]
            (mail::ADDRESSES, "List the addresses and mailboxes that Apple Mail has on this computer."),
            #[cfg(mail_source_reviewed)]
            (mail::STATE, "Report how reading Apple Mail for assigned addresses is going on this computer."),
            #[cfg(mail_source_reviewed)]
            (mail::WATCH, "Tell the caller when the addresses or the reading state change."),
            #[cfg(mail_source_reviewed)]
            (mail::GAP, "Clear one warning about mail that may have been missed."),
            #[cfg(mail_source_reviewed)]
            (mail::BATCH, "Look for new mail at an assigned address and return only how many messages are new."),
        ]
        .into_iter()
        .map(|(name, description)| ManagementOperation {
            name: name.to_string(),
            kind: if name == crate::management::IMPORT_LOGIN {
                // A successful import changes the closed durable profile's
                // cookie store after the person chooses a source browser.
                ManagementOperationKind::Mutate
            } else if name == crate::management::CAPTURE_LOGIN {
                // A capture stores a login in the vault.
                ManagementOperationKind::Mutate
            } else if matches!(
                name,
                crate::management::REVOKE_ACCESS
                    | crate::permissions::REVOKE
                    | crate::fleet_permissions::operations::DELIVER
                    | crate::fleet_permissions::operations::CAUGHT_UP
                    | crate::management_dispatch::ability_access::GRANT
                    | crate::management_dispatch::ability_access::REVOKE
            ) || mail_operation_mutates(name) {
                // Grants and Mail progress can change durable records.
                ManagementOperationKind::Mutate
            } else {
                // The remaining operations report state or arrange authority;
                // browser actions happen later on the tool surface.
                ManagementOperationKind::Query
            },
            // These are the operations our refusals NAME as the remedy -- a
            // caller told to "mint a covering grant" arrives here to find out
            // what that means. An empty description satisfies the compiler and
            // leaves the remedy pointing at nothing.
            description: Some(description.to_string()),
        })
        .collect(),
        config_schema: json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false,
        }),
        observability: Vec::new(),
        identity_scope: vec![IdentityScope::Session, IdentityScope::Project],
    }
}

#[cfg(mail_source_reviewed)]
fn mail_operation_mutates(name: &str) -> bool {
    matches!(name, mail::GAP | mail::BATCH)
}

#[cfg(not(mail_source_reviewed))]
fn mail_operation_mutates(_: &str) -> bool {
    false
}

/// The plain name every CortexKit app and `ck` shows for this module.
pub(crate) const DISPLAY_NAME: &str = "Browser and Computer Use";

pub fn build(module_id: &str) -> ModuleManifest {
    build_with_browser_config(module_id, false)
}

/// What this binary can honestly say about where it came from.
///
/// The commit is reported only when the tree was CLEAN at build time. A dirty
/// tree produces bytes that no commit describes, so naming one would attest a
/// commit that does not contain what is running -- worse than saying nothing,
/// because the daemon has no way to tell a precise answer from a wrong one. The
/// same reasoning governs staging, which refuses to publish a dirty artifact.
///
/// `unknown` is the build script's answer when there is no git directory at all
/// -- a source tarball is a legitimate way to build this -- and it is not a
/// commit, so it is reported as absence rather than passed through as a value.
///
/// `wire_crate_version` is the linked crate's own compile-time constant, so it
/// describes the code in THIS binary rather than a manifest sitting beside it.
/// That distinction is why it is filled while `build_lock_digest` is not: a lock
/// digest read here would describe the source tree next to the running binary,
/// which is the claim provenance exists to avoid.
///
/// The block is therefore never absent. Absence on the wire reads as
/// `unverifiable` -- the module made no claim at all -- and this module always
/// has at least one honest fact to state.
pub(crate) fn build_provenance() -> Option<ManifestProvenance> {
    // Where the launch nonce came from (the daemon's pipe or the environment
    // copy) is a fact about this running process rather than the build, but
    // the registered manifest's provenance is where the daemon records it.
    // `--manifest` reports the build without starting the module, so it
    // leaves the field out.
    build_offline_provenance().map(|provenance| {
        provenance.with_launch_nonce_source(crate::launch_nonce::provenance_source())
    })
}

pub(crate) fn build_offline_provenance() -> Option<ManifestProvenance> {
    let rev = env!("CEREBELLUM_BUILD_REV");
    let tree = env!("CEREBELLUM_BUILD_TREE");
    let build_git_sha = attestable_commit(rev, tree);
    Some(
        ManifestProvenance::new()
            .with_build_git_sha_absence_reason(
                build_git_sha
                    .is_none()
                    .then(|| build_git_sha_absence_reason(rev, tree)),
            )
            .with_build_git_sha(build_git_sha)
            .with_wire_crate_version(Some(subc_protocol::SUBC_PROTOCOL_CRATE_VERSION.to_string())),
    )
}

/// Why no commit is attested, when none is. A reader of an absent sha needs
/// to know whether the build declined to name a commit it had (dirty tree,
/// so the sha would not describe the binary) or never had one (build.rs
/// could not run git); the two are repaired in different places.
fn build_git_sha_absence_reason(rev: &str, tree: &str) -> BuildGitShaAbsenceReason {
    if tree != "clean" && !rev.is_empty() && !is_builder_sentinel(rev) {
        BuildGitShaAbsenceReason::DeclinedDirty
    } else {
        BuildGitShaAbsenceReason::NeverDerived
    }
}

/// Every builder sentinel, in any casing, not just the one our own build.rs
/// happens to emit. Matching only "unknown" would be adequate today and
/// silently inadequate the moment that script changes its stand-in -- and a
/// sentinel published as a fact is the failure this check exists to prevent,
/// because a present well-formed field stops the reader asking.
fn is_builder_sentinel(rev: &str) -> bool {
    const SENTINELS: [&str; 3] = ["unknown", "unavailable", "none"];
    SENTINELS.contains(&rev.to_ascii_lowercase().as_str())
}

/// The commit a binary may attest, given what the build observed.
///
/// Separated from its inputs because those arrive through `env!` and are fixed
/// when this file compiles: a test cannot produce a dirty build without
/// rebuilding, so the rule would be exercised in exactly one configuration --
/// whichever one the developer happened to be in -- and the refusing branch
/// would never run.
fn attestable_commit(rev: &str, tree: &str) -> Option<String> {
    if tree != "clean" || rev.is_empty() || is_builder_sentinel(rev) {
        return None;
    }
    Some(rev.to_string())
}

/// The recurring work this module starts on its own.
///
/// An empty list would be an affirmative claim of none, and it would be false:
/// two timers run without a request behind them, and one of them can end a
/// browser session a caller believes is still open.
///
/// Both cadences are `Derived` rather than `Literal`. Neither interval is a
/// compile-time constant -- each is computed from configuration this operator
/// supplied -- and copying a configured value in as a literal would state a
/// number that a different `cerebellum.jsonc` makes wrong.
fn self_signals() -> Vec<SelfSignalDeclaration> {
    vec![
        SelfSignalDeclaration {
            name: "route_requests_in_flight".to_string(),
            kind: SelfSignalKind::Busy,
            effect: SelfSignalEffect::Observe,
            anchored_to: SignalAnchor::HealthGauges { gauges: vec!["inFlightActions".to_string()] },
            cadence: None,
            domain: None,
            note: Some("A non-zero reading holds back shutdown while a synthetic input sequence or browser action is mid-flight. Requests parked on a consent prompt are not counted. browser.open_grant replies pending and finishes consent on a detached task; computer actions, computer.open_target and browser.import_login hold their request and park while awaiting consent.".to_string()),
        },
        SelfSignalDeclaration {
            name: "dispatch_heartbeat_restamp".to_string(),
            kind: SelfSignalKind::Heartbeat,
            // Observe: it re-stamps an atomic so an idle module does not read as
            // degraded. Nothing outside this process changes.
            effect: SelfSignalEffect::Observe,
            anchored_to: SignalAnchor::FixedInterval,
            cadence: Some(SignalCadence::Derived {
                source: "half of the fixed stuck-action threshold".to_string(),
            }),
            // No external surface: the effect is confined to this process's own
            // health reading, so naming a domain would invent a reach it has not.
            domain: None,
            note: Some(
                "Re-stamps the dispatch heartbeat on a bounded idle wake so an \
                 idle module does not report degraded. It wakes only the input \
                 wait, so a wedged handler still ages into degraded."
                    .to_string(),
            ),
        },
        SelfSignalDeclaration {
            name: "browser_session_idle_sweep".to_string(),
            kind: SelfSignalKind::Sweep,
            // Mutate, and the honest label: this observes browser exits and
            // expires idle sessions, which tears a browser down and writes its
            // profile to disk. Declaring it Observe because it usually finds
            // nothing would describe the common case rather than the authority.
            effect: SelfSignalEffect::Mutate,
            anchored_to: SignalAnchor::FixedInterval,
            cadence: Some(SignalCadence::Derived {
                source: "minimum of the browser.browser_idle_timeout_minutes setting, \
                         the fixed browser exit check time, and 50ms"
                    .to_string(),
            }),
            domain: Some("browser-session".to_string()),
            note: Some(
                "Observes browser process exits and expires idle sessions. \
                 Expiry runs the full graceful teardown, so a browser is asked \
                 to close and flush its profile before any force-kill. Present \
                 only when a browser is configured."
                    .to_string(),
            ),
        },
    ]
}

pub fn build_with_browser_config(module_id: &str, browser_configured: bool) -> ModuleManifest {
    build_with_browser_config_and_provenance(module_id, browser_configured, build_provenance())
}

pub(crate) fn build_with_provenance(
    module_id: &str,
    provenance: Option<ManifestProvenance>,
) -> ModuleManifest {
    build_with_browser_config_and_provenance(module_id, false, provenance)
}

/// The management queries that go on answering. Connected Devices passes their later
/// answers to a phone only when they are named here.
fn operation_delivery() -> BTreeMap<String, OperationDelivery> {
    #[cfg(mail_source_reviewed)]
    let watches = [(mail::WATCH.to_owned(), OperationDelivery::WATCH)];
    #[cfg(not(mail_source_reviewed))]
    let watches = [];
    BTreeMap::from(watches)
}

fn provider_declarations() -> ProviderDeclarations {
    use crate::management_dispatch::ability_access::{CHOICES, GRANT, LIST, REVOKE};

    // This limits what Connected Devices can offer; the dispatcher still checks who may call.
    // A person reads the title and the description on the page where they
    // switch off what a paired device may do.
    let operation = |name: &str, audience: &[&str], title: &str, description: &str| {
        json!({
            "surface": "management",
            "name": name,
            "audience": audience,
            "title": title,
            "description": description,
        })
    };
    let phone_operations = vec![
        operation(
            LIST,
            // Only the list is offered to the phone simulator, because it changes nothing.
            &["phone", "simulator", "app"],
            "See a Fonso's abilities",
            "Shows the abilities on this computer and which of them a Fonso may use.",
        ),
        operation(
            CHOICES,
            &["phone", "app"],
            "See what an ability can use",
            "Shows what you can choose for an ability, for example calendars, mail accounts or chats.",
        ),
        operation(
            GRANT,
            &["phone", "app"],
            "Turn on an ability",
            "Lets a Fonso use an ability with the choices you made, after you confirmed it.",
        ),
        operation(
            REVOKE,
            &["phone", "app"],
            "Turn off an ability",
            "Takes an ability away from a Fonso, without a further question.",
        ),
        // A paired computer has a Mail page of its own addresses, so only a
        // phone is offered these. None of them opens Mail or asks for anything.
        #[cfg(mail_source_reviewed)]
        operation(
            mail::ADDRESSES,
            &["phone"],
            "See the addresses in Apple Mail",
            "Shows which mail addresses on this computer you can assign to a Fonso.",
        ),
        #[cfg(mail_source_reviewed)]
        operation(
            mail::STATE,
            &["phone"],
            "See whether assigned mail is checked",
            "Shows when Apple Mail was last checked for an assigned address, or what stands in the way.",
        ),
        #[cfg(mail_source_reviewed)]
        operation(
            mail::WATCH,
            &["phone"],
            "Keep the Mail page up to date",
            "Tells your phone that the check of an assigned address changed while the page is open.",
        ),
        #[cfg(mail_source_reviewed)]
        operation(
            mail::GAP,
            &["phone"],
            "Dismiss a warning about missed mail",
            "Saves that you have read a warning that a Fonso may have missed mail.",
        ),
    ];
    let declaration = serde_json::Map::from_iter([
        ("version".into(), json!(1)),
        ("phone_operations".into(), json!(phone_operations)),
    ]);
    [
        ("callosum".into(), declaration),
        ("claustrum".into(), vault_declaration()),
    ]
    .into()
}

/// The one right that this module needs in the vault: to save the login that a
/// person captured. CortexKit Setup gives the same right as a row of its own; this
/// one stands also when somebody removes that row.
fn vault_declaration() -> serde_json::Map<String, serde_json::Value> {
    serde_json::Map::from_iter([
        ("v".into(), json!(1)),
        (
            "grants".into(),
            json!([{"category": "browser-session", "operation": "deposit"}]),
        ),
    ])
}

fn build_with_browser_config_and_provenance(
    module_id: &str,
    browser_configured: bool,
    provenance: Option<ManifestProvenance>,
) -> ModuleManifest {
    provider_manifest(
        module_id,
        browser_configured,
        provenance,
        #[cfg(mail_source_reviewed)]
        Some(crate::mail_address::assigned_tool::definition()),
        #[cfg(not(mail_source_reviewed))]
        None,
    )
}

fn provider_manifest(
    module_id: &str,
    browser_configured: bool,
    provenance: Option<ManifestProvenance>,
    assigned_mail: Option<Tool>,
) -> ModuleManifest {
    // Built through the builder rather than a struct literal: the manifest is
    // `#[non_exhaustive]` upstream precisely so a field added there does not
    // break every module's construction site at once. `protocol_ver` and
    // `consumes` are left to their defaults -- the linked protocol version and
    // an empty list are exactly what this module would have written.
    // No trust tier and no bindings: the daemon reads neither on any
    // production path (subc-protocol 0.19, the manifest diet), so declaring
    // `first_party` and a sqlite/project binding was this module saying
    // things about itself that nothing consumed -- including a storage kind
    // it does not open. Absence is the honest form; an old daemon that still
    // decodes them treats absence as it treated the fabricated values.
    ModuleManifest::builder(module_id.to_string(), env!("CARGO_PKG_VERSION").to_string())
        // The plain name every CortexKit app and `ck` shows for this module.
        // The literal already meets the builder's bounds (trimmed, short, no
        // control characters), so a rejection here is a bug, not input.
        .display_name(Some(DISPLAY_NAME.to_string()))
        .expect("the hardcoded module display name is valid display text")
        // The project's own name, shown under the plain name in Settings.
        .module_name(Some("Cerebellum".to_string()))
        .expect("the hardcoded module name is valid display text")
        // The Lucide icon Settings shows beside the module's name.
        .icon("mouse-pointer-click")
        .expect("the hardcoded module icon is a valid icon name")
        // Sandboxed catalog abilities count as Cerebellum's own code.
        .hosts_third_party_code(false)
        .provider_declarations(Some(provider_declarations()))
        .operation_delivery(operation_delivery())
        // Connected Devices delivers signed permission records to the modules
        // that declare this role, and only the kinds that they name.
        .role_declarations(
            [(
                crate::fleet_permissions::operations::ROLE.to_owned(),
                serde_json::Map::from_iter([(
                    "kinds".to_owned(),
                    json!(crate::fleet_permissions::operations::KINDS),
                )]),
            )]
            .into(),
        )
        .registration_channel(true)
        .provenance(provenance)
        .self_signals(Some(self_signals()))
        .provides(vec![
            ProviderRole::ToolProvider {
                tools: std::iter::once(crate::flat_tools::ability_tool())
                    .chain(assigned_mail)
                    .chain(
                        browser_configured
                            .then(browser_control_tools)
                            .into_iter()
                            .flatten(),
                    )
                    .collect(),
                identity_scope: vec![IdentityScope::Session, IdentityScope::Project],
                concurrency: Concurrency::ModuleManaged,
                emits_push: false,
                sub_supervises: false,
            },
            management_surface(),
            ProviderRole::InternalService {
                service_id: cortexkit_role_agent_data::SERVICE_ID.into(),
                transport: subc_protocol::manifest::InternalTransport::Bulk,
                agent_facing: false,
                operations: cortexkit_role_agent_data::Op::ALL
                    .into_iter()
                    .map(|op| op.method().into())
                    .collect(),
            },
            ProviderRole::InternalService {
                service_id: crate::ability_catalog::SERVICE.into(),
                transport: subc_protocol::manifest::InternalTransport::Bulk,
                agent_facing: false,
                operations: crate::ability_catalog::OPERATIONS.map(str::to_owned).into(),
            },
        ])
        // No capability is denied to this module as a caller.
        //
        // This module makes exactly one call to the vault (claustrum, the
        // `credentials-provider/v1` provider): the cookie deposit after a
        // person grants the `browser.capture_login` consent card. The daemon's
        // `must_never_reach` names whole capabilities, so denying that one
        // would refuse the deposit route too; it cannot be narrowed to one op.
        //
        // The narrowing lives in the vault instead. This module reaches it as
        // `reserved:cerebellum`, and claustrum's grant for that principal
        // allows one operation, `deposit`, in one category, `browser-session`;
        // every other operation is refused there. This module holds no grant
        // that reads a credential, so it still cannot pull a secret.
        //
        // This module-level declaration lets route openers discover scoped
        // admission support independently of the tool and management roles.
        .capabilities(Some(CapabilityDeclarations {
            provides: vec![
                crate::permissions::CAPABILITY.to_string(),
                crate::grant_revokes::CAPABILITY.to_string(),
                crate::grant_revokes::EVERYWHERE_CAPABILITY.to_string(),
                crate::fleet_permissions::operations::TAP.to_string(),
                crate::fleet_permissions::operations::RECORD_HOLD.to_string(),
                crate::private_content::CAPABILITY.to_string(),
                cortexkit_role_agent_data::PROVIDES.to_string(),
                crate::ability_catalog::CAPABILITY.to_string(),
                crate::ability_catalog::REPLACES_CAPABILITY.to_string(),
                crate::management_dispatch::ability_access::GRANT_ITEMS_CAPABILITY.to_string(),
                SCOPE_ADMISSION_CAPABILITY.to_string(),
                subc_protocol::scope::BIND_NO_PROJECT_CAPABILITY.to_string(),
                subc_protocol::scope::FLOW_SCOPES_CAPABILITY.to_string(),
                subc_protocol::call_mode::CALL_MODES_CAPABILITY.to_string(),
                subc_protocol::peer::OPERATOR_APP_CAPABILITY.to_string(),
                subc_protocol::peer::PEER_BUILD_CAPABILITY.to_string(),
                LATE_RESULTS_CAPABILITY.to_string(),
                SESSION_TURN_ENDED_CAPABILITY.to_string(),
                SECRET_USE_FLEET_CAPABILITY.to_string(),
                SAVED_LOGIN_SIGN_IN_CAPABILITY.to_string(),
                cortexkit_role_tool_provider::PROVIDES.to_string(),
                cortexkit_role_tool_provider::TOOL_VIEWS_CAPABILITY.to_string(),
                #[cfg(mail_source_reviewed)]
                "mail-source/v1".to_owned(),
                #[cfg(any(unix, all(windows, windows_agent_browser_reviewed)))]
                "doctor/v1".to_owned(),
            ]
            .into_iter()
            .chain(crate::ability::manifest_capabilities())
            .collect(),
            requires: Vec::new(),
            must_never_reach: Vec::new(),
        }))
        .build()
}

#[cfg(test)]
pub(crate) fn assigned_provider_sample(browser_configured: bool) -> ModuleManifest {
    let sample = provider_manifest(
        "cerebellum",
        browser_configured,
        None,
        Some(crate::mail_address::assigned_tool::definition()),
    );
    // The catalog fixture exercises the tool provider separately. Keep its
    // management surface independent of whether the test build has the key.
    #[cfg(mail_source_reviewed)]
    let sample = {
        let mut sample = sample;
        if let Some(capabilities) = &mut sample.capabilities {
            capabilities.provides.retain(|tag| tag != "mail-source/v1");
        }
        for role in &mut sample.provides {
            if let ProviderRole::ManagementSurface { operations, .. } = role {
                operations.retain(|op| {
                    !matches!(
                        op.name.as_str(),
                        mail::ADDRESSES | mail::STATE | mail::WATCH | mail::GAP | mail::BATCH
                    )
                });
            }
        }
        sample
    };
    sample
}

/// Compose only the browser routes the wire dispatcher admits.
/// A common pin failure suppresses every minted route; an extraction failure
/// suppresses the routes that consume accessibility or DOM data (snapshot and
/// click), leaving navigation available.
pub fn build_with_browser_plane_pins(
    module_id: &str,
    pins: Option<&ManifestPinSet>,
    common_artifacts_eligible: bool,
    extraction_evidence_eligible: bool,
) -> ModuleManifest {
    let mut manifest = build_with_browser_config(module_id, true);
    let Some(pins) = pins else {
        append_browser_flat_tool(&mut manifest);
        return manifest;
    };
    if pins.validate().is_err() || !common_artifacts_eligible {
        append_browser_flat_tool(&mut manifest);
        return manifest;
    }
    let ProviderRole::ToolProvider { tools, .. } = &mut manifest.provides[0] else {
        return manifest;
    };
    for (name, description, schema) in crate::browser::tool_definitions()
        .into_iter()
        .filter(|(name, _, _)| crate::browser::has_wire_dispatch_route(name))
    {
        let requires_extraction = matches!(
            name,
            crate::browser::SNAPSHOT | crate::browser::CLICK | crate::browser::TYPE
        );
        if requires_extraction
            && (!pins.extraction_group_eligible() || !extraction_evidence_eligible)
        {
            continue;
        }
        tools.push(Tool {
            name: name.to_string(),
            description: Some(description.to_string()),
            execution_mode: if matches!(
                name,
                crate::browser::NAVIGATE
                    | crate::browser::CLICK
                    | crate::browser::TYPE
                    | crate::browser::CLICK_POINT
            ) {
                ExecutionMode::Unfenceable
            } else {
                ExecutionMode::Pure
            },
            schema,
        });
    }
    append_browser_flat_tool(&mut manifest);
    manifest
}

fn append_browser_flat_tool(manifest: &mut ModuleManifest) {
    let Some(ProviderRole::ToolProvider { tools, .. }) = manifest.provides.get_mut(0) else {
        return;
    };
    let admitted = tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect::<Vec<_>>();
    if let Some(tool) = crate::flat_tools::browser_tool(&admitted) {
        tools.push(tool);
    }
}

/// Serialize the standard manifest and its single top-level browser-plane
/// extension for HELLO/release tooling. The external `subc_protocol` manifest type used by
/// status-only builds predates extensions, so composition is explicit here.
pub fn serialize_with_browser_plane_pins(
    module_id: &str,
    pins: Option<&ManifestPinSet>,
    common_artifacts_eligible: bool,
    extraction_evidence_eligible: bool,
) -> Value {
    let manifest = build_with_browser_plane_pins(
        module_id,
        pins,
        common_artifacts_eligible,
        extraction_evidence_eligible,
    );
    let mut value = serde_json::to_value(manifest).expect("module manifest serializes");
    if let Some(pins) = pins {
        if common_artifacts_eligible && pins.validate().is_ok() {
            let mut pin_value = serde_json::to_value(pins).expect("pins serialize");
            if !pins
                .browser_type_evidence_eligibility_sha256
                .as_deref()
                .is_some_and(custody::valid_digest)
            {
                pin_value
                    .as_object_mut()
                    .expect("pins are an object")
                    .remove("browser_type_evidence_eligibility_sha256");
            }
            value
                .as_object_mut()
                .expect("manifest is an object")
                .insert("browser_plane_pins".into(), pin_value);
        }
    }
    value
}

/// The external manifest-bound inputs required to advertise one unfenceable
/// capability.
///
/// Each input is absent until bound at release time. Absence gates
/// advertisement (the capability stays unadvertised) but never blocks slice
/// implementation, and is reported distinctly from an implementation failure.
#[derive(Debug, Clone, Default)]
pub struct UnfenceableReleaseInputs {
    /// The browser evidence eligibility digests (manifest value, source lock,
    /// computed artifact).
    pub evidence: Option<EvidenceEligibilityInput>,
}

/// The outcome of evaluating one release gate.
///
/// A missing external input and an implementation failure are DIFFERENT facts
/// and never collapse into one outcome: the former means the gate could not be
/// evaluated because its external dependency is not bound; the latter means the
/// inputs were present but the implementation could not satisfy the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateOutcome {
    /// The gate passed.
    Pass,
    /// A required external manifest-bound input is absent or incompatible.
    MissingInput { gate: &'static str },
    /// An implementation check ran against present inputs and failed.
    ImplementationFailure { gate: &'static str },
}

/// The B2A release report: the outcome of every gate evaluated for a surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseReport {
    pub outcomes: Vec<GateOutcome>,
}

impl ReleaseReport {
    /// Whether every gate passed (the surface may be advertised).
    pub fn passed(&self) -> bool {
        self.outcomes.iter().all(|o| matches!(o, GateOutcome::Pass))
    }

    /// The gates suppressed by a missing external input.
    pub fn missing_inputs(&self) -> Vec<&'static str> {
        self.outcomes
            .iter()
            .filter_map(|o| match o {
                GateOutcome::MissingInput { gate } => Some(*gate),
                _ => None,
            })
            .collect()
    }

    /// The gates suppressed by an implementation failure.
    pub fn implementation_failures(&self) -> Vec<&'static str> {
        self.outcomes
            .iter()
            .filter_map(|o| match o {
                GateOutcome::ImplementationFailure { gate } => Some(*gate),
                _ => None,
            })
            .collect()
    }
}

/// Evaluate every B2A release gate applicable to an unfenceable capability.
///
/// The browser evidence eligibility digest is ONE gate among several; it alone
/// never authorizes advertisement. Each gate reports a missing external input
/// distinctly from an implementation failure.
pub fn evaluate_unfenceable_gates(inputs: &UnfenceableReleaseInputs) -> ReleaseReport {
    let mut outcomes = Vec::new();

    // Gate: browser evidence eligibility (manifest value, source lock, computed
    // artifact all agree).
    outcomes.push(match &inputs.evidence {
        None => GateOutcome::MissingInput {
            gate: "browser_evidence",
        },
        Some(evidence) => {
            if browser_type_registration_eligible(evidence) {
                GateOutcome::Pass
            } else {
                GateOutcome::ImplementationFailure {
                    gate: "browser_evidence",
                }
            }
        }
    });

    ReleaseReport { outcomes }
}

/// Build the manifest, adding the granular `browser.type` tool only when every
/// release check passes and the browser plane has a wire route that serves it.
pub fn build_with_unfenceable_evidence(inputs: &UnfenceableReleaseInputs) -> ModuleManifest {
    let mut manifest = build("cerebellum");
    if !evaluate_unfenceable_gates(inputs).passed() {
        return manifest;
    }
    if !crate::browser::has_wire_dispatch_route(BROWSER_TYPE_TOOL) {
        return manifest;
    }
    let ProviderRole::ToolProvider { tools, .. } = &mut manifest.provides[0] else {
        return manifest;
    };
    if !tools.iter().any(|tool| tool.name == BROWSER_TYPE_TOOL) {
        tools.push(browser_type_tool());
    }
    manifest
}

/// Construct the frame-bound browser typing tool definition.
pub fn browser_type_tool() -> Tool {
    Tool {
        name: BROWSER_TYPE_TOOL.to_string(),
        description: Some(
            "Focus an eligible text target, optionally replace its selection, and insert literal text after two snapshot verifications."
                .to_string(),
        ),
        execution_mode: ExecutionMode::Unfenceable,
        schema: json!({
            "type": "object",
            "properties": {
                "ref": {"type": "string"},
                "text": {"type": "string", "maxLength": 10000},
                "clear_first": {"type": "boolean", "default": false},
            },
            "required": ["ref", "text"],
            "additionalProperties": false,
        }),
    }
}

/// Return the manifest's immutable eligibility digest without exposing a
/// mutable approval or ambient registration switch.
pub fn browser_evidence_eligibility_sha256() -> &'static str {
    BROWSER_EVIDENCE_ELIGIBILITY_SHA256
}

// ---------------------------------------------------------------------------
// Browser-plane release pins: values that identify the exact contracts and
// policies used by the browser-facing execution plane.
// ---------------------------------------------------------------------------

/// The closed top-level browser-plane pin object. It is kept separate from
/// tool JSON schemas so release tooling and browser-facing protocol messages
/// serialize and reuse exactly the same pin bytes.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestPinSet {
    pub schema: String,
    pub spec_a_contract_sha256: String,
    pub spec_b2_contract_bundle_sha256: String,
    pub browser_custody_sha256: String,
    pub browser_address_policy_sha256: String,
    pub browser_connector_evidence_sha256: String,
    pub browser_connector_runner_revision: String,
    pub browser_connector_test_plan_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_extraction_corpus_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_extraction_evidence_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_extraction_runner_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_type_evidence_eligibility_sha256: Option<String>,
}

pub const MANIFEST_PINS_SCHEMA: &str = "ck-browser-plane-pins/v1";
pub type BrowserPlanePins = ManifestPinSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrozenTypeEvidenceStatus {
    Absent,
    Accepted,
    OmittedMalformed,
    OmittedMismatched,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestPinParseReport {
    pub frozen_type_evidence: FrozenTypeEvidenceStatus,
    pub messages: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedManifestPins {
    pub pins: ManifestPinSet,
    pub report: ManifestPinParseReport,
    pub canonical_bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestPinError {
    InvalidJson,
    NonCanonical,
    UnknownField(String),
    MissingField(&'static str),
    InvalidField(&'static str),
}

impl ManifestPinSet {
    pub fn parse(
        bytes: &[u8],
        expected_frozen_type_digest: &str,
    ) -> Result<ParsedManifestPins, ManifestPinError> {
        parse_manifest_pins(bytes, expected_frozen_type_digest)
    }

    pub fn validate(&self) -> Result<(), ManifestPinError> {
        self.validate_common()
    }

    /// Validate fields that gate every minted capability. Extraction pins are
    /// checked separately because snapshot consumers may be suppressed while
    /// navigate, screenshot, click-point, and wait-for remain live.
    pub fn validate_common(&self) -> Result<(), ManifestPinError> {
        if self.schema != MANIFEST_PINS_SCHEMA {
            return Err(ManifestPinError::InvalidField("schema"));
        }
        for (name, value) in [
            ("spec_a_contract_sha256", &self.spec_a_contract_sha256),
            (
                "spec_b2_contract_bundle_sha256",
                &self.spec_b2_contract_bundle_sha256,
            ),
            ("browser_custody_sha256", &self.browser_custody_sha256),
            (
                "browser_address_policy_sha256",
                &self.browser_address_policy_sha256,
            ),
            (
                "browser_connector_evidence_sha256",
                &self.browser_connector_evidence_sha256,
            ),
            (
                "browser_connector_test_plan_sha256",
                &self.browser_connector_test_plan_sha256,
            ),
        ] {
            if !custody::valid_digest(value) {
                return Err(ManifestPinError::InvalidField(name));
            }
        }
        if !(1..=256).contains(&self.browser_connector_runner_revision.len())
            || matches!(
                self.browser_connector_runner_revision
                    .to_ascii_lowercase()
                    .as_str(),
                "placeholder" | "tbd" | "unknown"
            )
        {
            return Err(ManifestPinError::InvalidField(
                "browser_connector_runner_revision",
            ));
        }
        // The legacy type-route digest is optional and non-blocking. Invalid or
        // mismatched candidates are omitted by `parse_manifest_pins`; they never
        // gate a newly minted browser capability.
        Ok(())
    }

    /// Whether the extraction pins are present and usable as a group.
    ///
    /// The three are eligible together or not at all. A partly supplied group is
    /// refused for the same reason an absent one is, which is deliberate: the
    /// pins describe one artifact set, and two of three would gate a capability
    /// on evidence that does not cover it.
    pub fn extraction_group_eligible(&self) -> bool {
        let extraction = [
            self.browser_extraction_corpus_sha256.as_ref(),
            self.browser_extraction_evidence_sha256.as_ref(),
            self.browser_extraction_runner_revision.as_ref(),
        ];
        if extraction.iter().any(Option::is_none) {
            return false;
        }
        let (Some(corpus), Some(evidence), Some(revision)) = (
            self.browser_extraction_corpus_sha256.as_ref(),
            self.browser_extraction_evidence_sha256.as_ref(),
            self.browser_extraction_runner_revision.as_ref(),
        ) else {
            return false;
        };
        custody::valid_digest(corpus)
            && custody::valid_digest(evidence)
            && (1..=256).contains(&revision.len())
            && !matches!(
                revision.to_ascii_lowercase().as_str(),
                "placeholder" | "tbd" | "unknown"
            )
    }

    pub fn canonical_bytes(&self) -> Vec<u8> {
        custody::canonical_json_bytes(&serde_json::to_value(self).expect("manifest pins serialize"))
    }
}

/// Parse a canonical pin object. The optional pin for the expected frozen
/// browser type is handled differently: if it is invalid or does not match the
/// expected digest, report and remove it instead of blocking a minted action.
///
/// The expected digest is required rather than optional. It was optional, and a
/// caller passing nothing got [`FrozenTypeEvidenceStatus::Accepted`] for any
/// well-formed digest -- a verified-looking answer produced without comparing
/// anything. A caller that does not know the value it expects is exactly the one
/// that must not be told the pin was accepted, and it can pass the digest it
/// believes correct to have that belief checked. Compare
/// [`browser_type::validate_evidence_eligibility`], which refuses outright when
/// a digest is missing.
pub fn parse_manifest_pins(
    bytes: &[u8],
    expected_frozen_type_digest: &str,
) -> Result<ParsedManifestPins, ManifestPinError> {
    let mut value: Value =
        serde_json::from_slice(bytes).map_err(|_| ManifestPinError::InvalidJson)?;
    if custody::canonical_json_bytes(&value) != bytes {
        return Err(ManifestPinError::NonCanonical);
    }
    let object = value.as_object_mut().ok_or(ManifestPinError::InvalidJson)?;
    let allowed = [
        "schema",
        "spec_a_contract_sha256",
        "spec_b2_contract_bundle_sha256",
        "browser_custody_sha256",
        "browser_address_policy_sha256",
        "browser_connector_evidence_sha256",
        "browser_connector_runner_revision",
        "browser_connector_test_plan_sha256",
        "browser_extraction_corpus_sha256",
        "browser_extraction_evidence_sha256",
        "browser_extraction_runner_revision",
        "browser_type_evidence_eligibility_sha256",
    ];
    if let Some(field) = object
        .keys()
        .find(|field| !allowed.contains(&field.as_str()))
    {
        return Err(ManifestPinError::UnknownField(field.clone()));
    }
    let candidate = object
        .get("browser_type_evidence_eligibility_sha256")
        .cloned();
    let (status, message) = match candidate {
        None => (FrozenTypeEvidenceStatus::Absent, None),
        Some(Value::String(value))
            if custody::valid_digest(&value) && expected_frozen_type_digest == value =>
        {
            (FrozenTypeEvidenceStatus::Accepted, None)
        }
        Some(Value::String(_)) => {
            object.remove("browser_type_evidence_eligibility_sha256");
            (
                FrozenTypeEvidenceStatus::OmittedMismatched,
                Some("optional frozen-type evidence digest omitted: mismatch"),
            )
        }
        Some(_) => {
            object.remove("browser_type_evidence_eligibility_sha256");
            (
                FrozenTypeEvidenceStatus::OmittedMalformed,
                Some("optional frozen-type evidence digest omitted: malformed"),
            )
        }
    };
    let normalized_bytes = custody::canonical_json_bytes(&value);
    let pins: ManifestPinSet = serde_json::from_value(value).map_err(|error| {
        let text = error.to_string();
        if text.contains("missing field") {
            ManifestPinError::MissingField("browser_plane_pins")
        } else {
            ManifestPinError::InvalidField("browser_plane_pins")
        }
    })?;
    pins.validate()?;
    Ok(ParsedManifestPins {
        pins,
        report: ManifestPinParseReport {
            frozen_type_evidence: status,
            messages: message.into_iter().collect(),
        },
        canonical_bytes: normalized_bytes,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityGateInputs {
    pub common_artifacts_eligible: bool,
    pub extraction_evidence_eligible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapabilityEligibility {
    pub capability: &'static str,
    pub eligible: bool,
    pub requires_extraction: bool,
}

pub fn capability_relative_eligibility(
    pins: &ManifestPinSet,
    capability: &str,
    gates: CapabilityGateInputs,
) -> CapabilityEligibility {
    let requires_extraction = matches!(capability, "browser.snapshot" | "browser.click");
    let known = matches!(
        capability,
        "browser.navigate"
            | "browser.snapshot"
            | "browser.click"
            | "browser.screenshot"
            | "browser.click_point"
            | "browser.wait_for"
    );
    let eligible = known
        && pins.validate().is_ok()
        && gates.common_artifacts_eligible
        && (!requires_extraction
            || (pins.extraction_group_eligible() && gates.extraction_evidence_eligible));
    CapabilityEligibility {
        capability: match capability {
            "browser.navigate" => "browser.navigate",
            "browser.snapshot" => "browser.snapshot",
            "browser.click" => "browser.click",
            "browser.screenshot" => "browser.screenshot",
            "browser.click_point" => "browser.click_point",
            "browser.wait_for" => "browser.wait_for",
            _ => "",
        },
        eligible,
        requires_extraction,
    }
}

pub fn capability_is_eligible(
    pins: &ManifestPinSet,
    capability: &str,
    gates: CapabilityGateInputs,
) -> bool {
    capability_relative_eligibility(pins, capability, gates).eligible
}

#[cfg(test)]
mod tests {
    #[test]
    fn both_roles_declare_the_same_concurrency() {
        let manifest = super::build("cerebellum");
        let tool_concurrency = match &manifest.provides[0] {
            super::ProviderRole::ToolProvider { concurrency, .. } => concurrency,
            _ => panic!("first role must be the tool provider"),
        };
        let management_concurrency = match &manifest.provides[1] {
            super::ProviderRole::ManagementSurface { concurrency, .. } => concurrency,
            _ => panic!("second role must be the management surface"),
        };
        assert_eq!(tool_concurrency, management_concurrency);
    }

    /// HELLO carries the module's plain name exactly as the apps show it.
    ///
    /// Asserted against the builder rather than the wire bytes so the pin
    /// stays readable when unrelated manifest fields move.
    #[test]
    fn the_manifest_carries_the_fleet_display_name() {
        let manifest = super::build("cerebellum");
        assert_eq!(
            manifest.display_name.as_deref(),
            Some("Browser and Computer Use")
        );
        assert_eq!(manifest.module_name.as_deref(), Some("Cerebellum"));
        assert_eq!(manifest.icon.as_deref(), Some("mouse-pointer-click"));
    }

    /// A dirty tree names no commit.
    ///
    /// The rule this fences is that a sha is a claim about WHICH BYTES are
    /// running. A dirty build produces bytes no commit contains, so reporting
    /// the checked-out sha would attest a commit that does not describe them --
    /// and a consumer cannot tell a precise answer from a confidently wrong one,
    /// which makes it worse than absence rather than merely imprecise.
    #[test]
    fn a_commit_is_attested_only_when_the_build_tree_was_clean() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            super::attestable_commit(sha, "clean"),
            Some(sha.to_string()),
            "a clean build knows which commit produced it"
        );
        assert_eq!(
            super::attestable_commit(sha, "dirty"),
            None,
            "a dirty build must not name a commit that does not contain its bytes"
        );
        // The build script's answer when there is no git directory. It is not a
        // commit, and passing it through would put the literal string "unknown"
        // in a field a reader parses as a sha.
        assert_eq!(super::attestable_commit("unknown", "clean"), None);
    }

    /// The absence reason names the repair: a dirty tree with a real revision
    /// is a build that DECLINED (rebuild from a clean tree); a sentinel or an
    /// empty revision is one that never had a commit (build.rs could not run
    /// git). A wrong implementation that always says NeverDerived sends the
    /// dirty-tree case to the wrong place.
    #[test]
    fn the_absence_reason_distinguishes_declined_from_never_derived() {
        use subc_protocol::manifest::BuildGitShaAbsenceReason as R;
        let sha = "0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            super::build_git_sha_absence_reason(sha, "dirty"),
            R::DeclinedDirty
        );
        assert_eq!(
            super::build_git_sha_absence_reason("unknown", "clean"),
            R::NeverDerived
        );
        assert_eq!(
            super::build_git_sha_absence_reason("unknown", "dirty"),
            R::NeverDerived
        );
        assert_eq!(
            super::build_git_sha_absence_reason("", "dirty"),
            R::NeverDerived
        );
        assert_eq!(super::attestable_commit("", "clean"), None);

        // Every builder sentinel in the fleet contract, in casings a script
        // might emit. Only "unknown" is reachable from our own build.rs today;
        // the others are refused so that changing that stand-in cannot quietly
        // start publishing one as a fact.
        for sentinel in ["unavailable", "none", "UNKNOWN", "Unavailable", "NONE"] {
            assert_eq!(
                super::attestable_commit(sentinel, "clean"),
                None,
                "{sentinel} is a stand-in for a missing commit, not a commit"
            );
        }
    }

    /// The idle sweep declares that it MUTATES.
    ///
    /// It expires idle browser sessions, which tears a browser down and writes
    /// its profile to disk -- a caller's live session ending without a caller
    /// asking. Declaring it Observe would be defensible on frequency, since it
    /// usually finds nothing, and wrong on authority: the declaration states
    /// what the signal MAY do, and an analyst reading it is asking what can
    /// happen without a request behind it.
    ///
    /// Asserted by name rather than over the list, so a second mutating signal
    /// added later cannot satisfy this by standing in for the sweep.
    #[test]
    fn the_browser_idle_sweep_declares_itself_mutating() {
        let signals = super::self_signals();
        let sweep = signals
            .iter()
            .find(|signal| signal.name == "browser_session_idle_sweep")
            .expect("the idle sweep is declared");
        assert_eq!(sweep.effect, SelfSignalEffect::Mutate);
        assert!(
            sweep
                .note
                .as_deref()
                .is_some_and(|note| note.contains("teardown")),
            "the note must say the expiry runs a graceful teardown: {:?}",
            sweep.note
        );

        // The heartbeat is the contrast. Both are periodic and unrequested; only
        // one can end something, and a reader must be able to tell them apart.
        let heartbeat = signals
            .iter()
            .find(|signal| signal.name == "dispatch_heartbeat_restamp")
            .expect("the heartbeat is declared");
        assert_eq!(heartbeat.effect, SelfSignalEffect::Observe);
        assert!(
            heartbeat.domain.is_none(),
            "the heartbeat touches no external surface, so it must name no domain"
        );
    }

    /// The linked crate's version is a compile-time constant of the code in this
    /// binary, so it is knowable honestly here and the block is never absent.
    /// Absence would read as `unverifiable` -- a module that made no claim --
    /// which is untrue of a module that can state this much.
    #[test]
    fn provenance_states_the_wire_crate_version_it_was_built_against() {
        let provenance = super::build_provenance().expect("provenance block is always present");
        assert_eq!(
            provenance.wire_crate_version.as_deref(),
            Some(subc_protocol::SUBC_PROTOCOL_CRATE_VERSION),
            "the reported wire crate version must be the linked crate's own constant"
        );
        assert!(
            provenance.build_lock_digest.is_none(),
            "a lock digest read here would describe the tree beside the binary, not the binary"
        );
    }

    use super::*;

    #[test]
    fn doctor_capability_matches_the_offline_entry_gate() {
        let capabilities = build("cerebellum").capabilities.unwrap();
        assert_eq!(
            capabilities
                .provides
                .iter()
                .filter(|name| *name == "doctor/v1")
                .count(),
            usize::from(cfg!(any(
                unix,
                all(windows, windows_agent_browser_reviewed)
            )))
        );
    }

    #[test]
    fn browser_controls_follow_configuration_presence() {
        let absent = build("cerebellum");
        let ProviderRole::ToolProvider { tools, .. } = &absent.provides[0] else {
            panic!("expected a ToolProvider role");
        };
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            std::iter::once("ability_use")
                .chain(cfg!(mail_source_reviewed).then_some("mail_apple"))
                .collect::<Vec<_>>()
        );

        let configured = build_with_browser_config("cerebellum", true);
        let ProviderRole::ToolProvider { tools, .. } = &configured.provides[0] else {
            panic!("expected a ToolProvider role");
        };
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            std::iter::once("ability_use")
                .chain(cfg!(mail_source_reviewed).then_some("mail_apple"))
                .chain(["browser.launch", "browser.status", "browser.close"])
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn hello_manifest_always_declares_ability_catalog_consumer() {
        for configured in [false, true] {
            let manifest =
                serde_json::to_value(build_with_browser_config("cerebellum", configured)).unwrap();
            let capabilities = manifest["capabilities"]["provides"].as_array().unwrap();
            for capability in [
                "ck-catalog-consumer-ability/v1",
                "ck-catalog-consumer-check-replaces/v1",
            ] {
                assert_eq!(
                    capabilities.iter().filter(|tag| *tag == capability).count(),
                    1
                );
            }
            let roles = manifest["provides"].as_array().unwrap();
            let catalog: Vec<_> = roles
                .iter()
                .filter(|role| role["service_id"] == "catalog-consumer")
                .collect();
            assert_eq!(
                catalog,
                [&serde_json::json!({
                    "role": "internal_service",
                    "service_id": "catalog-consumer",
                    "transport": "bulk",
                    "agent_facing": false,
                    "operations": ["catalog_consumer.check", "catalog_consumer.prefetch"],
                })]
            );
        }
    }

    #[test]
    fn hello_manifest_mail_source_is_a_build_fact() {
        let keyed = cfg!(mail_source_reviewed);
        if option_env!("CEREBELLUM_MAIL_SOURCE_REVIEW_REVISION") == Some("mail-source-ci") {
            assert_eq!(keyed, cfg!(target_os = "macos"));
        }
        for configured in [false, true] {
            let manifest = build_with_browser_config("cerebellum", configured);
            // Without this a paired phone gets the first answer and no later one.
            assert_eq!(
                manifest.is_watch_operation("mail.source_state_watch"),
                keyed
            );
            let capabilities = manifest.capabilities.unwrap();
            assert_eq!(
                capabilities
                    .provides
                    .iter()
                    .filter(|name| *name == "mail-source/v1")
                    .count(),
                usize::from(keyed)
            );
            let operations = manifest
                .provides
                .iter()
                .find_map(|role| match role {
                    ProviderRole::ManagementSurface { operations, .. } => Some(operations),
                    _ => None,
                })
                .unwrap();
            for (method, kind) in [
                ("mail.source_addresses", ManagementOperationKind::Query),
                ("mail.source_state", ManagementOperationKind::Query),
                ("mail.source_state_watch", ManagementOperationKind::Query),
                ("mail.gap_seen", ManagementOperationKind::Mutate),
                ("mail.next_batch", ManagementOperationKind::Mutate),
            ] {
                assert_eq!(
                    operations
                        .iter()
                        .find(|op| op.name == method)
                        .map(|op| &op.kind),
                    keyed.then_some(&kind)
                );
            }
        }
    }

    #[test]
    fn hello_manifest_declares_callosum_ability_settings() {
        let manifest = build("cerebellum");
        assert_eq!(manifest.hosts_third_party_code, Some(false));
        // With scope-federated/v1 the daemon would add a `scope` field to
        // paired route.bind messages. The reader rejects that field, and the
        // paired_recordings tests replay the messages without it.
        let provides = &manifest.capabilities.as_ref().unwrap().provides;
        assert!(provides.iter().any(|name| name == "peer-build/v1"));
        assert!(!provides.iter().any(|name| name == "scope-federated/v1"));
        let wire = serde_json::to_value(manifest).unwrap();
        let mut declarations = wire["provider_declarations"].clone();
        // Connected Devices shows at most 60 and 120 characters, and a person
        // reads them, so no operation may come without both.
        for operation in declarations["callosum"]["phone_operations"]
            .as_array_mut()
            .unwrap()
        {
            for (field, limit) in [("title", 60), ("description", 120)] {
                let text = operation.as_object_mut().unwrap().remove(field).unwrap();
                let length = text.as_str().unwrap().chars().count();
                assert!((1..=limit).contains(&length), "{field}: {text}");
            }
        }
        #[cfg_attr(not(mail_source_reviewed), allow(unused_mut))]
        let mut expected = json!({
            "callosum": {
                "version": 1,
                "phone_operations": [
                    {"surface": "management", "name": "ability_access.list", "audience": ["phone", "simulator", "app"]},
                    {"surface": "management", "name": "ability_access.choices", "audience": ["phone", "app"]},
                    {"surface": "management", "name": "ability_access.grant", "audience": ["phone", "app"]},
                    {"surface": "management", "name": "ability_access.revoke", "audience": ["phone", "app"]}
                ]
            },
            "claustrum": {
                "v": 1,
                "grants": [{"category": "browser-session", "operation": "deposit"}]
            }
        });
        #[cfg(mail_source_reviewed)]
        for name in [
            "mail.source_addresses",
            "mail.source_state",
            "mail.source_state_watch",
            "mail.gap_seen",
        ] {
            expected["callosum"]["phone_operations"]
                .as_array_mut()
                .unwrap()
                .push(json!({"surface": "management", "name": name, "audience": ["phone"]}));
        }
        assert_eq!(
            canonical_json_bytes(&declarations),
            canonical_json_bytes(&expected)
        );
        assert!(declarations["callosum"]["phone_operations"]
            .as_array()
            .unwrap()
            .iter()
            .all(|operation| operation["name"] != "ability_access.get"));
        // A simulator may at most read access; it is never offered a change.
        for operation in declarations["callosum"]["phone_operations"]
            .as_array()
            .unwrap()
        {
            let audience = operation["audience"].as_array().unwrap();
            let simulator = audience.iter().any(|entry| entry == "simulator");
            assert_eq!(
                simulator,
                operation["name"] == "ability_access.list",
                "{operation}"
            );
        }
    }

    #[test]
    fn hello_manifest_callosum_operations_are_on_the_management_surface() {
        use crate::fleet_permissions::operations::RECOVERY_INVENTORY;

        let manifest = build("cerebellum");
        let Some(ProviderRole::ManagementSurface { operations, .. }) = manifest
            .provides
            .iter()
            .find(|role| matches!(role, ProviderRole::ManagementSurface { .. }))
        else {
            panic!("expected a ManagementSurface role");
        };
        let inventory = operations
            .iter()
            .find(|operation| operation.name == RECOVERY_INVENTORY)
            .expect("management declares recovery inventory");
        assert_eq!(inventory.kind, ManagementOperationKind::Query);
        let declarations = manifest.provider_declarations.as_ref().unwrap();
        let phone_operations = declarations["callosum"]["phone_operations"]
            .as_array()
            .unwrap();
        for operation in phone_operations {
            let name = operation["name"].as_str().unwrap();
            assert_ne!(name, crate::management::DETECT_BROWSER);
            assert_ne!(name, RECOVERY_INVENTORY);
            assert!(
                operations.iter().any(|operation| operation.name == name),
                "Callosum declares {name}, which is not on the management surface"
            );
        }
    }

    /// The management surface advertises only what the dispatcher will serve.
    ///
    /// Both read one constant, so the two cannot drift: an operation added to
    /// this list without a route to serve it would have to be added to the
    /// routing as well, because there is only one name to add.
    ///
    /// The reverse case is what makes it worth asserting. A capability that is
    /// advertised and cannot be served fails at the moment a caller believes it
    /// can be, which is later and further from the change that caused it.
    #[test]
    fn every_advertised_operation_is_one_the_dispatcher_serves() {
        let manifest = build("cerebellum");
        let Some(ProviderRole::ManagementSurface { operations, .. }) = manifest
            .provides
            .iter()
            .find(|role| matches!(role, ProviderRole::ManagementSurface { .. }))
        else {
            panic!("expected a ManagementSurface role");
        };

        let advertised: Vec<&str> = operations
            .iter()
            .map(|operation| operation.name.as_str())
            .collect();
        let [detect] = operations
            .iter()
            .filter(|operation| operation.name == "browser.detect")
            .collect::<Vec<_>>()[..]
        else {
            panic!("expected one browser.detect")
        };
        assert_eq!(detect.kind, ManagementOperationKind::Query);
        let mut expected = vec![
            cortexkit_role_tool_display::DISPLAY_READ,
            "ability_access.choices",
            "ability_access.grant",
            "ability_access.revoke",
            "ability_access.get",
            "ability_access.list",
            "ability_access.guides",
            "ability_access.automations",
            crate::management::WOULD_ASK,
            crate::management::OPEN_TARGET,
            crate::management::OPEN_GRANT,
            crate::management::IMPORT_LOGIN,
            crate::management::PRESENT,
            crate::management::RESUME,
            crate::management::REBIND_PROFILE_ROOT,
            crate::management::CAPTURE_LOGIN,
            crate::management::CLEAR_LAUNCH_RECOVERY,
            "browser.detect",
            crate::management::RESTORE_HERE,
            crate::management::REVOKE_ACCESS,
            crate::permissions::LIST,
            crate::permissions::REVOKE,
            crate::permissions::RECORD,
            crate::fleet_permissions::operations::DELIVER,
            crate::fleet_permissions::operations::HELD,
            crate::fleet_permissions::operations::RECOVERY_INVENTORY,
            crate::fleet_permissions::operations::CAUGHT_UP,
            crate::private_content::QUERY,
            crate::management::SESSION_TURN_ENDED,
        ];
        if cfg!(mail_source_reviewed) {
            expected.extend([
                "mail.source_addresses",
                "mail.source_state",
                "mail.source_state_watch",
                "mail.gap_seen",
                "mail.next_batch",
            ]);
        }
        assert_eq!(advertised, expected);
        // The assigned Mail operations have a dispatcher of their own, which
        // sees each request before the ordinary one does.
        let served = |name: &str| {
            crate::dispatchable_management_operation(name)
                || crate::management_dispatch::mail_source::is_operation(name)
        };
        let dispatchable = crate::management::OPERATIONS
            .into_iter()
            .filter(|name| served(name))
            .collect::<Vec<_>>();
        assert_eq!(advertised, dispatchable);
        assert!(advertised.iter().all(|name| served(name)));
    }

    #[test]
    fn bind_no_project_is_declared_beside_scope_admission() {
        for browser_configured in [false, true] {
            let manifest = build_with_browser_config("cerebellum", browser_configured);
            let provides = &manifest.capabilities.as_ref().unwrap().provides;
            let scope = provides
                .iter()
                .position(|name| name == SCOPE_ADMISSION_CAPABILITY)
                .unwrap();
            assert_eq!(
                provides[scope + 1],
                subc_protocol::scope::BIND_NO_PROJECT_CAPABILITY
            );
        }
    }

    /// The vault looks for this exact word before it starts asking the person
    /// itself, with or without a configured browser.
    #[test]
    fn hello_manifest_declares_that_it_reads_the_vaults_own_questions() {
        for browser_configured in [false, true] {
            let manifest = build_with_browser_config("cerebellum", browser_configured);
            let provides = &manifest.capabilities.as_ref().unwrap().provides;
            assert_eq!(
                provides
                    .iter()
                    .filter(|name| *name == "secret-use-fleet/v1")
                    .count(),
                1
            );
        }
    }

    #[test]
    fn session_turn_ended_is_declared_beside_late_results_and_changes_nothing_durable() {
        let manifest = build("cerebellum");
        let provides = manifest.capabilities.as_ref().unwrap().provides.clone();
        let late = provides
            .iter()
            .position(|name| name == LATE_RESULTS_CAPABILITY)
            .unwrap();
        assert_eq!(provides[late + 1], SESSION_TURN_ENDED_CAPABILITY);
        let Some(ProviderRole::ManagementSurface { operations, .. }) = manifest
            .provides
            .iter()
            .find(|role| matches!(role, ProviderRole::ManagementSurface { .. }))
        else {
            panic!("expected a ManagementSurface role");
        };
        let operation = operations
            .iter()
            .find(|operation| operation.name == crate::management::SESSION_TURN_ENDED)
            .unwrap();
        // It hides a cosmetic badge and stores nothing.
        assert_eq!(operation.kind, ManagementOperationKind::Query);
    }

    #[test]
    fn importing_a_login_is_advertised_as_a_mutation() {
        let manifest = build("cerebellum");
        let Some(ProviderRole::ManagementSurface { operations, .. }) = manifest
            .provides
            .iter()
            .find(|role| matches!(role, ProviderRole::ManagementSurface { .. }))
        else {
            panic!("expected a ManagementSurface role");
        };
        let import = operations
            .iter()
            .find(|operation| operation.name == crate::management::IMPORT_LOGIN)
            .expect("browser.import_login is advertised");
        assert_eq!(import.kind, ManagementOperationKind::Mutate);
    }

    /// Opening a target is advertised as a query.
    ///
    /// It reports what authority exists and, when none does, arranges for the
    /// user to be asked. Nothing about the machine it names is changed, and the
    /// distinction is not cosmetic: whether a call is a query decides whether
    /// its response body is written to durable storage as it is forwarded.
    #[test]
    fn opening_a_target_is_a_query() {
        let manifest = build("cerebellum");
        let Some(ProviderRole::ManagementSurface { operations, .. }) = manifest
            .provides
            .iter()
            .find(|role| matches!(role, ProviderRole::ManagementSurface { .. }))
        else {
            panic!("expected a ManagementSurface role");
        };
        assert_eq!(operations[0].kind, ManagementOperationKind::Query);
    }

    #[test]
    fn browser_status_is_pure() {
        let manifest = build_with_browser_config("cerebellum", true);
        let ProviderRole::ToolProvider { tools, .. } = &manifest.provides[0] else {
            panic!("expected a ToolProvider role");
        };
        let status = tools
            .iter()
            .find(|tool| tool.name == BROWSER_STATUS)
            .unwrap();
        assert_eq!(status.execution_mode, ExecutionMode::Pure);
    }

    #[test]
    fn browser_status_schema_is_closed() {
        let manifest = build_with_browser_config("cerebellum", true);
        let ProviderRole::ToolProvider { tools, .. } = &manifest.provides[0] else {
            panic!("expected a ToolProvider role");
        };
        let schema = &tools
            .iter()
            .find(|tool| tool.name == BROWSER_STATUS)
            .unwrap()
            .schema;
        assert_eq!(schema.get("type").and_then(|v| v.as_str()), Some("object"));
        assert_eq!(
            schema.get("additionalProperties").and_then(|v| v.as_bool()),
            Some(false)
        );
    }

    #[test]
    fn manifest_protocol_version_is_v2() {
        let manifest = build("cerebellum");
        assert_eq!(manifest.protocol_ver, 2);
    }

    /// The diet's honest form: this module claims no trust tier and no
    /// bindings, because the daemon reads neither. A test asserting
    /// `first_party` here would be asserting a fabrication.
    #[test]
    fn manifest_declares_no_trust_tier_and_no_bindings() {
        let manifest = build("cerebellum");
        assert_eq!(manifest.trust_tier, None);
        assert!(manifest.bindings.is_none());
    }

    #[test]
    fn manifest_tool_schema_has_no_evidence_approval_member() {
        let manifest = build_with_browser_config("cerebellum", true);
        let ProviderRole::ToolProvider { tools, .. } = &manifest.provides[0] else {
            panic!("expected a ToolProvider role");
        };
        assert!(tools.iter().all(|tool| tool
            .schema
            .get("browser_evidence_eligibility_sha256")
            .is_none()));
    }

    fn valid_evidence() -> EvidenceEligibilityInput {
        let digest = crate::browser_type::computed_eligibility_artifact_digest();
        EvidenceEligibilityInput {
            manifest_digest: Some(digest.clone()),
            source_lock_digest: Some(digest.clone()),
            computed_artifact_digest: Some(digest),
            ..EvidenceEligibilityInput::default()
        }
    }

    fn valid_inputs() -> UnfenceableReleaseInputs {
        UnfenceableReleaseInputs {
            evidence: Some(valid_evidence()),
        }
    }

    fn valid_browser_pins(with_extraction: bool) -> ManifestPinSet {
        let digest = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();
        ManifestPinSet {
            schema: MANIFEST_PINS_SCHEMA.to_string(),
            spec_a_contract_sha256: digest.clone(),
            spec_b2_contract_bundle_sha256: digest.clone(),
            browser_custody_sha256: digest.clone(),
            browser_address_policy_sha256: digest.clone(),
            browser_connector_evidence_sha256: digest.clone(),
            browser_connector_runner_revision: "runner-v1".to_string(),
            browser_connector_test_plan_sha256: digest.clone(),
            browser_extraction_corpus_sha256: with_extraction.then(|| digest.clone()),
            browser_extraction_evidence_sha256: with_extraction.then(|| digest.clone()),
            browser_extraction_runner_revision: with_extraction.then(|| "extract-v1".to_string()),
            browser_type_evidence_eligibility_sha256: Some("not-a-digest".to_string()),
        }
    }

    /// Without the tools that need no browser.
    fn browser_tool_count(tools: &[Tool]) -> usize {
        tools
            .iter()
            .filter(|tool| !["ability_use", "mail_apple"].contains(&tool.name.as_str()))
            .count()
    }

    #[test]
    fn browser_plane_routes_require_extraction_for_type() {
        let common_only = build_with_browser_plane_pins(
            "cerebellum",
            Some(&valid_browser_pins(false)),
            true,
            false,
        );
        let ProviderRole::ToolProvider { tools, .. } = &common_only.provides[0] else {
            panic!("expected tool provider");
        };
        // Structured page readers need evidence that the connector passes its
        // extraction corpus tests. Screenshot and viewport scroll do not use
        // that structured-data projection: they capture pixels or move the
        // viewport without classifying or activating a form control.
        assert_eq!(
            browser_tool_count(tools),
            8,
            "three controls, navigate, the extraction-free capture, the coordinate \
             click whose mapping is verified against a live browser, viewport scroll, and browser_use"
        );
        assert!(!tools.iter().any(|tool| tool.name == BROWSER_TYPE_TOOL));

        let all = build_with_browser_plane_pins(
            "cerebellum",
            Some(&valid_browser_pins(true)),
            true,
            true,
        );
        let ProviderRole::ToolProvider { tools, .. } = &all.provides[0] else {
            panic!("expected tool provider");
        };
        assert_eq!(
            browser_tool_count(tools),
            11,
            "three controls, navigate, screenshot, snapshot, click, type, the coordinate \
             click, and browser_use"
        );
        assert!(tools.iter().any(|tool| tool.name == BROWSER_TYPE_TOOL));
        let serialized = serialize_with_browser_plane_pins(
            "cerebellum",
            Some(&valid_browser_pins(true)),
            true,
            true,
        );
        assert!(serialized.get("browser_plane_pins").is_some());
        assert!(serialized["provides"]
            .to_string()
            .find("browser_evidence_eligibility_sha256")
            .is_none());
    }

    fn has_browser_type(manifest: &ModuleManifest) -> bool {
        let ProviderRole::ToolProvider { tools, .. } = &manifest.provides[0] else {
            panic!("expected a ToolProvider role");
        };
        tools.iter().any(|tool| tool.name == BROWSER_TYPE_TOOL)
    }

    #[test]
    fn unfenceable_advertisement_requires_connector_evidence() {
        // The release checks pass on their own, and the builder then advertises typing.
        assert!(evaluate_unfenceable_gates(&valid_inputs()).passed());
        assert!(has_browser_type(&build_with_unfenceable_evidence(
            &valid_inputs()
        )));
        let mut no_evidence = valid_inputs();
        no_evidence.evidence = None;
        assert!(!evaluate_unfenceable_gates(&no_evidence).passed());
        assert!(!has_browser_type(&build_with_unfenceable_evidence(
            &no_evidence
        )));
    }

    #[test]
    fn release_report_distinguishes_missing_input_from_implementation_failure() {
        let missing = UnfenceableReleaseInputs::default();
        let missing_report = evaluate_unfenceable_gates(&missing);
        assert_eq!(missing_report.missing_inputs(), vec!["browser_evidence"]);
        assert!(missing_report.implementation_failures().is_empty());
        assert!(!missing_report.passed());

        let mut failed = valid_inputs();
        failed.evidence.as_mut().unwrap().manifest_digest = Some("wrong".into());
        let failed_report = evaluate_unfenceable_gates(&failed);
        assert_eq!(
            failed_report.implementation_failures(),
            vec!["browser_evidence"]
        );
        assert!(failed_report.missing_inputs().is_empty());
        assert!(!failed_report.passed());

        // The two outcomes are distinct variants for the same gate.
        assert_ne!(
            missing_report.outcomes[0], failed_report.outcomes[0],
            "missing input and implementation failure must be distinct outcomes"
        );
    }
}
