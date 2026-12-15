//! Cerebellum's user-only managed settings. Reviews use immutable snapshots;
//! only the delivery path can touch runtime state or probe the browser binary.

use std::path::Path;
use std::sync::LazyLock;

use cerebellum_core::config::{self, AppUse, ConfigReason, HealthConfig};
use serde_json::{json, Value};
use subc_client_rs::config::{
    ApplyKind, ConfigDeclareRequest, ConfigReviewRefusal, ConfigReviewReply, ConfigReviewRequest,
    ConfigStatus, ConfigView, FieldChange, Layer, LayerValue, RecordedValue, Schema,
    ValidationContext,
};

use crate::browser_config::{
    self, BrowserConfigReason, MAX_ACTION_DEADLINE_MS, MAX_LAUNCH_DEADLINE_MS,
    MAX_TERMINATION_DEADLINE_MS,
};
use crate::website_access::WebsiteAccessMode;
use crate::BrowserSurface;

mod session;
pub(crate) use session::{ApplyReport, Session};

const PATH: &str = "/browser/executable_path";
const IDENTITY: &str = "/browser/expected_identity";
const APP_USE: &str = "/computer_use/app_use";
const BROWSER_WEBSITE_APPROVAL: &str = "/browser/website_approval";
const USER_BROWSER_WEBSITE_APPROVAL: &str = "/user_browser/website_approval";
const APP_APPROVAL: &str = "/computer_use/app_approval";
const TAKEOVER_APPROVAL: &str = "/computer_use/takeover_approval";
const DEVICE_CHECK: &str = "/approvals/device_check";
const WEBSITE_ACCESS: &str = "/approvals/website_access";
// After a day, a stale queue or idle browser should already have expired.
const MAX_STALE_OR_IDLE_MS: u64 = 24 * 60 * 60 * 1_000;

static SCHEMA: LazyLock<(Value, Schema)> = LazyLock::new(|| {
    let declaration = schema_declaration();
    let schema = Schema::new(declaration.clone()).expect("Cerebellum's settings schema is valid");
    (declaration, schema)
});

