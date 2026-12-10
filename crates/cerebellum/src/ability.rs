//! Management-only personal-data ability admission, bindings and descriptions.

use std::sync::Arc;

use cerebellum_ability::{
    cursor::CursorContext,
    schema::token_schemas,
    tokens::{Platform, Token},
    validate_args, validate_scope, BoundScope, ValidatedArgs, ValidationError,
};
use serde_json::{json, Map, Value};
use subc_protocol::{call_mode::CallMode, scope::ScopeKind, Frame, Principal};

use crate::{
    ability_grants::{
        card_picks::{PickError, PickRequest},
        GuardRefusal, InvocationGuard,
    },
    ability_source::{QueueError, Source, SourceUnit, SourceUnits, UnitKind, UnitStatus},
    browser::BrowserPlane,
    terminal_arbiter::TerminalArbiter,
    AcceptedBindFacts, ModuleError, Planes,
};

mod binding;
mod eds;
mod helper;
mod journal;
mod outlook;
mod serving;
use binding::{BindingReader, UnavailableBindingReader};
use serving::{ReadOperation, ReadReply, ReadRequest, ReadResult, ScopeChoice};

pub(crate) const DESCRIBE: &str = "ability.describe";
pub(crate) const SCOPE_CHOICES: &str = "ability.scope_choices";
pub(crate) const SETUP: &str = "ability.setup";
pub(crate) const CALL: &str = "ability.call";
pub(crate) const OPERATIONS: [&str; 4] = [DESCRIBE, SCOPE_CHOICES, SETUP, CALL];

pub(crate) fn is_operation(method: &str) -> bool {
    OPERATIONS.contains(&method)
}

pub(crate) const fn platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::MacOs
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Linux
    }
}

/// The manifest declares a build's potential, not the person's current access.
/// Catalog tokens and supervisor capability identifiers use different spellings.
pub(crate) fn manifest_capabilities() -> impl Iterator<Item = String> {
    platform().tokens().iter().map(|token| {
        map_capability(token.as_str()).expect("declared ability token has a manifest form")
    })
}

/// Map either catalog-token or manifest spelling to the other. Area and verb
/// contain no hyphens, so the reverse mapping is unambiguous.
fn map_capability(value: &str) -> Option<String> {
    fn part(value: &str) -> bool {
        value.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && value
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    }
    if let Some(value) = value.strip_prefix("cap/") {
        let (name, version) = value.split_once('@')?;
        let mut parts = name.split('.');
        let area = parts.next()?;
        let verb = parts.next();
        if !part(area) || verb.is_some_and(|verb| !part(verb)) || parts.next().is_some() {
            return None;
        }
        let capability = format!("cap-{}/v{version}", name.replace('.', "-"));
        subc_protocol::manifest::is_valid_capability_identifier(&capability).then_some(capability)
    } else {
        if !subc_protocol::manifest::is_valid_capability_identifier(value) {
            return None;
        }
        let (name, version) = value.strip_prefix("cap-")?.split_once("/v")?;
        let mut parts = name.split('-');
        let area = parts.next()?;
        let verb = parts.next();
        if !part(area) || verb.is_some_and(|verb| !part(verb)) || parts.next().is_some() {
            return None;
        }
        Some(format!("cap/{}@{version}", name.replace('-', ".")))
    }
}

/// Adapters return owned records, tagged from their own containers, never from
/// the requested scope. A read opens and drops its session on one pool thread.
trait StatusSource: Send + Sync + 'static {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()>;

    /// Thread-affine adapters override this to keep preflight and the read in
    /// one session, owned entirely by the request's blocking closure.
    fn request(&self, request: ReadRequest) -> ReadResult {
        serving::read_inner(self, request)
    }

    fn choices(&self, _token: Token) -> Result<Vec<serving::ScopeChoice>, Refusal> {
        Err(Refusal::SourceFailed)
    }

    fn setup(&self, _token: Token) -> Result<Value, Refusal> {
        Err(Refusal::SourceFailed)
    }

    fn read(
        &self,
        _token: Token,
        _op: &str,
        _args: &ValidatedArgs,
        _scope: &BoundScope,
    ) -> Result<serving::SourceRead, Refusal> {
        Err(Refusal::SourceFailed)
    }
}

