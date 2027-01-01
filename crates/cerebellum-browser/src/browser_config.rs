//! Browser-plane configuration parsing kept out of the shared substrate.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserSurface {
    NotConfigured,
    Refused(BrowserConfigError),
    Available(BrowserConfig),
}

#[doc(hidden)]
#[cfg(any(test, browser_fixtures))]
pub fn short_test_browser_config() -> BrowserConfig {
    BrowserConfig {
        executable_path: None,
        expected_identity: None,
        launch_handshake_deadline_ms: 100,
        termination_grace_period_ms: 100,
        browser_idle_timeout_ms: 30_000,
        browser_exit_observation_deadline_ms: 100,
        navigation_settle_deadline_ms: 100,
    }
}

#[doc(hidden)]
pub fn browser_build_admits() -> bool {
    #[cfg(browser_fixtures)]
    std::hint::black_box(crate::FIXTURES_MARKER);
    cfg!(any(target_os = "macos", target_os = "linux"))
        || (cfg!(all(windows, windows_agent_browser_reviewed))
            && WINDOWS_AGENT_BROWSER_REVIEW.is_some_and(|revision| !revision.trim().is_empty()))
}

pub(crate) const WINDOWS_AGENT_BROWSER_REVIEW: Option<&str> =
    option_env!("CEREBELLUM_WINDOWS_AGENT_BROWSER_REVIEW_REVISION");

// Each renderer step gets at most the 30s budget already used by computer.wait.
// Launch may use the same budget to reach its pipe handshake. Teardown gets
// two 5s windows (grace and exit observation), matching the shipped defaults:
// it must not turn a failed launch or close into another full action wait.
#[doc(hidden)]
pub const MAX_ACTION_DEADLINE_MS: u64 = 30_000;
#[doc(hidden)]
pub const MAX_LAUNCH_DEADLINE_MS: u64 = MAX_ACTION_DEADLINE_MS;
#[doc(hidden)]
pub const MAX_TERMINATION_DEADLINE_MS: u64 = 5_000;

// The browser's time limits are fixed. They used to be settings, so settings
// files may still name them; those values are accepted and ignored.
//
// Starting gets 20s on every system: a cold start of real Chrome on Windows can
// need more than 10s, and a longer limit only delays a refusal.
#[doc(hidden)]
pub const LAUNCH_HANDSHAKE_DEADLINE_MS: u64 = 20_000;
#[doc(hidden)]
pub const TERMINATION_GRACE_PERIOD_MS: u64 = 5_000;
#[doc(hidden)]
pub const BROWSER_EXIT_OBSERVATION_DEADLINE_MS: u64 = 5_000;
#[doc(hidden)]
pub const NAVIGATION_SETTLE_DEADLINE_MS: u64 = 10_000;

// Settlement needs QUIET_MS of network silence after load, so a settle limit at
// or below it could never succeed on any page. The other limits stay within
// the caps the former settings enforced.
const _: () = assert!(
    NAVIGATION_SETTLE_DEADLINE_MS > crate::browser::QUIET_MS
        && NAVIGATION_SETTLE_DEADLINE_MS <= MAX_ACTION_DEADLINE_MS
        && LAUNCH_HANDSHAKE_DEADLINE_MS <= MAX_LAUNCH_DEADLINE_MS
        && TERMINATION_GRACE_PERIOD_MS <= MAX_TERMINATION_DEADLINE_MS
        && BROWSER_EXIT_OBSERVATION_DEADLINE_MS <= MAX_TERMINATION_DEADLINE_MS
);
#[cfg(all(windows, windows_agent_browser_reviewed))]
#[doc(hidden)]
pub use crate::windows_launch::discovery::CHROME_PUBLISHER;

/// "Close an unused browser after (minutes)", in whole minutes: 10 by default, at most
/// a day.
#[doc(hidden)]
pub const DEFAULT_IDLE_TIMEOUT_MINUTES: u64 = 10;
#[doc(hidden)]
pub const MAX_IDLE_TIMEOUT_MINUTES: u64 = 24 * 60;
const MS_PER_MINUTE: u64 = 60_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)]
pub enum BrowserMode {
    #[default]
    Off,
    Automatic,
}

