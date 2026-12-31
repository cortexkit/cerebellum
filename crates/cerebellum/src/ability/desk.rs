//! Owner-run checks of `ck-cerebellum-pim` and `ck-cerebellum-fda` placed next to
//! the example executable. Neither the daemon nor its journal or grant files are used.

use std::{
    ffi::OsString,
    io::{BufRead, Write},
    sync::{atomic::AtomicBool, Arc},
};

use cerebellum_ability::{mime, tokens::ScopeCheck, Platform, Token};
use cerebellum_core::identity::{ProfileDisposition, RouteIdentity, RouteSurface, SessionKind};
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::time::Instant;

use super::{AbilityPlane, ScopeChoice, StoreCall};
use crate::{
    ability::call::AbilityCall,
    ability_grants::{
        card_picks::{PickError, PickRequest},
        turn_on::AbilityVersion,
        AbilityGrants, GrantRow, InvocationGuard, Picks, Reach,
    },
    ability_helper::{
        Completion, ErrorCode, Failure, Manager, PermissionStatus, Reply, Request, TokenStatus,
    },
    ability_source::{UnitKind, SOURCE_LIMIT},
    AcceptedBindFacts,
};

#[cfg(any(test, organizer_changes_reviewed))]
mod changes;

const PROBE_ID: &str = "macos-abilities-desk-check";
const USAGE: &str = "usage: macos_abilities_desk_check status | cleanup-check | \
                     (setup | choices | read) <calendar|reminders|contacts|messages|mail> | \
                     changes [calendar|reminders|contacts]";
const HALF_WINDOW_MS: i64 = 46 * 24 * 60 * 60 * 1_000;
const MAX_GETS: usize = 5;
/// The most chats read under "All chats"; any beyond are reported unverified.
const MAX_DESK_CHATS: usize = 20;
const MAIL_COUNT_OP: &str = "desk.mailbox_counts";
const MAIL_BODY_OP: &str = "desk.mail_body_steps";
const CONVERSATION_TEXT_OP: &str = "desk.conversation_text_counts";
type Verdict<T = ()> = Result<T, &'static str>;

#[derive(Clone, Copy)]
enum Arm {
    Status,
    Setup(Token),
    Choices(Token),
    Read(Token),
    /// Change items in new places, for one token or for all three.
    Changes(Option<Token>),
    CleanupCheck,
}

impl Arm {
    fn parse(args: &[OsString]) -> Verdict<Self> {
        match args {
            [arm] if arm == "status" => Ok(Self::Status),
            [arm] if arm == "cleanup-check" => Ok(Self::CleanupCheck),
            [arm] if arm == "changes" => Ok(Self::Changes(None)),
            [arm, token] => {
                let name = token.to_str().ok_or(USAGE)?;
                let token = Platform::MacOs
                    .tokens()
                    .iter()
                    .copied()
                    .filter(|&token| token != Token::Notes)
                    .find(|&token| name == short_name(token) || name == token.as_str())
                    .ok_or(USAGE)?;
                match arm.to_str() {
                    Some("setup") => Ok(Self::Setup(token)),
                    Some("choices") => Ok(Self::Choices(token)),
                    Some("read") => Ok(Self::Read(token)),
                    Some("changes") if !matches!(token, Token::Messages | Token::Mail) => {
                        Ok(Self::Changes(Some(token)))
                    }
                    _ => Err(USAGE),
                }
            }
            _ => Err(USAGE),
        }
    }
}

fn short_name(token: Token) -> &'static str {
    match token {
        Token::Calendar => "calendar",
        Token::Reminders => "reminders",
        Token::Contacts => "contacts",
        Token::Messages => "messages",
        Token::Mail => "mail",
        Token::Notes => "notes",
    }
}

struct Driver {
    ability: AbilityPlane,
    activity: cerebellum_core::activity::ActivityLog,
    grants: Arc<AbilityGrants>,
    facts: AcceptedBindFacts,
    /// The person asked to stop. Only a run of changes looks at it.
    stopped: AtomicBool,
}

#[derive(Default)]
struct ReadCounts {
    listed: usize,
    more: bool,
    matched: usize,
    bodies: usize,
    texts: usize,
    /// Mail only: each opened message's id and reported body state. The id
    /// goes back to the helper and is never printed.
    opened: Vec<(Value, Value)>,
}

// The names the desk output may print. A diagnostic value outside its list
// is counted as `unknown`, so the output never repeats a helper's text.
const BODY_STATES: &[&str] = &["ok", "html", "no_text", "not_downloaded", "undecodable"];
const BODY_STEPS: &[&str] = &[
    "ok",
    "html",
    "no_text",
    "plain_undecodable",
    "html_undecodable",
    "bad_location",
    "mailbox_dir_missing",
    "mailbox_dir_failed",
    "entries_failed",
    "no_store_dir",
    "too_many_stores",
    "file_absent",
    "open_failed",
    "multiple_full",
    "multiple_partial",
    "read_failed",
    "too_large",
    "frame_failed",
    "mime_malformed",
    "mime_too_deep",
    "mime_too_many_parts",
];
/// Why a body part could not be decoded (`mime::TextFailureStep` names).
const DECODE_STEPS: &[&str] = &[
    "transfer_unknown",
    "transfer_decode",
    "charset_unknown",
    "charset_mismatch_utf8",
    "charset_mismatch",
];
const ALTERNATE_ROUTES: &[&str] = &["unreversed", "flat", "no_store", "none"];
const FRAME_SHAPES: &[&str] = &[
    "digits_lf",
    "digits_crlf",
    "digits_padded",
    "leading_space",
    "no_digits",
    "no_line_end",
    "length_overflow",
    "zero_length",
    "length_exceeds_file",
    "other",
    "unreadable",
];
const NO_TEXT_REASONS: [&str; 12] = [
    "text",
    "body_text",
    "blank_shadows_body",
    "body_undecodable",
    "text_unreadable",
    "associated",
    "retracted",
    "event",
    "attachment_only",
    "body_empty",
    "text_blank",
    "both_empty",
];
/// Why the reader found an `attributedBody` undecodable: the decoder's
/// refusal steps (`typedstream::Undecodable` names), then `not_blob`.
const UNDECODABLE_STEPS: &[&str] = &[
    "too_large",
    "header",
    "truncated",
    "integer_tag_float",
    "integer_tag_object",
    "integer_tag_reserved",
    "bad_reference",
    "negative_length",
    "limit",
    "bad_encoding",
    "array_type",
    "struct_type",
    "union_type",
    "pointer_type",
    "other_type",
    "trailing_bytes",
    "root_not_object",
    "root_class",
    "string_not_object",
    "string_class",
    "string_layout",
    "invalid_utf8",
    "not_blob",
];
/// What a decoded `attributedBody` held when it held no visible text.
const DECODED_EMPTY: [&str; 3] = ["zero_length", "whitespace_only", "replacement_only"];
/// For messages counted as `body_empty`: how many have each of these
/// chat.db columns set (`attachment_rows`: rows in the attachment table),
/// then how many have none of them.
const EMPTY_BODY_KINDS: [&str; 11] = [
    "subject",
    "balloon_bundle_id",
    "payload_data",
    "message_summary_info",
    "date_edited",
    "expressive_send_style_id",
    "is_audio_message",
    "associated_message_guid",
    "is_empty",
    "attachment_rows",
    "none",
];

/// Counts of values from a fixed name list, plus values outside it.
struct Named {
    names: &'static [&'static str],
    counts: Vec<u64>,
    unknown: u64,
    /// Print every name, not only the ones counted.
    all: bool,
}

impl Named {
    fn new(names: &'static [&'static str], all: bool) -> Self {
        Self {
            names,
            counts: vec![0; names.len()],
            unknown: 0,
            all,
        }
    }

    fn add(&mut self, value: Option<&str>) {
        match self.names.iter().position(|name| Some(*name) == value) {
            Some(index) => self.counts[index] += 1,
            None => self.unknown += 1,
        }
    }

    fn merge(&mut self, other: &Self) {
        for (count, more) in self.counts.iter_mut().zip(&other.counts) {
            *count += more;
        }
        self.unknown += other.unknown;
    }
}

impl std::fmt::Display for Named {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut any = false;
        for (name, count) in self.names.iter().zip(&self.counts) {
            if self.all || *count > 0 {
                write!(f, "{}{name}={count}", if any { " " } else { "" })?;
                any = true;
            }
        }
        if self.unknown > 0 {
            write!(f, "{}unknown={}", if any { " " } else { "" }, self.unknown)?;
            any = true;
        }
        if !any {
            f.write_str("-")?;
        }
        Ok(())
    }
}

/// Mail bodies: the state each get reported and the step the desk helper
/// names for it.
struct BodyTally {
    states: Named,
    steps: Named,
    alternate: Named,
    frame: Named,
    /// Why a body part could not be decoded: the decoder's step, the
    /// declared charset and the transfer encoding, as its fixed names.
    decode: Named,
    charset: Named,
    transfer: Named,
    account_dir_missing: u64,
    mailbox_dir_elsewhere: u64,
    state_mismatch: u64,
    unavailable: u64,
    versions: u64,
    highest_version: u64,
}

impl Default for BodyTally {
    fn default() -> Self {
        Self {
            states: Named::new(BODY_STATES, true),
            steps: Named::new(BODY_STEPS, false),
            alternate: Named::new(ALTERNATE_ROUTES, false),
            frame: Named::new(FRAME_SHAPES, false),
            decode: Named::new(DECODE_STEPS, false),
            charset: Named::new(mime::CHARSET_NAMES, false),
            transfer: Named::new(mime::TRANSFER_NAMES, false),
            account_dir_missing: 0,
            mailbox_dir_elsewhere: 0,
            state_mismatch: 0,
            unavailable: 0,
            versions: 0,
            highest_version: 0,
        }
    }
}

impl BodyTally {
    fn add(&mut self, state: &Value, reply: Option<&Value>) {
        self.states.add(state.as_str());
        let Some(reply) = reply.and_then(Value::as_object) else {
            self.unavailable += 1;
            return;
        };
        let text = |key: &str| reply.get(key).and_then(Value::as_str);
        let number = |key: &str| reply.get(key).and_then(Value::as_u64);
        self.steps.add(text("step"));
        // Probes that did not apply to this body report "not_checked".
        if let Some(route) = text("alternate").filter(|route| *route != "not_checked") {
            self.alternate.add(Some(route));
        }
        if let Some(shape) = text("frame").filter(|shape| *shape != "not_checked") {
            self.frame.add(Some(shape));
        }
        for (key, named) in [
            ("decode_step", &mut self.decode),
            ("charset", &mut self.charset),
            ("transfer", &mut self.transfer),
        ] {
            if let Some(name) = text(key).filter(|name| *name != "not_checked") {
                named.add(Some(name));
            }
        }
        self.account_dir_missing += u64::from(number("account_dir") == Some(0));
        self.mailbox_dir_elsewhere +=
            u64::from(number("mailbox_dir_elsewhere").is_some_and(|count| count > 0));
        self.state_mismatch += u64::from(text("state") != state.as_str());
        self.versions = self.versions.max(number("versions").unwrap_or(0));
        self.highest_version = self
            .highest_version
            .max(number("highest_version").unwrap_or(0));
    }