fn schema_declaration() -> Value {
    // Every title is the label a person reads in the apps' Settings page; the
    // description is the one-line help under it.
    fn field(
        kind: &str,
        title: &str,
        description: &str,
        default: Value,
        apply: ApplyKind,
    ) -> Value {
        json!({"type": kind, "title": title, "description": description, "default": default,
            "x-ck-apply": apply, "x-ck-layers": ["user"]})
    }
    fn integer(title: &str, description: &str, default: u64, minimum: u64, maximum: u64) -> Value {
        let mut value = field(
            "integer",
            title,
            description,
            json!(default),
            ApplyKind::ModuleRestart,
        );
        value["minimum"] = json!(minimum);
        value["maximum"] = json!(maximum);
        value
    }
    fn group(title: &str, properties: Value) -> Value {
        json!({"type": "object", "title": title, "unevaluatedProperties": false, "properties": properties})
    }
    // The desktop Settings switch (Simple · Advanced · Expert) reads this tag.
    // A setting inherits the nearest tagged group above it, so only groups
    // and settings more technical than their group carry it.
    fn level(mut value: Value, level: &str) -> Value {
        value["x-ck-level"] = json!(level);
        value
    }
    fn safety_presets<T: serde::Serialize>(presets: [(T, &str); 4]) -> Value {
        let [open, balanced, careful, locked] =
            presets.map(|(value, line)| json!({"value": value, "line": line}));
        json!({"open": open, "balanced": balanced, "careful": careful, "locked": locked})
    }
    fn bounded_approval(
        title: &str,
        description: &str,
        order: Value,
        default: Value,
        safety: Value,
    ) -> Value {
        let boolean = default.is_boolean();
        let kind = if boolean { "boolean" } else { "string" };
        let mut value = level(
            field(kind, title, description, default, ApplyKind::Live),
            "simple",
        );
        value["x-ck-bound"] = json!("raise_only");
        value["x-ck-ordering"] = order.clone();
        value["x-ck-safety"] = safety;
        if !boolean {
            value["enum"] = order;
        }
        value
    }
    // Limits a setting to the systems where it does anything; apps hide it elsewhere.
    fn platforms(mut value: Value, platforms: &[&str]) -> Value {
        value["x-ck-platforms"] = json!(platforms);
        value
    }
    use ApplyKind::{Live, ModuleRestart};
    let mut app_use = field(
        "string",
        "How the agent uses apps",
        "Whether the agent works in apps in the background or brings them to the front.",
        json!("background"),
        Live,
    );
    app_use["enum"] = json!(AppUse::ALLOWED);
    let each_app = ("each_app", "Each new app asks you");
    let computer_use = json!({
        // The agent cursor overlay is drawn only on macOS.
        "agent_cursor": platforms(field("boolean", "Show the agent's cursor", "Show the agent's cursor and preview while it works in an app.", json!(true), ModuleRestart), &["macos"]),
        "app_use": app_use,
        "app_approval": bounded_approval(
            "App approval",
            "Choose whether each app asks or signed apps are allowed without asking.",
            json!(["signed_apps", "each_app"]),
            json!("each_app"),
            safety_presets([("signed_apps", "Signed apps don't ask"), each_app, each_app, each_app]),
        ),
    });
    #[cfg(takeover_timed_approval_reviewed)]
    let computer_use = {
        let mut properties = computer_use;
        let timed = (
            "timed",
            "One approval lets an agent use your mouse in an app for 30 minutes",
        );
        properties["takeover_approval"] = bounded_approval(
            "Takeover approval",
            "Choose whether using your mouse in an app asks for every action or every 30 minutes.",
            json!(["timed", "each_action"]),
            json!("each_action"),
            safety_presets([
                timed,
                timed,
                timed,
                ("each_action", "Each use of your mouse asks you"),
            ]),
        );
        properties
    };
    #[cfg(not(all(windows, windows_agent_browser_reviewed)))]
    let (executable_path, expected_identity) = (
        field(
            "string",
            "Browser program",
            "The browser program the agent uses. Leave it empty to turn the agent browser off.",
            json!(""),
            ModuleRestart,
        ),
        field(
            "string",
            "Expected browser identity",
            "The signature the browser program must carry. Leave it empty when no program is set.",
            json!(""),
            ModuleRestart,
        ),
    );
    #[cfg(all(windows, windows_agent_browser_reviewed))]
    let (executable_path, expected_identity) = {
        let publisher = browser_config::CHROME_PUBLISHER;
        let mut identity = field(
            "string",
            "Browser publisher",
            "The publisher that must sign the browser program before the agent starts it.",
            json!(publisher),
            ModuleRestart,
        );
        identity["enum"] = json!([publisher]);
        (
            field("string", "Browser program", "Full path to the browser program the agent uses. Omit it to search the standard install locations.", json!(""), ModuleRestart),
            group("Expected browser identity", json!({"windows_publisher": identity})),
        )
    };
    let each_site = ("each_site", "Each new website asks you");
    let each_chrome_site = ("each_site", "Each new website in your Chrome asks you");
    let tap = (false, "Approve with a tap");
    let device_check = (true, "Approve with Face ID or Touch ID");
    let full_site = (
        "full_site",
        "One approval gives Full site access on named sites",
    );
    let by_level = (
        "by_level",
        "Approve Browse, Edit or Full site access as needed",
    );
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Browser and desktop control",
        "type": "object", "unevaluatedProperties": false,
        "properties": {
            "health": level(group("Health checks", json!({
                "dispatch_heartbeat_stale_ms": integer("Report a stuck action after", "Milliseconds an action may go without progress before health reports it stuck.", config::DEFAULT_DISPATCH_HEARTBEAT_STALE_MS, 1, MAX_STALE_OR_IDLE_MS),
                "queue_age_stale_ms": integer("Report a waiting action after", "Milliseconds an action may wait in line before health reports it stuck.", config::DEFAULT_QUEUE_AGE_STALE_MS, 1, MAX_STALE_OR_IDLE_MS)
            })), "expert"),
            "computer_use": level(group("Desktop control", computer_use), "simple"),
            "browser": level(group("Agent browser", json!({
                "website_approval": bounded_approval(
                    "Website approval",
                    "Choose whether one approval covers public websites or each website asks separately.",
                    json!(["all_sites", "each_site"]),
                    json!("each_site"),
                    safety_presets([
                        ("all_sites", "Eligible public sites up to Edit; Full site access only on named sites"),
                        each_site, each_site, each_site,
                    ]),
                ),
                "executable_path": level(executable_path, "advanced"),
                "expected_identity": level(expected_identity, "advanced"),
                "launch_handshake_deadline_ms": level(integer("Browser start time limit", "Milliseconds the browser may take to start, including the system's first check of its signature.", 10_000, 1, MAX_LAUNCH_DEADLINE_MS), "expert"),
                "termination_grace_period_ms": level(integer("Browser close time limit", "How long the browser gets to close by itself, in milliseconds.", 5_000, 1, MAX_TERMINATION_DEADLINE_MS), "expert"),
                "browser_idle_timeout_ms": level(integer("Close an unused browser after", "Milliseconds without agent activity before the agent browser closes.", 600_000, 1, MAX_STALE_OR_IDLE_MS), "advanced"),
                "browser_exit_observation_deadline_ms": level(integer("Browser exit check time limit", "Milliseconds to confirm the browser has exited after it is told to close, apart from the close time limit.", 5_000, 1, MAX_TERMINATION_DEADLINE_MS), "expert"),
                "navigation_settle_deadline_ms": level(integer("Page load time limit", "How long a page may take to finish loading, in milliseconds.", 10_000, crate::browser::QUIET_MS + 1, MAX_ACTION_DEADLINE_MS), "expert")
            })), "simple"),
            "user_browser": group("Your Chrome tabs", json!({
                "website_approval": bounded_approval(
                    "Website approval in your Chrome tabs",
                    "Choose whether one approval covers public websites in tabs you hand over or each website asks separately.",
                    json!(["all_sites", "each_site"]),
                    json!("each_site"),
                    safety_presets([
                        ("all_sites", "Your Chrome: eligible public sites up to Edit; Full only on named sites"),
                        each_chrome_site, each_chrome_site, each_chrome_site,
                    ]),
                ),
            })),
            "approvals": group("Approvals", json!({
                "device_check": bounded_approval(
                    "Device check for approvals",
                    "Verify it's you when approving website access, app access, or mouse and keyboard control.",
                    json!([false, true]),
                    json!(false),
                    safety_presets([tap, tap, device_check, device_check]),
                ),
                "website_access": bounded_approval(
                    "Website access per approval",
                    "Choose whether site approvals grant Browse, Edit or Full as needed, or always offer Full. Full covers saving, sending, posting and submitting sign-in, payment and unchecked forms.",
                    json!(["full_site", "by_level"]),
                    json!("by_level"),
                    safety_presets([full_site, full_site, by_level, by_level]),
                ),
            }))
        }
    })
}

