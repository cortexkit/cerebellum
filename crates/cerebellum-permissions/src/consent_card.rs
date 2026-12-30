//! Consent rendering keeps display choices and the answer schema in agreement.
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::time::Duration;

pub mod offer;
pub mod words;
pub use words::{Fonso, Name, Phrase, Said};

/// How long a login consent card (`browser.capture_login`,
/// `browser.import_login`) stays open on the person's phone.
///
/// Thirty minutes, the span a browser origin grant card stays open
/// (`management::PHONE_CONSENT_DEADLINE`), because a person takes minutes to
/// notice a phone prompt and a shorter card shows them an "expired, retry"
/// note instead of the question. The call that files the card waits for only
/// part of this (`computer_grants::CONSENT_PARK_LIMIT`); an answer that
/// arrives after the call returned is remembered for the agent's retry.
pub const LOGIN_CARD_LIFETIME: Duration = Duration::from_secs(30 * 60);

/// Cingulate counts Unicode scalar values, not bytes, and rejects the whole
/// request if any option label exceeds this limit. Option details are uncapped.
pub const MAX_OPTION_LABEL_CHARS: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Effect {
    Grant,
    Decline,
}

#[derive(Serialize)]
pub struct ConsentOption {
    id: String,
    label: Said,
    effect: Effect,
    /// A sentence shown under the label explaining what choosing it allows.
    /// The code asking for consent records the grant's ceiling and duration by
    /// option id; display text does not decide what is authorized.
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<Said>,
    #[serde(skip_serializing_if = "Option::is_none")]
    group: Option<&'static str>,
    /// The label for an app that can't have `grant` signed.
    #[serde(skip_serializing_if = "Option::is_none")]
    local_label: Option<Said>,
    /// A permission that the person's device signs when they take this choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    grant: Option<Value>,
}

#[derive(Serialize)]
pub struct DeclineOption {
    id: String,
    label: Said,
    effect: Effect,
}

impl ConsentOption {
    pub fn grant(id: impl Into<String>, label: impl Into<Said>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            effect: Effect::Grant,
            detail: None,
            group: None,
            local_label: None,
            grant: None,
        }
    }
    /// Offer the choice as a signed permission. Approvals takes the two only together.
    pub(crate) fn signed(mut self, grant: Value, local_label: impl Into<Said>) -> Self {
        self.grant = Some(grant);
        self.local_label = Some(local_label.into());
        self
    }
    pub(crate) fn with_detail(mut self, detail: impl Into<Said>) -> Self {
        self.detail = Some(detail.into());
        self
    }
    pub(crate) fn danger(mut self) -> Self {
        self.group = Some("danger");
        self
    }
    pub fn decline(id: impl Into<String>, label: impl Into<Said>) -> DeclineOption {
        DeclineOption {
            id: id.into(),
            label: label.into(),
            effect: Effect::Decline,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetKind {
    Site,
    App,
    Machine,
}

#[derive(Serialize)]
pub struct Target {
    pub kind: TargetKind,
    pub label: Said,
}

#[derive(Serialize)]
pub struct Fact {
    label: Said,
    pub(crate) value: Said,
}
impl Fact {
    pub fn new(label: impl Into<Said>, value: impl Into<Said>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }
}

/// How loudly the person's phone announces a card.
///
/// The supervising module, which asks the person for consent, refuses a
/// consent request without one. The rule this crate
/// follows: `High` when a tool call is held open while the person decides, so
/// the agent is stuck until they answer; `Normal` when the question was asked
/// ahead and the call that raised it has already returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Urgency {
    Normal,
    High,
}

/// What a grant made from a card is bound to, sent as the card's `scope`.
///
/// Always a JSON object whose values are the ones the grant is actually keyed
/// on (an origin, a bundle identity, a profile uuid), never prose and never a
/// filesystem path: it is what the person's answer is recorded against.
/// The supervising module refuses a consent request that carries neither a scope nor
/// an argument digest, so every card carries one.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(transparent)]
pub struct Scope(Map<String, Value>);

impl Scope {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Self {
        self.0.insert(key.to_string(), value.into());
        self
    }
}

/// Whether an approval after the in-call wait can still take effect.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LateExecution {
    /// Runs held work or records approval for a matching retry.
    Execute,
    /// Records and reports the answer without authorizing any work.
    #[allow(
        dead_code,
        reason = "Every current card can still apply a late approval."
    )]
    NotifyOnly,
}