#[derive(Clone, Copy)]
struct Availability {
    unavailable_reason: Option<&'static str>,
}

impl Availability {
    fn unavailable(reason: &'static str) -> Self {
        Self {
            unavailable_reason: Some(reason),
        }
    }
}

struct UnavailableSource(Platform);
impl StatusSource for UnavailableSource {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        let reason = match self.0 {
            Platform::MacOs => "helper_unverified",
            Platform::Windows => "classic_outlook_missing",
            Platform::Linux => "data_service_missing",
        };
        Ok(tokens
            .iter()
            .map(|&token| (token, Availability::unavailable(reason)))
            .collect())
    }
}

struct StatusAdapter(Arc<dyn StatusSource>);
impl Source for StatusAdapter {
    type Request = ReadRequest;
    type Reply = Option<ReadReply>;
    type Status = Vec<(Token, Availability)>;
    type Error = Refusal;

    fn request(&self, request: Self::Request) -> Result<Self::Reply, Refusal> {
        serving::read(self.0.as_ref(), request)
    }

    fn status(&self, tokens: &'static [Token]) -> Result<Self::Status, Refusal> {
        self.0.status(tokens).map_err(|_| Refusal::SourceFailed)
    }
}

pub(crate) struct AbilityPlane {
    pub(crate) platform: Platform,
    macos_14_or_newer: bool,
    units: SourceUnits,
    source: Arc<StatusAdapter>,
    binding: Arc<dyn BindingReader>,
    pending: Vec<(UnitKind, tokio::sync::Mutex<Option<u64>>)>,
    setup_pending: tokio::sync::Mutex<Option<u64>>,
    helpers: Option<helper::Helpers>,
    #[cfg(test)]
    after_reserve: Option<Arc<dyn Fn(usize) + Send + Sync>>,
}

pub(crate) struct StoreCall<'a> {
    token: Token,
    op: &'a str,
    args: ValidatedArgs,
    scope: Option<&'a Value>,
}

impl<'a> StoreCall<'a> {
    /// Validate arguments without consulting a source or a grant. The tool can
    /// report the schema problem before asking the person to turn the ability on.
    pub(crate) fn prepare(
        token: Token,
        op: &'a str,
        args: &Value,
        scope: Option<&'a Value>,
    ) -> Result<Self, (&'static str, ValidationError)> {
        Ok(Self {
            token,
            op,
            args: validate_args(token, op, args)
                .map_err(|error| ("ability_request_invalid", error))?,
            scope,
        })
    }
}

impl Default for AbilityPlane {
    fn default() -> Self {
        let source: Arc<dyn StatusSource> = match platform() {
            Platform::Windows => Arc::new(outlook::source::OutlookSource::new(None)),
            Platform::Linux => Arc::new(eds::EdsSource::production()),
            Platform::MacOs => Arc::new(UnavailableSource(platform())),
        };
        let mut plane = Self::new(platform(), source, true);
        if plane.platform == Platform::MacOs {
            plane.helpers = Some(helper::Helpers::unverified());
        }
        plane
    }
}

impl AbilityPlane {
    // The platform adapter supplies the OS-version decision once, without
    // asking a helper or opening a source during request admission.
    fn new(platform: Platform, source: Arc<dyn StatusSource>, macos_14_or_newer: bool) -> Self {
        Self {
            platform,
            macos_14_or_newer,
            units: SourceUnits::new(platform),
            source: Arc::new(StatusAdapter(source)),
            binding: Arc::new(UnavailableBindingReader),
            pending: UnitKind::for_platform(platform)
                .iter()
                .map(|&kind| (kind, tokio::sync::Mutex::new(None)))
                .collect(),
            setup_pending: tokio::sync::Mutex::new(None),
            helpers: None,
            #[cfg(test)]
            after_reserve: None,
        }
    }