    fn merge(&mut self, other: &Self) {
        self.states.merge(&other.states);
        self.steps.merge(&other.steps);
        self.alternate.merge(&other.alternate);
        self.frame.merge(&other.frame);
        self.decode.merge(&other.decode);
        self.charset.merge(&other.charset);
        self.transfer.merge(&other.transfer);
        self.account_dir_missing += other.account_dir_missing;
        self.mailbox_dir_elsewhere += other.mailbox_dir_elsewhere;
        self.state_mismatch += other.state_mismatch;
        self.unavailable += other.unavailable;
        self.versions = self.versions.max(other.versions);
        self.highest_version = self.highest_version.max(other.highest_version);
    }
}

impl std::fmt::Display for BodyTally {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "states {} steps {} alternate {} frame {} decode {} charset {} transfer {} \
             account_dir_missing={} mailbox_dir_elsewhere={} state_mismatch={} unavailable={} \
             versions={} highest_version={}",
            self.states,
            self.steps,
            self.alternate,
            self.frame,
            self.decode,
            self.charset,
            self.transfer,
            self.account_dir_missing,
            self.mailbox_dir_elsewhere,
            self.state_mismatch,
            self.unavailable,
            self.versions,
            self.highest_version,
        )
    }
}

/// Why one conversation's examined messages had no text, or the fixed name
/// of the reason the desk helper gave no complete answer.
struct WhyCounts(Result<WhyValues, &'static str>);

/// The names a `why: unavailable` line may give. First the SQLite refusals
/// the desk helper names when the store refused its read (the same list as
/// the helper's), then why the call itself failed: the host's wait for the
/// helper, the error code the helper answered with, or a reply without
/// every count. Any other name prints as `other`.
const UNAVAILABLE_REASONS: &[&str] = &[
    "busy",
    "busy_recovery",
    "locked",
    "deadline",
    "wal_size",
    "wal_index",
    "io_read",
    "io_other",
    "cantopen",
    "protocol",
    "too_big",
    "read_only",
    "sqlite_other",
    "not_sqlite",
    "helper_unverified",
    "helper_revision_mismatch",
    "helper_timed_out",
    "helper_failed",
    "helper_stopped",
    "ability_scope_stale",
    "ability_item_not_found",
    "ability_source_timeout",
    "ability_source_failed",
    "unexpected_reply",
    "incomplete_reply",
    "other",
];

fn unavailable_reason(name: &str) -> &'static str {
    UNAVAILABLE_REASONS
        .iter()
        .find(|known| **known == name)
        .copied()
        .unwrap_or("other")
}

struct WhyValues {
    joined: u64,
    orphans: u64,
    recoverable: Option<u64>,
    absent_columns: u64,
    reasons: [u64; NO_TEXT_REASONS.len()],
    /// Counts in `UNDECODABLE_STEPS` order.
    undecodable: Vec<u64>,
    decoded: [u64; DECODED_EMPTY.len()],
    /// Counts in `EMPTY_BODY_KINDS` order.
    empty_bodies: [u64; EMPTY_BODY_KINDS.len()],
    /// How many of the columns behind `EMPTY_BODY_KINDS` the chat.db lacks.
    empty_absent: u64,
}

impl WhyCounts {
    /// The counts from a desk call, or why there are none.
    fn from_call(reply: Verdict<Value>) -> Self {
        match reply {
            Ok(value) => Self::from_reply(Some(&value)),
            Err(reason) => Self(Err(unavailable_reason(reason))),
        }
    }

    fn from_reply(reply: Option<&Value>) -> Self {
        // A helper whose read SQLite refused answers with only the
        // refusal's name.
        if let Some(name) = reply
            .and_then(Value::as_object)
            .filter(|reply| reply.len() == 1)
            .and_then(|reply| reply.get("unavailable"))
        {
            return Self(Err(name.as_str().map_or("other", unavailable_reason)));
        }
        let values = reply.and_then(Value::as_object).and_then(|reply| {
            let number = |key: &str| reply.get(key).and_then(Value::as_u64);
            let recoverable = match reply.get("recoverable")? {
                Value::Null => None,
                value => Some(value.as_u64()?),
            };
            let mut reasons = [0; NO_TEXT_REASONS.len()];
            for (count, name) in reasons.iter_mut().zip(NO_TEXT_REASONS) {
                *count = number(name)?;
            }
            let undecodable = UNDECODABLE_STEPS
                .iter()
                .map(|name| number(&format!("undecodable_{name}")))
                .collect::<Option<_>>()?;
            let mut decoded = [0; DECODED_EMPTY.len()];
            for (count, name) in decoded.iter_mut().zip(DECODED_EMPTY) {
                *count = number(&format!("decoded_{name}"))?;
            }
            let mut empty_bodies = [0; EMPTY_BODY_KINDS.len()];
            for (count, name) in empty_bodies.iter_mut().zip(EMPTY_BODY_KINDS) {
                *count = number(&format!("empty_{name}"))?;
            }
            Some(WhyValues {
                joined: number("joined")?,
                orphans: number("orphans")?,
                recoverable,
                absent_columns: number("absent_columns")?,
                reasons,
                undecodable,
                decoded,
                empty_bodies,
                empty_absent: number("empty_absent_columns")?,
            })
        });
        Self(values.ok_or("incomplete_reply"))
    }
}

fn write_reasons(f: &mut std::fmt::Formatter<'_>, reasons: &[u64]) -> std::fmt::Result {
    for (name, count) in NO_TEXT_REASONS.iter().zip(reasons) {
        write!(f, " {name}={count}")?;
    }
    Ok(())
}

/// The undecodable steps that were counted (`-` when none), then every
/// empty-decode count.
fn write_decoding(
    f: &mut std::fmt::Formatter<'_>,
    undecodable: &[u64],
    decoded: &[u64],
) -> std::fmt::Result {
    let steps = Named {
        names: UNDECODABLE_STEPS,
        counts: undecodable.to_vec(),
        unknown: 0,
        all: false,
    };
    write!(f, " undecodable {steps} decoded")?;
    for (name, count) in DECODED_EMPTY.iter().zip(decoded) {
        write!(f, " {name}={count}")?;
    }
    Ok(())
}

/// What carries the messages counted as `body_empty`: every count, then how
/// many of the columns behind them the chat.db lacks.
fn write_empty_bodies(
    f: &mut std::fmt::Formatter<'_>,
    empty: &[u64],
    absent: u64,
) -> std::fmt::Result {
    f.write_str(" empty")?;
    for (name, count) in EMPTY_BODY_KINDS.iter().zip(empty) {
        write!(f, " {name}={count}")?;
    }
    write!(f, " absent_columns={absent}")
}

impl std::fmt::Display for WhyCounts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let values = match &self.0 {
            Ok(values) => values,
            Err(reason) => return write!(f, "unavailable reason={reason}"),
        };
        write!(
            f,
            "joined={} orphans={} recoverable=",
            values.joined, values.orphans
        )?;
        match values.recoverable {
            Some(count) => write!(f, "{count}")?,
            None => f.write_str("na")?,
        }
        write!(f, " absent_columns={}", values.absent_columns)?;
        write_reasons(f, &values.reasons)?;
        write_decoding(f, &values.undecodable, &values.decoded)?;
        write_empty_bodies(f, &values.empty_bodies, values.empty_absent)
    }
}

/// The sum over every conversation diagnosed in one read.
#[derive(Default)]
struct WhyTotals {
    containers: u64,
    unavailable: u64,
    no_rows: u64,
    /// Conversations whose listed page was empty, which pass as `empty`.
    empty: u64,
    with_orphans: u64,
    with_recoverable: u64,
    recoverable_unknown: u64,
    absent_columns: u64,
    reasons: [u64; NO_TEXT_REASONS.len()],
    undecodable: [u64; UNDECODABLE_STEPS.len()],
    decoded: [u64; DECODED_EMPTY.len()],
    empty_bodies: [u64; EMPTY_BODY_KINDS.len()],
    empty_absent: u64,
}

impl WhyTotals {
    fn add(&mut self, why: &WhyCounts) {
        self.containers += 1;
        let Ok(values) = &why.0 else {
            self.unavailable += 1;
            return;
        };
        self.no_rows += u64::from(values.joined == 0);
        self.with_orphans += u64::from(values.orphans > 0);
        match values.recoverable {
            Some(count) => self.with_recoverable += u64::from(count > 0),
            None => self.recoverable_unknown += 1,
        }
        self.absent_columns = self.absent_columns.max(values.absent_columns);
        for (total, count) in self.reasons.iter_mut().zip(values.reasons) {
            *total += count;
        }
        for (total, count) in self.undecodable.iter_mut().zip(&values.undecodable) {
            *total += count;
        }
        for (total, count) in self.decoded.iter_mut().zip(values.decoded) {
            *total += count;
        }
        for (total, count) in self.empty_bodies.iter_mut().zip(values.empty_bodies) {
            *total += count;
        }
        self.empty_absent = self.empty_absent.max(values.empty_absent);
    }
}

impl std::fmt::Display for WhyTotals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "containers={} unavailable={} no_rows={} empty={} with_orphans={} \
             with_recoverable={} recoverable_unknown={} absent_columns={}",
            self.containers,
            self.unavailable,
            self.no_rows,
            self.empty,
            self.with_orphans,
            self.with_recoverable,
            self.recoverable_unknown,
            self.absent_columns,
        )?;
        write_reasons(f, &self.reasons)?;
        write_decoding(f, &self.undecodable, &self.decoded)?;
        write_empty_bodies(f, &self.empty_bodies, self.empty_absent)
    }
}