#[doc(hidden)]
pub struct ParsedBrowserConfig {
    #[doc(hidden)]
    pub mode: BrowserMode,
    #[doc(hidden)]
    pub config: BrowserConfig,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserConfig {
    pub executable_path: Option<PathBuf>,
    pub expected_identity: Option<String>,
    pub launch_handshake_deadline_ms: u64,
    pub termination_grace_period_ms: u64,
    pub browser_idle_timeout_ms: u64,
    pub browser_exit_observation_deadline_ms: u64,
    pub navigation_settle_deadline_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserConfigError {
    pub field: String,
    pub reason: BrowserConfigReason,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserConfigReason {
    Malformed(String),
    NotObject,
    UnknownMember(String),
    MissingMember,
    WrongType,
    NotOneOf,
    NotInteger,
    NotPositive,
    OutOfRange,
    PathNotAbsolute,
    ExpectedIdentityRequired,
    ExecutableProbeFailed(String),
}

impl BrowserConfigReason {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::Malformed(_) => "malformed",
            Self::NotObject => "not_object",
            Self::UnknownMember(_) => "unknown_member",
            Self::MissingMember => "missing_member",
            Self::WrongType => "wrong_type",
            Self::NotOneOf => "not_one_of",
            Self::NotInteger => "not_integer",
            Self::NotPositive => "not_positive",
            Self::OutOfRange => "out_of_range",
            Self::PathNotAbsolute => "path_not_absolute",
            Self::ExpectedIdentityRequired => "expected_identity_required",
            Self::ExecutableProbeFailed(_) => "executable_probe_failed",
        }
    }

    pub fn detail(&self) -> Option<&str> {
        match self {
            Self::Malformed(detail)
            | Self::UnknownMember(detail)
            | Self::ExecutableProbeFailed(detail) => Some(detail),
            Self::NotObject
            | Self::MissingMember
            | Self::WrongType
            | Self::NotOneOf
            | Self::NotInteger
            | Self::NotPositive
            | Self::OutOfRange
            | Self::PathNotAbsolute
            | Self::ExpectedIdentityRequired => None,
        }
    }
}

impl std::fmt::Display for BrowserConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.reason {
            BrowserConfigReason::Malformed(reason) => write!(f, "{}: {reason}", self.field),
            BrowserConfigReason::NotObject => write!(f, "{}: expected a JSON object", self.field),
            BrowserConfigReason::UnknownMember(member) => {
                write!(f, "{}: unknown member `{member}`", self.field)
            }
            BrowserConfigReason::MissingMember => {
                write!(f, "{}: required member is missing", self.field)
            }
            BrowserConfigReason::WrongType => write!(f, "{}: value has the wrong type", self.field),
            BrowserConfigReason::NotOneOf => write!(f, "{}: expected automatic or off", self.field),
            BrowserConfigReason::NotInteger => {
                write!(f, "{}: expected a positive integer", self.field)
            }
            BrowserConfigReason::NotPositive => {
                write!(f, "{}: value must be greater than zero", self.field)
            }
            BrowserConfigReason::OutOfRange => write!(f, "{}: value exceeds u64", self.field),
            BrowserConfigReason::PathNotAbsolute => {
                write!(f, "{}: expected an absolute path", self.field)
            }
            BrowserConfigReason::ExpectedIdentityRequired => write!(
                f,
                "browser.expected_identity: required when browser.executable_path is set"
            ),
            BrowserConfigReason::ExecutableProbeFailed(reason) => {
                write!(
                    f,
                    "browser.executable_path: executable identity probe failed: {reason}"
                )
            }
        }
    }
}

impl std::error::Error for BrowserConfigError {}

pub fn parse_browser_config(text: &str) -> Result<Option<BrowserConfig>, BrowserConfigError> {
    let stripped = subc_jsonc::jsonc_to_json(text).map_err(|reason| BrowserConfigError {
        field: "config".to_string(),
        reason: BrowserConfigReason::Malformed(reason),
    })?;
    let value: Value = serde_json::from_str(&stripped).map_err(|error| BrowserConfigError {
        field: "config".to_string(),
        reason: BrowserConfigReason::Malformed(error.to_string()),
    })?;
    Ok(parse_browser_config_value(&value)?.map(|parsed| parsed.config))
}

#[doc(hidden)]
pub fn parse_browser_config_value(
    value: &Value,
) -> Result<Option<ParsedBrowserConfig>, BrowserConfigError> {
    let top = value.as_object().ok_or_else(|| BrowserConfigError {
        field: "config".to_string(),
        reason: BrowserConfigReason::NotObject,
    })?;
    top.get("browser").map(parse_browser).transpose()
}

