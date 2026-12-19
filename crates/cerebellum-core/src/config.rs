//! `ck-cerebellum` configuration parsing.
//!
//! The health thresholds are fixed:
//!
//! - heartbeat age `2000` ms ([`DEFAULT_DISPATCH_HEARTBEAT_STALE_MS`]): the
//!   age above which dispatch is considered impaired.
//! - queue age `30000` ms ([`DEFAULT_QUEUE_AGE_STALE_MS`]): applied to the
//!   oldest queued-action age only. The caller supplies the in-flight bound.
//!
//! They used to be the settings `health.dispatch_heartbeat_stale_ms` and
//! `health.queue_age_stale_ms`. Settings files may still name them, so a
//! `health` object with those two members is accepted and their values are
//! ignored. `health` must still be an object, and any other member is an
//! error that prevents registration.
//!
//! The config file is `~/.config/cortexkit/cerebellum.jsonc` (JSONC: comments
//! and trailing commas are stripped via `subc_jsonc` before JSON parsing).
//! `computer_use.agent_cursor` is an optional Boolean, default true. It only
//! controls ephemeral cursor pictures and takes effect at module startup.
//! `computer_use.app_use` is `"background"` (the default) or `"foreground"`;
//! see [`AppUse`]. It is the one key whose edits a running module acts on:
//! the computer plane checks the file before each `computer_use` call, and on
//! a change parses the whole file again but uses only `app_use` from it. Every
//! other key, `agent_cursor` included, takes effect only at startup.

use std::path::PathBuf;
use std::time::Duration;

/// Default heartbeat staleness threshold: 2 seconds.
pub const DEFAULT_DISPATCH_HEARTBEAT_STALE_MS: u64 = 2000;

/// Default queue-age staleness threshold: 30 seconds.
pub const DEFAULT_QUEUE_AGE_STALE_MS: u64 = 30000;

/// A configuration error. Returned by [`parse_config`] for any malformed
/// value. The error is deterministic: the same input
/// always produces the same reason, with no silent fallback. Registration
/// fails deterministically when this is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub field: &'static str,
    pub reason: ConfigReason,
}

/// The kind of configuration failure. `UnknownMember` carries the offending
/// member name; the other variants name the rejected value shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigReason {
    /// `health` was present but not a JSON object.
    HealthNotObject,
    /// `health` contained a member other than the two accepted keys.
    UnknownMember(String),
    /// A threshold was not a JSON integer (e.g. a string, bool, null, or
    /// fractional number).
    NotInteger,
    /// A threshold was an integer but not strictly positive.
    NotPositive,
    /// A threshold was a positive integer but exceeded `u64::MAX` in the
    /// parsed representation.
    OutOfRange,
    /// The config document was not valid JSONC/JSON.
    Malformed(String),
    /// The config document was not a JSON object at the top level.
    TopLevelNotObject,
    ComputerUseNotObject,
    NotBoolean,
    /// A string-valued key held a value outside its closed set. Carries the
    /// allowed values so the message can name them.
    NotOneOf(&'static [&'static str]),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.reason {
            ConfigReason::HealthNotObject => write!(f, "health: expected a JSON object"),
            ConfigReason::ComputerUseNotObject => write!(f, "computer_use: expected a JSON object"),
            ConfigReason::NotBoolean => write!(f, "{}: expected a Boolean", self.field),
            ConfigReason::NotOneOf(allowed) => {
                let allowed: Vec<String> = allowed.iter().map(|value| format!("\"{value}\"")).collect();
                write!(f, "{}: expected one of {}", self.field, allowed.join(", "))
            }
            ConfigReason::UnknownMember(m) if self.field == "health" && m == "action_age_stale_ms" => write!(f, "health.action_age_stale_ms was renamed to health.queue_age_stale_ms; it now budgets the oldest queued age only"),
            ConfigReason::UnknownMember(m) => write!(f, "{}: unknown member `{m}`", self.field),
            ConfigReason::NotInteger => write!(f, "{}: expected a positive integer", self.field),
            ConfigReason::NotPositive => {
                write!(
                    f,
                    "{}: expected a positive integer (got zero or negative)",
                    self.field
                )
            }
            ConfigReason::OutOfRange => write!(f, "{}: value out of u64 range", self.field),
            ConfigReason::Malformed(msg) => write!(f, "config: malformed document: {msg}"),
            ConfigReason::TopLevelNotObject => {
                write!(f, "config: top-level value must be an object")
            }
        }
    }
}

impl std::error::Error for ConfigError {}