/// Tell the daemon where to find the user's configuration file. Cerebellum
/// consumes the resolved settings sent by the daemon.
pub(crate) fn config_declaration(path: &Path) -> Option<ConfigDeclareRequest> {
    Some(ConfigDeclareRequest::new(
        SCHEMA.0.clone(),
        path.to_str()?,
        vec![],
    ))
}

fn refusal(code: &str, paths: &[&str], reason: &str) -> ConfigReviewRefusal {
    ConfigReviewRefusal::new(
        code,
        paths.iter().map(|p| (*p).into()).collect(),
        vec![reason.into()],
    )
}

fn core_refusal(error: config::ConfigError) -> ConfigReviewRefusal {
    let path = match error.field {
        "dispatch_heartbeat_stale_ms" | "queue_age_stale_ms" => format!("/health/{}", error.field),
        "config" => String::new(),
        field => format!("/{}", field.replace('.', "/")),
    };
    let reason = match error.reason {
        ConfigReason::HealthNotObject
        | ConfigReason::TopLevelNotObject
        | ConfigReason::ComputerUseNotObject => "not_object",
        ConfigReason::UnknownMember(_) => "unknown_member",
        ConfigReason::NotInteger => "not_integer",
        ConfigReason::NotPositive => "not_positive",
        ConfigReason::OutOfRange => "out_of_range",
        ConfigReason::Malformed(_) => "malformed",
        ConfigReason::NotBoolean => "not_boolean",
        ConfigReason::NotOneOf(_) => "not_one_of",
    };
    refusal("value_invalid", &[&path], reason)
}

