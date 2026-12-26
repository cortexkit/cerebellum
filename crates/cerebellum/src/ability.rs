//! Internal readers and pick listings for personal-data abilities.

use std::sync::Arc;

use cerebellum_ability::{
    cursor::CursorContext,
    package::{HostBuiltin, HOST_BUILTINS},
    tokens::{Platform, ScopeCheck, Token},
    validate_args, validate_scope, BoundScope, ValidatedArgs, ValidationError,
};
use serde_json::{json, Value};

use crate::{
    ability_grants::{
        card_picks::{PickError, PickRequest},
        card_text, GuardRefusal, InvocationGuard,
    },
    ability_source::{QueueError, Source, SourceUnits, UnitKind},
    browser::BrowserPlane,
    terminal_arbiter::TerminalArbiter,
    AcceptedBindFacts,
};

#[cfg(all(feature = "desk-probe", any(target_os = "macos", all(test, unix))))]
pub mod desk;
mod eds;
mod helper;
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn helper_failure_code(error: crate::ability_helper::Failure) -> &'static str {
    helper::failure(error).wire().0
}
mod journal;
mod outlook;
mod serving;
use serving::{ReadOperation, ReadReply, ReadRequest, ReadResult, ScopeChoice};

pub(crate) use cerebellum_ability::package::{MAIL_ADDRESS, MAIL_DRAFTS};

pub(crate) const fn app_commands_reviewed(platform: Platform) -> bool {
    cfg!(app_commands_reviewed) && matches!(platform, Platform::MacOs)
}

pub(crate) fn host_builtin(name: &str) -> Option<&'static HostBuiltin> {
    HOST_BUILTINS.iter().find(|builtin| builtin.name == name)
}

pub(crate) fn host_builtin_reviewed(builtin: &HostBuiltin, platform: Platform) -> bool {
    let platform = match platform {
        Platform::MacOs => "macos",
        Platform::Windows => "windows",
        Platform::Linux => "linux",
    };
    builtin.platform == platform
        && env!("CEREBELLUM_BOUND_HOST_BUILTINS")
            .split(',')
            .any(|key| key == builtin.review_key)
}

/// Whether this build knows `name` as a host-run built-in ability but doesn't
/// offer it on `platform`. To look up a name somebody asked for, use
/// [`AbilityPlane::hides`], which also knows the readers of personal data.
pub(crate) fn hidden_builtin(platform: Platform, name: &str) -> bool {
    host_builtin(name).is_some_and(|builtin| !host_builtin_reviewed(builtin, platform))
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

/// What this build has a reader for. Windows is to read from Outlook, but that
/// reader isn't connected yet, and an ability that can never work isn't offered.
fn readable_tokens(platform: Platform) -> &'static [Token] {
    match platform {
        Platform::Windows => &[],
        platform => platform.tokens(),
    }
}