/// Health thresholds: two parsed budgets and one caller-derived execution bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthConfig {
    /// Heartbeat age staleness threshold in milliseconds.
    pub dispatch_heartbeat_stale_ms: u64,
    /// Queued age staleness threshold in milliseconds.
    pub queue_age_stale_ms: u64,
    /// Caller-derived execution age bound; not a configuration-file key.
    pub in_flight_age_stale_ms: u64,
}

impl HealthConfig {
    /// The default configuration: heartbeat 2000 ms, action age 30000 ms.
    pub const DEFAULT: Self = Self {
        dispatch_heartbeat_stale_ms: DEFAULT_DISPATCH_HEARTBEAT_STALE_MS,
        queue_age_stale_ms: DEFAULT_QUEUE_AGE_STALE_MS,
        in_flight_age_stale_ms: DEFAULT_QUEUE_AGE_STALE_MS,
    };

    /// Heartbeat staleness threshold as a [`Duration`].
    pub fn heartbeat_threshold(&self) -> Duration {
        Duration::from_millis(self.dispatch_heartbeat_stale_ms)
    }

    /// Execution-age staleness threshold as a [`Duration`].
    pub fn in_flight_age_threshold(&self) -> Duration {
        Duration::from_millis(self.in_flight_age_stale_ms)
    }

    /// Queue-age staleness threshold as a [`Duration`].
    pub fn queue_age_threshold(&self) -> Duration {
        Duration::from_millis(self.queue_age_stale_ms)
    }
}

impl Default for HealthConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Health and cosmetic computer settings. Other top-level keys are permitted
/// and parsed by their respective plane-specific loaders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub health: HealthConfig,
    pub computer_use: ComputerUseConfig,
}

/// Cosmetic settings grant no input or capture authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComputerUseConfig {
    pub agent_cursor: bool,
    /// `computer_use.app_use`. The `computer_use` section rejects members it
    /// does not know, so a binary built before this key existed cannot read a
    /// config file that sets it: rolling back to such a binary with the key
    /// still present leaves the whole config unreadable, and the module fails
    /// to register until the key is removed.
    ///
    /// Unlike every other key, an edit to this one is acted on while the
    /// module runs: it applies to the next `computer_use` call without a
    /// restart. Other keys take effect only at startup.
    pub app_use: AppUse,
}

impl Default for ComputerUseConfig {
    fn default() -> Self {
        Self {
            agent_cursor: true,
            app_use: AppUse::Background,
        }
    }
}

/// How `computer_use` treats the application it acts in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AppUse {
    /// Act without bringing the application to the front. The default.
    #[default]
    Background,
    /// Bring the application to the front before acting in it.
    Foreground,
}

impl AppUse {
    /// The values `computer_use.app_use` accepts, as spelled in the file.
    pub const ALLOWED: &'static [&'static str] = &["background", "foreground"];

    /// The value as spelled in the config file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Foreground => "foreground",
        }
    }
}

