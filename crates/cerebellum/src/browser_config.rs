//! Browser-plane configuration parsing kept out of the shared substrate.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

// Each renderer step gets at most the 30s budget already used by computer.wait.
// Launch may use the same budget to reach its pipe handshake. Teardown gets
// two 5s windows (grace and exit observation), matching the shipped defaults:
// it must not turn a failed launch or close into another full action wait.
pub(crate) const MAX_ACTION_DEADLINE_MS: u64 = 30_000;
pub(crate) const MAX_LAUNCH_DEADLINE_MS: u64 = MAX_ACTION_DEADLINE_MS;
pub(crate) const MAX_TERMINATION_DEADLINE_MS: u64 = 5_000;
#[cfg(all(windows, windows_agent_browser_reviewed))]
pub(crate) use crate::windows_launch::discovery::CHROME_PUBLISHER;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BrowserMode {
    #[default]
    Off,
    Automatic,
}

pub(crate) struct ParsedBrowserConfig {
    pub(crate) mode: BrowserMode,
    pub(crate) config: BrowserConfig,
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
    AboveDeadlineCap { cap_ms: u64 },
    PathNotAbsolute,
    ExpectedIdentityRequired,
    ExecutableProbeFailed(String),
    BelowSettlementQuietWindow { quiet_ms: u64 },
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
            Self::AboveDeadlineCap { .. } => "above_deadline_cap",
            Self::PathNotAbsolute => "path_not_absolute",
            Self::ExpectedIdentityRequired => "expected_identity_required",
            Self::ExecutableProbeFailed(_) => "executable_probe_failed",
            Self::BelowSettlementQuietWindow { .. } => "below_settlement_quiet_window",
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
            | Self::AboveDeadlineCap { .. }
            | Self::PathNotAbsolute
            | Self::ExpectedIdentityRequired
            | Self::BelowSettlementQuietWindow { .. } => None,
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
            BrowserConfigReason::AboveDeadlineCap { cap_ms } => {
                write!(f, "{}: deadline must not exceed {cap_ms}ms", self.field)
            }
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
            BrowserConfigReason::BelowSettlementQuietWindow { quiet_ms } => write!(
                f,
                "{}: must exceed {quiet_ms}ms, the network-quiet window a navigation \
                 must observe before it can settle; at or below it, wait=\"settle\" \
                 could never succeed on any page",
                self.field
            ),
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

pub(crate) fn parse_browser_config_value(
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
    const ACCEPTED: &[&str] = &[
        "mode",
        "executable_path",
        "expected_identity",
        "launch_handshake_deadline_ms",
        "termination_grace_period_ms",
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
        launch_handshake_deadline_ms: bounded_deadline_ms(
            object,
            "launch_handshake_deadline_ms",
            MAX_LAUNCH_DEADLINE_MS,
        )?,
        termination_grace_period_ms: bounded_deadline_ms(
            object,
            "termination_grace_period_ms",
            MAX_TERMINATION_DEADLINE_MS,
        )?,
        browser_idle_timeout_ms: required_positive_ms(object, "browser_idle_timeout_ms")?,
        browser_exit_observation_deadline_ms: bounded_deadline_ms(
            object,
            "browser_exit_observation_deadline_ms",
            MAX_TERMINATION_DEADLINE_MS,
        )?,
        navigation_settle_deadline_ms: settle_deadline_ms(object)?,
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

/// The settle deadline, refused when it cannot reach the quiet window.
///
/// Settlement needs `QUIET_MS` of network silence after load, and the drive
/// loop runs only while the clock is before the deadline. A deadline that does
/// not exceed the quiet window therefore makes `wait: "settle"` unable to
/// succeed on any page -- not slow, IMPOSSIBLE, and silently so: every
/// navigation returns not_settled with nothing to say why.
///
/// Refused here rather than documented, because a validator that accepts a
/// value which disables a capability leaves the next person to discover it the
/// hard way.
fn settle_deadline_ms(object: &Map<String, Value>) -> Result<u64, BrowserConfigError> {
    let value = bounded_deadline_ms(
        object,
        "navigation_settle_deadline_ms",
        MAX_ACTION_DEADLINE_MS,
    )?;
    if value <= crate::browser::QUIET_MS {
        return Err(BrowserConfigError {
            field: "browser.navigation_settle_deadline_ms".to_string(),
            reason: BrowserConfigReason::BelowSettlementQuietWindow {
                quiet_ms: crate::browser::QUIET_MS,
            },
        });
    }
    Ok(value)
}

fn required_positive_ms(
    object: &Map<String, Value>,
    member: &str,
) -> Result<u64, BrowserConfigError> {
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

fn bounded_deadline_ms(
    object: &Map<String, Value>,
    member: &str,
    cap_ms: u64,
) -> Result<u64, BrowserConfigError> {
    let value = required_positive_ms(object, member)?;
    if value > cap_ms {
        return Err(BrowserConfigError {
            field: format!("browser.{member}"),
            reason: BrowserConfigReason::AboveDeadlineCap { cap_ms },
        });
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> String {
        r#"{
            "browser": {
                "launch_handshake_deadline_ms": 1000,
                "termination_grace_period_ms": 2000,
                "browser_idle_timeout_ms": 3000,
                "browser_exit_observation_deadline_ms": 4000,
                "navigation_settle_deadline_ms": 5000
            }
        }"#
        .to_string()
    }

    #[test]
    fn deadlines_above_caps_are_refused_with_field_and_cap() {
        for (member, cap_ms) in [
            ("launch_handshake_deadline_ms", 30_000),
            ("termination_grace_period_ms", 5_000),
            ("browser_exit_observation_deadline_ms", 5_000),
            ("navigation_settle_deadline_ms", 30_000),
        ] {
            let mut value: Value = serde_json::from_str(&configured()).unwrap();
            value["browser"][member] = serde_json::json!(cap_ms);
            parse_browser_config(&value.to_string()).expect("cap itself must load");
            for above in [cap_ms + 1, u64::MAX] {
                value["browser"][member] = serde_json::json!(above);
                let error =
                    parse_browser_config(&value.to_string()).expect_err("never clamp a deadline");
                assert_eq!(error.field, format!("browser.{member}"));
                assert_eq!(
                    error.reason,
                    BrowserConfigReason::AboveDeadlineCap { cap_ms }
                );
                assert_eq!(error.reason.reason_code(), "above_deadline_cap");
                assert!(error.to_string().contains(&format!("{cap_ms}ms")));
                assert!(error.to_string().contains(member));
            }
        }
    }

    #[test]
    fn default_browser_deadlines_load_unchanged() {
        let config = parse_browser_config(
            r#"{"browser":{
            "launch_handshake_deadline_ms":10000,
            "termination_grace_period_ms":5000,
            "browser_idle_timeout_ms":60000,
            "browser_exit_observation_deadline_ms":5000,
            "navigation_settle_deadline_ms":30000
        }}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(config.launch_handshake_deadline_ms, 10_000);
        assert_eq!(config.termination_grace_period_ms, 5_000);
        assert_eq!(config.browser_idle_timeout_ms, 60_000);
        assert_eq!(config.browser_exit_observation_deadline_ms, 5_000);
        assert_eq!(config.navigation_settle_deadline_ms, 30_000);
    }

    #[test]
    fn absence_and_misspelling_are_both_unconfigured() {
        assert_eq!(parse_browser_config("{}").unwrap(), None);
        assert_eq!(parse_browser_config(r#"{"browsers": {}}"#).unwrap(), None);
    }

    #[test]
    fn a_present_browser_member_is_complete_and_closed() {
        let parsed = parse_browser_config(&configured()).unwrap().unwrap();
        assert_eq!(parsed.browser_idle_timeout_ms, 3000);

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
    fn every_duration_is_required_and_positive() {
        let members = [
            "launch_handshake_deadline_ms",
            "termination_grace_period_ms",
            "browser_idle_timeout_ms",
            "browser_exit_observation_deadline_ms",
            "navigation_settle_deadline_ms",
        ];
        for member in members {
            let mut missing: Value = serde_json::from_str(&configured()).unwrap();
            missing["browser"].as_object_mut().unwrap().remove(member);
            assert_eq!(
                parse_browser_config(&missing.to_string())
                    .unwrap_err()
                    .reason,
                BrowserConfigReason::MissingMember
            );
            for (value, reason) in [
                (serde_json::json!(0), BrowserConfigReason::NotPositive),
                (serde_json::json!(-1), BrowserConfigReason::NotPositive),
                (serde_json::json!(1.5), BrowserConfigReason::NotInteger),
                (serde_json::json!("1"), BrowserConfigReason::NotInteger),
            ] {
                let mut invalid: Value = serde_json::from_str(&configured()).unwrap();
                invalid["browser"][member] = value;
                assert_eq!(
                    parse_browser_config(&invalid.to_string())
                        .unwrap_err()
                        .reason,
                    reason
                );
            }
        }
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

#[cfg(test)]
mod settle_deadline_tests {
    use super::*;

    /// A settle deadline at or below the quiet window cannot ever settle.
    ///
    /// Settlement requires `QUIET_MS` of network silence AFTER load, and the
    /// drive loop runs only while the clock is before the deadline. So a
    /// deadline that does not exceed the quiet window leaves `wait: "settle"`
    /// structurally unable to succeed: every navigation returns not_settled, on
    /// every page, forever, with nothing in the logs to say why.
    ///
    /// Rejected at parse rather than documented, because a validator that
    /// accepts a value which disables a capability is a footgun the next person
    /// steps on for the same reason this one existed.
    #[test]
    fn a_settle_deadline_that_cannot_reach_the_quiet_window_is_refused() {
        let with = |ms: u64| {
            format!(
                r#"{{"browser":{{
                    "launch_handshake_deadline_ms": 10000,
                    "termination_grace_period_ms": 5000,
                    "browser_idle_timeout_ms": 60000,
                    "browser_exit_observation_deadline_ms": 5000,
                    "navigation_settle_deadline_ms": {ms}
                }}}}"#
            )
        };

        let quiet = crate::browser::QUIET_MS;

        let refused = parse_browser_config(&with(quiet)).expect_err("equal to the quiet window");
        assert_eq!(refused.field, "browser.navigation_settle_deadline_ms");

        parse_browser_config(&with(quiet - 1)).expect_err("below the quiet window");
        parse_browser_config(&with(1)).expect_err("far below the quiet window");

        // Above it is accepted: the check must not refuse everything, which
        // would pass this test while making the browser unconfigurable.
        let accepted = parse_browser_config(&with(quiet + 1))
            .expect("above the quiet window parses")
            .expect("a browser section is present");
        assert_eq!(accepted.navigation_settle_deadline_ms, quiet + 1);
    }
}