impl Driver {
    fn new(ability: AbilityPlane) -> Self {
        Self {
            ability,
            activity: cerebellum_core::activity::ActivityLog::off(),
            grants: Arc::new(AbilityGrants::in_memory()),
            stopped: AtomicBool::new(false),
            facts: AcceptedBindFacts {
                identity: RouteIdentity {
                    conversation_key: PROBE_ID.into(),
                    agent_project_id: PROBE_ID.into(),
                    session_kind: SessionKind::Ephemeral,
                    profile_disposition: ProfileDisposition::None,
                    witness: Default::default(),
                    origin: Default::default(),
                },
                principal: None,
                operator_app: None,
                peer_build: None,
                agent_project_id_attested: false,
                acts_as_agent: false,
                session_kind_attested: false,
                control_operations: vec![],
                effective_capability_scope: Some(vec![]),
                consumer_capabilities: vec![],
                surface: RouteSurface::Tools,
                scope: None,
                call_mode: subc_protocol::call_mode::CallMode::Classic,
                codemode_head: None,
                flow_id: None,
                paired_device: None,
                history_device: None,
                record_carrier: false,
            },
        }
    }

    async fn execute(&self, arm: Arm, out: &mut impl Write, now_ms: i64) -> Verdict {
        match arm {
            Arm::Status => self.status(false, out).await,
            Arm::CleanupCheck => self.status(true, out).await,
            Arm::Setup(token) => {
                let count = self
                    .choices(token, PickRequest::DesktopChoices)
                    .await?
                    .len();
                line(out, format_args!("choices: {count}"))
            }
            Arm::Choices(token) => {
                let count = self
                    .choices(token, PickRequest::ChoicesWithoutSetup)
                    .await?
                    .len();
                line(out, format_args!("choices: {count}"))
            }
            Arm::Read(token) => self.read(token, now_ms, out).await,
            Arm::Changes(token) => self.changes(token, now_ms, out).await,
        }
    }

    #[cfg(any(test, organizer_changes_reviewed))]
    async fn changes(&self, token: Option<Token>, now_ms: i64, out: &mut impl Write) -> Verdict {
        let helpers = self.ability.helpers.as_ref().ok_or("helper_unverified")?;
        let tokens = token
            .as_ref()
            .map_or(&changes::TOKENS[..], std::slice::from_ref);
        changes::run(helpers, tokens, now_ms, &self.stopped, out).await
    }

    #[cfg(not(any(test, organizer_changes_reviewed)))]
    async fn changes(&self, _: Option<Token>, _: i64, _: &mut impl Write) -> Verdict {
        Err("this desk build can't make changes; build it with CK_DESK_ORGANIZER_CHANGES=1")
    }

    async fn status(&self, cleanup: bool, out: &mut impl Write) -> Verdict {
        let helpers = self.ability.helpers.as_ref().ok_or("helper_unverified")?;
        let mut clean = true;
        let mut status_error = false;
        for unit in [UnitKind::Pim, UnitKind::Fda] {
            let tokens: Vec<_> = unit
                .tokens()
                .iter()
                .copied()
                .filter(|&token| !self.ability.os_unsupported(token))
                .collect();
            let replies = raw_status(&helpers.for_unit(unit), &tokens).await;
            for &token in unit.tokens() {
                let state = match &replies {
                    _ if self.ability.os_unsupported(token) => Err("os_unsupported"),
                    Ok(values) => Ok(values.iter().find(|row| row.token == token).unwrap().status),
                    Err(reason) => Err(*reason),
                };
                status_error |= state.is_err();
                let expected = match unit {
                    UnitKind::Pim => PermissionStatus::Undecided,
                    _ => PermissionStatus::PermissionMissing,
                };
                clean &= state == Ok(expected);
                let name = short_name(token);
                match state {
                    Ok(status) => {
                        let status = json!(status);
                        line(out, format_args!("{name}: {}", status.as_str().unwrap()))?;
                    }
                    Err(reason) => line(out, format_args!("{name}: {reason}"))?,
                }
            }
        }
        if cleanup && !clean {
            Err("cleanup check failed")
        } else if status_error {
            Err("status check failed")
        } else if cleanup {
            line(out, format_args!("cleanup check passed"))
        } else {
            Ok(())
        }
    }

    async fn choices(&self, token: Token, request: PickRequest) -> Verdict<Vec<ScopeChoice>> {
        self.ability
            .offer_choices(
                &self.activity,
                &self.facts,
                gate(),
                token,
                request,
                Vec::new(),
            )
            .await
            .map_err(|error| match error {
                PickError::StoreUnavailable { reason, .. } => reason,
                _ => error.code().unwrap_or("stopped"),
            })
    }

    fn bind(&self, token: Token, id: &str) -> Verdict<Arc<InvocationGuard>> {
        let reach = Reach {
            mail_address: false,
            app_commands: vec![],
            apps: vec![],
            sites: vec![],
            stores: vec![token.as_str().into()],
        };
        let version = AbilityVersion {
            ability: PROBE_ID.into(),
            reach_digest: PROBE_ID.into(),
            reach: reach.clone(),
            acts: false,
        };
        let row = GrantRow {
            agent_id: PROBE_ID.into(),
            ability: version.ability.clone(),
            reach,
            reach_digest: version.reach_digest.clone(),
            acts_allowed: false,
            picks: Picks {
                mail_address: None,
                apps: vec![],
                sites: vec![],
                stores: [(token.as_str().into(), vec![id.into()])].into(),
            },
            granted_at_ms: 0,
            machine_uuid: None,
        };
        let previous = self
            .grants
            .snapshot(PROBE_ID, PROBE_ID)
            .map_err(|error| error.code())?;
        self.grants
            .compare_and_write(row.clone(), previous.stamp)
            .map_err(|error| error.code())?
            .ok_or("grant changed")?;
        let stamp = self
            .grants
            .snapshot(PROBE_ID, PROBE_ID)
            .map_err(|error| error.code())?
            .stamp;
        InvocationGuard::bind(&self.grants, &row, stamp, version, None, None)
            .map_err(|error| error.code())
    }

    async fn call(
        &self,
        token: Token,
        op: &str,
        args: Value,
        guard: &Arc<InvocationGuard>,
    ) -> Verdict<Value> {
        let call = StoreCall::prepare(token, op, &args, None).map_err(|(code, _)| code)?;
        self.ability
            .read_guarded(gate(), call, guard, || ())
            .await
            .map_err(|(code, _)| code)?
            .ok_or("stopped")
    }

    async fn read(&self, token: Token, now_ms: i64, out: &mut impl Write) -> Verdict {
        if token == Token::Messages {
            return self.read_messages(now_ms, out).await;
        }
        let mut choices = self
            .choices(token, PickRequest::ChoicesWithoutSetup)
            .await?;
        // A pick of a whole Mail account isn't a mailbox that can be listed.
        choices.retain(|choice| !cerebellum_ability::mailboxes::is_account_id(&choice.id));
        line(out, format_args!("containers: {}", choices.len()))?;
        let mut all_passed = true;
        let mut body_totals = BodyTally::default();
        for (index, choice) in choices.into_iter().enumerate() {
            let mut counts = ReadCounts::default();
            let mut index_count = 0;
            let mut index_count_ok = false;
            let mut bodies_tally = None;
            let passed = match self.bind(token, &choice.id) {
                Ok(guard) => {
                    let result = self
                        .read_container(token, now_ms, &choice.id, &guard, &mut counts)
                        .await;
                    if token == Token::Mail {
                        if let Ok(count) = self.mail_index_count(&guard).await {
                            index_count = count;
                            index_count_ok = true;
                        }
                    }
                    if !counts.opened.is_empty() {
                        bodies_tally = Some(self.diagnose_bodies(&guard, &counts).await);
                    }
                    result.is_ok() && (token != Token::Mail || index_count_ok)
                }
                Err(_) => false,
            };
            let index = index + 1;
            let ReadCounts {
                listed,
                more,
                matched,
                bodies,
                ..
            } = counts;
            let more = u8::from(more);
            let verdict = if passed { "pass" } else { "fail" };
            match token {
                Token::Mail => {
                    let index_count_ok = u8::from(index_count_ok);
                    line(out, format_args!("container {index}: listed={listed} more={more} matched={matched} bodies={bodies} index={index_count} index_ok={index_count_ok} {verdict}"))?;
                }
                _ => line(out, format_args!("container {index}: listed={listed} more={more} matched={matched} {verdict}"))?,
            }
            if let Some(tally) = bodies_tally {
                line(out, format_args!("container {index} body: {tally}"))?;
                body_totals.merge(&tally);
            }
            all_passed &= passed;
        }
        if token == Token::Mail {
            line(out, format_args!("body totals: {body_totals}"))?;
        }
        if all_passed {
            Ok(())
        } else {
            Err("container check failed")
        }
    }

    /// Counts-only diagnostics from the desk helper: the step at which each
    /// opened Mail body stopped.
    async fn diagnose_bodies(
        &self,
        guard: &Arc<InvocationGuard>,
        counts: &ReadCounts,
    ) -> BodyTally {
        let mut tally = BodyTally::default();
        for (id, state) in &counts.opened {
            let reply = self
                .desk_call(guard, Token::Mail, MAIL_BODY_OP, json!({"id": id}))
                .await;
            tally.add(state, reply.ok().as_ref());
        }
        tally
    }

    /// Messages picks are people, or "All chats", which only the helper can
    /// map to chats. Bind "All chats", list its chats and read the first
    /// `MAX_DESK_CHATS` of them; then bind one picked person, if any, list
    /// the chats the helper says that person covers (the host checks each
    /// item's covering pick) and read the first. Only counts and codes are
    /// printed. Zero chats under "All chats" verifies nothing and fails.
    async fn read_messages(&self, now_ms: i64, out: &mut impl Write) -> Verdict {
        let token = Token::Messages;
        let ScopeCheck::Covering { all } = token.info().scope_check else {
            return Err("messages scope is not covering");
        };
        let choices = self
            .choices(token, PickRequest::ChoicesWithoutSetup)
            .await?;
        let person = choices.iter().find(|choice| choice.id != all);
        let people = choices.iter().filter(|choice| choice.id != all).count();
        line(
            out,
            format_args!("choices: {} people={people}", choices.len()),
        )?;
        let mut passed = true;
        let mut why_totals = WhyTotals::default();

        let observed = match self.list_chats(token, all).await {
            Ok((guard, chats, more)) => {
                let listed = chats.len();
                line(
                    out,
                    format_args!("all: chats={listed} more={}", u8::from(more)),
                )?;
                for (index, chat) in chats.iter().take(MAX_DESK_CHATS).enumerate() {
                    passed &= self
                        .read_chat(
                            now_ms,
                            chat,
                            &guard,
                            &format!("chat {}", index + 1),
                            out,
                            &mut why_totals,
                        )
                        .await?;
                }
                if listed > MAX_DESK_CHATS || more {
                    let checked = listed.min(MAX_DESK_CHATS);
                    line(out, format_args!("all: checked={checked} rest unverified"))?;
                }
                listed
            }
            Err(code) => {
                line(out, format_args!("all: failed code={code}"))?;
                passed = false;
                0
            }
        };

        match person {
            None => line(out, format_args!("person: none to pick"))?,
            Some(person) => match self.list_chats(token, &person.id).await {
                Ok((guard, chats, more)) => {
                    line(
                        out,
                        format_args!("person: chats={} more={}", chats.len(), u8::from(more)),
                    )?;
                    match chats.first() {
                        Some(chat) => {
                            passed &= self
                                .read_chat(
                                    now_ms,
                                    chat,
                                    &guard,
                                    "person chat 1",
                                    out,
                                    &mut why_totals,
                                )
                                .await?;
                        }
                        None => line(out, format_args!("person: unverified"))?,
                    }
                }
                Err(code) => {
                    line(out, format_args!("person: failed code={code}"))?;
                    passed = false;
                }
            },
        }

        line(out, format_args!("why totals: {why_totals}"))?;
        if !passed {
            Err("messages check failed")
        } else if observed == 0 {
            Err("no chats observed under all chats")
        } else {
            Ok(())
        }
    }

