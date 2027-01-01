//! Internal readers and pick listings for personal-data abilities.

pub mod budgets;
pub mod call;

use std::sync::Arc;

use cerebellum_ability::{
    app_command::AppCommand,
    cursor::CursorContext,
    package::{HostBuiltin, HOST_BUILTINS, PHOTOSHOP_EXPORT},
    tokens::{Platform, ScopeCheck, Token},
    validate_args, validate_scope, BoundScope, ValidatedArgs, ValidationError,
};
use cerebellum_core::activity::{ActivityLog, Place};
use serde_json::{json, Value};

#[cfg(all(test, target_os = "macos"))]
use crate::ability_source::UnitKind;

use crate::{
    ability::call::AbilityCall,
    ability_grants::{
        card_picks::{PickError, PickRequest},
        card_text, GuardRefusal, InvocationGuard,
    },
    ability_source::{QueueError, Source, SourceUnits},
    AcceptedBindFacts,
};

pub mod activity;
pub mod choices;
#[cfg(all(feature = "desk-probe", any(target_os = "macos", all(test, unix))))]
pub mod desk;
mod eds;
mod helper;
#[cfg(all(test, target_os = "macos"))]
pub(crate) fn helper_failure_code(error: crate::ability_helper::Failure) -> &'static str {
    helper::failure(error).wire().0
}
pub mod managed;
pub mod operations;
mod outlook;
pub mod routes;
pub mod serving;
use serving::{ReadOperation, ReadReply, ReadRequest, ReadResult, ReadStage, ScopeChoice};

pub use cerebellum_ability::package::MAIL_DRAFTS;

/// Whether the build bound the review key for the built-in that declares
/// `command` on this `platform`. A key for a different built-in is not enough.
pub fn app_command_reviewed(platform: Platform, command: AppCommand) -> bool {
    command_owner(command).is_some_and(|builtin| host_builtin_reviewed(builtin, platform))
}

#[cfg(any(test, ability_fixtures))]
pub fn app_command_reviewed_with(
    bound_keys: &str,
    platform: Platform,
    command: AppCommand,
) -> bool {
    command_owner(command).is_some_and(|builtin| reviewed_with(bound_keys, builtin, platform))
}

/// Whether this build may change items in Calendar, Reminders and Contacts on
/// `platform`. The build script sets the flag only when the build names a
/// completed security review for the readers and another for the changes.
#[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
pub const fn organizer_changes_reviewed(platform: Platform) -> bool {
    cfg!(organizer_changes_reviewed) && matches!(platform, Platform::MacOs)
}

fn command_owner(command: AppCommand) -> Option<&'static HostBuiltin> {
    let owner = match command {
        AppCommand::MailCreateDraft | AppCommand::MailSend => MAIL_DRAFTS,
        AppCommand::PhotoshopDocuments | AppCommand::PhotoshopExport => PHOTOSHOP_EXPORT,
    };
    host_builtin(owner)
}

pub fn host_builtin(name: &str) -> Option<&'static HostBuiltin> {
    HOST_BUILTINS.iter().find(|builtin| builtin.name == name)
}

pub use crate::ability_catalog::reconcile::resolve::{host_builtin_reviewed, platform};

#[cfg(any(test, ability_fixtures))]
fn reviewed_with(bound_keys: &str, builtin: &HostBuiltin, platform: Platform) -> bool {
    let platform = match platform {
        Platform::MacOs => "macos",
        Platform::Windows => "windows",
        Platform::Linux => "linux",
    };
    builtin.platform == platform && bound_keys.split(',').any(|key| key == builtin.review_key)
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
pub fn manifest_capabilities() -> impl Iterator<Item = String> {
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
pub trait StatusSource: Send + Sync + 'static {
    #[allow(
        clippy::result_unit_err,
        reason = "the reader reports that status is unavailable without exposing the adapter's error"
    )]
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
pub struct Availability {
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

pub struct AbilityPlane {
    pub(crate) platform: Platform,
    /// The built-in abilities that people and Fonsos can see.
    offered: &'static [Token],
    macos_14_or_newer: bool,
    units: SourceUnits,
    source: Arc<StatusAdapter>,
    helpers: Option<helper::Helpers>,
    #[cfg(any(test, ability_fixtures))]
    before_read: Option<Arc<dyn Fn() + Send + Sync>>,
}

pub struct StoreCall<'a> {
    token: Token,
    op: &'a str,
    args: ValidatedArgs,
    scope: Option<&'a Value>,
}

