//! Cerebellum's user-only managed settings. Review and startup projection
//! validate snapshots without inspecting a browser installation.

use std::path::Path;
use std::sync::LazyLock;

use cerebellum_core::config::{self, AppUse, ConfigReason, HealthConfig};
use serde_json::{json, Value};
use subc_client_rs::config::{
    ApplyKind, ConfigDeclareRequest, ConfigReviewRefusal, ConfigReviewReply, ConfigReviewRequest,
    ConfigStatus, ConfigView, FieldChange, Layer, LayerValue, RecordedValue, Schema,
    ValidationContext,
};

use crate::browser_choice::{BrowserChoice, BrowserProduct, BrowserSettings, BrowserTiming};
use crate::browser_config::{
    self, BrowserConfigReason, BrowserMode, MAX_ACTION_DEADLINE_MS, MAX_LAUNCH_DEADLINE_MS,
    MAX_TERMINATION_DEADLINE_MS,
};

use crate::website_access::WebsiteAccessMode;

mod session;
pub(crate) use session::{ApplyReport, Session};

const PATH: &str = "/browser/executable_path";
const IDENTITY: &str = "/browser/expected_identity";
const BROWSER_MODE: &str = "/browser/mode";
const APP_USE: &str = "/computer_use/app_use";
const BROWSER_WEBSITE_APPROVAL: &str = "/browser/website_approval";
const USER_BROWSER_WEBSITE_APPROVAL: &str = "/user_browser/website_approval";
const APP_APPROVAL: &str = "/computer_use/app_approval";
const PERMISSION_NOTICES: &str = "/computer_use/permission_notices";
const TAKEOVER_APPROVAL: &str = "/computer_use/takeover_approval";
const DEVICE_CHECK: &str = "/approvals/device_check";
const WEBSITE_ACCESS: &str = "/approvals/website_access";
const IDLE_MINUTES: &str = "/browser/browser_idle_timeout_minutes";
const IDLE_MS: &str = "/browser/browser_idle_timeout_ms";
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
    fn hidden(mut value: Value) -> Value {
        value["x-ck-hidden"] = json!(true);
        value
    }
    fn safety_presets<T: serde::Serialize>(presets: [(T, &str); 4]) -> Value {
        let [open, balanced, careful, locked] =
            presets.map(|(value, line)| json!({"value": value, "line": line}));
        json!({"open": open, "balanced": balanced, "careful": careful, "locked": locked})
    }
    // The values from the least to the most protection. A card for changed
    // settings then says when a change loosens a protection.
    fn directed(value: &mut Value, order: Value) {
        value["x-ck-bound"] = json!("raise_only");
        value["x-ck-ordering"] = order;
    }
    fn bounded_approval(
        title: &str,
        description: &str,
        choices: [Value; 2],
        default: Value,
        safety: Value,
    ) -> Value {
        let mut value = level(
            field("string", title, description, default, ApplyKind::Live),
            "simple",
        );
        // The approval card shows the title. Compare the stored values so that
        // changing a title cannot change which choice is more restrictive.
        directed(&mut value, json!(choices.each_ref().map(|c| &c["const"])));
        value["x-ck-safety"] = safety;
        value["oneOf"] = json!(choices);
        value
    }
    // Limits a setting to the systems where it does anything; apps hide it elsewhere.
    fn platforms(mut value: Value, platforms: &[&str]) -> Value {
        value["x-ck-platforms"] = json!(platforms);
        value
    }
    // Former settings that are now fixed. Settings files may still name them,
    // and the daemon refuses members a group does not declare, so each stays
    // declared but hidden, with its old type and bounds; the value is ignored.
    fn retired(title: &str, default: u64, minimum: u64, maximum: u64) -> Value {
        hidden(integer(
            title,
            "Former setting, now fixed. Kept only so existing settings files still load; its value is ignored.",
            default,
            minimum,
            maximum,
        ))
    }
    use ApplyKind::{Live, ModuleRestart};
    let mut app_use = field(
        "string",
        "How apps are used",
        "Whether work in apps stays in the background or brings them to the front.",
        json!("background"),
        Live,
    );
    app_use["oneOf"] = json!([
        {"const": AppUse::Background.as_str(), "title": "Keep apps in the background"},
        {"const": AppUse::Foreground.as_str(), "title": "Let Fonsos bring apps to the front"}
    ]);
    // The display order here is the reverse of the protection order.
    directed(&mut app_use, json!(["foreground", "background"]));
    let each_app = ("each_app", "Each new app asks you");
    let computer_use = json!({
        // The agent cursor overlay is drawn only on macOS.
        "agent_cursor": platforms(field("boolean", "Show the Fonso's cursor", "Show the Fonso's cursor and preview while it works in an app.", json!(true), ModuleRestart), &["macos"]),
        "app_use": app_use,
        "app_approval": bounded_approval(
            "App approval",
            "Choose whether each app asks or signed apps are allowed without asking. Terminal apps always ask.",
            [
                json!({"const": "signed_apps", "title": "Let Fonsos use signed apps without asking"}),
                json!({"const": "each_app", "title": "Ask for each app"}),
            ],
            json!("each_app"),
            safety_presets([("signed_apps", "Signed apps don't ask"), each_app, each_app, each_app]),
        ),
    });
    #[cfg(takeover_timed_approval_reviewed)]
    let computer_use = {
        let mut properties = computer_use;
        let timed = (
            "timed",
            "One approval allows use of your mouse in an app for 30 minutes",
        );
        properties["takeover_approval"] = bounded_approval(
            "Takeover approval",
            "Choose whether using your mouse in an app asks for every action or every 30 minutes.",
            [
                json!({"const": "timed", "title": "Allow up to 30 minutes in one app"}),
                json!({"const": "each_action", "title": "Ask for each action"}),
            ],
            json!("timed"),
            safety_presets([
                timed,
                timed,
                timed,
                ("each_action", "Each use of your mouse asks you"),
            ]),
        );
        properties
    };
    #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
    let computer_use = {
        let mut properties = computer_use;
        // Only macOS shows such windows.
        properties["permission_notices"] = platforms(
            field(
                "boolean",
                "Tell you when your Mac asks for a permission",
                &format!(
                    "Send a notice to your phone when macOS waits for your answer and nobody is at the Mac. \
                     It works once \"Browser and Computer Use\" is allowed under Privacy & Security → {}.",
                    crate::computer_capability::settings_pane_name(),
                ),
                json!(true),
                Live,
            ),
            &["macos"],
        );
        properties
    };
    #[cfg(not(all(windows, windows_agent_browser_reviewed)))]
    let (executable_path, expected_identity) = (
        field(
            "string",
            "Browser program",
            "Legacy browser program path, retained for settings validation only.",
            json!(""),
            ModuleRestart,
        ),
        field(
            "string",
            "Expected browser identity",
            "Legacy browser program identity, retained for settings validation only.",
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
            "Legacy browser publisher, retained for settings validation only.",
            json!(publisher),
            ModuleRestart,
        );
        identity["enum"] = json!([publisher]);
        (
            field(
                "string",
                "Browser program",
                "Legacy browser program path, retained for settings validation only.",
                json!(""),
                ModuleRestart,
            ),
            group(
                "Expected browser identity",
                json!({"windows_publisher": hidden(identity)}),
            ),
        )
    };
    let mut browser_mode = field(
        "string",
        "Fonso browser",
        "Find and verify the stable version of Google Chrome when a Fonso needs a browser.",
        json!("off"),
        ModuleRestart,
    );
    browser_mode["oneOf"] = json!([
        {"const": "automatic", "title": "Automatic"},
        {"const": "off", "title": "Off"}
    ]);
    directed(&mut browser_mode, json!(["automatic", "off"]));
    let each_site = ("each_site", "Each new website asks you");
    let each_chrome_site = ("each_site", "Each new website in your Chrome asks you");
    let website_choices = [
        json!({"const": "all_sites", "title": "Offer one approval for all public websites"}),
        json!({"const": "each_site", "title": "Ask for each website"}),
    ];
    // The person now decides this once, in the settings of Approvals. The
    // value still counts with an Approvals that has no such setting. It stays
    // out of the safety levels, which can't write a hidden setting.
    let mut device_check = hidden(level(
        field(
            "boolean",
            "Verify it's you for approvals",
            "Former setting. Approvals decides now whether approving needs a check; this value counts only with an older version of Approvals.",
            json!(false),
            Live,
        ),
        "simple",
    ));
    directed(&mut device_check, json!([false, true]));
    let full_site = (
        "full_site",
        "One approval gives Full site access on named sites",
    );
    let by_level = (
        "by_level",
        "Approve Browse, Edit or Full site access as needed",
    );
    let website_access = bounded_approval(
        "Website access per approval",
        "Choose how much access to offer when a Fonso asks to use a website.",
        [
            json!({
                "const": full_site.0,
                "title": "Full site access",
                "description": "One approval covers lasting changes and submitting forms, including sign-in and payment forms."
            }),
            json!({
                "const": by_level.0,
                "title": "Ask by level",
                "description": "Ask for Browse, Edit or Full site access as needed."
            }),
        ],
        json!(full_site.0),
        safety_presets([full_site, full_site, by_level, by_level]),
    );
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "Browser and desktop control",
        "type": "object", "unevaluatedProperties": false,
        "properties": {
            "health": hidden(level(group("Health checks", json!({
                "dispatch_heartbeat_stale_ms": retired("Report a stuck action after", config::DEFAULT_DISPATCH_HEARTBEAT_STALE_MS, 1, MAX_STALE_OR_IDLE_MS),
                "queue_age_stale_ms": retired("Report a waiting action after", config::DEFAULT_QUEUE_AGE_STALE_MS, 1, MAX_STALE_OR_IDLE_MS)
            })), "expert")),
            "computer_use": level(group("Desktop control", computer_use), "simple"),
            "browser": level(group("Fonso browser", json!({
                "mode": browser_mode,
                "website_approval": bounded_approval(
                    "Website approval",
                    "Choose whether one approval covers public websites or each website asks separately.",
                    website_choices.clone(),
                    json!("each_site"),
                    safety_presets([
                        ("all_sites", "All public websites up to Edit; Full site access only on named sites"),
                        each_site, each_site, each_site,
                    ]),
                ),
                "executable_path": hidden(level(executable_path, "advanced")),
                "expected_identity": hidden(level(expected_identity, "advanced")),
                "launch_handshake_deadline_ms": level(retired("Browser start time limit", browser_config::LAUNCH_HANDSHAKE_DEADLINE_MS, 1, MAX_LAUNCH_DEADLINE_MS), "expert"),
                "termination_grace_period_ms": level(retired("Browser close time limit", browser_config::TERMINATION_GRACE_PERIOD_MS, 1, MAX_TERMINATION_DEADLINE_MS), "expert"),
                "browser_idle_timeout_minutes": level(integer("Close an unused browser after", "Minutes without browser actions before the Fonso browser closes.", browser_config::DEFAULT_IDLE_TIMEOUT_MINUTES, 1, browser_config::MAX_IDLE_TIMEOUT_MINUTES), "advanced"),
                // The former form of the setting above, still read from files
                // that set it without the minutes.
                "browser_idle_timeout_ms": hidden(level(integer("Close an unused browser after (milliseconds)", "Former setting, replaced by the minutes setting. Used, rounded up to whole minutes, only when the minutes setting is not set.", 600_000, 1, MAX_STALE_OR_IDLE_MS), "advanced")),
                "browser_exit_observation_deadline_ms": level(retired("Browser exit check time limit", browser_config::BROWSER_EXIT_OBSERVATION_DEADLINE_MS, 1, MAX_TERMINATION_DEADLINE_MS), "expert"),
                "navigation_settle_deadline_ms": level(retired("Page load time limit", browser_config::NAVIGATION_SETTLE_DEADLINE_MS, crate::browser::QUIET_MS + 1, MAX_ACTION_DEADLINE_MS), "expert")
            })), "simple"),
            "user_browser": group("Your Chrome tabs", json!({
                "website_approval": bounded_approval(
                    "Website approval in your Chrome tabs",
                    "Choose whether one approval covers public websites in tabs you hand over or each website asks separately.",
                    website_choices,
                    json!("each_site"),
                    safety_presets([
                        ("all_sites", "Your Chrome: all public websites up to Edit; Full only on named sites"),
                        each_chrome_site, each_chrome_site, each_chrome_site,
                    ]),
                ),
            })),
            "approvals": group("Approvals", json!({
                "device_check": device_check,
                "website_access": website_access,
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
        // fill managed defaults before checking the required idle timeout.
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
                | PERMISSION_NOTICES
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
    /// Whether a waiting permission window is reported to the phone. The
    /// default of this type, before any settings have arrived, is off.
    #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
    pub(crate) permission_notices: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ApprovalSettings {
    pub(crate) browser_all_sites: bool,
    pub(crate) user_browser_all_sites: bool,
    pub(crate) signed_apps: bool,
    /// The default of this type, before any settings have been read, is off, so
    /// that each action asks. The setting's own default is on.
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
            takeover_timed: effective.pointer(TAKEOVER_APPROVAL).is_none()
                || choice(TAKEOVER_APPROVAL, "timed", "each_action")?,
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
                None => WebsiteAccessMode::FullSite,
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

// Approval choices and the switch for permission notices are interpreted here,
// not by the legacy browser launch and desktop configuration parsers. Keep all
// other members for their checks.
fn without_approval_leaves(effective: &Value) -> Value {
    let mut value = effective.clone();
    for (group, leaf) in [
        ("browser", "website_approval"),
        ("computer_use", "app_approval"),
        ("computer_use", "takeover_approval"),
        #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
        ("computer_use", "permission_notices"),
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
    pub(crate) browser: BrowserSettings,
    pub(crate) live: LiveSettings,
}

/// Whether a layer this build doesn't know set one of the fields. The decoder
/// accepts such a view, but this module can't tell what that layer may set, so
/// it neither applies the view nor reviews a change against it.
fn has_unknown_source(view: &ConfigView) -> bool {
    view.source_layers()
        .any(|(_, layer)| layer.known_layer().is_none())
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
            // The daemon fills both idle-timeout members with their defaults.
            // The older milliseconds member counts only when the user set it
            // and not the minutes; otherwise the minutes decide.
            let user = |path| view.sources.get(path) == Some(&Layer::User);
            if user(IDLE_MS) && !user(IDLE_MINUTES) {
                browser.remove("browser_idle_timeout_minutes");
            } else if browser.contains_key("browser_idle_timeout_minutes") {
                browser.remove("browser_idle_timeout_ms");
            }
        }
        let parsed = browser_config::parse_browser_config_value(&value)
            .map_err(|error| error.to_string())?;
        let mode = parsed
            .as_ref()
            .map_or(BrowserMode::Off, |parsed| parsed.mode);
        let choice = match (mode, view.sources.get(BROWSER_MODE)) {
            (BrowserMode::Automatic, Some(Layer::User)) => BrowserChoice::Automatic {
                product: BrowserProduct::ChromeStable,
            },
            (BrowserMode::Off, None | Some(Layer::Default | Layer::User)) => {
                BrowserChoice::Disabled
            }
            _ => {
                return Err(format!(
                    "settings delivery has an invalid source for {BROWSER_MODE}"
                ))
            }
        };
        let timing = parsed.map_or_else(BrowserTiming::default, |parsed| {
            BrowserTiming::from_config(&parsed.config)
        });
        Ok(Self {
            health: core.health,
            agent_cursor: core.computer_use.agent_cursor,
            browser: BrowserSettings { choice, timing },
            live: LiveSettings {
                app_use: core.computer_use.app_use,
                approved: matches!(view.status, ConfigStatus::Active | ConfigStatus::Pending),
                approvals: ApprovalSettings::from_effective(&view.effective)?,
                #[cfg(all(permission_notice_reviewed, any(target_os = "macos", test)))]
                permission_notices: match view.effective.pointer(PERMISSION_NOTICES) {
                    None => true,
                    Some(value) => value.as_bool().ok_or_else(|| {
                        format!("settings delivery has an invalid value for {PERMISSION_NOTICES}")
                    })?,
                },
            },
        })
    }
}

#[cfg(test)]
mod tests;