    /// Bind `pick` alone and list the chats it covers through that binding.
    async fn list_chats(
        &self,
        token: Token,
        pick: &str,
    ) -> Verdict<(Arc<InvocationGuard>, Vec<String>, bool)> {
        let guard = self.bind(token, pick)?;
        let page = self
            .call(token, "conversations.list", json!({}), &guard)
            .await?;
        let chats = page["items"]
            .as_array()
            .ok_or("invalid list reply")?
            .iter()
            .map(|chat| chat["id"].as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or("invalid list reply")?;
        Ok((guard, chats, page.get("next_cursor").is_some()))
    }

    /// Read one listed chat's messages under `guard` and print its counts.
    /// When the listed page had no text, also print the desk helper's counts
    /// of why each examined message had none, and add them to `why_totals`.
    async fn read_chat(
        &self,
        now_ms: i64,
        chat: &str,
        guard: &Arc<InvocationGuard>,
        name: &str,
        out: &mut impl Write,
        why_totals: &mut WhyTotals,
    ) -> Verdict<bool> {
        let mut counts = ReadCounts::default();
        let result = self
            .read_container(Token::Messages, now_ms, chat, guard, &mut counts)
            .await;
        let ReadCounts {
            listed,
            more,
            texts,
            ..
        } = counts;
        let more = u8::from(more);
        // A chat with no messages to list is correctly empty.
        let verdict = if listed == 0 { "empty" } else { "pass" };
        why_totals.empty += u64::from(result.is_ok() && listed == 0);
        match &result {
            Ok(()) => line(
                out,
                format_args!("{name}: listed={listed} more={more} text={texts} {verdict}"),
            )?,
            Err(code) => line(
                out,
                format_args!("{name}: listed={listed} more={more} text={texts} fail code={code}"),
            )?,
        }
        if texts == 0 {
            let reply = self
                .desk_call(
                    guard,
                    Token::Messages,
                    CONVERSATION_TEXT_OP,
                    json!({"conversation": chat}),
                )
                .await;
            let why = WhyCounts::from_call(reply);
            line(out, format_args!("{name} why: {why}"))?;
            why_totals.add(&why);
        }
        Ok(result.is_ok())
    }

    async fn read_container(
        &self,
        token: Token,
        now_ms: i64,
        id: &str,
        guard: &Arc<InvocationGuard>,
        counts: &mut ReadCounts,
    ) -> Verdict {
        let (list, args, get) = match token {
            Token::Calendar => (
                "events.list",
                json!({"from_ms": now_ms - HALF_WINDOW_MS, "to_ms": now_ms + HALF_WINDOW_MS}),
                Some("events.get"),
            ),
            Token::Reminders => ("reminders.list", json!({}), Some("reminders.get")),
            Token::Contacts => ("contacts.list", json!({}), Some("contacts.get")),
            Token::Messages => ("messages.list", json!({"conversation": id}), None),
            Token::Mail => (
                "messages.list",
                json!({"mailbox": id}),
                Some("messages.get"),
            ),
            Token::Notes => return Err("Notes has a separate desk check"),
        };
        let page = self.call(token, list, args, guard).await?;
        let items = page["items"].as_array().ok_or("invalid list reply")?;
        counts.listed = items.len();
        counts.more = page.get("next_cursor").is_some();
        if let Some(get) = get {
            let mut passed = true;
            for listed in items.iter().take(MAX_GETS) {
                match self.get(token, get, listed, guard).await {
                    Ok(item) => {
                        // Plain text and text converted from HTML both count.
                        counts.bodies += usize::from(
                            token == Token::Mail
                                && (item["body_state"] == "ok" || item["body_state"] == "html"),
                        );
                        if token == Token::Mail {
                            counts
                                .opened
                                .push((listed["id"].clone(), item["body_state"].clone()));
                        }
                        if matches_listed(token, listed, &item) {
                            counts.matched += 1;
                        } else {
                            passed = false;
                        }
                    }
                    Err(_) => passed = false,
                }
            }
            if !passed {
                return Err("get failed or differs from list");
            }
        } else {
            counts.texts = items
                .iter()
                .filter(|item| {
                    item["text"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty())
                })
                .count();
            // An empty page passes and is reported as `empty`. A listed page
            // with no text passes only when the reader marks every message
            // as having none (`absent`, such as a link preview or an app
            // message); blank text marked `ok`, or undecodable text, fails.
            let all_absent = items.iter().all(|item| item["text_state"] == "absent");
            if counts.listed > 0 && counts.texts == 0 && !all_absent {
                return Err("no message text");
            }
        }
        Ok(())
    }

    async fn mail_index_count(&self, guard: &Arc<InvocationGuard>) -> Verdict<u64> {
        // The signed desk helper handles the count itself; the driver never
        // opens the Envelope Index. The regular list/get calls stay unchanged.
        let value = self
            .desk_call(guard, Token::Mail, MAIL_COUNT_OP, json!({}))
            .await
            .map_err(|_| "mail index count failed")?;
        let count = value
            .as_object()
            .filter(|obj| obj.len() == 1)
            .and_then(|obj| obj.get("count"))
            .and_then(Value::as_u64);
        count.ok_or("invalid mail index count")
    }

    /// Send one desk-only operation, scoped to the guard's single pick,
    /// straight to the desk helper. Only desk helper builds answer these.
    async fn desk_call(
        &self,
        guard: &Arc<InvocationGuard>,
        token: Token,
        op: &str,
        args: Value,
    ) -> Verdict<Value> {
        guard.check().map_err(|error| error.code())?;
        let [id] = guard
            .reach()
            .store_ids(token.as_str())
            .map_err(|error| error.code())?
        else {
            return Err("invalid desk scope");
        };
        let helpers = self.ability.helpers.as_ref().ok_or("helper_unverified")?;
        let manager = helpers.for_unit(UnitKind::Fda);
        let mut scope = serde_json::Map::new();
        scope.insert(token.info().scope_key.into(), json!([id]));
        let value = helper_value(&manager, token, op, args, Value::Object(scope)).await?;
        guard.check().map_err(|error| error.code())?;
        Ok(value)
    }

    async fn get(
        &self,
        token: Token,
        op: &str,
        listed: &Value,
        guard: &Arc<InvocationGuard>,
    ) -> Verdict<Value> {
        let mut reply = self
            .call(token, op, json!({"id": listed["id"]}), guard)
            .await?;
        Ok(reply.get_mut("item").ok_or("invalid get reply")?.take())
    }
}

fn matches_listed(token: Token, listed: &Value, fetched: &Value) -> bool {
    listed.as_object().is_some_and(|fields| {
        fields.iter().all(|(field, value)| {
            let Some(actual) = fetched.get(field) else {
                return false;
            };
            // The Mail list carries a summary. Full-body truncation cannot change
            // whether that summary agrees with the get.
            if token == Token::Mail && field == "truncated" {
                match (value.as_array(), actual.as_array()) {
                    (Some(expected), Some(actual)) => {
                        expected.iter().eq(actual.iter().filter(|v| *v != "body"))
                    }
                    _ => false,
                }
            } else {
                value == actual
            }
        })
    })
}

fn gate() -> Arc<dyn AbilityCall> {
    crate::terminal_arbiter::ability_call::unowned_ability_call(
        Frame::build(
            FrameType::Request,
            crate::control_flags(),
            1,
            1,
            1,
            b"{}".to_vec(),
        )
        .expect("fixed desk request frame"),
    )
}

/// Send one operation straight to a helper and return the value it answers.
async fn helper_value(
    manager: &Manager,
    token: Token,
    op: &str,
    args: Value,
    scope: Value,
) -> Verdict<Value> {
    let response = manager
        .request(
            Request::Call {
                token,
                op: op.into(),
                args,
                scope,
            },
            Instant::now() + SOURCE_LIMIT,
            gate().as_ref(),
        )
        .await
        .map_err(|failure| match failure {
            Failure::Unverified => "helper_unverified",
            Failure::RevisionMismatch => "helper_revision_mismatch",
            Failure::TimedOut => "helper_timed_out",
            Failure::Failed => "helper_failed",
            Failure::Stopped => "helper_stopped",
        })?;
    match response {
        Completion::Reply(Reply::Result { value }) => Ok(value),
        Completion::Reply(Reply::Error { code }) => Err(error_code_name(&code)),
        _ => Err("unexpected_reply"),
    }
}

async fn raw_status(manager: &Manager, tokens: &[Token]) -> Verdict<Vec<TokenStatus>> {
    let response = manager
        .request(
            Request::Status {
                tokens: tokens.to_vec(),
            },
            Instant::now() + SOURCE_LIMIT,
            gate().as_ref(),
        )
        .await
        .map_err(|failure| match failure {
            Failure::Unverified => "helper_unverified",
            Failure::RevisionMismatch => "helper_revision_mismatch",
            Failure::TimedOut => "ability_source_timeout",
            Failure::Failed => "ability_source_failed",
            Failure::Stopped => "stopped",
        })?;
    let Completion::Reply(Reply::Status { tokens: statuses }) = response else {
        return Err("ability_source_failed");
    };
    if statuses.len() != tokens.len()
        || tokens
            .iter()
            .any(|token| statuses.iter().filter(|row| row.token == *token).count() != 1)
    {
        manager.invalidate().await;
        return Err("ability_source_failed");
    }
    Ok(statuses)
}

fn line(out: &mut impl Write, args: std::fmt::Arguments<'_>) -> Verdict {
    writeln!(out, "{args}").map_err(|_| "output failed")
}

fn error_code_name(code: &ErrorCode) -> &'static str {
    match code {
        ErrorCode::AbilityScopeStale => "ability_scope_stale",
        ErrorCode::AbilityItemNotFound => "ability_item_not_found",
        ErrorCode::AbilitySourceTimeout => "ability_source_timeout",
        ErrorCode::AbilitySourceFailed => "ability_source_failed",
        ErrorCode::HelperUnverified => "helper_unverified",
    }
}