pub fn reader_feature(token: Token) -> cerebellum_core::permission_feature::Feature {
    use cerebellum_core::permission_feature::Feature;
    match token {
        Token::Calendar => Feature::Calendar,
        Token::Reminders => Feature::Reminders,
        Token::Contacts => Feature::Contacts,
        Token::Mail => Feature::Mail,
        Token::Messages => Feature::Messages,
        Token::Notes => Feature::Notes,
    }
}

impl<'a> StoreCall<'a> {
    pub(crate) fn setup_feature(&self) -> cerebellum_core::permission_feature::Feature {
        reader_feature(self.token)
    }

    /// Validate arguments without consulting a source or a grant. The tool can
    /// report the schema problem before asking the person to turn the ability on.
    pub fn prepare(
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
pub enum AbilityLauncherKind {
    Verified,
    Unverified,
}

#[cfg(target_os = "macos")]
pub const fn ability_launcher_kind() -> AbilityLauncherKind {
    if cfg!(macos_ability_readers_reviewed) {
        AbilityLauncherKind::Verified
    } else {
        AbilityLauncherKind::Unverified
    }
}

#[cfg(any(target_os = "macos", test, ability_fixtures))]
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
    #[cfg(any(app_commands_test_support, all(unix, feature = "test-support")))]
    pub fn for_mail_privacy_test() -> Self {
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

    #[cfg(any(test, ability_fixtures))]
    pub fn pretend(&mut self, platform: Platform) {
        self.platform = platform;
        self.offered = readable_tokens(platform);
    }

    #[cfg(any(test, ability_fixtures))]
    pub fn as_built_for(platform: Platform) -> Self {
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
            helpers: None,
            #[cfg(any(test, ability_fixtures))]
            before_read: None,
        }
    }

    pub const fn offered(&self) -> &'static [Token] {
        self.offered
    }

    pub const fn platform(&self) -> Platform {
        self.platform
    }

    /// The queue that lets only one organizer change use the helper at a time.
    /// A platform without helpers has no queue.
    #[cfg(any(test, ability_fixtures, organizer_changes_reviewed))]
    pub fn change_turns(&self) -> Option<&Arc<crate::ability_helper::change_turn::ChangeTurns>> {
        self.helpers.as_ref().map(helper::Helpers::change_turns)
    }

    fn os_unsupported(&self, token: Token) -> bool {
        self.platform == Platform::MacOs
            && !self.macos_14_or_newer
            && matches!(token, Token::Calendar | Token::Reminders)
    }

    #[cfg(any(test, ability_fixtures, all(feature = "desk-probe", unix)))]
    pub async fn read_guarded(
        &self,
        gate: Arc<dyn AbilityCall>,
        call: StoreCall<'_>,
        guard: &Arc<InvocationGuard>,
        on_commit: impl FnOnce(),
    ) -> Result<Option<Value>, (&'static str, &'static str)> {
        self.read_checked(gate, call, guard, on_commit)
            .await
            .map_err(Refusal::wire)
    }

    pub async fn read_checked(
        &self,
        gate: Arc<dyn AbilityCall>,
        call: StoreCall<'_>,
        guard: &Arc<InvocationGuard>,
        on_commit: impl FnOnce(),
    ) -> Result<Option<Value>, Refusal> {
        let StoreCall {
            token,
            op,
            args,
            scope,
        } = call;
        let ids = guard
            .reach()
            .store_ids(token.as_str())
            .map_err(|error| Refusal::UseRefused(error.code()))?;
        let picked = validate_scope(token, &json!({token.info().scope_key: ids}))
            .map_err(|_| Refusal::ScopeInvalid)?;
        let scope = match scope {
            None => picked,
            Some(scope) => {
                let scope =
                    validate_scope(token, scope).map_err(|_| Refusal::RequestScopeInvalid)?;
                if !scope.is_subset_of(&picked) {
                    return Err(Refusal::UseRefused("ability_out_of_reach"));
                }
                scope
            }
        };
        if let Some(cursor) = args.cursor() {
            CursorContext::for_call(token, op, &args, &scope)
                .and_then(|context| context.validate(cursor))
                .map_err(|_| Refusal::ArgsInvalid)?;
        }
        check_message_scope(token, op, &args, &scope)
            .map_err(|_| Refusal::UseRefused("ability_out_of_reach"))?;
        if !self.platform.tokens().contains(&token) {
            return Err(Refusal::TokenUnknown);
        }
        if self.os_unsupported(token) {
            return Err(Refusal::Unavailable("os_unsupported"));
        }
        let operation = ReadOperation::Call {
            op: op.to_owned(),
            args,
            scope,
        };
        self.read_at_source(token, gate, operation, Some(guard), || {
            on_commit();
            Ok(())
        })
        .await
        .map(|result| result.map(wire_read))
    }