fn parse_browser(value: &Value) -> Result<ParsedBrowserConfig, BrowserConfigError> {
    let object = value.as_object().ok_or_else(|| BrowserConfigError {
        field: "browser".to_string(),
        reason: BrowserConfigReason::NotObject,
    })?;
    // The four time limits are former settings: still accepted so existing
    // files load, but ignored in favour of the fixed limits. The idle timeout
    // in milliseconds is the former form of the minutes setting.
    const ACCEPTED: &[&str] = &[
        "mode",
        "executable_path",
        "expected_identity",
        "launch_handshake_deadline_ms",
        "termination_grace_period_ms",
        "browser_idle_timeout_minutes",
        "browser_idle_timeout_ms",
        "browser_exit_observation_deadline_ms",
        "navigation_settle_deadline_ms",
    ];
    if let Some(member) = object
        .keys()
        .filter(|member| !ACCEPTED.contains(&member.as_str()))
        .min()
    {
        return Err(BrowserConfigError {
            field: "browser".to_string(),
            reason: BrowserConfigReason::UnknownMember(member.clone()),
        });
    }

    let mode = match object.get("mode") {
        None => BrowserMode::Off,
        Some(Value::String(mode)) if mode == "off" => BrowserMode::Off,
        Some(Value::String(mode)) if mode == "automatic" => BrowserMode::Automatic,
        Some(invalid) => {
            return Err(BrowserConfigError {
                field: "browser.mode".into(),
                reason: if invalid.is_string() {
                    BrowserConfigReason::NotOneOf
                } else {
                    BrowserConfigReason::WrongType
                },
            });
        }
    };

    let executable_path = match object.get("executable_path") {
        None => None,
        Some(Value::String(path)) if Path::new(path).is_absolute() => Some(PathBuf::from(path)),
        Some(Value::String(_)) => {
            return Err(BrowserConfigError {
                field: "browser.executable_path".to_string(),
                reason: BrowserConfigReason::PathNotAbsolute,
            });
        }
        Some(_) => {
            return Err(BrowserConfigError {
                field: "browser.executable_path".to_string(),
                reason: BrowserConfigReason::WrongType,
            });
        }
    };
    let expected_identity = parse_expected_identity(object.get("expected_identity"))?;
    if executable_path.is_some() && expected_identity.is_none() {
        return Err(BrowserConfigError {
            field: "browser.expected_identity".to_string(),
            reason: BrowserConfigReason::ExpectedIdentityRequired,
        });
    }

    let config = BrowserConfig {
        executable_path,
        expected_identity,
        launch_handshake_deadline_ms: LAUNCH_HANDSHAKE_DEADLINE_MS,
        termination_grace_period_ms: TERMINATION_GRACE_PERIOD_MS,
        browser_idle_timeout_ms: idle_timeout_ms(object)?,
        browser_exit_observation_deadline_ms: BROWSER_EXIT_OBSERVATION_DEADLINE_MS,
        navigation_settle_deadline_ms: NAVIGATION_SETTLE_DEADLINE_MS,
    };
    Ok(ParsedBrowserConfig { mode, config })
}

#[cfg(not(all(windows, windows_agent_browser_reviewed)))]
fn parse_expected_identity(value: Option<&Value>) -> Result<Option<String>, BrowserConfigError> {
    Ok(match value {
        None => None,
        Some(Value::String(identity)) if !identity.is_empty() => Some(identity.clone()),
        Some(_) => {
            return Err(BrowserConfigError {
                field: "browser.expected_identity".to_string(),
                reason: BrowserConfigReason::WrongType,
            });
        }
    })
}

#[cfg(all(windows, windows_agent_browser_reviewed))]
pub(crate) fn parse_expected_identity(
    value: Option<&Value>,
) -> Result<Option<String>, BrowserConfigError> {
    if let Some(value) = value {
        let table = value.as_object().ok_or_else(|| BrowserConfigError {
            field: "browser.expected_identity".into(),
            reason: BrowserConfigReason::WrongType,
        })?;
        if let Some(key) = table.keys().filter(|key| *key != "windows_publisher").min() {
            return Err(BrowserConfigError {
                field: "browser.expected_identity".into(),
                reason: BrowserConfigReason::UnknownMember(key.clone()),
            });
        }
        match table.get("windows_publisher") {
            Some(Value::String(name)) if name == CHROME_PUBLISHER => {}
            invalid => {
                return Err(BrowserConfigError {
                    field: "browser.expected_identity.windows_publisher".into(),
                    reason: if invalid.is_none() {
                        BrowserConfigReason::MissingMember
                    } else {
                        BrowserConfigReason::WrongType
                    },
                })
            }
        }
    }
    Ok(Some(CHROME_PUBLISHER.into()))
}

