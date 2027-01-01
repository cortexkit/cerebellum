use super::super::{ErrorCode, PermissionStatus, TokenStatus};
use cerebellum_ability::{
    helper_server::{Setup, Store},
    page::ScopeChoice,
    Token,
};
use serde_json::{json, Value};
use std::{
    sync::{mpsc, Arc, Mutex},
    thread::{self, ThreadId},
    time::Instant,
};

pub(crate) type Calls = Arc<Mutex<Vec<(&'static str, ThreadId)>>>;

pub(in crate::ability_helper) struct Block {
    pub(in crate::ability_helper) entered: Option<mpsc::Sender<()>>,
    pub(in crate::ability_helper) release: mpsc::Receiver<()>,
}

impl Block {
    fn wait(self) {
        if let Some(entered) = self.entered {
            entered.send(()).unwrap();
        }
        self.release.recv().unwrap();
    }
}

#[derive(Default)]
pub(in crate::ability_helper) struct TestStore {
    pub(in crate::ability_helper) calls: Calls,
    pub(in crate::ability_helper) prompting: bool,
    pub(in crate::ability_helper) choices: Arc<[ScopeChoice]>,
    pub(in crate::ability_helper) call_result: Value,
    pub(in crate::ability_helper) block_call: Option<Block>,
    pub(in crate::ability_helper) block_proceed: Option<Block>,
}

impl TestStore {
    pub(in crate::ability_helper) fn record(&self, method: &'static str) {
        self.calls
            .lock()
            .unwrap()
            .push((method, thread::current().id()));
    }
}

impl Store for TestStore {
    fn status(&mut self, tokens: &[Token], _: Instant) -> Result<Vec<TokenStatus>, ErrorCode> {
        self.record("status");
        Ok(tokens
            .iter()
            .map(|&token| TokenStatus {
                token,
                status: PermissionStatus::Granted,
            })
            .collect())
    }

    fn setup(&mut self, token: Token, _: Instant) -> Result<Setup, ErrorCode> {
        self.record("setup");
        assert_eq!(token, Token::Contacts);
        Ok(if self.prompting {
            Setup::Prompting
        } else {
            Setup::Decided(PermissionStatus::Denied)
        })
    }

    fn choices(
        &mut self,
        _: Token,
        _: &[String],
        _: Instant,
    ) -> Result<Vec<ScopeChoice>, ErrorCode> {
        self.record("choices");
        Ok(self.choices.to_vec())
    }

    fn call(
        &mut self,
        token: Token,
        op: &str,
        _: &Value,
        scope: &Value,
        _: Instant,
    ) -> Result<Value, ErrorCode> {
        self.record("call");
        assert_eq!(token, Token::Contacts);
        assert_eq!(op, "contacts.list");
        assert_eq!(scope, &json!({"group":["sample"]}));
        if let Some(block) = self.block_call.take() {
            block.wait();
        }
        Ok(std::mem::take(&mut self.call_result))
    }

    fn proceed(&mut self, token: Token) -> Result<PermissionStatus, ErrorCode> {
        self.record("proceed");
        assert_eq!(token, Token::Contacts);
        if let Some(block) = self.block_proceed.take() {
            block.wait();
        }
        Ok(PermissionStatus::Granted)
    }
}

pub(crate) fn assert_calls(calls: &Calls, expected: &[&str]) {
    let calls = calls.lock().unwrap();
    assert_eq!(
        calls.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
        expected
    );
    if let Some((_, worker)) = calls.first() {
        assert_ne!(*worker, thread::current().id());
        assert!(calls.iter().all(|(_, id)| id == worker));
    }
}

pub(crate) fn choice_store(choices: Arc<[ScopeChoice]>, calls: Calls) -> impl Store {
    let store = TestStore {
        choices,
        calls,
        ..Default::default()
    };
    store.record("factory");
    store
}