    pub async fn offer_choices(
        &self,
        log: &ActivityLog,
        facts: &AcceptedBindFacts,
        gate: Arc<dyn AbilityCall>,
        token: Token,
        request: PickRequest,
        saved: Vec<String>,
    ) -> Result<Vec<ScopeChoice>, PickError> {
        let operation = ReadOperation::OfferChoices { request, saved };
        match self.offer(log, facts, gate, token, operation).await? {
            ReadReply::OfferChoices(choices) => Ok(choices),
            _ => unreachable!("offer choices return internal records"),
        }
    }

    /// What a turn-on card offers for a store, and what its answer is checked
    /// against. A store with an id covering everything offers only that id on
    /// a card. The store is checked to be available, but nothing in it is
    /// listed: the person has not agreed to a read yet, and the card must not
    /// carry the names or addresses of the people they write with.
    pub async fn card_choices(
        &self,
        log: &ActivityLog,
        facts: &AcceptedBindFacts,
        gate: Arc<dyn AbilityCall>,
        token: Token,
        request: PickRequest,
    ) -> Result<Vec<ScopeChoice>, PickError> {
        let ScopeCheck::Covering { all } = token.info().scope_check else {
            return self
                .offer_choices(log, facts, gate, token, request, Vec::new())
                .await;
        };
        let operation = ReadOperation::OfferReady(request);
        self.offer(log, facts, gate, token, operation).await?;
        Ok(vec![card_text::covering_choice(all)])
    }

    async fn offer(
        &self,
        log: &ActivityLog,
        facts: &AcceptedBindFacts,
        gate: Arc<dyn AbilityCall>,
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
        #[cfg(notes_reviewed)]
        let again = matches!(
            &operation,
            ReadOperation::OfferChoices { request, .. } | ReadOperation::OfferReady(request)
                if token == Token::Notes && request.allows_setup()
        )
        .then(|| operation.clone());
        let result = self.read(token, gate.clone(), operation, || Ok(())).await;
        #[cfg(notes_reviewed)]
        let result = match (result, again) {
            (Err(Refusal::NotesPermission), Some(operation)) => {
                match crate::notes_port::question_state() {
                    Ok(question) => {
                        let again = self.read(token, gate.clone(), operation, || Ok(()));
                        Box::pin(crate::notes_port::question::finish_offer(
                            &question, &gate, again,
                        ))
                        .await
                    }
                    Err(refusal) => Err(refusal),
                }
            }
            (Err(Refusal::NotesPermission), None) => Err(Refusal::Unavailable("setup_needed")),
            (result, _) => result,
        };
        let (how, count) = match &result {
            _ if gate.stopped() => ("stopped", None),
            Err(error) => (error.wire().0, None),
            Ok(None) => ("stopped", None),
            Ok(Some(ReadReply::OfferChoices(choices))) => ("ok", Some(choices.len())),
            Ok(Some(_)) => ("ok", None),
        };
        activity::note(
            log,
            facts,
            "ability.scope_choices",
            Place::ability(token.as_str()),
            how,
            count,
        );
        if gate.stopped() {
            return Err(PickError::Stopped);
        }
        match result {
            Ok(Some(reply)) => Ok(reply),
            Ok(None) => Err(PickError::Stopped),
            Err(Refusal::OfferSetupDeclined) => Err(PickError::SetupDeclined { store: token }),
            Err(refusal) => Err(PickError::unavailable(token.as_str(), refusal.wire().0)),
        }
    }

