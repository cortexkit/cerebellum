//! Owner-run checks of `ck-cerebellum-pim` and `ck-cerebellum-fda` placed next to
//! the example executable. Neither the daemon nor its journal or grant files are used.

use std::{ffi::OsString, io::Write, sync::Arc};

use cerebellum_ability::{tokens::ScopeCheck, Platform, Token};
use cerebellum_core::identity::{ProfileDisposition, RouteIdentity, RouteSurface, SessionKind};
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::time::Instant;

use super::{AbilityPlane, ScopeChoice, StoreCall};
use crate::{
    ability_grants::{
        card_picks::{PickError, PickRequest},
        turn_on::AbilityVersion,
        AbilityGrants, GrantRow, InvocationGuard, Picks, Reach,
    },
    ability_helper::{Completion, Failure, Manager, PermissionStatus, Reply, Request, TokenStatus},
    ability_source::{UnitKind, SOURCE_LIMIT},
    browser::BrowserPlane,
    terminal_arbiter::TerminalArbiter,
    AcceptedBindFacts,
};

const PROBE_ID: &str = "macos-abilities-desk-check";
const USAGE: &str = "usage: macos_abilities_desk_check status | cleanup-check | \
                     (setup | choices | read) <calendar|reminders|contacts|messages|mail>";
const HALF_WINDOW_MS: i64 = 46 * 24 * 60 * 60 * 1_000;
const MAX_GETS: usize = 5;
/// The most chats read under "All chats"; any beyond are reported unverified.
const MAX_DESK_CHATS: usize = 20;
const MAIL_COUNT_OP: &str = "desk.mailbox_counts";
const MAIL_NAMES_OP: &str = "desk.account_names";
/// Mailboxes checked per Mail account, so a large account stays a short check.
const MAX_MAILBOXES: usize = 20;
type Verdict<T = ()> = Result<T, &'static str>;

#[derive(Clone, Copy)]
enum Arm {
    Status,
    Setup(Token),
    Choices(Token),
    Read(Token),
    CleanupCheck,
}

