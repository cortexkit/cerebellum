use std::{collections::BTreeMap, sync::OnceLock};

use cerebellum_ability_host::{InvokeError, TrapKind};
use serde_json::{json, Value};

use super::{cap, grant_required, guest_failed, refusal, Failure};
use crate::ability_grants::{GuardRefusal, InvocationGuard};
use crate::ability_runtime::SeamOutcome;

#[cfg(test)]
mod tests;

pub(in crate::ability_runtime) const MAX_REPLY_BYTES: usize = 1 << 20;

#[derive(Debug)]
pub(in crate::ability_runtime) struct Ending {
    pub code: &'static str,
    pub failure: Failure,
}

impl Ending {
    pub fn from_code(code: &'static str) -> Self {
        let failure = match code {
            "ability_grant_required" => grant_required(),
            "cancelled" | "ability_suppressed" => Failure::Stopped,
            _ => refusal(code),
        };
        Self { code, failure }
    }

    pub fn invalid(field: &str, reason: &str) -> Self {
        Self {
            code: "ability_request_invalid",
            failure: Failure::Reply(json!({"outcome":"ability_request_invalid",
                "detail":{"field":field,"reason":reason}})),
        }
    }

    pub fn out_of_reach(kind: &str) -> Self {
        let mut reply = json!({"outcome":"ability_out_of_reach","detail":{"kind":kind}});
        if kind == "site" {
            reply["remedy"] = json!("Use a site allowed for this ability, or review its site access in this Fonso's settings.");
        }
        Self::host_reply("ability_out_of_reach", reply)
    }

    fn host_reply(code: &'static str, reply: Value) -> Self {
        Self {
            code,
            failure: Failure::Reply(reply),
        }
    }

    pub fn browser_launch(refusal: &Value) -> Self {
        let outcome = refusal["outcome"].as_str().unwrap_or("internal_failure");
        // Keep the diagnostic words, not the direct launch reply's profile,
        // executable or session identifiers.
        let mut detail = json!({"kind": "browser_launch"});
        for key in ["reason_code", "stage", "cause"] {
            if let Some(word) = refusal["detail"][key]
                .as_str()
                .or_else(|| refusal[key].as_str())
            {
                detail[key] = json!(word);
            }
        }
        if let Some(stage) = crate::browser_launch::diagnostics::Stage::from_reply(refusal) {
            detail["launch_stage"] = json!(stage);
        }
        let remedy = refusal["remedy"].as_str().unwrap_or(match outcome {
            "executable_missing" if refusal["reason"] == crate::browser_choice::launch::OFF_MESSAGE =>
                "Turn on Fonso browser in Settings, then restart Browser and Computer Use with `ck module restart cerebellum`.",
            "executable_missing" => "Check that the configured browser is installed.",
            "browser_launch_unsupported" => "Use a build of Browser and Computer Use that supports starting a browser on this computer.",
            "identity_unverifiable" | "executable_identity_mismatch" => "Check the browser installation before trying again.",
            "profile_busy" | "resource_busy" => "Wait for the other browser session to close before trying again.",
            "launch_cancelled" => "If you still need the result, start a new call.",
            _ => "Try again. If the browser still cannot start, ask an operator to check Browser and Computer Use health.",
        });
        Self::host_reply(
            "ability_failed",
            json!({"outcome":outcome,"detail":detail,"remedy":remedy}),
        )
    }
}

impl From<GuardRefusal> for Ending {
    fn from(reason: GuardRefusal) -> Self {
        if GuardRefusal::is_mail_code(reason.code()) {
            Self {
                code: reason.code(),
                failure: reason.into(),
            }
        } else {
            Self::from_code(reason.code())
        }
    }
}

#[derive(Debug)]
pub(in crate::ability_runtime) enum Answer {
    Ok(Value),
    Error(Value),
    Abort(Ending),
}