    async fn describe(&self, gate: Arc<TerminalArbiter>) -> Value {
        let mut checks = tokio::task::JoinSet::new();
        for unit in self.units.iter() {
            let unit: SourceUnit = unit.clone();
            let source = self.source.clone();
            let gate = gate.clone();
            let tokens = if unit.kind() == UnitKind::Pim && !self.macos_14_or_newer {
                &[Token::Contacts][..]
            } else {
                unit.kind().tokens()
            };
            let helper = self
                .helpers
                .as_ref()
                .map(|helpers| helpers.for_unit(unit.kind()));
            checks.spawn(async move {
                if let Some(helper) = helper {
                    helper::describe(&unit, &helper, gate, tokens).await
                } else {
                    unit.status_for_tokens(source, gate, tokens).await
                }
            });
        }
        let mut statuses = Vec::new();
        while let Some(result) = checks.join_next().await {
            if let Ok(UnitStatus::Responsive(values)) = result {
                statuses.extend(values);
            }
        }
        let tokens: Vec<_> = token_schemas(self.platform)
            .into_iter()
            .map(|schema| {
                let availability = if self.os_unsupported(schema.token) {
                    Availability::unavailable("os_unsupported")
                } else {
                    statuses
                        .iter()
                        .find(|(token, _)| *token == schema.token)
                        .map(|(_, availability)| *availability)
                        .unwrap_or(Availability::unavailable("source_unresponsive"))
                };
                let mut entry =
                    serde_json::to_value(schema).expect("static token schema serializes");
                entry["available"] = json!(availability.unavailable_reason.is_none());
                if let Some(reason) = availability.unavailable_reason {
                    entry["unavailable_reason"] = json!(reason);
                }
                entry
            })
            .collect();
        json!({"tokens": tokens})
    }

    fn os_unsupported(&self, token: Token) -> bool {
        self.platform == Platform::MacOs
            && !self.macos_14_or_newer
            && matches!(token, Token::Calendar | Token::Reminders)
    }

    async fn call(
        &self,
        facts: &AcceptedBindFacts,
        params: &Map<String, Value>,
        token: Token,
        gate: Arc<TerminalArbiter>,
        browser: &BrowserPlane,
    ) -> Result<Option<Value>, Refusal> {
        let op = params["op"].as_str().expect("validated op type");
        if token.operation(op).is_none() {
            return Err(Refusal::OpUnknown);
        }
        let scope = validate_scope(token, &params["scope"]).map_err(|_| Refusal::ScopeInvalid)?;
        let args = validate_args(token, op, &params["args"]).map_err(|_| Refusal::ArgsInvalid)?;
        if let Some(cursor) = args.cursor() {
            CursorContext::for_call(token, op, &args, &scope)
                .and_then(|context| context.validate(cursor))
                .map_err(|_| Refusal::ArgsInvalid)?;
        }
        check_message_scope(token, op, &args, &scope)?;
        let key = params["key"].as_str().expect("validated key type");
        let Some(install) = binding::authorize(
            self.binding.as_ref(),
            facts.flow_id.as_deref().expect("admitted flow"),
            key,
            &scope,
            &gate,
        )
        .await?
        else {
            return Ok(None);
        };
        self.journaled(
            browser,
            facts,
            CALL,
            params,
            token,
            gate,
            Some((op.to_owned(), args, scope, install)),
        )
        .await
    }