pub struct ConsentCard {
    pub title: Said,
    pub prompt: Said,
    pub target: Target,
    pub facts: Vec<Fact>,
    pub grants: Vec<ConsentOption>,
    pub decline: DeclineOption,
    pub expires_in: Duration,
    pub material_damage: bool,
    pub late_execution: LateExecution,
    pub urgency: Urgency,
    pub scope: Scope,
}

impl ConsentCard {
    /// The separate decline is always the last option, and it is also the
    /// card's `default` and `on_expiry` answer, so a card nobody answers
    /// grants nothing.
    ///
    /// The card is returned as `{"params": ...}`; `cingulate_client::card`
    /// turns those params into the `consent.request` sent to Cingulate.
    ///
    /// If every text has its facts, they stand beside `params` as `words`. They
    /// only go into the request for a Cingulate that takes them, because an
    /// older one refuses a card with a member that it doesn't know.
    pub fn render(self) -> Value {
        let words = words::of_card(&self);
        let default = &self.decline.id;
        let options: Vec<_> = self
            .grants
            .iter()
            .map(|o| json!(o))
            .chain(std::iter::once(json!(self.decline)))
            .collect();
        let params = json!({
            "kind": "consent", "title": self.title, "prompt": self.prompt,
            "target": self.target, "facts": self.facts, "options": options,
            "default": default, "on_expiry": "deny", "urgency": self.urgency,
            "scope": self.scope,
            "expires_in_ms": self.expires_in.as_millis() as u64,
            "material_damage": self.material_damage, "late_execution": self.late_execution
        });
        let mut body = json!({ "params": params });
        if let Some(words) = words {
            body["words"] = words;
        }
        body
    }
}

/// Add a fact to a rendered card. If the fact has only its English, or the card would
/// get too large, the whole card loses its facts for apps.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn add_fact(body: &mut Value, fact: &Fact) {
    body["params"]["facts"]
        .as_array_mut()
        .expect("a rendered card has facts")
        .push(json!(fact));
    let Some(mut words) = body.as_object_mut().and_then(|body| body.remove("words")) else {
        return;
    };
    let Some(added) = words::of_fact(fact) else {
        return;
    };
    if words.get("facts").is_none() {
        words["facts"] = json!([]);
    }
    words["facts"].as_array_mut().expect("a list").push(added);
    if let Some(words) = words::fitting(words) {
        body["words"] = words;
    }
}