impl Answer {
    pub fn error(code: &str, message: &str) -> Self {
        Self::Error(json!({"code":code,"message":cap(message)}))
    }

    pub fn bytes(&self) -> Result<Vec<u8>, Ending> {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "lowercase")]
        enum Envelope<'a> {
            Ok(&'a Value),
            Error(&'a Value),
        }
        let envelope = match self {
            Self::Ok(value) => Envelope::Ok(value),
            Self::Error(value) => Envelope::Error(value),
            Self::Abort(_) => unreachable!("an abort has no guest envelope"),
        };
        let bytes = serde_json::to_vec(&envelope).expect("JSON values serialize");
        if bytes.len() > MAX_REPLY_BYTES {
            return Err(Ending::from_code("ability_output_too_large"));
        }
        Ok(bytes)
    }
}

const INNER_CONSENT_PENDING: &str = "consent_pending";
// The vocabulary defines which actions can return these terminal successes.
// Treating a completed action as an error can make a guest repeat an action
// that already happened. The schema encodes membership, not success polarity.
const INNER_ORDINARY: &[&str] = &[
    "ok",
    "completed",
    "launched",
    "already_running",
    "predicate_satisfied",
];
// The consent seam emits this reply directly, outside the browser result schema.
const BROWSER_SEAM_REFUSALS: &[&str] = &["not_started"];

#[derive(Clone, Copy)]
pub(in crate::ability_runtime) enum Vocabulary<'a> {
    Computer(&'a str),
    Browser,
}

impl Vocabulary<'_> {
    fn outcomes(self) -> &'static [String] {
        static BROWSER: OnceLock<Vec<String>> = OnceLock::new();
        static COMPUTER: OnceLock<BTreeMap<String, Vec<String>>> = OnceLock::new();
        match self {
            Self::Browser => BROWSER.get_or_init(|| {
                let mut outcomes = words(&crate::browser::browser_result_outcome_schema()["enum"]);
                outcomes.extend(words(&crate::browser::bounded_call_reply_schema()["properties"]["outcome"]["enum"]));
                outcomes.extend(BROWSER_SEAM_REFUSALS.iter().map(|word| (*word).to_owned()));
                outcomes.sort_unstable();
                outcomes.dedup();
                outcomes
            }),
            Self::Computer(capability) => COMPUTER
                .get_or_init(|| {
                    use cerebellum_computer::platform::vocabulary::COMPUTER_ACTION_VOCABULARY_ARTIFACT;
                    let artifact: Value = serde_json::from_slice(COMPUTER_ACTION_VOCABULARY_ARTIFACT)
                        .expect("frozen vocabulary is valid JSON");
                    artifact["rows"].as_array().expect("frozen vocabulary rows")
                        .iter().map(|row| (
                            row["capability_id"].as_str().expect("frozen capability id").to_owned(),
                            words(&row["result_schema"]["properties"]["outcome"]["enum"]),
                        )).collect()
                })
                .get(capability)
                .map_or(&[], Vec::as_slice),
        }
    }

    fn inner_refusals(self) -> impl Iterator<Item = &'static str> {
        self.outcomes()
            .iter()
            .map(String::as_str)
            .filter(|word| *word != INNER_CONSENT_PENDING && !INNER_ORDINARY.contains(word))
    }

    fn classify(self, outcome: &str) -> Option<OutcomeClass> {
        Some(if self.inner_refusals().any(|word| word == outcome) {
            OutcomeClass::Refusal
        } else if !self.outcomes().iter().any(|word| word == outcome) {
            return None;
        } else if outcome == INNER_CONSENT_PENDING {
            OutcomeClass::Consent
        } else {
            OutcomeClass::Ordinary
        })
    }
}

fn words(values: &Value) -> Vec<String> {
    let mut outcomes: Vec<_> = values
        .as_array()
        .expect("outcome enum")
        .iter()
        .map(|value| value.as_str().expect("outcome word").to_owned())
        .collect();
    outcomes.sort_unstable();
    outcomes.dedup();
    outcomes
}