#[cfg(target_os = "macos")]
fn report(result: Verdict, err: &mut impl Write) -> bool {
    if let Err(reason) = result {
        let _ = line(err, format_args!("{reason}"));
        false
    } else {
        true
    }
}

/// A run of changes saves to the person's stores, so ask once more.
fn person_confirms(mut answer: impl BufRead, question: &mut impl Write) -> Verdict {
    line(
        question,
        format_args!(
            "This creates a calendar, a reminder list or a contact group on this Mac, changes \
             test items in it and removes it again. It touches nothing else. Type yes to start:"
        ),
    )?;
    let mut typed = String::new();
    answer.read_line(&mut typed).map_err(|_| "no answer")?;
    (typed.trim() == "yes").then_some(()).ok_or("not confirmed")
}

/// Exercise the signed macOS personal-information and Full Disk Access helpers.
/// Failures never carry input or item data.
#[cfg(target_os = "macos")]
pub fn run() -> std::process::ExitCode {
    use std::{
        io::{self, IsTerminal},
        process::ExitCode,
        time::{SystemTime, UNIX_EPOCH},
    };

    let mut err = io::stderr().lock();
    let arm = match Arm::parse(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        Ok(arm) => arm,
        Err(reason) => {
            report(Err(reason), &mut err);
            return ExitCode::from(2);
        }
    };
    if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some(std::ffi::OsStr::new("1")) {
        report(
            Err("set CK_DESK_PROBE_APPROVED=1 only for the owner-approved desk run"),
            &mut err,
        );
        return ExitCode::from(2);
    }
    if matches!(arm, Arm::Changes(_)) {
        let stdin = io::stdin().lock();
        let confirmed = if stdin.is_terminal() {
            person_confirms(stdin, &mut err)
        } else {
            Err("changes need a person at a terminal")
        };
        if !report(confirmed, &mut err) {
            return ExitCode::from(2);
        }
    }
    let result = (|| {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock unavailable")?
            .as_millis();
        let now_ms = i64::try_from(now_ms).map_err(|_| "clock unavailable")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "runtime unavailable")?;
        let driver = Driver::new(AbilityPlane::default());
        let mut out = io::stdout().lock();
        let result = runtime.block_on(async {
            let run = driver.execute(arm, &mut out, now_ms);
            let result = match arm {
                Arm::Read(_) => run_read_until_cancelled(run).await,
                Arm::Changes(_) => run_changes(run, &driver.stopped).await,
                _ => run.await,
            };
            if let Some(helpers) = &driver.ability.helpers {
                for unit in [UnitKind::Pim, UnitKind::Fda] {
                    helpers.for_unit(unit).invalidate().await;
                }
            }
            result
        });
        runtime.shutdown_background();
        result
    })();
    let passed = if matches!(arm, Arm::Read(_)) {
        if result.is_err_and(|reason| reason != "container check failed") {
            let _ = line(&mut err, format_args!("read: fail"));
        }
        result.is_ok()
    } else {
        report(result, &mut err)
    };
    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(target_os = "macos")]
async fn run_read_until_cancelled(run: impl std::future::Future<Output = Verdict>) -> Verdict {
    let cancelled = terminal_cancellation()?;
    tokio::select! {
        biased;
        () = cancelled => Err("cancelled"),
        result = run => result,
    }
}

/// Dropping this run could leave a test calendar behind. A signal only asks it
/// to stop, and it then removes what it created before it ends.
#[cfg(target_os = "macos")]
async fn run_changes(
    run: impl std::future::Future<Output = Verdict>,
    stopped: &AtomicBool,
) -> Verdict {
    let cancelled = terminal_cancellation()?;
    let mut run = std::pin::pin!(run);
    tokio::select! {
        biased;
        () = cancelled => stopped.store(true, std::sync::atomic::Ordering::Relaxed),
        result = &mut run => return result,
    }
    run.await
}