/// The idle timeout in milliseconds, from `browser_idle_timeout_minutes`, or
/// from the older `browser_idle_timeout_ms` when the minutes are not set. The
/// older value is rounded up to whole minutes, so a browser never closes
/// sooner than that file asked. Both members are checked when present; the
/// minutes win.
fn idle_timeout_ms(object: &Map<String, Value>) -> Result<u64, BrowserConfigError> {
    let legacy = object
        .contains_key("browser_idle_timeout_ms")
        .then(|| required_positive(object, "browser_idle_timeout_ms"))
        .transpose()?;
    let (member, minutes) = match (object.contains_key("browser_idle_timeout_minutes"), legacy) {
        (true, _) | (false, None) => (
            "browser_idle_timeout_minutes",
            required_positive(object, "browser_idle_timeout_minutes")?,
        ),
        (false, Some(ms)) => ("browser_idle_timeout_ms", ms.div_ceil(MS_PER_MINUTE)),
    };
    minutes
        .checked_mul(MS_PER_MINUTE)
        .ok_or_else(|| BrowserConfigError {
            field: format!("browser.{member}"),
            reason: BrowserConfigReason::OutOfRange,
        })
}

fn required_positive(object: &Map<String, Value>, member: &str) -> Result<u64, BrowserConfigError> {
    let field = format!("browser.{member}");
    let value = object.get(member).ok_or_else(|| BrowserConfigError {
        field: field.clone(),
        reason: BrowserConfigReason::MissingMember,
    })?;
    match value {
        Value::Number(number) => {
            if let Some(value) = number.as_u64() {
                if value == 0 {
                    Err(BrowserConfigError {
                        field,
                        reason: BrowserConfigReason::NotPositive,
                    })
                } else {
                    Ok(value)
                }
            } else if number.is_i64() {
                Err(BrowserConfigError {
                    field,
                    reason: BrowserConfigReason::NotPositive,
                })
            } else if number.as_f64().is_some() {
                Err(BrowserConfigError {
                    field,
                    reason: BrowserConfigReason::NotInteger,
                })
            } else {
                Err(BrowserConfigError {
                    field,
                    reason: BrowserConfigReason::OutOfRange,
                })
            }
        }
        _ => Err(BrowserConfigError {
            field,
            reason: BrowserConfigReason::NotInteger,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> String {
        r#"{
            "browser": {
                "browser_idle_timeout_minutes": 3
            }
        }"#
        .to_string()
    }

    /// The four time limits used to be settings. A file that still names them,
    /// with any value, loads with the fixed limits.
    #[test]
    fn former_time_limit_settings_load_and_are_ignored() {
        let former = [
            "launch_handshake_deadline_ms",
            "termination_grace_period_ms",
            "browser_exit_observation_deadline_ms",
            "navigation_settle_deadline_ms",
        ];
        let fixed = |config: &BrowserConfig| {
            assert_eq!(config.launch_handshake_deadline_ms, 20_000);
            assert_eq!(config.termination_grace_period_ms, 5_000);
            assert_eq!(config.browser_exit_observation_deadline_ms, 5_000);
            assert_eq!(config.navigation_settle_deadline_ms, 10_000);
        };
        fixed(&parse_browser_config(&configured()).unwrap().unwrap());
        for value in [
            serde_json::json!(1),
            serde_json::json!(10_000),
            serde_json::json!(u64::MAX),
            serde_json::json!(0),
            serde_json::json!("1"),
        ] {
            let mut file: Value = serde_json::from_str(&configured()).unwrap();
            for member in former {
                file["browser"][member] = value.clone();
            }
            let config = parse_browser_config(&file.to_string())
                .unwrap_or_else(|error| panic!("{value}: {error}"))
                .unwrap();
            fixed(&config);
            assert_eq!(config.browser_idle_timeout_ms, 180_000);
        }
    }

    #[test]
    fn absence_and_misspelling_are_both_unconfigured() {
        assert_eq!(parse_browser_config("{}").unwrap(), None);
        assert_eq!(parse_browser_config(r#"{"browsers": {}}"#).unwrap(), None);
    }

    #[test]
    fn a_present_browser_member_is_complete_and_closed() {
        let parsed = parse_browser_config(&configured()).unwrap().unwrap();
        assert_eq!(parsed.browser_idle_timeout_ms, 180_000);

        let mut value: Value = serde_json::from_str(&configured()).unwrap();
        value["browser"]["unknown"] = Value::Bool(true);
        let error = parse_browser_config(&value.to_string()).unwrap_err();
        assert_eq!(error.field, "browser");
        assert_eq!(
            error.reason,
            BrowserConfigReason::UnknownMember("unknown".to_string())
        );
    }

    #[test]
    fn the_idle_timeout_is_required_and_positive() {
        let mut missing: Value = serde_json::from_str(&configured()).unwrap();
        missing["browser"]
            .as_object_mut()
            .unwrap()
            .remove("browser_idle_timeout_minutes");
        let error = parse_browser_config(&missing.to_string()).unwrap_err();
        assert_eq!(error.field, "browser.browser_idle_timeout_minutes");
        assert_eq!(error.reason, BrowserConfigReason::MissingMember);
        for member in ["browser_idle_timeout_minutes", "browser_idle_timeout_ms"] {
            for (value, reason) in [
                (serde_json::json!(0), BrowserConfigReason::NotPositive),
                (serde_json::json!(-1), BrowserConfigReason::NotPositive),
                (serde_json::json!(1.5), BrowserConfigReason::NotInteger),
                (serde_json::json!("1"), BrowserConfigReason::NotInteger),
            ] {
                let mut invalid: Value = serde_json::from_str(&configured()).unwrap();
                invalid["browser"][member] = value;
                let error = parse_browser_config(&invalid.to_string()).unwrap_err();
                assert_eq!(error.field, format!("browser.{member}"));
                assert_eq!(error.reason, reason);
            }
        }
    }

    /// The idle timeout used to be set in milliseconds. A file with only that
    /// member keeps working, rounded up to whole minutes; when a file has both,
    /// the minutes win.
    #[test]
    fn a_legacy_idle_timeout_in_milliseconds_rounds_up_to_whole_minutes() {
        let idle = |browser: Value| {
            parse_browser_config(&serde_json::json!({ "browser": browser }).to_string())
                .unwrap()
                .unwrap()
                .browser_idle_timeout_ms
        };
        for (ms, expected_minutes) in [
            (1, 1),
            (59_999, 1),
            (60_000, 1),
            (60_001, 2),
            (600_000, 10),
            (86_400_000, 1_440),
        ] {
            assert_eq!(
                idle(serde_json::json!({"browser_idle_timeout_ms": ms})),
                expected_minutes * 60_000,
                "{ms}ms"
            );
        }
        assert_eq!(
            idle(serde_json::json!({
                "browser_idle_timeout_minutes": 7,
                "browser_idle_timeout_ms": 600_000
            })),
            420_000
        );
        let overflow = parse_browser_config(
            &serde_json::json!({"browser": {"browser_idle_timeout_ms": u64::MAX}}).to_string(),
        )
        .unwrap_err();
        assert_eq!(overflow.field, "browser.browser_idle_timeout_ms");
        assert_eq!(overflow.reason, BrowserConfigReason::OutOfRange);
    }

    #[test]
    fn configured_executable_requires_absolute_pinned_identity() {
        let mut value: Value = serde_json::from_str(&configured()).unwrap();
        value["browser"]["executable_path"] = serde_json::json!("relative/chrome");
        assert_eq!(
            parse_browser_config(&value.to_string()).unwrap_err().reason,
            BrowserConfigReason::PathNotAbsolute
        );
        let absolute_executable = if cfg!(windows) {
            r"C:\Chrome\chrome.exe"
        } else {
            "/Applications/Chrome"
        };
        value["browser"]["executable_path"] = serde_json::json!(absolute_executable);
        if cfg!(all(windows, windows_agent_browser_reviewed)) {
            assert_eq!(
                parse_browser_config(&value.to_string())
                    .unwrap()
                    .unwrap()
                    .expected_identity
                    .as_deref(),
                Some("Google LLC")
            );
            value["browser"]["expected_identity"] =
                serde_json::json!({"windows_publisher": "Google LLC"});
        } else {
            assert_eq!(
                parse_browser_config(&value.to_string()).unwrap_err().reason,
                BrowserConfigReason::ExpectedIdentityRequired
            );
            value["browser"]["expected_identity"] = serde_json::json!("com.example.Chrome");
        }
        assert!(parse_browser_config(&value.to_string()).is_ok());
    }
}