#[derive(Debug, PartialEq, Eq)]
enum OutcomeClass {
    Consent,
    Ordinary,
    Refusal,
}

pub(in crate::ability_runtime) fn seam(
    outcome: SeamOutcome,
    vocabulary: Vocabulary<'_>,
    kind: &str,
) -> Answer {
    match outcome {
        SeamOutcome::Reply { value, .. } => {
            let code = value["outcome"].as_str().unwrap_or_default();
            match vocabulary.classify(code) {
                Some(OutcomeClass::Ordinary) => Answer::Ok(value),
                Some(OutcomeClass::Consent) => Answer::Abort(Ending {
                    code: "ability_consent_pending",
                    failure: Failure::Reply(value),
                }),
                Some(OutcomeClass::Refusal) => inner_refusal(vocabulary, value),
                None => Answer::Abort(Ending::invalid("outcome", "unclassified_outcome")),
            }
        }
        SeamOutcome::RouteError(error) => Answer::error(&error.code, &error.message),
        SeamOutcome::Suppressed => Answer::Abort(Ending::from_code("ability_suppressed")),
        SeamOutcome::OutOfReach => Answer::Abort(Ending::out_of_reach(kind)),
        SeamOutcome::GuardRefused(reason) => Answer::Abort(reason.into()),
    }
}

fn inner_refusal(vocabulary: Vocabulary<'_>, mut value: Value) -> Answer {
    let code = value["outcome"].as_str().unwrap_or_default();
    // These are host decisions, not recoverable errors from a browser action.
    if matches!(vocabulary, Vocabulary::Browser) {
        const SITE: &str = "Check whether this Fonso has permission to use the site.";
        let terminal = match code {
            "authorization_denied" => Some(("authorization_denied", SITE)),
            "consent_unavailable" => Some(("consent_unavailable", SITE)),
            "action_deadline_exceeded" => Some((
                "action_deadline_exceeded",
                "Try again with less work in one call or a longer call timeout.",
            )),
            _ => None,
        };
        if let Some((code, remedy)) = terminal {
            if value["remedy"].as_str().is_none() {
                value["remedy"] = json!(remedy);
            }
            return Answer::Abort(Ending::host_reply(code, value));
        }
    }
    Answer::error(
        code,
        value["remedy"]
            .as_str()
            .or_else(|| value["reason"].as_str())
            .or_else(|| value["detail"]["reason"].as_str())
            .unwrap_or(code),
    )
}

pub(in crate::ability_runtime) fn envelope(bytes: &[u8]) -> Result<Value, Failure> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|_| refusal("ability_abi_violation"))?;
    if let Some(ok) = value.get("ok") {
        return Ok(ok.clone());
    }
    match (
        value["error"]["code"].as_str(),
        value["error"]["message"].as_str(),
    ) {
        (Some(code), Some(message)) => Err(guest_failed(code, message)),
        _ => Err(refusal("ability_abi_violation")),
    }
}

pub(in crate::ability_runtime) fn failed(
    error: InvokeError,
    ending: Option<Ending>,
    guard: &InvocationGuard,
) -> Failure {
    if error == InvokeError::Cancelled {
        return Failure::Stopped;
    }
    if let Some(reason) = guard.grant_loss() {
        return reason.into();
    }
    match error {
        InvokeError::Aborted { code } => match ending {
            Some(ending) if ending.code == code => ending.failure,
            _ if code == "ability_suppressed" || code == "cancelled" => Failure::Stopped,
            _ => refusal(&code),
        },
        InvokeError::Trapped { kind } => {
            let trap = match kind {
                TrapKind::Wasm(code) => code.trap_message(),
                TrapKind::Runtime => "runtime",
            };
            Failure::Reply(json!({"outcome":"ability_trapped","detail":{"trap":trap}}))
        }
        other => refusal(other.code()),
    }
}