/// Watch from now on for the signals that a terminal sends to end a program.
#[cfg(target_os = "macos")]
fn terminal_cancellation() -> Verdict<impl std::future::Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};

    let listen = |kind| signal(kind).map_err(|_| "cannot watch for terminal cancellation");
    let mut interrupt = listen(SignalKind::interrupt())?;
    let mut hangup = listen(SignalKind::hangup())?;
    let mut terminate = listen(SignalKind::terminate())?;
    let mut quit = listen(SignalKind::quit())?;
    let mut suspend = listen(SignalKind::from_raw(rustix::process::Signal::TSTP.as_raw()))?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = hangup.recv() => {}
            _ = terminate.recv() => {}
            _ = quit.recv() => {}
            _ = suspend.recv() => {}
        }
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::VecDeque, io, path::Path, sync::Mutex};

    use cerebellum_ability::items::{
        BodyState, Contact, Conversation, Event, MailMessage, MailSummary, Message, Reminder,
        TextState,
    };
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt, DuplexStream},
        task::JoinHandle,
    };

    use super::*;
    use crate::ability::{helper::Helpers, UnavailableSource};
    use crate::ability_helper::{Channel, ErrorCode, HelperFuture, Launcher, Process};

    const NOW_MS: i64 = 1_800_000_000_000;
    const CONTAINER: &str = "fixture-private-container";
    const PRIVATE_TEXT: &str = "fixture-private-text";
    const BOUND: &str = "picked-id";
    const COMMIT: &str = "desk-fixture-commit";

    type Step = (UnitKind, Value);

    struct Fake {
        replies: [Mutex<VecDeque<Reply>>; 2],
        trace: Mutex<Vec<Step>>,
    }

    fn driver(pim: Vec<Reply>, fda: Vec<Reply>) -> (Driver, Arc<Fake>) {
        let fake = Arc::new(Fake {
            replies: [Mutex::new(pim.into()), Mutex::new(fda.into())],
            trace: Mutex::default(),
        });
        let mut plane = AbilityPlane::new(
            Platform::MacOs,
            Arc::new(UnavailableSource(Platform::MacOs)),
            true,
        );
        plane.helpers = Some(Helpers::new(
            COMMIT.into(),
            Arc::new(FakeLauncher(Arc::clone(&fake))),
        ));
        (Driver::new(plane), fake)
    }

    struct FakeLauncher(Arc<Fake>);

    impl Launcher for FakeLauncher {
        fn start<'a>(
            &'a self,
            unit: UnitKind,
            _: &'a Path,
        ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
            let fake = Arc::clone(&self.0);
            Box::pin(async move {
                let (host, mut helper) = tokio::io::duplex(8192);
                let task = tokio::spawn(async move {
                    send(
                        &mut helper,
                        Reply::Hello {
                            build_commit: COMMIT.into(),
                        },
                    )
                    .await?;
                    while let Ok(len) = helper.read_u32().await {
                        let mut bytes = vec![0; len as usize];
                        helper.read_exact(&mut bytes).await?;
                        let request = serde_json::from_slice(&bytes).unwrap();
                        fake.trace.lock().unwrap().push((unit, request));
                        let reply = fake.replies[usize::from(unit == UnitKind::Fda)]
                            .lock()
                            .unwrap()
                            .pop_front()
                            .unwrap_or(Reply::Error {
                                code: ErrorCode::AbilitySourceFailed,
                            });
                        send(&mut helper, reply).await?;
                    }
                    Ok(())
                });
                Ok(Box::new(FakeProcess {
                    host: Some(host),
                    task,
                }) as Box<dyn Process>)
            })
        }
    }

    async fn send(stream: &mut DuplexStream, reply: Reply) -> io::Result<()> {
        let bytes = serde_json::to_vec(&reply).unwrap();
        stream.write_u32(bytes.len() as u32).await?;
        stream.write_all(&bytes).await
    }

    struct FakeProcess {
        host: Option<DuplexStream>,
        task: JoinHandle<io::Result<()>>,
    }

    impl Process for FakeProcess {
        fn channel(&mut self) -> &mut dyn Channel {
            self.host.as_mut().unwrap()
        }
        fn has_exited(&mut self) -> io::Result<bool> {
            Ok(self.task.is_finished())
        }
        fn kill(&mut self) -> io::Result<()> {
            self.task.abort();
            Ok(())
        }
        fn close_channel(&mut self) {
            self.host.take();
        }
        fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
            Box::pin(async {
                let _ = (&mut self.task).await;
                Ok(())
            })
        }
    }

    fn assert_trace(fake: &Fake, expected: &[Step]) {
        assert_eq!(*fake.trace.lock().unwrap(), expected);
        assert!(fake
            .replies
            .iter()
            .all(|queue| queue.lock().unwrap().is_empty()));
    }

    fn unit(token: Token) -> UnitKind {
        if matches!(token, Token::Messages | Token::Mail) {
            UnitKind::Fda
        } else {
            UnitKind::Pim
        }
    }

    fn token_driver(token: Token, replies: Vec<Reply>) -> (Driver, Arc<Fake>) {
        if unit(token) == UnitKind::Pim {
            driver(replies, vec![])
        } else {
            driver(vec![], replies)
        }
    }

    fn request_status(unit: UnitKind, tokens: &[Token]) -> Step {
        (unit, json!({"method":"status", "tokens":tokens}))
    }

    fn status_reply(statuses: impl IntoIterator<Item = (Token, PermissionStatus)>) -> Reply {
        Reply::Status {
            tokens: statuses
                .into_iter()
                .map(|(token, status)| TokenStatus { token, status })
                .collect(),
        }
    }

    fn granted(token: Token) -> Reply {
        status_reply([(token, PermissionStatus::Granted)])
    }

    fn response(value: Value) -> Reply {
        Reply::Result { value }
    }

    fn choice_reply(token: Token, labels: &[&str]) -> Reply {
        let choices: Vec<_> = labels
            .iter()
            .enumerate()
            .map(|(index, label)| {
                let id = if index == 0 {
                    BOUND.into()
                } else {
                    format!("picked-id-{index}")
                };
                if token == Token::Contacts {
                    json!({"id":id, "label":label, "kind":"group"})
                } else {
                    json!({"id":id, "label":label})
                }
            })
            .collect();
        response(json!({"choices":choices}))
    }

    fn request_choices(token: Token, key: &str) -> Step {
        (
            unit(token),
            json!({"method":"choices", "token":token, "key":key, "limit":200, "cursor":null}),
        )
    }

    fn request_call(token: Token, op: &str, args: Value, key: &str) -> Step {
        (
            unit(token),
            json!({"method":"call", "token":token, "op":op, "args":args, "scope":{key:[BOUND]}}),
        )
    }

    async fn arm(driver: &Driver, argv: &[&str]) -> (Verdict, String) {
        let arm = Arm::parse(&argv.iter().map(OsString::from).collect::<Vec<_>>()).unwrap();
        let mut out = vec![];
        let result = driver.execute(arm, &mut out, NOW_MS).await;
        (result, String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn only_setup_can_send_setup_and_proceed() {
        use PermissionStatus::*;
        let token = Token::Calendar;
        let pim = UnitKind::Pim;
        for name in ["choices", "read"] {
            let (driver, fake) = token_driver(token, vec![status_reply([(token, Undecided)])]);
            assert_eq!(
                arm(&driver, &[name, "calendar"]).await.0,
                Err("setup_needed")
            );
            assert_trace(&fake, &[request_status(pim, &[token])]);
        }
        let replies = vec![
            status_reply([(token, Undecided)]),
            Reply::Prompting,
            Reply::Setup { status: Granted },
            granted(token),
            choice_reply(token, &[CONTAINER]),
        ];
        let (driver, fake) = token_driver(token, replies);
        assert_eq!(
            arm(&driver, &["setup", "calendar"]).await,
            (Ok(()), "choices: 1\n".into())
        );
        assert_trace(
            &fake,
            &[
                request_status(pim, &[token]),
                (pim, json!({"method":"setup", "token":token})),
                (pim, json!({"method":"proceed"})),
                request_status(pim, &[token]),
                request_choices(token, "calendar"),
            ],
        );
        for name in ["setup", "choices"] {
            let (driver, fake) = token_driver(
                token,
                vec![granted(token), choice_reply(token, &[CONTAINER])],
            );
            assert_eq!(
                arm(&driver, &[name, "calendar"]).await,
                (Ok(()), "choices: 1\n".into())
            );
            assert_trace(
                &fake,
                &[
                    request_status(pim, &[token]),
                    request_choices(token, "calendar"),
                ],
            );
        }
    }

    fn status_driver(pim: PermissionStatus, fda: PermissionStatus) -> (Driver, Arc<Fake>) {
        driver(
            vec![status_reply(
                [Token::Calendar, Token::Reminders, Token::Contacts].map(|token| (token, pim)),
            )],
            vec![status_reply(
                [Token::Messages, Token::Mail].map(|token| (token, fda)),
            )],
        )
    }

    fn assert_status_only(fake: &Fake) {
        assert_trace(
            fake,
            &[
                request_status(
                    UnitKind::Pim,
                    &[Token::Calendar, Token::Reminders, Token::Contacts],
                ),
                request_status(UnitKind::Fda, &[Token::Messages, Token::Mail]),
            ],
        );
    }

    #[tokio::test]
    async fn status_and_cleanup_check_use_only_raw_status() {
        use PermissionStatus::*;
        let (driver, fake) = status_driver(Denied, FormatUnrecognized);
        let (result, out) = arm(&driver, &["status"]).await;
        assert_eq!(result, Ok(()));
        assert_eq!(out, "calendar: denied\nreminders: denied\ncontacts: denied\nmessages: format_unrecognized\nmail: format_unrecognized\n");
        assert_status_only(&fake);

        let cases = [
            Granted,
            Undecided,
            Denied,
            Restricted,
            WriteOnly,
            PermissionMissing,
            SourceMissing,
            FormatUnrecognized,
        ];
        for (pim, fda) in cases
            .map(|pim| (pim, PermissionMissing))
            .into_iter()
            .chain(cases.map(|fda| (Undecided, fda)))
        {
            let (driver, fake) = status_driver(pim, fda);
            let (result, _) = arm(&driver, &["cleanup-check"]).await;
            assert_eq!(
                result,
                if pim == Undecided && fda == PermissionMissing {
                    Ok(())
                } else {
                    Err("cleanup check failed")
                }
            );
            assert_status_only(&fake);
        }
    }

    fn read_replies(token: Token, items: Vec<Value>) -> Vec<Reply> {
        vec![
            granted(token),
            choice_reply(token, &[CONTAINER]),
            granted(token),
            response(json!({"items":items})),
        ]
    }

    fn read_trace(token: Token, key: &str, list: &str, args: Value) -> Vec<Step> {
        vec![
            request_status(unit(token), &[token]),
            request_choices(token, key),
            request_status(unit(token), &[token]),
            request_call(token, list, args, key),
        ]
    }

    #[tokio::test]
    async fn pim_reads_send_the_exact_scoped_first_page_and_at_most_five_gets() {
        let cases = [
            (
                Token::Calendar,
                "calendar",
                "events.list",
                "events.get",
                json!({"from_ms":1796025600000_i64, "to_ms":1803974400000_i64, "limit":100}),
                json!(Event {
                    id: "first".into(),
                    calendar: BOUND.into(),
                    ..Event::default()
                }),
            ),
            (
                Token::Reminders,
                "list",
                "reminders.list",
                "reminders.get",
                json!({"include_completed":false, "limit":100}),
                json!(Reminder {
                    id: "first".into(),
                    list: BOUND.into(),
                    ..Reminder::default()
                }),
            ),
            (
                Token::Contacts,
                "group",
                "contacts.list",
                "contacts.get",
                json!({"limit":100}),
                json!(Contact {
                    id: "first".into(),
                    groups: vec![BOUND.into()],
                    ..Contact::default()
                }),
            ),
        ];
        for (token, key, list, get, args, item) in cases {
            let items: Vec<_> = (0..6)
                .map(|i| {
                    let mut item = item.clone();
                    item["id"] = json!(format!("fixture-item-{i}"));
                    item
                })
                .collect();
            let mut replies = read_replies(token, items.clone());
            for item in &items[..5] {
                replies.extend([granted(token), response(json!({"item":item}))]);
            }
            let (driver, fake) = token_driver(token, replies);
            assert_eq!(
                arm(&driver, &["read", short_name(token)]).await,
                (
                    Ok(()),
                    "containers: 1\ncontainer 1: listed=6 more=0 matched=5 pass\n".into()
                )
            );
            let mut expected = read_trace(token, key, list, args);
            for item in &items[..5] {
                expected.extend([
                    request_status(unit(token), &[token]),
                    request_call(token, get, json!({"id":item["id"]}), key),
                ]);
            }
            assert_trace(&fake, &expected);

            let rows = driver.grants.rows_for_agent(PROBE_ID).unwrap();
            assert_eq!(rows.len(), 1);
            assert!(!rows[0].durable());
            assert_eq!(
                rows[0].picks.stores,
                [(token.as_str().into(), vec![BOUND.into()])].into()
            );
            assert!(Driver::new(AbilityPlane::default())
                .grants
                .rows_for_agent(PROBE_ID)
                .unwrap()
                .is_empty());
        }
    }

    const PERSON: &str = "p:fixture-person";

    /// A Messages helper reply item: a chat or message tagged with the pick
    /// that covers it, as the FDA helper sends it.
    fn tagged(mut item: Value, covering: &str) -> Value {
        item["scope"] = json!(covering);
        item
    }

    fn chat(id: &str, covering: &str) -> Value {
        tagged(
            json!(Conversation {
                id: id.into(),
                title: Some(format!("{PRIVATE_TEXT} title")),
                participants: vec![format!("{PRIVATE_TEXT} member")],
                ..Conversation::default()
            }),
            covering,
        )
    }

    fn message(chat: &str, covering: &str, text: bool) -> Value {
        tagged(
            json!(Message {
                id: format!("{chat}-message"),
                conversation: chat.into(),
                text_state: if text {
                    TextState::Ok
                } else {
                    TextState::Absent
                },
                text: text.then(|| format!("leading {PRIVATE_TEXT} trailing")),
                ..Message::default()
            }),
            covering,
        )
    }

    fn messages_choices(people: bool) -> Reply {
        let mut choices = vec![json!({"id":"all", "label":"All chats"})];
        if people {
            choices.push(json!({"id":PERSON, "label":PRIVATE_TEXT, "detail":PRIVATE_TEXT}));
        }
        response(json!({"choices":choices}))
    }

    /// One guarded read: the helper's status check, then the call under
    /// exactly the one bound pick.
    fn guarded(op: &str, args: Value, pick: &str) -> [Step; 2] {
        let token = Token::Messages;
        [
            request_status(UnitKind::Fda, &[token]),
            (
                UnitKind::Fda,
                json!({"method":"call", "token":token, "op":op, "args":args,
                    "scope":{"conversation":[pick]}}),
            ),
        ]
    }

    fn list_chats(pick: &str) -> [Step; 2] {
        guarded("conversations.list", json!({"limit":100}), pick)
    }

    fn list_messages(chat: &str, pick: &str) -> [Step; 2] {
        guarded(
            "messages.list",
            json!({"conversation":chat, "limit":100}),
            pick,
        )
    }

    fn why_request(chat: &str, pick: &str) -> Step {
        let [_, call] = guarded(CONVERSATION_TEXT_OP, json!({"conversation":chat}), pick);
        call
    }

    /// The totals line when no chat was diagnosed.
    fn no_why_totals() -> String {
        format!(
            "why totals: containers=0 unavailable=0 no_rows=0 empty=0 with_orphans=0 \
             with_recoverable=0 recoverable_unknown=0 absent_columns=0{}",
            reasons(&[])
        )
    }

    fn messages_start() -> Vec<Step> {
        vec![
            request_status(UnitKind::Fda, &[Token::Messages]),
            request_choices(Token::Messages, "conversation"),
        ]
    }

    async fn read_messages(replies: Vec<Reply>) -> (Verdict, String, Arc<Fake>) {
        let (driver, fake) = token_driver(Token::Messages, replies);
        let (verdict, out) = arm(&driver, &["read", "messages"]).await;
        assert!(!out.contains(PRIVATE_TEXT) && !out.contains("c-"), "{out}");
        assert!(!out.contains(PERSON), "{out}");
        (verdict, out, fake)
    }

    #[tokio::test]
    async fn messages_reads_all_chats_then_one_picked_person_by_counts_only() {
        let token = Token::Messages;
        let replies = vec![
            granted(token),
            messages_choices(true),
            granted(token),
            response(json!({"items":[chat("c-1", "all"), chat("c-2", "all")]})),
            granted(token),
            response(json!({"items":[message("c-1", "all", true)]})),
            granted(token),
            response(json!({"items":[message("c-2", "all", true)]})),
            granted(token),
            response(json!({"items":[chat("c-2", PERSON)]})),
            granted(token),
            response(json!({"items":[message("c-2", PERSON, true)]})),
        ];
        let (verdict, out, fake) = read_messages(replies).await;
        assert_eq!(verdict, Ok(()));
        assert_eq!(
            out,
            format!(
                "choices: 2 people=1\nall: chats=2 more=0\n\
                 chat 1: listed=1 more=0 text=1 pass\nchat 2: listed=1 more=0 text=1 pass\n\
                 person: chats=1 more=0\nperson chat 1: listed=1 more=0 text=1 pass\n{}\n",
                no_why_totals()
            )
        );
        let mut expected = messages_start();
        expected.extend(list_chats("all"));
        expected.extend(list_messages("c-1", "all"));
        expected.extend(list_messages("c-2", "all"));
        expected.extend(list_chats(PERSON));
        expected.extend(list_messages("c-2", PERSON));
        assert_trace(&fake, &expected);
    }

    #[tokio::test]
    async fn zero_chats_under_all_chats_verifies_nothing() {
        let token = Token::Messages;
        let replies = vec![
            granted(token),
            messages_choices(false),
            granted(token),
            response(json!({"items":[]})),
        ];
        let (verdict, out, fake) = read_messages(replies).await;
        assert_eq!(verdict, Err("no chats observed under all chats"));
        assert_eq!(
            out,
            format!(
                "choices: 1 people=0\nall: chats=0 more=0\nperson: none to pick\n{}\n",
                no_why_totals()
            )
        );
        let mut expected = messages_start();
        expected.extend(list_chats("all"));
        assert_trace(&fake, &expected);
    }

    #[tokio::test]
    async fn a_chat_the_helper_tags_with_an_unbound_pick_is_refused_by_the_host() {
        let token = Token::Messages;
        let replies = vec![
            granted(token),
            messages_choices(true),
            granted(token),
            response(json!({"items":[chat("c-1", "all")]})),
            granted(token),
            response(json!({"items":[message("c-1", "all", true)]})),
            granted(token),
            // Under the person, a chat tagged "all" claims a pick not bound.
            response(json!({"items":[chat("c-1", "all")]})),
        ];
        let (verdict, out, fake) = read_messages(replies).await;
        assert_eq!(verdict, Err("messages check failed"));
        assert_eq!(
            out,
            format!(
                "choices: 2 people=1\nall: chats=1 more=0\n\
                 chat 1: listed=1 more=0 text=1 pass\n\
                 person: failed code=ability_source_failed\n{}\n",
                no_why_totals()
            )
        );
        let mut expected = messages_start();
        expected.extend(list_chats("all"));
        expected.extend(list_messages("c-1", "all"));
        expected.extend(list_chats(PERSON));
        assert_trace(&fake, &expected);
    }

    #[tokio::test]
    async fn only_the_first_twenty_chats_under_all_are_read_and_the_rest_named_unverified() {
        let token = Token::Messages;
        let chats: Vec<_> = (0..21).map(|n| format!("c-{n:02}")).collect();
        let mut replies = vec![
            granted(token),
            messages_choices(true),
            granted(token),
            response(json!({"items":chats.iter().map(|id| chat(id, "all")).collect::<Vec<_>>()})),
        ];
        for id in &chats[..MAX_DESK_CHATS] {
            replies.extend([
                granted(token),
                response(json!({"items":[message(id, "all", true)]})),
            ]);
        }
        // The person covers no chat: nothing more is read or claimed.
        replies.extend([granted(token), response(json!({"items":[]}))]);
        let (verdict, out, fake) = read_messages(replies).await;
        assert_eq!(verdict, Ok(()));
        let lines: Vec<_> = out.lines().collect();
        assert_eq!(lines[..2], ["choices: 2 people=1", "all: chats=21 more=0"]);
        assert_eq!(lines[21], "chat 20: listed=1 more=0 text=1 pass");
        assert_eq!(
            lines[22..],
            [
                "all: checked=20 rest unverified",
                "person: chats=0 more=0",
                "person: unverified",
                no_why_totals().as_str()
            ]
        );
        let mut expected = messages_start();
        expected.extend(list_chats("all"));
        for id in &chats[..MAX_DESK_CHATS] {
            expected.extend(list_messages(id, "all"));
        }
        expected.extend(list_chats(PERSON));
        assert_trace(&fake, &expected);
    }

    #[tokio::test]
    async fn a_chat_page_without_text_is_diagnosed_and_passes_only_when_empty_or_absent() {
        let token = Token::Messages;
        let why = reasons(&[]);
        let diagnosed = |empty: u8| {
            format!(
                "chat 1 why: joined=0 orphans=0 recoverable=na absent_columns=0{why}\n\
                 person: none to pick\n\
                 why totals: containers=1 unavailable=0 no_rows=1 empty={empty} with_orphans=0 \
                 with_recoverable=0 recoverable_unknown=1 absent_columns=0{why}"
            )
        };
        // A link preview or app message: the reader says it has no text.
        let absent = message("c-1", "all", false);
        let mut blank = message("c-1", "all", true);
        blank["text"] = json!(" ");
        for (items, expect, output) in [
            // No messages to list: the chat is empty, and passes.
            (
                vec![],
                Ok(()),
                format!("listed=0 more=0 text=0 empty\n{}", diagnosed(1)),
            ),
            // Every listed message is marked as having no text, so the page
            // passes without text.
            (
                vec![absent.clone(), absent.clone()],
                Ok(()),
                format!("listed=2 more=0 text=0 pass\n{}", diagnosed(0)),
            ),
            // Blank text the reader marks `ok` is still a failure.
            (
                vec![absent, blank],
                Err("messages check failed"),
                format!(
                    "listed=2 more=0 text=0 fail code=no message text\n{}",
                    diagnosed(0)
                ),
            ),
        ] {
            let (verdict, out, fake) = read_messages(vec![
                granted(token),
                messages_choices(false),
                granted(token),
                response(json!({"items":[chat("c-1", "all")]})),
                granted(token),
                response(json!({"items":items})),
                response(why_reply(&[])),
            ])
            .await;
            assert_eq!(verdict, expect);
            assert_eq!(
                out,
                format!("choices: 1 people=0\nall: chats=1 more=0\nchat 1: {output}\n")
            );
            let mut expected = messages_start();
            expected.extend(list_chats("all"));
            expected.extend(list_messages("c-1", "all"));
            expected.push(why_request("c-1", "all"));
            assert_trace(&fake, &expected);
        }
    }

    #[tokio::test]
    async fn an_undiagnosed_conversation_names_why_in_a_fixed_word() {
        let token = Token::Messages;
        let mut blank = message("c-1", "all", true);
        blank["text"] = json!(" ");
        let totals = format!(
            "why totals: containers=1 unavailable=1 no_rows=0 empty=0 with_orphans=0 \
             with_recoverable=0 recoverable_unknown=0 absent_columns=0{}",
            reasons(&[])
        );
        for (reply, reason) in [
            (
                Reply::Error {
                    code: ErrorCode::AbilitySourceTimeout,
                },
                "ability_source_timeout",
            ),
            (response(json!({"unavailable":"too_big"})), "too_big"),
        ] {
            let (verdict, out, _) = read_messages(vec![
                granted(token),
                messages_choices(false),
                granted(token),
                response(json!({"items":[chat("c-1", "all")]})),
                granted(token),
                response(json!({"items":[blank.clone()]})),
                reply,
            ])
            .await;
            assert_eq!(verdict, Err("messages check failed"));
            assert_eq!(
                out,
                format!(
                    "choices: 1 people=0\nall: chats=1 more=0\n\
                     chat 1: listed=1 more=0 text=0 fail code=no message text\n\
                     chat 1 why: unavailable reason={reason}\nperson: none to pick\n{totals}\n"
                )
            );
        }
    }

    fn summary(id: &str) -> Value {
        json!(MailSummary {
            id: id.into(),
            mailbox: BOUND.into(),
            subject: Some("fixture subject".into()),
            ..MailSummary::default()
        })
    }

    fn mail(id: &str, body: Option<String>) -> Value {
        let body_state = if body.is_some() {
            BodyState::Ok
        } else {
            BodyState::NotDownloaded
        };
        json!(MailMessage {
            id: id.into(),
            mailbox: BOUND.into(),
            subject: Some("fixture subject".into()),
            body,
            body_state,
            ..MailMessage::default()
        })
    }

    #[tokio::test]
    async fn mail_reads_gets_in_order_and_ignores_only_body_truncation() {
        let token = Token::Mail;
        let mut fetched = mail(
            "second",
            Some(format!("{PRIVATE_TEXT}{}", "x".repeat(256 * 1024))),
        );
        let body = "states ok=1 html=0 no_text=0 not_downloaded=1 undecodable=0 \
                    steps ok=1 file_absent=1 alternate none=1 frame - decode - charset - \
                    transfer - account_dir_missing=0 mailbox_dir_elsewhere=0 state_mismatch=0 \
                    unavailable=0 versions=1 highest_version=10";
        for (mismatch, expect, output) in [
            (false, Ok(()), "matched=2 bodies=1 index=3 index_ok=1 pass"),
            (
                true,
                Err("container check failed"),
                "matched=1 bodies=1 index=3 index_ok=1 fail",
            ),
        ] {
            if mismatch {
                fetched["subject"] = json!("changed despite matching id");
            }
            let mut replies = read_replies(token, vec![summary("first"), summary("second")]);
            replies.extend([
                granted(token),
                response(json!({"item":mail("first", None)})),
                granted(token),
                response(json!({"item":fetched})),
                response(json!({"count":3})),
                response(body_reply("not_downloaded", "file_absent", "none")),
                response(body_reply("ok", "ok", "not_checked")),
            ]);
            let (driver, fake) = token_driver(token, replies);
            assert_eq!(
                arm(&driver, &["read", "mail"]).await,
                (
                    expect,
                    format!(
                        "containers: 1\ncontainer 1: listed=2 more=0 {output}\n\
                         container 1 body: {body}\nbody totals: {body}\n"
                    )
                )
            );
            let mut expected = read_trace(
                token,
                "mailbox",
                "messages.list",
                json!({"mailbox":BOUND, "limit":100}),
            );
            for id in ["first", "second"] {
                expected.extend([
                    request_status(unit(token), &[token]),
                    request_call(token, "messages.get", json!({"id":id}), "mailbox"),
                ]);
            }
            expected.push(request_call(token, MAIL_COUNT_OP, json!({}), "mailbox"));
            for id in ["first", "second"] {
                expected.push(request_call(
                    token,
                    MAIL_BODY_OP,
                    json!({"id":id}),
                    "mailbox",
                ));
            }
            assert_trace(&fake, &expected);
        }
    }

    fn body_reply(state: &str, step: &str, alternate: &str) -> Value {
        json!({"state":state, "step":step, "account_dir":1, "stores":1, "other_entries":0,
            "alternate":alternate, "frame":"not_checked", "versions":1,
            "highest_version":10, "mailbox_dir_elsewhere":0, "decode_step":"not_checked",
            "charset":"not_checked", "transfer":"not_checked"})
    }

    #[test]
    fn body_lines_count_html_bodies_and_name_why_a_part_was_undecodable() {
        let mut tally = BodyTally::default();
        tally.add(
            &json!("html"),
            Some(&body_reply("html", "html", "not_checked")),
        );
        tally.add(
            &json!("no_text"),
            Some(&body_reply("no_text", "no_text", "not_checked")),
        );
        for (step, decode, charset, transfer) in [
            ("plain_undecodable", "charset_unknown", "utf_7", "absent"),
            (
                "plain_undecodable",
                "charset_mismatch_utf8",
                "absent",
                "8bit",
            ),
            (
                "html_undecodable",
                "charset_unknown",
                "utf_7",
                "quoted_printable",
            ),
        ] {
            let mut reply = body_reply("undecodable", step, "not_checked");
            reply["decode_step"] = json!(decode);
            reply["charset"] = json!(charset);
            reply["transfer"] = json!(transfer);
            tally.add(&json!("undecodable"), Some(&reply));
        }
        assert_eq!(
            tally.to_string(),
            "states ok=0 html=1 no_text=1 not_downloaded=0 undecodable=3 \
             steps html=1 no_text=1 plain_undecodable=2 html_undecodable=1 alternate - \
             frame - decode charset_unknown=2 charset_mismatch_utf8=1 \
             charset absent=1 utf_7=2 transfer 8bit=1 quoted_printable=1 absent=1 \
             account_dir_missing=0 mailbox_dir_elsewhere=0 state_mismatch=0 unavailable=0 \
             versions=1 highest_version=10"
        );
        let names: Vec<_> = mime::TextFailureStep::ALL
            .iter()
            .map(|step| step.name())
            .collect();
        assert_eq!(names, DECODE_STEPS);
    }

    fn why_reply(counts: &[(&str, u64)]) -> Value {
        let mut reply = json!({"joined":0, "orphans":0, "recoverable":null, "absent_columns":0});
        for name in NO_TEXT_REASONS {
            reply[name] = json!(0);
        }
        for name in UNDECODABLE_STEPS {
            reply[format!("undecodable_{name}")] = json!(0);
        }
        for name in DECODED_EMPTY {
            reply[format!("decoded_{name}")] = json!(0);
        }
        for name in EMPTY_BODY_KINDS {
            reply[format!("empty_{name}")] = json!(0);
        }
        reply["empty_absent_columns"] = json!(0);
        for (name, count) in counts {
            reply[*name] = json!(count);
        }
        reply
    }

    /// The printed reason and decoding counts, each zero unless given.
    fn reasons(counts: &[(&str, u64)]) -> String {
        let count = |name: &str| {
            counts
                .iter()
                .find(|(given, _)| *given == name)
                .map_or(0, |(_, count)| *count)
        };
        let mut printed: String = NO_TEXT_REASONS
            .iter()
            .map(|name| format!(" {name}={}", count(name)))
            .collect();
        let steps: Vec<_> = UNDECODABLE_STEPS
            .iter()
            .filter_map(|name| {
                let n = count(&format!("undecodable_{name}"));
                (n > 0).then(|| format!("{name}={n}"))
            })
            .collect();
        printed.push_str(&format!(
            " undecodable {} decoded",
            if steps.is_empty() {
                "-".to_owned()
            } else {
                steps.join(" ")
            }
        ));
        for name in DECODED_EMPTY {
            printed.push_str(&format!(" {name}={}", count(&format!("decoded_{name}"))));
        }
        printed.push_str(" empty");
        for name in EMPTY_BODY_KINDS {
            printed.push_str(&format!(" {name}={}", count(&format!("empty_{name}"))));
        }
        printed.push_str(&format!(
            " absent_columns={}",
            count("empty_absent_columns")
        ));
        printed
    }

    #[test]
    fn undecodable_steps_are_the_decoders_names_then_not_blob() {
        let mut names: Vec<_> = cerebellum_ability::typedstream::Undecodable::ALL
            .iter()
            .map(|step| step.name())
            .collect();
        names.push("not_blob");
        assert_eq!(names, UNDECODABLE_STEPS);
    }

    #[test]
    fn why_lines_print_counted_decoder_steps_and_every_empty_decode_count() {
        let counts = [
            ("joined", 4),
            ("body_undecodable", 3),
            ("body_empty", 1),
            ("undecodable_array_type", 2),
            ("undecodable_not_blob", 1),
            ("decoded_whitespace_only", 1),
            ("empty_balloon_bundle_id", 1),
            ("empty_none", 1),
            ("empty_absent_columns", 3),
        ];
        let why = WhyCounts::from_reply(Some(&why_reply(&counts)));
        let printed = why.to_string();
        assert!(
            printed.ends_with(
                " undecodable array_type=2 not_blob=1 decoded zero_length=0 \
                 whitespace_only=1 replacement_only=0 empty subject=0 balloon_bundle_id=1 \
                 payload_data=0 message_summary_info=0 date_edited=0 \
                 expressive_send_style_id=0 is_audio_message=0 associated_message_guid=0 \
                 is_empty=0 attachment_rows=0 none=1 absent_columns=3"
            ),
            "{printed}"
        );
        assert_eq!(
            printed,
            format!(
                "joined=4 orphans=0 recoverable=na absent_columns=0{}",
                reasons(&counts)
            )
        );
        let mut totals = WhyTotals::default();
        totals.add(&why);
        totals.add(&why);
        assert!(
            totals.to_string().ends_with(
                " undecodable array_type=4 not_blob=2 decoded zero_length=0 \
                     whitespace_only=2 replacement_only=0 empty subject=0 balloon_bundle_id=2 \
                     payload_data=0 message_summary_info=0 date_edited=0 \
                     expressive_send_style_id=0 is_audio_message=0 associated_message_guid=0 \
                     is_empty=0 attachment_rows=0 none=2 absent_columns=3"
            ),
            "{totals}"
        );
        // A reply missing any decoding or empty-body count is incomplete.
        for missing in ["undecodable_header", "empty_none", "empty_absent_columns"] {
            let mut partial = why_reply(&counts);
            partial.as_object_mut().unwrap().remove(missing);
            assert_eq!(
                WhyCounts::from_reply(Some(&partial)).to_string(),
                "unavailable reason=incomplete_reply",
                "{missing}"
            );
        }
    }

    #[tokio::test]
    async fn read_continues_after_a_failed_container_with_a_fresh_single_container_scope() {
        // Container picks (not Messages, whose picks are people).
        let token = Token::Calendar;
        let next = "picked-id-1";
        let window = json!({"from_ms":1796025600000_i64, "to_ms":1803974400000_i64, "limit":100});
        let replies = vec![
            granted(token),
            choice_reply(token, &[CONTAINER, CONTAINER]),
            granted(token),
            Reply::Error {
                code: ErrorCode::AbilitySourceFailed,
            },
            granted(token),
            response(json!({"items":[]})),
        ];
        let (driver, fake) = token_driver(token, replies);
        assert_eq!(
            arm(&driver, &["read", "calendar"]).await,
            (Err("container check failed"), "containers: 2\ncontainer 1: listed=0 more=0 matched=0 fail\ncontainer 2: listed=0 more=0 matched=0 pass\n".into())
        );
        let mut expected = read_trace(token, "calendar", "events.list", window.clone());
        expected.extend([
            request_status(unit(token), &[token]),
            (
                unit(token),
                json!({"method":"call", "token":token, "op":"events.list",
                "args":window, "scope":{"calendar":[next]}}),
            ),
        ]);
        assert_trace(&fake, &expected);
        let rows = driver.grants.rows_for_agent(PROBE_ID).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].picks.stores,
            [(token.as_str().into(), vec![next.into()])].into()
        );
        let argv = ["read", "messages", CONTAINER].map(OsString::from);
        assert!(matches!(Arm::parse(&argv), Err(USAGE)));
    }

    /// A desk helper that answers with anything other than its fixed names
    /// and integers is counted as unknown or unavailable, never echoed.
    #[test]
    fn diagnostics_print_only_their_own_names_and_numbers() {
        let mut tally = BodyTally::default();
        tally.add(
            &json!(PRIVATE_TEXT),
            Some(&json!({"state":PRIVATE_TEXT, "step":PRIVATE_TEXT,
                "alternate":PRIVATE_TEXT, "frame":PRIVATE_TEXT, "decode_step":PRIVATE_TEXT,
                "charset":PRIVATE_TEXT, "transfer":PRIVATE_TEXT, "versions":2})),
        );
        tally.add(&json!("ok"), None);
        tally.add(&json!("undecodable"), Some(&json!(PRIVATE_TEXT)));
        let printed = tally.to_string();
        assert_eq!(
            printed,
            "states ok=1 html=0 no_text=0 not_downloaded=0 undecodable=1 unknown=1 \
             steps unknown=1 alternate unknown=1 frame unknown=1 decode unknown=1 \
             charset unknown=1 transfer unknown=1 account_dir_missing=0 \
             mailbox_dir_elsewhere=0 state_mismatch=0 unavailable=2 versions=2 \
             highest_version=0"
        );
        assert!(!printed.contains(PRIVATE_TEXT));

        for (reply, reason) in [
            (None, "incomplete_reply"),
            (Some(json!(PRIVATE_TEXT)), "incomplete_reply"),
            (Some(json!({"joined":PRIVATE_TEXT})), "incomplete_reply"),
            (
                Some({
                    let mut reply = why_reply(&[]);
                    reply["recoverable"] = json!(PRIVATE_TEXT);
                    reply
                }),
                "incomplete_reply",
            ),
            (Some(json!({"unavailable":PRIVATE_TEXT})), "other"),
            (Some(json!({"unavailable":7})), "other"),
            (Some(json!({"unavailable":"too_big"})), "too_big"),
        ] {
            let why = WhyCounts::from_reply(reply.as_ref());
            assert_eq!(why.to_string(), format!("unavailable reason={reason}"));
            let mut totals = WhyTotals::default();
            totals.add(&why);
            assert!(totals
                .to_string()
                .starts_with("containers=1 unavailable=1 "));
        }
        for (call, reason) in [
            (Err(PRIVATE_TEXT), "other"),
            (Err("helper_timed_out"), "helper_timed_out"),
            (Ok(json!({"unavailable":"busy"})), "busy"),
        ] {
            assert_eq!(
                WhyCounts::from_call(call).to_string(),
                format!("unavailable reason={reason}")
            );
        }
    }
}