impl Arm {
    fn parse(args: &[OsString]) -> Verdict<Self> {
        match args {
            [arm] if arm == "status" => Ok(Self::Status),
            [arm] if arm == "cleanup-check" => Ok(Self::CleanupCheck),
            [arm, token] => {
                let name = token.to_str().ok_or(USAGE)?;
                let token = Platform::MacOs
                    .tokens()
                    .iter()
                    .copied()
                    .find(|&token| name == short_name(token) || name == token.as_str())
                    .ok_or(USAGE)?;
                match arm.to_str() {
                    Some("setup") => Ok(Self::Setup(token)),
                    Some("choices") => Ok(Self::Choices(token)),
                    Some("read") => Ok(Self::Read(token)),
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
    }
}

struct Driver {
    ability: AbilityPlane,
    browser: BrowserPlane,
    grants: Arc<AbilityGrants>,
    facts: AcceptedBindFacts,
}

#[derive(Default)]
struct ReadCounts {
    listed: usize,
    more: bool,
    matched: usize,
    bodies: usize,
    texts: usize,
}

impl Driver {
    fn new(ability: AbilityPlane) -> Self {
        Self {
            ability,
            browser: BrowserPlane::default(),
            grants: Arc::new(AbilityGrants::in_memory()),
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
                line(out, format_args!("choices: {count}"))?;
                if token == Token::Mail {
                    let (source, hidden) = self.mail_account_names().await?;
                    line(out, format_args!("account names: {source} hidden={hidden}"))?;
                }
                Ok(())
            }
            Arm::Read(token) => self.read(token, now_ms, out).await,
        }
    }

    /// Which case decided the Mail account choices: "accounts4" when Mail's
    /// account store was read (and how many removed accounts it hid), or
    /// "unavailable" when it wasn't and every account was offered under a
    /// fallback label. Counts only; the desk-only helper op reads no mail.
    async fn mail_account_names(&self) -> Verdict<(&'static str, u64)> {
        let helpers = self.ability.helpers.as_ref().ok_or("helper_unverified")?;
        let response = helpers
            .for_unit(UnitKind::Fda)
            .request(
                Request::Call {
                    token: Token::Mail,
                    op: MAIL_NAMES_OP.into(),
                    args: json!({}),
                    scope: json!({}),
                },
                Instant::now() + SOURCE_LIMIT,
                &gate(),
            )
            .await
            .map_err(|_| "account names failed")?;
        let Completion::Reply(Reply::Result { value }) = response else {
            return Err("account names failed");
        };
        let object = value
            .as_object()
            .filter(|object| object.len() == 2)
            .ok_or("invalid account names")?;
        let source = match object.get("source").and_then(Value::as_str) {
            Some("accounts4") => "accounts4",
            Some("unavailable") => "unavailable",
            _ => return Err("invalid account names"),
        };
        let hidden = object
            .get("hidden")
            .and_then(Value::as_u64)
            .ok_or("invalid account names")?;
        Ok((source, hidden))
    }

    async fn status(&self, cleanup: bool, out: &mut impl Write) -> Verdict {
        let helpers = self.ability.helpers.as_ref().ok_or("helper_unverified")?;
        let mut clean = true;
        let mut status_error = false;
        for &unit in UnitKind::for_platform(Platform::MacOs) {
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
            .offer_choices(&self.browser, &self.facts, gate(), token, request)
            .await
            .map_err(|error| match error {
                PickError::StoreUnavailable { reason, .. } => reason,
                _ => error.code().unwrap_or("stopped"),
            })
    }

    fn bind(&self, token: Token, id: &str) -> Verdict<Arc<InvocationGuard>> {
        let reach = Reach {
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
        guard: &InvocationGuard,
    ) -> Verdict<Value> {
        let call = StoreCall::prepare(token, op, &args, None).map_err(|(code, _)| code)?;
        self.ability
            .read_guarded(&self.browser, &self.facts, gate(), call, guard, || ())
            .await
            .map_err(|(code, _)| code)?
            .ok_or("stopped")
    }

    async fn read(&self, token: Token, now_ms: i64, out: &mut impl Write) -> Verdict {
        if token == Token::Messages {
            return self.read_messages(now_ms, out).await;
        }
        let choices = self
            .choices(token, PickRequest::ChoicesWithoutSetup)
            .await?;
        line(out, format_args!("containers: {}", choices.len()))?;
        let mut all_passed = true;
        for (index, choice) in choices.into_iter().enumerate() {
            let index = index + 1;
            if token == Token::Mail {
                all_passed &= self
                    .read_mail_account(now_ms, index, &choice.id, out)
                    .await?;
                continue;
            }
            let mut counts = ReadCounts::default();
            let passed = match self.bind(token, &choice.id) {
                Ok(guard) => self
                    .read_container(token, now_ms, &choice.id, &guard, &mut counts)
                    .await
                    .is_ok(),
                Err(_) => false,
            };
            let ReadCounts {
                listed,
                more,
                matched,
                ..
            } = counts;
            let more = u8::from(more);
            let verdict = if passed { "pass" } else { "fail" };
            line(
                out,
                format_args!(
                    "container {index}: listed={listed} more={more} matched={matched} {verdict}"
                ),
            )?;
            all_passed &= passed;
        }
        if all_passed {
            Ok(())
        } else {
            Err("container check failed")
        }
    }

    /// A Mail pick is an account. Check each mailbox the account lists, up to
    /// `MAX_MAILBOXES`: its first page, gets, and the index count. The account
    /// passes when it lists at least one mailbox and every checked one passes.
    async fn read_mail_account(
        &self,
        now_ms: i64,
        index: usize,
        account: &str,
        out: &mut impl Write,
    ) -> Verdict<bool> {
        let token = Token::Mail;
        let listed = match self.bind(token, account) {
            Ok(guard) => self
                .call(token, "mailboxes.list", json!({}), &guard)
                .await
                .ok()
                .and_then(|page| {
                    page["items"].as_array().map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item["id"].as_str().map(str::to_owned))
                            .collect::<Vec<_>>()
                    })
                })
                .map(|mailboxes| (guard, mailboxes)),
            Err(_) => None,
        };
        let Some((guard, mailboxes)) = listed else {
            line(out, format_args!("container {index}: mailboxes=0 fail"))?;
            return Ok(false);
        };
        let mut all_passed = !mailboxes.is_empty();
        let verdict = if all_passed { "listed" } else { "fail" };
        line(
            out,
            format_args!("container {index}: mailboxes={} {verdict}", mailboxes.len()),
        )?;
        for (number, mailbox) in mailboxes.iter().take(MAX_MAILBOXES).enumerate() {
            let number = number + 1;
            let mut counts = ReadCounts::default();
            let result = self
                .read_container(token, now_ms, mailbox, &guard, &mut counts)
                .await;
            let index_count = self.mail_index_count(&guard, mailbox).await;
            let passed = result.is_ok() && index_count.is_ok();
            let index_ok = u8::from(index_count.is_ok());
            let index_count = index_count.unwrap_or(0);
            let ReadCounts {
                listed,
                more,
                matched,
                bodies,
                ..
            } = counts;
            let more = u8::from(more);
            let verdict = if passed { "pass" } else { "fail" };
            line(out, format_args!("mailbox {index}.{number}: listed={listed} more={more} matched={matched} bodies={bodies} index={index_count} index_ok={index_ok} {verdict}"))?;
            all_passed &= passed;
        }
        Ok(all_passed)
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

        let observed = match self.list_chats(token, all).await {
            Ok((guard, chats, more)) => {
                let listed = chats.len();
                line(
                    out,
                    format_args!("all: chats={listed} more={}", u8::from(more)),
                )?;
                for (index, chat) in chats.iter().take(MAX_DESK_CHATS).enumerate() {
                    passed &= self
                        .read_chat(now_ms, chat, &guard, &format!("chat {}", index + 1), out)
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
                                .read_chat(now_ms, chat, &guard, "person chat 1", out)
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
    async fn read_chat(
        &self,
        now_ms: i64,
        chat: &str,
        guard: &InvocationGuard,
        name: &str,
        out: &mut impl Write,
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
        match &result {
            Ok(()) => line(
                out,
                format_args!("{name}: listed={listed} more={more} text={texts} pass"),
            )?,
            Err(code) => line(
                out,
                format_args!("{name}: listed={listed} more={more} text={texts} fail code={code}"),
            )?,
        }
        Ok(result.is_ok())
    }

    async fn read_container(
        &self,
        token: Token,
        now_ms: i64,
        id: &str,
        guard: &InvocationGuard,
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
                        counts.bodies +=
                            usize::from(token == Token::Mail && item["body_state"] == "ok");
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
            if counts.texts == 0 {
                return Err("no message text");
            }
        }
        Ok(())
    }

    async fn mail_index_count(&self, guard: &InvocationGuard, mailbox: &str) -> Verdict<u64> {
        // The signed desk helper handles the count itself; the driver never
        // opens the Envelope Index. The regular list/get calls stay unchanged.
        // The scope is the picked account; the helper counts one of its
        // readable mailboxes and refuses any other.
        guard.check().map_err(|error| error.code())?;
        let [id] = guard
            .reach()
            .store_ids(Token::Mail.as_str())
            .map_err(|error| error.code())?
        else {
            return Err("invalid mail index scope");
        };
        let helpers = self.ability.helpers.as_ref().ok_or("helper_unverified")?;
        let manager = helpers.for_unit(UnitKind::Fda);
        let response = manager
            .request(
                Request::Call {
                    token: Token::Mail,
                    op: MAIL_COUNT_OP.into(),
                    args: json!({"mailbox": mailbox}),
                    scope: json!({"mailbox":[id]}),
                },
                Instant::now() + SOURCE_LIMIT,
                &gate(),
            )
            .await
            .map_err(|_| "mail index count failed")?;
        let Completion::Reply(Reply::Result { value }) = response else {
            return Err("mail index count failed");
        };
        guard.check().map_err(|error| error.code())?;
        let count = value
            .as_object()
            .filter(|obj| obj.len() == 1)
            .and_then(|obj| obj.get("count"))
            .and_then(Value::as_u64);
        count.ok_or("invalid mail index count")
    }

    async fn get(
        &self,
        token: Token,
        op: &str,
        listed: &Value,
        guard: &InvocationGuard,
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

fn gate() -> Arc<TerminalArbiter> {
    Arc::new(TerminalArbiter::new(
        Frame::build(
            FrameType::Request,
            crate::control_flags(),
            1,
            1,
            1,
            b"{}".to_vec(),
        )
        .expect("fixed desk request frame"),
    ))
}

async fn raw_status(manager: &Manager, tokens: &[Token]) -> Verdict<Vec<TokenStatus>> {
    let response = manager
        .request(
            Request::Status {
                tokens: tokens.to_vec(),
            },
            Instant::now() + SOURCE_LIMIT,
            &gate(),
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

#[cfg(target_os = "macos")]
fn report(result: Verdict, err: &mut impl Write) -> bool {
    if let Err(reason) = result {
        let _ = line(err, format_args!("{reason}"));
        false
    } else {
        true
    }
}

/// Exercise the signed macOS personal-information and Full Disk Access helpers.
/// Failures never carry input or item data.
#[cfg(target_os = "macos")]
pub fn run() -> std::process::ExitCode {
    use std::{
        io,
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
            let result = if matches!(arm, Arm::Read(_)) {
                run_read_until_cancelled(run).await
            } else {
                run.await
            };
            if let Some(helpers) = &driver.ability.helpers {
                for &unit in UnitKind::for_platform(Platform::MacOs) {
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
    use tokio::signal::unix::{signal, SignalKind};

    let listen = |kind| signal(kind).map_err(|_| "cannot watch for terminal cancellation");
    let mut interrupt = listen(SignalKind::interrupt())?;
    let mut hangup = listen(SignalKind::hangup())?;
    let mut terminate = listen(SignalKind::terminate())?;
    let mut quit = listen(SignalKind::quit())?;
    let mut suspend = listen(SignalKind::from_raw(rustix::process::Signal::TSTP.as_raw()))?;
    tokio::select! {
        biased;
        _ = interrupt.recv() => Err("cancelled"),
        _ = hangup.recv() => Err("cancelled"),
        _ = terminate.recv() => Err("cancelled"),
        _ = quit.recv() => Err("cancelled"),
        _ = suspend.recv() => Err("cancelled"),
        result = run => result,
    }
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
        if token == Token::Mail {
            use cerebellum_ability::{cursor::MailChoicesCursor, page::ScopeChoice};

            let [label] = labels else {
                panic!("expected one Mail fixture account")
            };
            let key = token.info().scope_key;
            let choices = [ScopeChoice {
                id: desk_mail_pick(),
                label: (*label).into(),
                detail: None,
                kind: None,
                account: None,
            }];
            let revision = MailChoicesCursor::revision_for(key, &choices);
            let cursor =
                MailChoicesCursor::encode(key, revision, Some(&choices[0].id), true).unwrap();
            return response(json!({"choices": choices, "next_cursor": cursor}));
        }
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
        let picked = if token == Token::Mail {
            desk_mail_pick()
        } else {
            BOUND.to_owned()
        };
        (
            unit(token),
            json!({"method":"call", "token":token, "op":op, "args":args, "scope":{key:[picked]}}),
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

            assert_eq!(
                driver.browser.retained_journal_store_count_for_test().await,
                0
            );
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
            "choices: 2 people=1\nall: chats=2 more=0\n\
             chat 1: listed=1 more=0 text=1 pass\nchat 2: listed=1 more=0 text=1 pass\n\
             person: chats=1 more=0\nperson chat 1: listed=1 more=0 text=1 pass\n"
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
            "choices: 1 people=0\nall: chats=0 more=0\nperson: none to pick\n"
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
            response(json!({"items":[message("c-1", "all", false)]})),
            granted(token),
            // Under the person, a chat tagged "all" claims a pick not bound.
            response(json!({"items":[chat("c-1", "all")]})),
        ];
        let (verdict, out, fake) = read_messages(replies).await;
        assert_eq!(verdict, Err("messages check failed"));
        assert_eq!(
            out,
            "choices: 2 people=1\nall: chats=1 more=0\n\
             chat 1: listed=1 more=0 text=0 fail code=no message text\n\
             person: failed code=ability_source_failed\n"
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
                "person: unverified"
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

    /// A mailbox of the picked Mail account.
    const MAILBOX: &str = "imap://11111111-AAAA-4AAA-8AAA-111111111111/INBOX";

    fn desk_mail_pick() -> String {
        use cerebellum_ability::mailboxes::{parse, MacMailPick};
        MacMailPick::encode(
            parse(MAILBOX).unwrap().authority,
            CONTAINER,
            "work@example.test",
        )
        .unwrap()
    }

    fn summary(id: &str) -> Value {
        json!(MailSummary {
            id: id.into(),
            mailbox: MAILBOX.into(),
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
            mailbox: MAILBOX.into(),
            subject: Some("fixture subject".into()),
            body,
            body_state,
            ..MailMessage::default()
        })
    }

    #[tokio::test]
    async fn mail_reads_each_mailbox_of_the_picked_account_and_ignores_only_body_truncation() {
        let token = Token::Mail;
        let mut fetched = mail(
            "second",
            Some(format!("{PRIVATE_TEXT}{}", "x".repeat(256 * 1024))),
        );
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
            let mut replies = read_replies(
                token,
                vec![json!({"id":MAILBOX, "title":"INBOX", "account":"Fixture", "truncated":[]})],
            );
            replies.extend([
                granted(token),
                response(json!({"items":[summary("first"), summary("second")]})),
                granted(token),
                response(json!({"item":mail("first", None)})),
                granted(token),
                response(json!({"item":fetched})),
                response(json!({"count":3})),
            ]);
            let (driver, fake) = token_driver(token, replies);
            assert_eq!(
                arm(&driver, &["read", "mail"]).await,
                (
                    expect,
                    format!(
                        "containers: 1\ncontainer 1: mailboxes=1 listed\n\
                         mailbox 1.1: listed=2 more=0 {output}\n"
                    )
                )
            );
            let mut expected = read_trace(token, "mailbox", "mailboxes.list", json!({"limit":100}));
            expected.extend([
                request_status(unit(token), &[token]),
                request_call(
                    token,
                    "messages.list",
                    json!({"mailbox":MAILBOX, "limit":100}),
                    "mailbox",
                ),
            ]);
            for id in ["first", "second"] {
                expected.extend([
                    request_status(unit(token), &[token]),
                    request_call(token, "messages.get", json!({"id":id}), "mailbox"),
                ]);
            }
            expected.push(request_call(
                token,
                MAIL_COUNT_OP,
                json!({"mailbox":MAILBOX}),
                "mailbox",
            ));
            assert_trace(&fake, &expected);
        }
    }

    #[tokio::test]
    async fn mail_choices_print_which_case_named_the_accounts() {
        let token = Token::Mail;
        for (reply, expect, output) in [
            (
                json!({"source":"accounts4","hidden":2}),
                Ok(()),
                "choices: 1\naccount names: accounts4 hidden=2\n",
            ),
            (
                json!({"source":"unavailable","hidden":0}),
                Ok(()),
                "choices: 1\naccount names: unavailable hidden=0\n",
            ),
            (
                json!({"source":"guessed","hidden":0}),
                Err("invalid account names"),
                "choices: 1\n",
            ),
        ] {
            let (driver, fake) = token_driver(
                token,
                vec![
                    granted(token),
                    choice_reply(token, &[CONTAINER]),
                    response(reply),
                ],
            );
            assert_eq!(
                arm(&driver, &["choices", "mail"]).await,
                (expect, output.into())
            );
            assert_trace(
                &fake,
                &[
                    request_status(UnitKind::Fda, &[token]),
                    request_choices(token, "mailbox"),
                    (
                        UnitKind::Fda,
                        json!({"method":"call", "token":token, "op":MAIL_NAMES_OP,
                            "args":{}, "scope":{}}),
                    ),
                ],
            );
        }
    }

    #[tokio::test]
    async fn a_mail_account_without_mailboxes_fails_its_check() {
        let token = Token::Mail;
        let (driver, fake) = token_driver(token, read_replies(token, vec![]));
        assert_eq!(
            arm(&driver, &["read", "mail"]).await,
            (
                Err("container check failed"),
                "containers: 1\ncontainer 1: mailboxes=0 fail\n".into()
            )
        );
        assert_trace(
            &fake,
            &read_trace(token, "mailbox", "mailboxes.list", json!({"limit":100})),
        );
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
}
