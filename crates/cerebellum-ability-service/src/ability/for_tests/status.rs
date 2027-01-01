use super::super::*;
use crate::ability_source::{UnitKind, UnitStatus};
use cerebellum_ability::{address::Address, schema::token_schemas};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Condvar, Mutex,
};

#[derive(Default)]
pub struct FakeStatus {
    pub calls: AtomicUsize,
    pub seen: Mutex<Vec<Vec<Token>>>,
    pub fail_pim: bool,
    pub block_pim: Option<Arc<Block>>,
}

#[derive(Default)]
pub struct Block {
    pub started: tokio::sync::Notify,
    pub(crate) done: Mutex<bool>,
    pub(crate) wake: Condvar,
}
impl Block {
    pub fn release(&self) {
        *self.done.lock().unwrap() = true;
        self.wake.notify_all();
    }

    pub fn wait_for_release(&self) {
        drop(
            self.wake
                .wait_while(self.done.lock().unwrap(), |done| !*done)
                .unwrap(),
        );
    }

    pub fn released_within(&self, time: std::time::Duration) -> bool {
        let (done, _) = self
            .wake
            .wait_timeout_while(self.done.lock().unwrap(), time, |done| !*done)
            .unwrap();
        *done
    }
}
pub struct Release(pub Arc<Block>);
impl Drop for Release {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl StatusSource for FakeStatus {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(tokens.to_vec());
        if tokens.contains(&Token::Calendar) {
            if let Some(block) = &self.block_pim {
                block.started.notify_one();
                let mut done = block.done.lock().unwrap();
                while !*done {
                    done = block.wake.wait(done).unwrap();
                }
            }
            if self.fail_pim {
                return Err(());
            }
        }
        Ok(tokens
            .iter()
            .map(|&token| {
                (
                    token,
                    Availability {
                        unavailable_reason: None,
                    },
                )
            })
            .collect())
    }
}

impl AbilityPlane {
    pub async fn describe(&self, gate: Arc<dyn call::AbilityCall>) -> Value {
        let mut checks = tokio::task::JoinSet::new();
        let mut statuses = Vec::new();
        for unit in self.units.iter() {
            #[cfg(notes_reviewed)]
            if unit.kind() == UnitKind::Notes {
                // Notes has no helper. Describing Notes must not open the app
                // or test the person's Automation permission.
                if !unit.quarantined() {
                    statuses.push((
                        Token::Notes,
                        Availability {
                            unavailable_reason: None,
                        },
                    ));
                }
                continue;
            }
            let unit = unit.clone();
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
        while let Some(result) = checks.join_next().await {
            if let Ok(UnitStatus::Responsive(values)) = result {
                statuses.extend(values);
            }
        }
        let tokens: Vec<_> = token_schemas(self.platform)
            .into_iter()
            .map(|schema| {
                let reason = if self.os_unsupported(schema.token) {
                    Some("os_unsupported")
                } else {
                    statuses
                        .iter()
                        .find(|(token, _)| *token == schema.token)
                        .map_or(Some("source_unresponsive"), |(_, availability)| {
                            availability.unavailable_reason
                        })
                };
                let mut entry = serde_json::to_value(schema).unwrap();
                entry["available"] = json!(reason.is_none());
                if let Some(reason) = reason {
                    entry["unavailable_reason"] = json!(reason);
                }
                entry
            })
            .collect();
        json!({"tokens": tokens})
    }

    /// For settings tests: nothing can be listed from any store, for this reason.
    pub fn for_refused_access_tests(platform: Platform, reason: &'static str) -> Self {
        struct Refusing(&'static str);
        impl StatusSource for Refusing {
            fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
                let refused = |&token| (token, Availability::unavailable(self.0));
                Ok(tokens.iter().map(refused).collect())
            }
        }
        // A system that is too old is refused before anything is read.
        let system_is_new_enough = reason != "os_unsupported";
        Self::new(platform, Arc::new(Refusing(reason)), system_is_new_enough)
    }

    pub fn for_access_tests(
        platform: Platform,
        choices: Arc<Mutex<Vec<serving::ScopeChoice>>>,
        source_calls: Arc<AtomicUsize>,
    ) -> Self {
        struct Choices {
            records: Arc<Mutex<Vec<serving::ScopeChoice>>>,
            source_calls: Arc<AtomicUsize>,
        }
        impl StatusSource for Choices {
            fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
                self.source_calls.fetch_add(1, Ordering::SeqCst);
                FakeStatus::default().status(tokens)
            }

            fn choices(&self, _: Token) -> Result<Vec<serving::ScopeChoice>, Refusal> {
                self.source_calls.fetch_add(1, Ordering::SeqCst);
                Ok(self.records.lock().unwrap().clone())
            }

            // As the macOS helper does for an address on no contact card: one
            // option per address, in its canonical spelling.
            fn choices_with_saved(
                &self,
                token: Token,
                saved: &[String],
            ) -> Result<Vec<serving::ScopeChoice>, Refusal> {
                let mut choices = self.choices(token)?;
                for id in saved {
                    let Some(address) = id.strip_prefix("h:").map(Address::parse) else {
                        continue;
                    };
                    let id = format!("h:{}", address.canonical());
                    if choices.iter().any(|choice| choice.id == id) {
                        continue;
                    }
                    choices.push(serving::ScopeChoice {
                        id,
                        label: address.canonical().into(),
                        account: None,
                        kind: None,
                        detail: None,
                    });
                }
                Ok(choices)
            }

            fn read(
                &self,
                _: Token,
                _: &str,
                _: &ValidatedArgs,
                _: &BoundScope,
            ) -> Result<serving::SourceRead, Refusal> {
                self.source_calls.fetch_add(1, Ordering::SeqCst);
                Err(Refusal::SourceFailed)
            }
        }
        Self::new(
            platform,
            Arc::new(Choices {
                records: choices,
                source_calls,
            }),
            true,
        )
    }

    /// A plane whose stores are set up but can't be read.
    pub fn unreadable_for_access_tests(platform: Platform) -> Self {
        Self::new(platform, Arc::new(FakeStatus::default()), true)
    }
}