#[cfg(test)]
mod cursor_config_tests {
    use super::*;
    #[test]
    fn cursor_setting_is_default_true_and_strictly_boolean() {
        assert!(parse_config("{}").unwrap().computer_use.agent_cursor);
        assert!(
            !parse_config(r#"{"computer_use":{"agent_cursor":false}}"#)
                .unwrap()
                .computer_use
                .agent_cursor
        );
        assert!(parse_config(r#"{"computer_use":{"agent_cursor":"false"}}"#).is_err());
        assert!(parse_config(r#"{"computer_use":{"unknown":true}}"#).is_err());
        assert!(parse_config(r#"{"computer_use":null}"#).is_err());
    }

    #[test]
    fn app_use_is_background_when_absent_and_strictly_one_of_two_words() {
        assert_eq!(
            parse_config("{}").unwrap().computer_use.app_use,
            AppUse::Background
        );
        assert_eq!(
            parse_config(r#"{"computer_use":{"agent_cursor":false}}"#)
                .unwrap()
                .computer_use
                .app_use,
            AppUse::Background
        );
        for (text, expected) in [
            (
                r#"{"computer_use":{"app_use":"background"}}"#,
                AppUse::Background,
            ),
            (
                r#"{"computer_use":{"app_use":"foreground"}}"#,
                AppUse::Foreground,
            ),
        ] {
            assert_eq!(parse_config(text).unwrap().computer_use.app_use, expected);
        }
        // Setting app_use leaves agent_cursor at its own default.
        assert!(
            parse_config(r#"{"computer_use":{"app_use":"foreground"}}"#)
                .unwrap()
                .computer_use
                .agent_cursor
        );
        for invalid in [
            r#""Foreground""#,
            r#""front""#,
            r#""""#,
            "true",
            "null",
            "1",
            r#"["foreground"]"#,
        ] {
            let error = parse_config(&format!(r#"{{"computer_use":{{"app_use":{invalid}}}}}"#))
                .unwrap_err();
            assert_eq!(error.field, "computer_use.app_use", "{invalid}");
            assert_eq!(error.reason, ConfigReason::NotOneOf(AppUse::ALLOWED));
            assert_eq!(
                error.to_string(),
                r#"computer_use.app_use: expected one of "background", "foreground""#,
                "{invalid}"
            );
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            health: HealthConfig::DEFAULT,
            computer_use: ComputerUseConfig::default(),
        }
    }
}

/// The canonical config file path: `~/.config/cortexkit/cerebellum.jsonc`.
pub fn config_path() -> Option<PathBuf> {
    // The daemon's config ladder, so `cerebellum.jsonc` is looked for where
    // `subc.jsonc` is found. With only HOME consulted, an operator who set
    // XDG_CONFIG_HOME had the daemon reading its config from there and this
    // module reading "no config" from ~/.config -- browser silently
    // unconfigured, no error anywhere.
    crate::platform_dirs::config_home().map(|mut p| {
        p.push("cortexkit");
        p.push("cerebellum.jsonc");
        p
    })
}

/// Parse a JSONC configuration document (the contents of
/// `~/.config/cortexkit/cerebellum.jsonc`) into a [`Config`].
///
/// JSONC comments and trailing commas are stripped via `subc_jsonc` before
/// JSON parsing. The health thresholds are always [`HealthConfig::DEFAULT`];
/// a present `health` must be an object whose only members are the two
/// former threshold settings, whose values are ignored.
pub fn parse_config(text: &str) -> Result<Config, ConfigError> {
    let stripped = subc_jsonc::jsonc_to_json(text).map_err(|e| ConfigError {
        field: "config",
        reason: ConfigReason::Malformed(e),
    })?;
    let value: serde_json::Value = serde_json::from_str(&stripped).map_err(|e| ConfigError {
        field: "config",
        reason: ConfigReason::Malformed(e.to_string()),
    })?;
    parse_config_value(&value)
}

/// Parse an already-deserialized top-level JSON value into a [`Config`].
pub fn parse_config_value(value: &serde_json::Value) -> Result<Config, ConfigError> {
    let obj = value.as_object().ok_or(ConfigError {
        field: "config",
        reason: ConfigReason::TopLevelNotObject,
    })?;

    if let Some(h) = obj.get("health") {
        check_former_health_settings(h)?;
    }
    let health = HealthConfig::DEFAULT;

    let mut computer_use = ComputerUseConfig::default();
    if let Some(value) = obj.get("computer_use") {
        let object = value.as_object().ok_or(ConfigError {
            field: "computer_use",
            reason: ConfigReason::ComputerUseNotObject,
        })?;
        for key in object.keys() {
            if key != "agent_cursor" && key != "app_use" {
                return Err(ConfigError {
                    field: "computer_use",
                    reason: ConfigReason::UnknownMember(key.clone()),
                });
            }
        }
        if let Some(value) = object.get("agent_cursor") {
            computer_use.agent_cursor = value.as_bool().ok_or(ConfigError {
                field: "computer_use.agent_cursor",
                reason: ConfigReason::NotBoolean,
            })?;
        }
        if let Some(value) = object.get("app_use") {
            computer_use.app_use = match value.as_str() {
                Some("background") => AppUse::Background,
                Some("foreground") => AppUse::Foreground,
                _ => {
                    return Err(ConfigError {
                        field: "computer_use.app_use",
                        reason: ConfigReason::NotOneOf(AppUse::ALLOWED),
                    })
                }
            };
        }
    }
    Ok(Config {
        health,
        computer_use,
    })
}

/// Check a `health` object from a settings file. Its two members are former
/// threshold settings: accepted so existing files load, with their values
/// ignored. Anything else in it is still refused, so a typo is not silently
/// dropped.
fn check_former_health_settings(value: &serde_json::Value) -> Result<(), ConfigError> {
    let obj = value.as_object().ok_or(ConfigError {
        field: "health",
        reason: ConfigReason::HealthNotObject,
    })?;
    const ACCEPTED: &[&str] = &["dispatch_heartbeat_stale_ms", "queue_age_stale_ms"];
    for key in obj.keys() {
        if !ACCEPTED.contains(&key.as_str()) {
            return Err(ConfigError {
                field: "health",
                reason: ConfigReason::UnknownMember(key.clone()),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_key_is_refused_by_name_with_the_new_one_in_the_message() {
        let error = parse_config(r#"{"health":{"action_age_stale_ms":30000}}"#).unwrap_err();
        assert_eq!(error.to_string(), "health.action_age_stale_ms was renamed to health.queue_age_stale_ms; it now budgets the oldest queued age only");
        assert!(parse_config(r#"{"health":{"in_flight_age_stale_ms":30000}}"#).is_err());
    }

    #[test]
    fn defaults_are_2000_and_30000() {
        assert_eq!(DEFAULT_DISPATCH_HEARTBEAT_STALE_MS, 2000);
        assert_eq!(DEFAULT_QUEUE_AGE_STALE_MS, 30000);
        assert_eq!(
            HealthConfig::DEFAULT,
            HealthConfig {
                dispatch_heartbeat_stale_ms: 2000,
                queue_age_stale_ms: 30000,
                in_flight_age_stale_ms: 30000,
            }
        );
    }

    #[test]
    fn absent_health_uses_defaults() {
        let cfg = parse_config(r#"{"other": 1}"#).unwrap();
        assert_eq!(cfg.health, HealthConfig::DEFAULT);
    }

    #[test]
    fn empty_object_uses_defaults() {
        let cfg = parse_config("{}").unwrap();
        assert_eq!(cfg.health, HealthConfig::DEFAULT);
    }

    /// The thresholds used to be settings. A file that still names them, with
    /// any value, loads with the fixed thresholds.
    #[test]
    fn former_threshold_settings_load_and_are_ignored() {
        for text in [
            r#"{"health": {"dispatch_heartbeat_stale_ms": 5000}}"#,
            r#"{"health": {"queue_age_stale_ms": 70000}}"#,
            r#"{"health": {"dispatch_heartbeat_stale_ms": 3000, "queue_age_stale_ms": 45000}}"#,
            r#"{"health": {"dispatch_heartbeat_stale_ms": 0, "queue_age_stale_ms": -1}}"#,
            r#"{"health": {"dispatch_heartbeat_stale_ms": "2000", "queue_age_stale_ms": 23.5}}"#,
            r#"{"health": {"dispatch_heartbeat_stale_ms": 18446744073709551615}}"#,
            r#"{
                // line comment
                "health": {
                    "dispatch_heartbeat_stale_ms": 1234, /* block */
                    "queue_age_stale_ms": 5678,
                }
            }"#,
        ] {
            let cfg = parse_config(text).unwrap_or_else(|error| panic!("{text}: {error}"));
            assert_eq!(cfg.health, HealthConfig::DEFAULT, "{text}");
        }
    }

    #[test]
    fn health_not_object_rejected() {
        let err = parse_config(r#"{"health": 2000}"#).unwrap_err();
        assert_eq!(err.reason, ConfigReason::HealthNotObject);

        let err = parse_config(r#"{"health": [1, 2]}"#).unwrap_err();
        assert_eq!(err.reason, ConfigReason::HealthNotObject);

        let err = parse_config(r#"{"health": "fast"}"#).unwrap_err();
        assert_eq!(err.reason, ConfigReason::HealthNotObject);

        let err = parse_config(r#"{"health": null}"#).unwrap_err();
        assert_eq!(err.reason, ConfigReason::HealthNotObject);
    }

    #[test]
    fn unknown_member_rejected() {
        let err = parse_config(r#"{"health": {"heartbeat_ms": 2000}}"#).unwrap_err();
        assert_eq!(
            err.reason,
            ConfigReason::UnknownMember("heartbeat_ms".to_string())
        );

        let err = parse_config(r#"{"health": {"dispatch_heartbeat_stale_ms": 2000, "extra": 1}}"#)
            .unwrap_err();
        assert_eq!(err.reason, ConfigReason::UnknownMember("extra".to_string()));
    }

    #[test]
    fn malformed_json_rejected() {
        let err = parse_config(r#"{"health": {"dispatch_heartbeat_stale_ms": 2000,}"#).unwrap_err();
        // Trailing comma inside the object is stripped by subc_jsonc, but the
        // outer document is still missing a closing brace, so it is malformed.
        assert!(matches!(err.reason, ConfigReason::Malformed(_)));
    }

    #[test]
    fn top_level_not_object_rejected() {
        let err = parse_config(r#"2000"#).unwrap_err();
        assert_eq!(err.reason, ConfigReason::TopLevelNotObject);

        let err = parse_config(r#"[1, 2, 3]"#).unwrap_err();
        assert_eq!(err.reason, ConfigReason::TopLevelNotObject);
    }
}
