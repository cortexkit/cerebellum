use super::super::{
    call::AbilityCall, check_message_scope, serving::ReadOperation, wire_read, AbilityPlane,
    StoreCall,
};
use super::status::Block;

pub(crate) fn source_request(
    source: &dyn StatusSource,
    request: super::super::serving::ReadRequest,
) -> super::super::serving::ReadResult {
    super::super::serving::read_inner(source, request)
}
use cerebellum_ability::{cursor::CursorContext, validate_scope};
use serde_json::Map;

// Existing adapter fixtures express their inputs as JSON. Translate them to
// internal operations without exercising management-request wrapping or admission checks.
pub(crate) async fn dispatch(
    plane: &AbilityPlane,
    method: &str,
    request: &Map<String, Value>,
    gate: Arc<dyn AbilityCall>,
) -> Result<Option<Value>, Refusal> {
    if method == DESCRIBE {
        return Ok(Some(plane.describe(gate).await));
    }
    let params = request["params"].as_object().unwrap();
    let token = Token::parse(params["token"].as_str().unwrap()).unwrap();
    assert!(plane.platform.tokens().contains(&token));
    if plane.os_unsupported(token) {
        return Err(Refusal::Unavailable("os_unsupported"));
    }
    let operation = match method {
        CALL => {
            let op = params["op"].as_str().unwrap();
            let scope =
                validate_scope(token, &params["scope"]).map_err(|_| Refusal::ScopeInvalid)?;
            let args = StoreCall::prepare(token, op, &params["args"], None)
                .map_err(|_| Refusal::ArgsInvalid)?
                .args;
            if let Some(cursor) = args.cursor() {
                CursorContext::for_call(token, op, &args, &scope)
                    .and_then(|context| context.validate(cursor))
                    .map_err(|_| Refusal::ArgsInvalid)?;
            }
            check_message_scope(token, op, &args, &scope)?;
            ReadOperation::Call {
                op: op.into(),
                args,
                scope,
            }
        }
        SCOPE_CHOICES => ReadOperation::choices(params),
        SETUP => {
            assert!(plane.helpers.is_some(), "setup runs only on the helper");
            ReadOperation::Setup
        }
        _ => unreachable!("unknown reader fixture"),
    };
    plane
        .read(token, gate, operation, || Ok(()))
        .await
        .map(|result| result.map(wire_read))
}
use super::super::{
    serving::{ScopeChoice, SourceRead, SourceRecord},
    Availability, Refusal, StatusSource,
};
use cerebellum_ability::{
    filter::TaggedItem, items::*, time::ReminderDue, tokens::Platform, BoundScope, Item, Token,
    ValidatedArgs,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
};

pub(crate) const CALL: &str = "fixture.read";
pub(crate) const SCOPE_CHOICES: &str = "fixture.choices";
pub(crate) const DESCRIBE: &str = "fixture.status";
pub(crate) const SETUP: &str = "fixture.setup";

pub(crate) struct Data {
    pub(crate) items: Vec<Item>,
    pub(crate) choices: Vec<ScopeChoice>,
    pub(crate) containers: BTreeSet<String>,
    pub(crate) zone: Option<String>,
    pub(crate) due: BTreeMap<String, ReminderDue>,
    pub(crate) unavailable: Option<&'static str>,
    pub(crate) calls: AtomicUsize,
    pub(crate) block: Option<Arc<Block>>,
}

impl Default for Data {
    fn default() -> Self {
        Self {
            items: vec![],
            choices: vec![],
            containers: ["bound", "also-bound", "outside"].map(str::to_owned).into(),
            zone: Some("UTC".into()),
            due: BTreeMap::new(),
            unavailable: None,
            calls: AtomicUsize::new(0),
            block: None,
        }
    }
}

impl StatusSource for Data {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(tokens
            .iter()
            .map(|&token| {
                (
                    token,
                    Availability {
                        unavailable_reason: self.unavailable,
                    },
                )
            })
            .collect())
    }

    fn choices(&self, _: Token) -> Result<Vec<ScopeChoice>, Refusal> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.choices.clone())
    }

    fn read(
        &self,
        _: Token,
        _: &str,
        _: &ValidatedArgs,
        _: &BoundScope,
    ) -> Result<SourceRead, Refusal> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(block) = &self.block {
            block.started.notify_one();
            let mut done = block.done.lock().unwrap();
            while !*done {
                done = block.wake.wait(done).unwrap();
            }
        }
        Ok(SourceRead {
            containers: self.containers.clone(),
            time_zone: self.zone.clone(),
            omitted: 0,
            records: self
                .items
                .iter()
                .cloned()
                .map(|item| SourceRecord {
                    reminder_due: self.due.get(item.id()).copied(),
                    tagged: TaggedItem::from_item(item),
                })
                .collect(),
        })
    }
}

pub(crate) fn call(token: Token, op: &str, args: Value) -> Value {
    json!({"method":CALL,"params":{"key":format!("{}-first", token.as_str()),"token":token.as_str(),"op":op,"args":args,
        "scope":{token.info().scope_key:["bound"]}}})
}

pub(crate) fn fixture_tokens() -> impl Iterator<Item = Token> {
    Platform::MacOs
        .tokens()
        .iter()
        .copied()
        .filter(|&token| token != Token::Notes)
}

pub(crate) fn item(token: Token, id: &str, container: &str) -> Item {
    match token {
        Token::Calendar => Item::Event(Event {
            id: id.into(),
            calendar: container.into(),
            start_ms: Some(10),
            end_ms: Some(20),
            ..Default::default()
        }),
        Token::Reminders => Item::Reminder(Reminder {
            id: id.into(),
            list: container.into(),
            ..Default::default()
        }),
        Token::Contacts => Item::Contact(Contact {
            id: id.into(),
            groups: vec![container.into()],
            ..Default::default()
        }),
        Token::Messages => Item::Message(Message {
            id: id.into(),
            conversation: container.into(),
            sent_ms: Some(10),
            ..Default::default()
        }),
        Token::Mail => Item::MailSummary(MailSummary {
            id: id.into(),
            mailbox: container.into(),
            date_ms: Some(10),
            ..Default::default()
        }),
        Token::Notes => unreachable!("Notes uses its own worker"),
    }
}

pub(crate) fn list(token: Token, limit: usize) -> Value {
    match token {
        Token::Calendar => call(
            token,
            "events.list",
            json!({"from_ms":0,"to_ms":30,"limit":limit}),
        ),
        Token::Reminders => call(token, "reminders.list", json!({"limit":limit})),
        Token::Contacts => call(token, "contacts.list", json!({"limit":limit})),
        Token::Messages => call(
            token,
            "messages.list",
            json!({"conversation":"bound","limit":limit}),
        ),
        Token::Mail => call(
            token,
            "messages.list",
            json!({"mailbox":"bound","limit":limit}),
        ),
        Token::Notes => unreachable!("Notes uses its own worker"),
    }
}