fn browser_refusal(error: browser_config::BrowserConfigError) -> ConfigReviewRefusal {
    if error.reason == BrowserConfigReason::ExpectedIdentityRequired {
        return refusal(
            "value_invalid",
            &[PATH, IDENTITY],
            error.reason.reason_code(),
        );
    }
    let path = format!("/{}", error.field.replace('.', "/"));
    refusal("value_invalid", &[&path], error.reason.reason_code())
}

pub(crate) fn config_review(module_id: &str, request: ConfigReviewRequest) -> ConfigReviewReply {
    match review(module_id, request) {
        Ok(fields) => ConfigReviewReply::new(fields, vec![]),
        Err(refusal) => ConfigReviewReply::new(vec![], vec![refusal]),
    }
}

fn review(
    module_id: &str,
    request: ConfigReviewRequest,
) -> Result<Vec<FieldChange>, ConfigReviewRefusal> {
    let schema = &SCHEMA.1;
    let mut layers = Vec::new();
    for snapshot in request.layers {
        let layer = snapshot
            .layer
            .known_layer()
            .ok_or_else(|| refusal("layer_forbidden", &[], "unknown layer"))?;
        let Some(bytes) = snapshot.bytes else {
            continue;
        };
        if layer != Layer::User
            || snapshot.module_id != module_id
            || snapshot.project_id.is_some()
            || snapshot.workspace_id.is_some()
        {
            return Err(refusal(
                "layer_forbidden",
                &[],
                "Cerebellum accepts only its own user settings",
            ));
        }
        let value = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|text| subc_jsonc::jsonc_to_json(text).ok())
            .and_then(|json| serde_json::from_str::<Value>(&json).ok())
            .ok_or_else(|| refusal("value_invalid", &[], "malformed"))?;
        // Keep browser_config's refusal reasons (such as PathNotAbsolute), but
        // fill managed defaults before checking the five required deadlines.
        // An explicitly empty path or identity is still invalid.
        let mut candidate = without_approval_leaves(&value);
        config::parse_config_value(&candidate).map_err(core_refusal)?;
        if let Some(browser) = candidate.get_mut("browser").and_then(Value::as_object_mut) {
            let defaults = schema.defaults();
            for (key, value) in defaults["browser"].as_object().expect("browser defaults") {
                if !matches!(
                    key.as_str(),
                    "executable_path" | "expected_identity" | "website_approval"
                ) {
                    browser.entry(key).or_insert_with(|| value.clone());
                }
            }
        }
        browser_config::parse_browser_config_value(&candidate).map_err(browser_refusal)?;
        layers.push(LayerValue::new(layer, value));
    }
    let tuple = schema
        .review_tuple(&layers, &ValidationContext::new(module_id, None))
        .map_err(|error| {
            let code = serde_json::to_value(error.code).expect("schema refusal code serializes");
            refusal(
                code.as_str().expect("schema refusal code is a string"),
                &[&error.path],
                "settings schema refused this field",
            )
        })?;
    let mut fields = Vec::new();
    for (path, &new_source) in &tuple.sources {
        let Some(new) = tuple.effective.pointer(path) else {
            continue;
        };
        if new.is_object() {
            continue;
        }
        let old = request
            .base
            .as_ref()
            .and_then(|view| view.effective.pointer(path));
        let old_source = request
            .base
            .as_ref()
            .and_then(|view| view.sources.get(path))
            .copied()
            .unwrap_or(Layer::Default);
        if old == Some(new) && old_source == new_source {
            continue;
        }
        let apply = if matches!(
            path.as_str(),
            APP_USE
                | BROWSER_WEBSITE_APPROVAL
                | USER_BROWSER_WEBSITE_APPROVAL
                | APP_APPROVAL
                | TAKEOVER_APPROVAL
                | DEVICE_CHECK
                | WEBSITE_ACCESS
        ) {
            ApplyKind::Live
        } else {
            ApplyKind::ModuleRestart
        };
        let mut field = FieldChange::new(
            module_id,
            path,
            RecordedValue::new(old.cloned().unwrap_or(Value::Null)),
            RecordedValue::new(new.clone()),
            apply,
        );
        field.old_source = old_source;
        field.new_source = new_source;
        fields.push(field);
    }
    Ok(fields)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LiveSettings {
    pub(crate) app_use: AppUse,
    pub(crate) approved: bool,
    pub(crate) approvals: ApprovalSettings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ApprovalSettings {
    pub(crate) browser_all_sites: bool,
    pub(crate) user_browser_all_sites: bool,
    pub(crate) signed_apps: bool,
    #[cfg(takeover_timed_approval_reviewed)]
    pub(crate) takeover_timed: bool,
    pub(crate) device_check: bool,
    pub(crate) website_access: WebsiteAccessMode,
}

impl ApprovalSettings {
    fn from_effective(effective: &Value) -> Result<Self, String> {
        let choice = |path, open, default| match effective.pointer(path).map(Value::as_str) {
            Some(Some(value)) if value == open => Ok(true),
            Some(Some(value)) if value == default => Ok(false),
            None => Ok(false),
            _ => Err(format!("settings delivery has an invalid value for {path}")),
        };
        #[cfg(not(takeover_timed_approval_reviewed))]
        if effective.pointer(TAKEOVER_APPROVAL).is_some() {
            return Err(format!(
                "settings delivery has an invalid value for {TAKEOVER_APPROVAL}"
            ));
        }
        Ok(Self {
            browser_all_sites: choice(BROWSER_WEBSITE_APPROVAL, "all_sites", "each_site")?,
            user_browser_all_sites: choice(
                USER_BROWSER_WEBSITE_APPROVAL,
                "all_sites",
                "each_site",
            )?,
            signed_apps: choice(APP_APPROVAL, "signed_apps", "each_app")?,
            #[cfg(takeover_timed_approval_reviewed)]
            takeover_timed: choice(TAKEOVER_APPROVAL, "timed", "each_action")?,
            device_check: match effective.pointer(DEVICE_CHECK) {
                Some(Value::Bool(required)) => *required,
                None => false,
                _ => {
                    return Err(format!(
                        "settings delivery has an invalid value for {DEVICE_CHECK}"
                    ))
                }
            },
            website_access: match effective.pointer(WEBSITE_ACCESS) {
                None => WebsiteAccessMode::default(),
                Some(value) => match value.as_str() {
                    Some("by_level") => WebsiteAccessMode::ByLevel,
                    Some("full_site") => WebsiteAccessMode::FullSite,
                    _ => {
                        return Err(format!(
                            "settings delivery has an invalid value for {WEBSITE_ACCESS}"
                        ))
                    }
                },
            },
        })
    }
}

// Approval choices are interpreted here, not by the legacy browser launch
// and desktop configuration parsers. Keep all other members for their checks.
fn without_approval_leaves(effective: &Value) -> Value {
    let mut value = effective.clone();
    for (group, leaf) in [
        ("browser", "website_approval"),
        ("computer_use", "app_approval"),
        ("computer_use", "takeover_approval"),
    ] {
        if let Some(object) = value.get_mut(group).and_then(Value::as_object_mut) {
            object.remove(leaf);
        }
    }
    value
}

pub(crate) struct StartupSettings {
    pub(crate) health: HealthConfig,
    pub(crate) agent_cursor: bool,
    pub(crate) browser: BrowserSurface,
    pub(crate) live: LiveSettings,
    #[cfg(target_os = "linux")]
    pub(crate) stamped: bool,
}

fn validate_view(view: &ConfigView) -> Result<(), &'static str> {
    if view.project_id.is_some()
        || view
            .layers
            .iter()
            .any(|layer| layer.layer.known_layer().is_none())
    {
        return Err("settings delivery has an unknown layer or project");
    }
    match view.status {
        ConfigStatus::Active | ConfigStatus::Pending | ConfigStatus::Unstamped => Ok(()),
        _ => Err("settings delivery is not active, pending, or unstamped"),
    }
}