#[cfg(any(test, permission_fixtures))]
pub fn assert_contract(body: &Value, ids: &[&str], decline: &str) {
    let p = &body["params"];
    assert_eq!(p["kind"], "consent");
    assert!(!ids.is_empty());
    assert_eq!(
        p["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(p["default"], decline);
    assert_eq!(p["on_expiry"], "deny");
    for option in p["options"].as_array().unwrap() {
        assert_eq!(
            option["effect"],
            if option["id"] == decline {
                "decline"
            } else {
                "grant"
            }
        );
    }
}

/// Why the supervising module refuses a consent request: the `code` and `message` of
/// core's `Refusal`.
#[cfg(any(test, permission_fixtures))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoreRefusal {
    pub code: &'static str,
    pub message: String,
}

#[cfg(any(test, permission_fixtures))]
impl std::fmt::Display for CoreRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

#[cfg(any(test, permission_fixtures))]
fn core_invalid(message: impl Into<String>) -> CoreRefusal {
    CoreRefusal {
        code: "elicitation_invalid_request",
        message: message.into(),
    }
}

/// The top-level keys `ConsentRequest` requires and the ones it also accepts.
/// Every struct core decodes is `deny_unknown_fields`, so any other key is
/// refused.
#[cfg(any(test, permission_fixtures))]
const CORE_REQUIRED_KEYS: [&str; 11] = [
    "kind",
    "title",
    "prompt",
    "options",
    "default",
    "urgency",
    "on_expiry",
    "material_damage",
    "late_execution",
    "target",
    "expires_in_ms",
];
#[cfg(any(test, permission_fixtures))]
const CORE_OPTIONAL_KEYS: [&str; 13] = [
    "requester_ref",
    "binding",
    "call_key",
    "dedup_key",
    "scope",
    "duration",
    "args_digest",
    "session_ref",
    "parent_session_ref",
    "facts",
    "preview",
    "requestedSchema",
    "single_use",
];

/// The longest a consent request may stay open in the supervising module: a day.
#[cfg(any(test, permission_fixtures))]
const CORE_RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

/// serde's decode of one `deny_unknown_fields` struct whose fields are named
/// in `required` and `optional`.
#[cfg(any(test, permission_fixtures))]
fn core_decode_struct(
    value: &Value,
    what: &str,
    required: &[&str],
    optional: &[&str],
) -> Result<(), CoreRefusal> {
    let Some(object) = value.as_object() else {
        return Err(core_invalid(format!(
            "invalid type: {what} is not an object"
        )));
    };
    if let Some(key) = object
        .keys()
        .find(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err(core_invalid(format!("unknown field `{key}` in {what}")));
    }
    if let Some(key) = required.iter().find(|key| !object.contains_key(**key)) {
        return Err(core_invalid(format!("missing field `{key}` in {what}")));
    }
    Ok(())
}

/// serde's decode of the named fields of `value` as `String`, or as
/// `Option<String>` (absent or null allowed) when `optional`.
#[cfg(any(test, permission_fixtures))]
fn core_decode_strings(value: &Value, keys: &[&str], optional: bool) -> Result<(), CoreRefusal> {
    for key in keys {
        let field = &value[*key];
        if !(field.is_string() || optional && field.is_null()) {
            return Err(core_invalid(format!(
                "invalid type: `{key}` is not a string"
            )));
        }
    }
    Ok(())
}

/// Local test checks for closed consent shapes and fail-closed option defaults.
///
/// Unknown option groups, danger defaults and danger-only grants are rejected:
/// removing broad choices must leave a usable, non-dangerous consent card.
/// These rules are checked against the vendored `danger-option-group-v1`
/// vectors. Tests also use historical supervisor request vectors to pin the
/// legacy renderer's field shapes.
///
/// This is not Cingulate's production validator. It checks both the legacy
/// fields core still accepts (`requestedSchema`, `call_key`, `next_step`),
/// which the renderer no longer produces, and the fields sent to Cingulate
/// today (`requester_ref`, `binding`).
#[cfg(any(test, permission_fixtures))]
pub fn core_verdict(params: &Value) -> Result<(), CoreRefusal> {
    // Decoding: shape, unknown and missing fields, and types.
    core_decode_struct(
        params,
        "the request",
        &CORE_REQUIRED_KEYS,
        &CORE_OPTIONAL_KEYS,
    )?;
    core_decode_strings(
        params,
        &[
            "kind",
            "title",
            "prompt",
            "default",
            "urgency",
            "on_expiry",
            "late_execution",
        ],
        false,
    )?;
    core_decode_strings(
        params,
        &[
            "call_key",
            "dedup_key",
            "args_digest",
            "session_ref",
            "parent_session_ref",
        ],
        true,
    )?;
    if !params["material_damage"].is_boolean() {
        return Err(core_invalid(
            "invalid type: `material_damage` is not a bool",
        ));
    }
    if params
        .get("single_use")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(core_invalid("single_use must be a boolean"));
    }
    let Some(expires_in_ms) = params["expires_in_ms"].as_i64() else {
        return Err(core_invalid("invalid type: `expires_in_ms` is not an i64"));
    };
    let Some(options) = params["options"].as_array() else {
        return Err(core_invalid("invalid type: `options` is not a sequence"));
    };
    for option in options {
        core_decode_struct(
            option,
            "an option",
            &["id", "label", "effect"],
            &["detail", "next_step", "group"],
        )?;
        core_decode_strings(option, &["id", "label", "effect"], false)?;
        core_decode_strings(option, &["detail", "next_step"], true)?;
        if option
            .get("group")
            .is_some_and(|group| !group.is_null() && group != "danger")
        {
            return Err(core_invalid("unknown option group"));
        }
    }
    let target = &params["target"];
    core_decode_struct(target, "target", &["kind", "label"], &[])?;
    core_decode_strings(target, &["kind", "label"], false)?;
    // `facts` defaults to empty when absent, but a present null is not a list.
    if let Some(facts) = params.get("facts") {
        let Some(facts) = facts.as_array() else {
            return Err(core_invalid("invalid type: `facts` is not a sequence"));
        };
        for fact in facts {
            core_decode_struct(fact, "a fact", &["label", "value"], &[])?;
            core_decode_strings(fact, &["label", "value"], false)?;
        }
    }
    let preview = &params["preview"];
    if !preview.is_null() {
        core_decode_struct(preview, "preview", &["label", "text"], &[])?;
        core_decode_strings(preview, &["label", "text"], false)?;
    }

    // Validation, in `ConsentRequest::validate`'s order. Every field read
    // below was checked for its type above.
    let text = |key: &str| params[key].as_str().unwrap_or_default();
    let blank = |value: &Value| value.as_str().unwrap_or_default().trim().is_empty();
    if params.get("single_use").is_some() && text("kind") != "consent" {
        return Err(core_invalid("single_use requires consent kind"));
    }
    if text("kind") != "consent" {
        return Err(CoreRefusal {
            code: "elicitation_unknown_kind",
            message: "only consent is supported".into(),
        });
    }
    if text("title").trim().is_empty() || text("prompt").trim().is_empty() || options.is_empty() {
        return Err(core_invalid(
            "title, prompt and nonempty options are required",
        ));
    }
    let mut option_ids: Vec<&str> = Vec::new();
    for option in options {
        let id = option["id"].as_str().unwrap_or_default();
        if id.trim().is_empty() || blank(&option["label"]) || option_ids.contains(&id) {
            return Err(core_invalid(
                "option ids must be unique and nonempty; labels must be nonempty",
            ));
        }
        option_ids.push(id);
    }
    // An absent or null schema is not checked. A present one must carry a
    // decision enum of strings equal to the option ids as a set: core sorts
    // both before comparing.
    let schema = &params["requestedSchema"];
    if !schema.is_null() {
        let mismatch = || core_invalid("requestedSchema decision enum must equal option ids");
        let mut schema_ids = schema
            .pointer("/properties/decision/enum")
            .and_then(Value::as_array)
            .and_then(|values| values.iter().map(Value::as_str).collect::<Option<Vec<_>>>())
            .ok_or_else(mismatch)?;
        let mut offered = option_ids.clone();
        schema_ids.sort_unstable();
        offered.sort_unstable();
        if schema_ids != offered {
            return Err(mismatch());
        }
    }
    let Some(default) = options.iter().find(|o| o["id"] == params["default"]) else {
        return Err(core_invalid("default must name an option"));
    };
    if default["effect"] != "decline" || text("on_expiry") != "deny" {
        return Err(CoreRefusal {
            code: "elicitation_fail_closed_required",
            message: "consent requires a decline default and on_expiry deny".into(),
        });
    }
    if default["group"] == "danger" {
        return Err(CoreRefusal {
            code: "elicitation_fail_closed_required",
            message: "the default must not be in the danger group".into(),
        });
    }
    let grants: Vec<_> = options
        .iter()
        .filter(|option| option["effect"] == "grant")
        .collect();
    if !grants.is_empty() && grants.iter().all(|option| option["group"] == "danger") {
        return Err(core_invalid(
            "at least one grant must be outside the danger group",
        ));
    }
    if !matches!(text("urgency"), "low" | "normal" | "high")
        || !matches!(text("late_execution"), "execute" | "notify_only")
    {
        return Err(core_invalid("invalid urgency or late_execution"));
    }
    if expires_in_ms <= 0 || expires_in_ms > CORE_RETENTION_MS {
        return Err(core_invalid(
            "expires_in_ms must be positive and at most 24 hours",
        ));
    }
    // Core decodes `scope` as `Option<Value>`, so an explicit null is absent.
    if blank(&params["args_digest"]) && params["scope"].is_null() {
        return Err(core_invalid("provide args_digest or scope"));
    }
    if blank(&target["kind"]) || blank(&target["label"]) {
        return Err(core_invalid("target kind and label must be nonempty"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_core::artifact_bytes::sha256_hex;

    fn card(grants: Vec<ConsentOption>) -> ConsentCard {
        ConsentCard {
            title: Said::as_written("Consent"),
            prompt: Said::as_written("Allow access?"),
            target: Target {
                kind: TargetKind::Machine,
                label: Said::as_written("machine"),
            },
            facts: vec![],
            grants,
            decline: ConsentOption::decline("deny", Phrase::DontAllow),
            expires_in: Duration::from_secs(300),
            material_damage: true,
            late_execution: LateExecution::NotifyOnly,
            urgency: Urgency::Normal,
            scope: Scope::new().with("takeover", "machine"),
        }
    }
    #[test]
    fn decline_is_last_and_is_the_default() {
        let body = card(vec![
            ConsentOption::grant("first", Said::as_written("First")),
            ConsentOption::grant("second", Said::as_written("Second")),
        ])
        .render();
        assert_contract(&body, &["first", "second", "deny"], "deny");
        assert_eq!(body["params"]["options"][2]["effect"], "decline");
        assert_eq!(
            body["params"]["options"][2]["id"],
            body["params"]["default"]
        );
    }
    #[test]
    fn default_is_the_decline_not_a_grant() {
        let body = card(vec![ConsentOption::grant("allow", Phrase::Allow)]).render();
        assert_contract(&body, &["allow", "deny"], "deny");
    }

    #[test]
    fn late_execution_renders_the_builders_explicit_choice() {
        let mut execute = card(vec![ConsentOption::grant("allow", Phrase::Allow)]);
        execute.late_execution = LateExecution::Execute;
        assert_eq!(execute.render()["params"]["late_execution"], "execute");
        let notify = card(vec![ConsentOption::grant("allow", Phrase::Allow)]);
        assert_eq!(notify.render()["params"]["late_execution"], "notify_only");
    }

    #[test]
    fn call_key_and_next_step_are_optional_strings_in_the_closed_card_schema() {
        let body = card(vec![ConsentOption::grant("allow", Phrase::Allow)]).render();
        let mut params = body["params"].clone();
        params["options"][0]["next_step"] =
            json!("Call browser_use with action present for https://example.test.");
        params["call_key"] = json!("pf:schema");
        assert_eq!(core_verdict(&params), Ok(()));
        params["call_key"] = json!(7);
        assert!(core_verdict(&params)
            .unwrap_err()
            .message
            .contains("call_key"));
        params["call_key"] = json!("pf:schema");
        params["options"][0]["next_step"] = json!(false);
        assert!(core_verdict(&params)
            .unwrap_err()
            .message
            .contains("next_step"));
        params["options"][0]["next_step"] = Value::Null;
        assert_eq!(core_verdict(&params), Ok(()));
        params["options"][0]["unknown"] = json!("still refused");
        assert!(core_verdict(&params)
            .unwrap_err()
            .message
            .contains("unknown field"));
    }

    #[test]
    fn single_use_is_an_optional_boolean_only_for_consent_requests() {
        let body = card(vec![ConsentOption::grant("allow", Phrase::Allow)]).render();
        let mut params = body["params"].clone();
        assert_eq!(core_verdict(&params), Ok(()));
        params["single_use"] = json!(true);
        assert_eq!(core_verdict(&params), Ok(()));
        params["single_use"] = json!(false);
        assert_eq!(core_verdict(&params), Ok(()));
        params["single_use"] = json!("yes");
        let invalid_type = core_verdict(&params).unwrap_err();
        assert_eq!(invalid_type.code, "elicitation_invalid_request");
        assert!(invalid_type.message.contains("single_use"));
        params["single_use"] = json!(true);
        params["kind"] = json!("browser");
        let invalid_kind = core_verdict(&params).unwrap_err();
        assert_eq!(invalid_kind.code, "elicitation_invalid_request");
        assert!(invalid_kind.message.contains("single_use"));
    }

    /// The supervising module's consent request vectors, copied byte for byte
    /// from its published vectors (see the README
    /// beside the directory for the source commit).
    const REQUEST_VECTORS: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../cerebellum/tests/fixtures/elicitation-request-v1"
    );

    /// The SHA-256 of the copied `SHA256SUMS`. The manifest covers every other
    /// file but cannot cover itself, so the vectors' README asks consumers to
    /// pin its hash.
    const REQUEST_VECTORS_MANIFEST_SHA256: &str =
        "70617099cddb426b8ce4b6cf49d04337e58dd61230f909bc0bcba31c73c64c88";

    /// Every file under `dir`, as a path relative to `root` with `/` between
    /// components, the form `SHA256SUMS` names them in.
    fn files_under(root: &std::path::Path, dir: &std::path::Path, found: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                files_under(root, &path, found);
            } else {
                let relative = path.strip_prefix(root).unwrap();
                found.push(
                    relative
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/"),
                );
            }
        }
    }

    /// The vectors are trusted only as the exact bytes the supervising module published:
    /// an edited or reformatted body could agree with this crate's mirror and
    /// disagree with core.
    #[test]
    fn the_request_vectors_are_the_ones_prefrontal_published() {
        let root = std::path::Path::new(REQUEST_VECTORS);
        let manifest = std::fs::read(root.join("SHA256SUMS")).unwrap();
        assert_eq!(
            sha256_hex(&manifest),
            REQUEST_VECTORS_MANIFEST_SHA256,
            "SHA256SUMS is not the manifest Prefrontal published"
        );
        let mut listed = Vec::new();
        for line in String::from_utf8(manifest).unwrap().lines() {
            let (expected, name) = line
                .split_once("  ")
                .unwrap_or_else(|| panic!("SHA256SUMS line is not `<hash>  <path>`: {line}"));
            let bytes = std::fs::read(root.join(name))
                .unwrap_or_else(|error| panic!("{name} is listed but unreadable: {error}"));
            assert_eq!(
                sha256_hex(&bytes),
                expected,
                "{name} does not match SHA256SUMS"
            );
            listed.push(name.to_string());
        }
        let mut present = Vec::new();
        files_under(root, root, &mut present);
        present.retain(|name| name != "SHA256SUMS");
        present.sort();
        listed.sort();
        assert_eq!(
            present, listed,
            "the vector directory holds files SHA256SUMS does not list, or lacks listed ones"
        );
    }

    /// The supervising module's published verdicts on 31 request bodies, against
    /// `core_verdict`. Every valid card is accepted; every refused body is
    /// refused with core's code, in a message containing the part of core's
    /// diagnostic the vector pins. So the mirror the rendered cards are held to
    /// cannot accept anything core refuses among these bodies, nor refuse
    /// what core accepts.
    #[test]
    fn the_contract_mirror_agrees_with_core_on_every_request_vector() {
        let read = |path: std::path::PathBuf| -> Value {
            serde_json::from_slice(&std::fs::read(&path).unwrap())
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()))
        };
        let root = std::path::Path::new(REQUEST_VECTORS);
        let bodies = |dir: &str| {
            let mut names: Vec<String> = std::fs::read_dir(root.join(dir))
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".json") && !name.ends_with(".expected.json"))
                .collect();
            names.sort();
            names
        };

        let valid = bodies("valid");
        for name in &valid {
            let body = read(root.join("valid").join(name));
            if let Err(refusal) = core_verdict(&body) {
                panic!("valid/{name}: core accepts it, the mirror refused it: {refusal}");
            }
        }

        let refused = bodies("refused");
        for name in &refused {
            let body = read(root.join("refused").join(name));
            let expected = read(
                root.join("refused")
                    .join(name.replace(".json", ".expected.json")),
            );
            let refusal = core_verdict(&body).err().unwrap_or_else(|| {
                panic!("refused/{name}: core refuses it, the mirror accepted it")
            });
            assert_eq!(
                refusal.code, expected["code"],
                "refused/{name}: wrong refusal code ({refusal})"
            );
            let pinned = expected["message_contains"].as_str().unwrap();
            assert!(
                refusal.message.contains(pinned),
                "refused/{name}: `{}` does not contain core's `{pinned}`",
                refusal.message
            );
        }
        assert_eq!(
            (valid.len(), refused.len()),
            (7, 24),
            "the vector set changed size; check it was updated deliberately"
        );
    }
}