    fn reserve(
        &self,
        store: Option<&mut crate::journal::store::JournalStore>,
        pending: &mut Option<u64>,
        facts: &AcceptedBindFacts,
        detail: Value,
    ) -> Result<journal::Reservation, crate::journal::JournalError> {
        #[cfg(not(test))]
        {
            journal::reserve(store, pending, facts, detail)
        }
        #[cfg(test)]
        {
            let mut store = store;
            let reservation = journal::reserve(store.as_deref_mut(), pending, facts, detail)?;
            if let Some(hook) = &self.after_reserve {
                hook(
                    store
                        .as_ref()
                        .map_or(0, |s| s.status().active_reservation_count as usize),
                );
            }
            Ok(reservation)
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn journaled(
        &self,
        browser: &BrowserPlane,
        facts: &AcceptedBindFacts,
        method: &str,
        params: &Map<String, Value>,
        token: Token,
        gate: Arc<TerminalArbiter>,
        call: Option<(String, ValidatedArgs, BoundScope, binding::Install)>,
    ) -> Result<Option<Value>, Refusal> {
        if self.os_unsupported(token) {
            return Err(Refusal::Unavailable("os_unsupported"));
        }
        let detail = journal::detail(
            facts,
            self.platform,
            method,
            token,
            params,
            call.as_ref().map(|(_, _, scope, install)| (scope, install)),
        );
        if method == SETUP && self.platform != Platform::MacOs {
            let mut pending = self.setup_pending.lock().await;
            return browser
                .with_ability_journal(|store| {
                    if gate.gate.stopped() {
                        return Ok(None);
                    }
                    let mut store = store;
                    let reservation =
                        self.reserve(store.as_deref_mut(), &mut pending, facts, detail)?;
                    let result = if gate.gate.stopped() {
                        Ok(None)
                    } else {
                        Ok(Some(ReadReply::Wire(json!({"state":"not_required"}))))
                    };
                    reservation.commit(store, &mut pending, &result)?;
                    Ok(result.expect("setup cannot refuse").map(wire_read))
                })
                .await
                .map_err(|_| Refusal::JournalUnavailable);
        }
        let operation = match call {
            Some((op, args, scope, _)) => ReadOperation::Call { op, args, scope },
            None if method == SETUP => ReadOperation::Setup,
            None => ReadOperation::choices(params),
        };
        self.journaled_read(browser, facts, detail, token, gate, operation, || Ok(()))
            .await
            .map(|result| result.map(wire_read))
    }

    pub(crate) async fn read_guarded(
        &self,
        browser: &BrowserPlane,
        facts: &AcceptedBindFacts,
        gate: Arc<TerminalArbiter>,
        call: StoreCall<'_>,
        guard: &InvocationGuard,
        on_commit: impl FnOnce(),
    ) -> Result<Option<Value>, (&'static str, &'static str)> {
        let StoreCall {
            token,
            op,
            args,
            scope,
        } = call;
        let ids = guard
            .reach()
            .store_ids(token.as_str())
            .map_err(|error| Refusal::UseRefused(error.code()).wire())?;
        let picked = validate_scope(token, &json!({token.info().scope_key: ids}))
            .map_err(|_| Refusal::ScopeInvalid.wire())?;
        let scope = match scope {
            None => picked,
            Some(scope) => {
                let scope = validate_scope(token, scope)
                    .map_err(|_| ("ability_request_invalid", Refusal::ScopeInvalid.wire().1))?;
                if !scope.is_subset_of(&picked) {
                    return Err(Refusal::UseRefused("ability_out_of_reach").wire());
                }
                scope
            }
        };
        if let Some(cursor) = args.cursor() {
            CursorContext::for_call(token, op, &args, &scope)
                .and_then(|context| context.validate(cursor))
                .map_err(|_| Refusal::ArgsInvalid.wire())?;
        }
        check_message_scope(token, op, &args, &scope)
            .map_err(|_| Refusal::UseRefused("ability_out_of_reach").wire())?;
        if !self.platform.tokens().contains(&token) {
            return Err(Refusal::TokenUnknown.wire());
        }
        if self.os_unsupported(token) {
            return Err(Refusal::Unavailable("os_unsupported").wire());
        }
        let detail = json!({"event": "ability.store_read", "token": token.as_str(), "operation": op,
            "bound_count": scope.ids().len()});
        let operation = ReadOperation::Call {
            op: op.to_owned(),
            args,
            scope,
        };
        self.journaled_read(browser, facts, detail, token, gate, operation, || {
            guard
                .check()
                .map_err(GuardRefusal::code)
                .map_err(Refusal::UseRefused)?;
            on_commit();
            Ok(())
        })
        .await
        .map(|result| result.map(wire_read))
        .map_err(Refusal::wire)
    }

    pub(crate) async fn offer_choices(
        &self,
        browser: &BrowserPlane,
        facts: &AcceptedBindFacts,
        gate: Arc<TerminalArbiter>,
        token: Token,
        request: PickRequest,
    ) -> Result<Vec<ScopeChoice>, PickError> {
        if !self.platform.tokens().contains(&token) {
            return Err(PickError::unavailable(
                token.as_str(),
                "ability_token_unknown",
            ));
        }
        if self.os_unsupported(token) {
            return Err(PickError::unavailable(token.as_str(), "os_unsupported"));
        }
        let params = Map::from_iter([("key".into(), json!(token.info().scope_key))]);
        let detail = journal::detail(facts, self.platform, SCOPE_CHOICES, token, &params, None);
        let result = self
            .journaled_read(
                browser,
                facts,
                detail,
                token,
                gate.clone(),
                ReadOperation::OfferChoices(request),
                || Ok(()),
            )
            .await;
        if gate.gate.stopped() {
            return Err(PickError::Stopped);
        }
        match result {
            Ok(Some(ReadReply::OfferChoices(choices))) => Ok(choices),
            Ok(Some(ReadReply::Wire(_))) => unreachable!("offer choices return internal records"),
            Ok(None) => Err(PickError::Stopped),
            Err(Refusal::OfferSetupDeclined) => Err(PickError::SetupDeclined),
            Err(refusal) => Err(PickError::unavailable(token.as_str(), refusal.wire().0)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn journaled_read(
        &self,
        browser: &BrowserPlane,
        facts: &AcceptedBindFacts,
        detail: Value,
        token: Token,
        gate: Arc<TerminalArbiter>,
        operation: ReadOperation,
        commit: impl FnOnce() -> Result<(), Refusal>,
    ) -> ReadResult {
        let unit = self.units.for_token(token).expect("declared token unit");
        let lease = match unit.arrive(gate.clone()).map(|ticket| ticket.wait()) {
            Ok(wait) => wait.await,
            Err(error) => Err(error),
        };
        match lease {
            Err(QueueError::Stopped) => Ok(None),
            Err(QueueError::SourceTimeout) => Err(Refusal::SourceTimeout),
            Ok(mut lease) => {
                let mut pending = self
                    .pending
                    .iter()
                    .find(|(kind, _)| *kind == unit.kind())
                    .expect("unit recovery slot")
                    .1
                    .lock()
                    .await;
                let reservation = browser
                    .with_ability_journal(|store| {
                        if gate.gate.stopped() {
                            return Ok(None);
                        }
                        self.reserve(store, &mut pending, facts, detail).map(Some)
                    })
                    .await
                    .map_err(|_| Refusal::JournalUnavailable)?;
                let Some(reservation) = reservation else {
                    return Ok(None);
                };
                let result = if gate.gate.stopped() {
                    Ok(None)
                } else if let Err(refusal) = commit() {
                    Err(refusal)
                } else {
                    let request = ReadRequest {
                        _reservation: reservation.proof(),
                        token,
                        gate,
                        operation,
                    };
                    self.serve(&mut lease, request).await
                };
                browser
                    .with_ability_journal(|store| reservation.commit(store, &mut pending, &result))
                    .await
                    .map_err(|_| Refusal::JournalUnavailable)?;
                result
            }
        }
    }
}

fn wire_read(reply: ReadReply) -> Value {
    match reply {
        ReadReply::Wire(value) => value,
        ReadReply::OfferChoices(_) => unreachable!("wire reads do not return internal choices"),
    }
}

fn check_message_scope(
    token: Token,
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
) -> Result<(), Refusal> {
    if op == "messages.list" && matches!(token, Token::Messages | Token::Mail) {
        let id = args.as_json()[token.info().scope_key]
            .as_str()
            .expect("validated message container");
        if !scope.contains(id) {
            return Err(Refusal::OutOfScope);
        }
    }
    Ok(())
}

fn admitted(facts: &AcceptedBindFacts, method: &str, origin_present: bool) -> bool {
    let stamped_flow = facts
        .scope
        .as_ref()
        .and_then(|stamp| stamp.attributes.flow_id.as_ref());
    let core = facts
        .principal
        .as_ref()
        .is_some_and(cerebellum_core::principal::is_prefrontal)
        && facts.flow_id.is_none()
        && stamped_flow.is_none()
        && facts.call_mode == CallMode::Classic
        && facts.codemode_head.is_none()
        && !facts.acts_as_agent
        && facts
            .scope
            .as_ref()
            .is_none_or(|stamp| stamp.attributes.run_id.is_none());
    let flow = facts.flow_id.is_some()
        && matches!(&facts.principal, Some(Principal::Reserved { module_id }) if module_id == "basal");
    match method {
        DESCRIBE => core || flow,
        CALL => flow,
        SCOPE_CHOICES | SETUP => {
            core && !origin_present
                && facts.scope.as_ref().is_none_or(|stamp| {
                    stamp.attributes.agent_id.is_none() && stamp.kind != ScopeKind::Worker
                })
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug)]
enum Refusal {
    PrincipalDenied,
    ArgsInvalid,
    TokenUnknown,
    OpUnknown,
    ScopeInvalid,
    OutOfScope,
    SourceFailed,
    SourceTimeout,
    BindingUnavailable,
    ScopeStale,
    ItemNotFound,
    RecurrenceUnsupported,
    JournalUnavailable,
    OfferSetupDeclined,
    Unavailable(&'static str),
    UseRefused(&'static str),
}
impl Refusal {
    fn wire(self) -> (&'static str, &'static str) {
        match self {
            Self::PrincipalDenied => (
                "principal_denied",
                "this route may not call this ability operation",
            ),
            Self::ArgsInvalid => ("ability_args_invalid", "the ability arguments are invalid"),
            Self::TokenUnknown => (
                "ability_token_unknown",
                "the ability token is not declared by this build",
            ),
            Self::OpUnknown => (
                "ability_op_unknown",
                "the ability operation is not declared for this token",
            ),
            Self::ScopeInvalid => ("ability_scope_invalid", "the ability scope is invalid"),
            Self::OutOfScope => (
                "ability_out_of_scope",
                "the ability request is outside the bound scope",
            ),
            Self::SourceFailed => (
                "ability_source_failed",
                "the ability source could not serve the request",
            ),
            Self::BindingUnavailable => (
                "ability_binding_unavailable",
                "the ability binding is unavailable",
            ),
            Self::SourceTimeout => (
                "ability_source_timeout",
                "the ability source did not answer in time",
            ),
            Self::ScopeStale => (
                "ability_scope_stale",
                "a bound ability container no longer exists",
            ),
            Self::ItemNotFound => ("ability_item_not_found", "the ability item was not found"),
            Self::RecurrenceUnsupported => (
                "ability_recurrence_unsupported",
                "the ability event recurrence or time zone is unsupported",
            ),
            Self::JournalUnavailable => (
                "journal_unavailable",
                "the ability request could not be audited",
            ),
            Self::OfferSetupDeclined => (
                "ability_setup_declined",
                "the personal-store setup was declined or unanswered",
            ),
            Self::Unavailable(reason) => (reason, "the ability token is unavailable"),
            Self::UseRefused(code) => (code, ""),
        }
    }
}

fn params<'a>(
    method: &str,
    request: &'a Map<String, Value>,
) -> Result<Option<&'a Map<String, Value>>, Refusal> {
    let params = match request.get("params") {
        None if method == DESCRIBE => return Ok(None),
        Some(Value::Object(params)) => params,
        _ => return Err(Refusal::ArgsInvalid),
    };
    let (required, optional): (&[&str], &[&str]) = match method {
        DESCRIBE => (&[], &[]),
        SCOPE_CHOICES => (&["token", "key"], &["limit", "cursor"]),
        SETUP => (&["token"], &[]),
        CALL => (&["key", "token", "op", "args", "scope"], &[]),
        _ => unreachable!(),
    };
    if params
        .keys()
        .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
        || required.iter().any(|key| !params.contains_key(*key))
        || params.iter().any(|(key, value)| match key.as_str() {
            "scope" | "args" => !value.is_object(),
            "limit" => !value.is_i64() && !value.is_u64(),
            _ => !value.is_string(),
        })
        || (method == CALL
            && params
                .get("key")
                .and_then(Value::as_str)
                .is_none_or(|key| key.is_empty() || key.len() > 256))
    {
        return Err(Refusal::ArgsInvalid);
    }
    Ok(Some(params))
}

fn validate_choices(token: Token, params: &Map<String, Value>) -> Result<(), Refusal> {
    let context = CursorContext::for_choices(token, params["key"].as_str().expect("validated key"))
        .map_err(|_| Refusal::ArgsInvalid)?;
    if params.get("limit").is_some_and(|limit| {
        limit
            .as_u64()
            .is_none_or(|limit| !(1..=200).contains(&limit))
    }) {
        return Err(Refusal::ArgsInvalid);
    }
    if let Some(cursor) = params.get("cursor").and_then(Value::as_str) {
        context.validate(cursor).map_err(|_| Refusal::ArgsInvalid)?;
    }
    Ok(())
}

async fn dispatch(
    plane: &AbilityPlane,
    browser: &BrowserPlane,
    facts: &AcceptedBindFacts,
    method: &str,
    request: &Map<String, Value>,
    gate: Arc<TerminalArbiter>,
) -> Result<Option<Value>, Refusal> {
    if !admitted(facts, method, request.contains_key("origin")) {
        return Err(Refusal::PrincipalDenied);
    }
    let params = params(method, request)?;
    if method == DESCRIBE {
        return Ok(Some(plane.describe(gate).await));
    }
    let params = params.expect("non-describe params");
    let token = params["token"]
        .as_str()
        .and_then(Token::parse)
        .filter(|token| plane.platform.tokens().contains(token))
        .ok_or(Refusal::TokenUnknown)?;
    match method {
        SCOPE_CHOICES => {
            validate_choices(token, params)?;
            plane
                .journaled(browser, facts, method, params, token, gate, None)
                .await
        }
        SETUP => {
            plane
                .journaled(browser, facts, method, params, token, gate, None)
                .await
        }
        CALL => plane.call(facts, params, token, gate, browser).await,
        _ => unreachable!(),
    }
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &tokio::sync::mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    method: &str,
    request: &Map<String, Value>,
) -> Result<(), ModuleError> {
    let gate =
        TerminalArbiter::current().unwrap_or_else(|| Arc::new(TerminalArbiter::new(frame.clone())));
    let result = dispatch(
        &planes.management.abilities,
        &planes.browser,
        facts,
        method,
        request,
        gate.clone(),
    )
    .await;
    respond(frame, writer, &gate, result).await
}

async fn respond(
    frame: &Frame,
    writer: &tokio::sync::mpsc::Sender<Frame>,
    gate: &TerminalArbiter,
    result: Result<Option<Value>, Refusal>,
) -> Result<(), ModuleError> {
    // A stopped handler leaves the terminal reply to the arbiter, even if its
    // binding future became ready at the same instant as the stop.
    if gate.gate.stopped() {
        return Ok(());
    }
    let (ver, channel, epoch, corr) = (
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    );
    match result {
        Ok(Some(reply)) => {
            crate::send_tool_response(writer, ver, channel, epoch, corr, reply).await
        }
        Ok(None) => Ok(()),
        Err(refusal) => {
            let (code, message) = refusal.wire();
            crate::send_route_error(writer, ver, channel, epoch, corr, code, message).await
        }
    }
}

#[cfg(test)]
mod tests;