pub(crate) fn config_apply(view: &ConfigView) -> Result<LiveSettings, String> {
    StartupSettings::from_view(view).map(|settings| settings.live)
}

impl StartupSettings {
    pub(crate) fn from_view(view: &ConfigView) -> Result<Self, String> {
        validate_view(view)?;
        let mut value = without_approval_leaves(&view.effective);
        let core = config::parse_config_value(&value).map_err(|error| error.to_string())?;
        if let Some(browser) = value.get_mut("browser").and_then(Value::as_object_mut) {
            for (path, key) in [(PATH, "executable_path"), (IDENTITY, "expected_identity")] {
                if view.sources.get(path) == Some(&Layer::Default)
                    && browser.get(key) == Some(&json!(""))
                {
                    browser.remove(key);
                }
            }
        }
        let browser = browser_config::parse_browser_config_value(&value)
            .map_err(|error| error.to_string())?;
        let browser = browser_surface(view, browser);
        Ok(Self {
            health: core.health,
            agent_cursor: core.computer_use.agent_cursor,
            browser,
            #[cfg(target_os = "linux")]
            stamped: matches!(view.status, ConfigStatus::Active | ConfigStatus::Pending),
            live: LiveSettings {
                app_use: core.computer_use.app_use,
                approved: matches!(view.status, ConfigStatus::Active | ConfigStatus::Pending),
                approvals: ApprovalSettings::from_effective(&view.effective)?,
            },
        })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn validate_browser(&mut self) -> crate::doctor::AppliedBrowser {
        let mut applied = crate::doctor::AppliedBrowser::new(self.stamped);
        if let BrowserSurface::Available(browser) = &self.browser {
            applied.executable_path = browser.executable_path.clone();
            applied.expected_identity = browser.expected_identity.clone();
            match browser_config::probe_browser_config_at_load(browser) {
                Ok(path) => applied.final_image_path = path,
                Err(error) => {
                    if let BrowserConfigReason::FinalImageMismatch { path, .. } = &error.reason {
                        applied.final_image_path = Some(path.clone());
                    }
                    self.browser = BrowserSurface::Refused(error);
                }
            }
        }
        applied
    }
}

fn browser_surface(
    view: &ConfigView,
    browser: Option<browser_config::BrowserConfig>,
) -> BrowserSurface {
    let available = |browser: &browser_config::BrowserConfig| {
        if browser_config::WINDOWS_DISCOVERS_CHROME {
            view.sources.iter().any(|(path, layer)| {
                *layer != Layer::Default
                    && path != BROWSER_WEBSITE_APPROVAL
                    && (path == "/browser" || path.starts_with("/browser/"))
            })
        } else {
            browser.executable_path.is_some()
        }
    };
    match browser {
        Some(browser) if available(&browser) => BrowserSurface::Available(browser),
        _ => BrowserSurface::NotConfigured,
    }
}

#[cfg(test)]
mod tests;