/// The manifest declares a build's potential, not the person's current access.
/// Catalog tokens and supervisor capability identifiers use different spellings.
pub(crate) fn manifest_capabilities() -> impl Iterator<Item = String> {
    readable_tokens(platform()).iter().map(|token| {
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

    /// The choices, including every address in `saved` (ids already granted).
    /// Only Messages picks addresses, and only the macOS helper reads Messages,
    /// so an in-process source has nothing to add.
    fn choices_with_saved(
        &self,
        token: Token,
        _saved: &[String],
    ) -> Result<Vec<serving::ScopeChoice>, Refusal> {
        self.choices(token)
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
    /// The built-in abilities that people and Fonsos can see.
    offered: &'static [Token],
    macos_14_or_newer: bool,
    units: SourceUnits,
    source: Arc<StatusAdapter>,
    pending: Vec<(UnitKind, tokio::sync::Mutex<Option<u64>>)>,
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
    pub(crate) fn setup_feature(&self) -> crate::permission_setup::Feature {
        crate::permission_setup::Feature::reader(self.token)
    }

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

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AbilityLauncherKind {
    Verified,
    Unverified,
}

#[cfg(target_os = "macos")]
pub(crate) const fn ability_launcher_kind() -> AbilityLauncherKind {
    if cfg!(macos_ability_readers_reviewed) {
        AbilityLauncherKind::Verified
    } else {
        AbilityLauncherKind::Unverified
    }
}

#[cfg(any(target_os = "macos", test))]
fn macos_14_or_newer(version: std::io::Result<u32>) -> bool {
    version.is_ok_and(|major| major >= 14)
}

impl Default for AbilityPlane {
    fn default() -> Self {
        let source: Arc<dyn StatusSource> = match platform() {
            Platform::Windows => Arc::new(outlook::source::OutlookSource::new(None)),
            Platform::Linux => Arc::new(eds::EdsSource::production()),
            Platform::MacOs => Arc::new(UnavailableSource(platform())),
        };
        #[cfg(target_os = "macos")]
        let version_supported = macos_14_or_newer(cerebellum_macos::macos_major_version());
        #[cfg(not(target_os = "macos"))]
        let version_supported = true;
        let plane = Self::with_readers(platform(), source, version_supported);
        #[cfg(target_os = "macos")]
        let plane = Self {
            helpers: Some(helper::Helpers::at_startup(
                ability_launcher_kind() == AbilityLauncherKind::Verified,
            )),
            ..plane
        };
        plane
    }
}

impl AbilityPlane {
    #[cfg(app_commands_test_support)]
    pub(crate) fn for_mail_privacy_test() -> Self {
        Self::new(
            Platform::MacOs,
            Arc::new(UnavailableSource(Platform::MacOs)),
            true,
        )
    }

    /// Offers only what this build has a reader for.
    fn with_readers(platform: Platform, source: Arc<dyn StatusSource>, macos_14: bool) -> Self {
        Self {
            offered: readable_tokens(platform),
            ..Self::new(platform, source, macos_14)
        }
    }

    #[cfg(test)]
    pub(crate) fn pretend(&mut self, platform: Platform) {
        self.platform = platform;
        self.offered = readable_tokens(platform);
    }

    #[cfg(test)]
    pub(crate) fn as_built_for(platform: Platform) -> Self {
        Self::with_readers(platform, Arc::new(UnavailableSource(platform)), true)
    }

    // The platform adapter supplies the OS-version decision once, without
    // asking a helper or opening a source during request admission.
    fn new(platform: Platform, source: Arc<dyn StatusSource>, macos_14_or_newer: bool) -> Self {
        Self {
            platform,
            offered: platform.tokens(),
            macos_14_or_newer,
            units: SourceUnits::new(platform),
            source: Arc::new(StatusAdapter(source)),
            pending: UnitKind::for_platform(platform)
                .iter()
                .map(|&kind| (kind, tokio::sync::Mutex::new(None)))
                .collect(),
            helpers: None,
            #[cfg(test)]
            after_reserve: None,
        }
    }

    pub(crate) const fn offered(&self) -> &'static [Token] {
        self.offered
    }

    /// Whether this build knows `name` as a built-in ability but doesn't offer
    /// it. A name that doesn't resolve is otherwise an uninstalled package,
    /// whose saved permissions are deleted for every agent. A hidden built-in
    /// keeps them, and a withdrawal removes only the one it names.
    pub(crate) fn hides(&self, name: &str) -> bool {
        hidden_builtin(self.platform, name)
            || crate::ability_catalog::reconcile::builtin_reader(name)
                .is_some_and(|token| !self.offered.contains(&token))
    }

    fn os_unsupported(&self, token: Token) -> bool {
        self.platform == Platform::MacOs
            && !self.macos_14_or_newer
            && matches!(token, Token::Calendar | Token::Reminders)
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
        let detail = journal::read_detail(token, op, &scope);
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
        saved: Vec<String>,
    ) -> Result<Vec<ScopeChoice>, PickError> {
        let operation = ReadOperation::OfferChoices { request, saved };
        match self.offer(browser, facts, gate, token, operation).await? {
            ReadReply::OfferChoices(choices) => Ok(choices),
            _ => unreachable!("offer choices return internal records"),
        }
    }

    /// What a turn-on card offers for a store, and what its answer is checked
    /// against. A store with an id covering everything offers only that id on
    /// a card. The store is checked to be available, but nothing in it is
    /// listed: the person has not agreed to a read yet, and the card must not
    /// carry the names or addresses of the people they write with.
    pub(crate) async fn card_choices(
        &self,
        browser: &BrowserPlane,
        facts: &AcceptedBindFacts,
        gate: Arc<TerminalArbiter>,
        token: Token,
        request: PickRequest,
    ) -> Result<Vec<ScopeChoice>, PickError> {
        let ScopeCheck::Covering { all } = token.info().scope_check else {
            return self
                .offer_choices(browser, facts, gate, token, request, Vec::new())
                .await;
        };
        let operation = ReadOperation::OfferReady(request);
        self.offer(browser, facts, gate, token, operation).await?;
        Ok(vec![card_text::covering_choice(all)])
    }

    async fn offer(
        &self,
        browser: &BrowserPlane,
        facts: &AcceptedBindFacts,
        gate: Arc<TerminalArbiter>,
        token: Token,
        operation: ReadOperation,
    ) -> Result<ReadReply, PickError> {
        if !self.platform.tokens().contains(&token) {
            return Err(PickError::unavailable(
                token.as_str(),
                "ability_token_unknown",
            ));
        }
        if self.os_unsupported(token) {
            return Err(PickError::unavailable(token.as_str(), "os_unsupported"));
        }
        let detail = journal::choices_detail(token);
        let result = self
            .journaled_read(
                browser,
                facts,
                detail,
                token,
                gate.clone(),
                operation,
                || Ok(()),
            )
            .await;
        if gate.gate.stopped() {
            return Err(PickError::Stopped);
        }
        match result {
            Ok(Some(reply)) => Ok(reply),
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
        ReadReply::OfferChoices(_) | ReadReply::OfferReady => {
            unreachable!("wire reads do not return internal replies")
        }
    }
}

fn check_message_scope(
    token: Token,
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
) -> Result<(), Refusal> {
    if op == "messages.list"
        && matches!(token, Token::Messages | Token::Mail)
        && token.info().scope_check == ScopeCheck::Containers
    {
        let id = args.as_json()[token.info().scope_key]
            .as_str()
            .expect("validated message container");
        if !scope.contains(id) {
            return Err(Refusal::OutOfScope);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
enum Refusal {
    ArgsInvalid,
    TokenUnknown,
    ScopeInvalid,
    OutOfScope,
    SourceFailed,
    SourceTimeout,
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
            Self::ArgsInvalid => ("ability_args_invalid", "the ability arguments are invalid"),
            Self::TokenUnknown => (
                "ability_token_unknown",
                "the ability token is not declared by this build",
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

/// The refusal every ability gives for a list cursor it doesn't accept.
pub(crate) fn args_invalid() -> Value {
    let (outcome, message) = Refusal::ArgsInvalid.wire();
    json!({"outcome": outcome, "message": message})
}

#[cfg(test)]
mod tests;

#[cfg(all(test, target_os = "macos"))]
#[test]
fn default_helpers_resolve_beside_the_kernel_executable_path() {
    let executable = cerebellum_macos::process_executable_path(std::process::id())
        .unwrap()
        .unwrap();
    let installed = executable.parent().unwrap();
    let plane = AbilityPlane::default();
    let helpers = plane.helpers.unwrap();
    for (unit, name) in [
        (UnitKind::Pim, "ck-cerebellum-pim"),
        (UnitKind::Fda, "ck-cerebellum-fda"),
    ] {
        assert_eq!(
            helpers.for_unit(unit).executable_path().unwrap(),
            installed.join(name)
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn default_ability_helpers_use_the_compiled_review() {
    use crate::ability_helper::macos::AbilityHelperLauncher;

    let reviewed = option_env!("CEREBELLUM_MACOS_ABILITY_READERS_REVIEW_REVISION")
        .is_some_and(|revision| !revision.trim().is_empty());
    let expected = if reviewed {
        AbilityLauncherKind::Verified
    } else {
        AbilityLauncherKind::Unverified
    };
    assert_eq!(ability_launcher_kind(), expected);

    let helpers = AbilityPlane::default().helpers.unwrap();
    for kind in [UnitKind::Pim, UnitKind::Fda] {
        assert_eq!(
            helpers
                .for_unit(kind)
                .uses_launcher::<AbilityHelperLauncher>(),
            reviewed,
            "{kind:?} launcher"
        );
    }
}
#[cfg(test)]
pub(crate) use tests::fake_calendar_plane;