    async fn read(
        &self,
        token: Token,
        gate: Arc<dyn AbilityCall>,
        operation: ReadOperation,
        commit: impl FnOnce() -> Result<(), Refusal>,
    ) -> ReadResult {
        self.read_at_source(token, gate, operation, None, commit)
            .await
    }

    async fn read_at_source(
        &self,
        token: Token,
        gate: Arc<dyn AbilityCall>,
        operation: ReadOperation,
        guard: Option<&Arc<InvocationGuard>>,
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
                #[cfg(any(test, ability_fixtures))]
                if let Some(hook) = &self.before_read {
                    hook();
                }
                if gate.stopped() {
                    return Ok(None);
                }
                let mut stage = ReadStage::Complete;
                let mut flight = None;
                if let Some(guard) = guard {
                    let end = Some(lease.source_deadline());
                    if token == Token::Mail && guard.mail_call().is_some() {
                        let preflight = ReadRequest {
                            token,
                            gate: Arc::clone(&gate),
                            operation: ReadOperation::Preflight,
                            stage: ReadStage::Preflight,
                            _flight: guard.reserve_read(end).await.map_err(Refusal::Guard)?,
                        };
                        if self.serve(&mut lease, preflight).await?.is_none() {
                            return Ok(None);
                        }
                        stage = ReadStage::Data;
                    }
                    flight = guard.reserve_read(end).await.map_err(Refusal::Guard)?;
                }
                if gate.stopped() {
                    return Ok(None);
                }
                commit()?;
                let request = ReadRequest {
                    token,
                    gate,
                    operation,
                    stage,
                    _flight: flight,
                };
                self.serve(&mut lease, request).await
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
    if ((op == "messages.list" && matches!(token, Token::Messages | Token::Mail))
        || (op == "notes.list" && token == Token::Notes))
        && token.info().scope_check == ScopeCheck::Containers
    {
        let id = args.as_json()[token.info().scope_key]
            .as_str()
            .expect("validated message container");
        if !scope.contains_container(id) {
            return Err(Refusal::OutOfScope);
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub enum Refusal {
    ArgsInvalid,
    TokenUnknown,
    ScopeInvalid,
    RequestScopeInvalid,
    OutOfScope,
    SourceFailed,
    SourceTimeout,
    #[cfg(any(notes_reviewed, test))]
    NotesUnresponsive,
    #[cfg(notes_reviewed)]
    NotesPermission,
    ScopeStale,
    ItemNotFound,
    RecurrenceUnsupported,
    OfferSetupDeclined,
    Unavailable(&'static str),
    UseRefused(&'static str),
    Guard(GuardRefusal),
}
impl Refusal {
    pub fn wire(self) -> (&'static str, &'static str) {
        match self {
            Self::ArgsInvalid => ("ability_args_invalid", "the ability arguments are invalid"),
            Self::TokenUnknown => (
                "ability_token_unknown",
                "the ability token is not declared by this build",
            ),
            Self::ScopeInvalid => ("ability_scope_invalid", "the ability scope is invalid"),
            Self::RequestScopeInvalid => ("ability_request_invalid", Self::ScopeInvalid.wire().1),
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
            #[cfg(any(notes_reviewed, test))]
            Self::NotesUnresponsive => (
                "ability_source_timeout",
                "Notes didn't answer in time: try again, and if that fails too, ask the person to check Notes on your Mac.",
            ),
            #[cfg(notes_reviewed)]
            Self::NotesPermission => (
                "permission_missing",
                card_text::NOTES_PERMISSION_REMEDY,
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
            Self::OfferSetupDeclined => (
                "ability_setup_declined",
                "the personal-store setup was declined or unanswered",
            ),
            Self::Unavailable(reason) => (reason, "the ability token is unavailable"),
            Self::UseRefused(code) => (code, ""),
            Self::Guard(reason) => (reason.code(), ""),
        }
    }
}

#[cfg(any(test, ability_fixtures))]
pub(crate) mod for_tests;
#[cfg(test)]
mod reader_tests;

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
