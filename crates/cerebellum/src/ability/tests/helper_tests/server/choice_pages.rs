use std::path::Path;

use cerebellum_ability::{
    helper_server::{Server, SystemClock, Transport},
    items::GroupKind,
    page::{ScopeChoice, MAX_PAGE_BYTES},
};
use tokio::{
    io::{self as async_io, AsyncReadExt, AsyncWriteExt, DuplexStream},
    runtime::Handle,
    task::{self, JoinHandle},
    time,
};

use super::super::*;
use super::{assert_calls, frame, Calls, Instant, TestStore, Timeline};
use crate::ability_grants::card_text::store_options;

const COMMIT: &str = "choice-page-test";

struct ChoiceServer {
    choices: Arc<[ScopeChoice]>,
    calls: Calls,
}

impl Launcher for ChoiceServer {
    fn start<'a>(
        &'a self,
        _: UnitKind,
        _: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async move {
            let (client, helper) = async_io::duplex(64 * 1024);
            let transport = BlockingTransport(Handle::current(), helper);
            let store = TestStore {
                choices: self.choices.clone(),
                calls: self.calls.clone(),
                ..Default::default()
            };
            let server = task::spawn_blocking(move || {
                Server::new(
                    transport,
                    SystemClock,
                    COMMIT.into(),
                    move || {
                        store.record("factory");
                        store
                    },
                    || Some(()),
                    |_, ()| true,
                )
                .serve();
            });
            Ok(Box::new(ChoiceProcess(Some(client), server)) as Box<dyn Process>)
        })
    }
}

struct ChoiceProcess(Option<DuplexStream>, JoinHandle<()>);

impl Process for ChoiceProcess {
    fn channel(&mut self) -> &mut dyn Channel {
        self.0.as_mut().unwrap()
    }

    fn has_exited(&mut self) -> io::Result<bool> {
        Ok(self.1.is_finished())
    }

    fn kill(&mut self) -> io::Result<()> {
        self.close_channel();
        Ok(())
    }

    fn close_channel(&mut self) {
        self.0 = None;
    }

    fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
        Box::pin(async { (&mut self.1).await.map_err(io::Error::other) })
    }
}

struct BlockingTransport(Handle, DuplexStream);

impl Transport for BlockingTransport {
    fn read(&mut self, bytes: &mut [u8], deadline: Instant) -> io::Result<usize> {
        self.0.block_on(async {
            time::timeout_at(deadline.into(), self.1.read(bytes))
                .await
                .map_err(|_| io::ErrorKind::TimedOut)?
        })
    }

    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.0.block_on(self.1.write_all(bytes))
    }
}

fn choice(id: impl Into<String>, label: impl Into<String>, account: Option<String>) -> ScopeChoice {
    ScopeChoice {
        id: id.into(),
        label: label.into(),
        kind: None,
        account,
    }
}

async fn offer(choices: Vec<ScopeChoice>) -> (Result<Vec<ScopeChoice>, PickError>, Calls) {
    let mut planes = fixture(Arc::new(FakeStatus::default()), Platform::MacOs);
    let abilities = &mut Arc::get_mut(&mut planes.management).unwrap().abilities;
    let calls = Calls::default();
    abilities.helpers = Some(Helpers::new(
        COMMIT.into(),
        Arc::new(ChoiceServer {
            choices: choices.into(),
            calls: calls.clone(),
        }),
    ));
    let result = abilities
        .offer_choices(
            &planes.browser,
            &facts("prefrontal"),
            Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"})))),
            Token::Calendar,
            PickRequest::Grant,
        )
        .await;
    (result, calls)
}

#[tokio::test]
async fn byte_cut_choice_pages_keep_raw_accounts_and_qualify_labels_on_the_card() {
    // Both accounts fit as raw text, but their JSON escapes push the array
    // past the byte bound before it reaches the second Work choice.
    let large_account = "\0".repeat(180_000);
    let cut_label = "x".repeat(1023);
    let (result, calls) = offer(vec![
        choice("d", "Work", Some("Personal".into())),
        choice("c", "Other", Some(large_account.clone())),
        choice("b", format!("{cut_label}é"), Some(large_account.clone())),
        choice("a", "Work", Some("Company".into())),
        choice("", "invalid", None),
        choice("é".repeat(1025), "invalid", None),
    ])
    .await;
    let choices = result.unwrap();
    assert_calls(&calls, &["factory", "status", "choices", "choices"]);
    assert_eq!(
        choices
            .iter()
            .map(|choice| choice.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c", "d"]
    );
    assert_eq!(choices[1].label, cut_label);
    assert_eq!(choices[1].account.as_deref(), Some(large_account.as_str()));
    assert_eq!(choices[2].account.as_deref(), Some(large_account.as_str()));
    assert_eq!(choices[0].label, "Work");
    assert_eq!(choices[3].label, "Work");
    assert_eq!(choices[0].account.as_deref(), Some("Company"));
    assert_eq!(choices[3].account.as_deref(), Some("Personal"));
    let options = store_options(&choices);
    assert_eq!(options[0], "Work · Company");
    assert_eq!(options[3], "Work · Personal");
}

#[tokio::test]
async fn choice_too_large_for_an_empty_page_refuses() {
    let account = "\0".repeat(MAX_PAGE_BYTES / 6 + 1);
    let (replies, calls) = choice_replies(
        &[Request::Choices {
            token: Token::Calendar,
            key: "calendar".into(),
            limit: Some(1),
            cursor: None,
        }],
        Arc::from([choice("a", "Work", Some(account))]),
    )
    .await;
    assert_eq!(
        replies,
        [json!({"type":"error", "code":"ability_source_failed"})]
    );
    assert_calls(&calls, &["factory", "choices"]);
}

#[tokio::test]
async fn choices_beyond_the_host_page_bound_refuse_without_a_partial_offer() {
    let (result, calls) = offer(
        (0..12_801)
            .rev()
            .map(|n| choice(format!("{n:05}"), "Calendar", None))
            .collect(),
    )
    .await;
    assert_eq!(
        result.unwrap_err(),
        PickError::StoreUnavailable {
            token: Token::Calendar.as_str().into(),
            reason: "ability_source_failed",
        }
    );
    let mut expected = vec!["factory", "status"];
    expected.extend(["choices"; 64]);
    assert_calls(&calls, &expected);
}

fn contacts_choices(key: &str, limit: Option<usize>, cursor: Option<String>) -> Request {
    Request::Choices {
        token: Token::Contacts,
        key: key.into(),
        limit,
        cursor,
    }
}

async fn choice_replies(requests: &[Request], choices: Arc<[ScopeChoice]>) -> (Vec<Value>, Calls) {
    let mut reads = Vec::new();
    for request in requests {
        reads.push((Duration::ZERO, frame(request).await));
    }
    let timeline = Timeline::new(reads, vec![]);
    let calls = timeline.serve(TestStore {
        choices,
        ..Default::default()
    });
    let replies = timeline
        .replies()
        .await
        .into_iter()
        .skip(1)
        .map(|(_, reply)| reply)
        .collect();
    (replies, calls)
}

#[tokio::test]
async fn choices_default_to_one_hundred_and_continue_with_a_changed_limit() {
    let choices: Arc<[ScopeChoice]> = (0..101)
        .rev()
        .map(|n| ScopeChoice {
            kind: Some(GroupKind::Group),
            ..choice(format!("g:{n:03}"), "Group", (n == 0).then(String::new))
        })
        .collect();
    let (replies, _) =
        choice_replies(&[contacts_choices("group", None, None)], choices.clone()).await;
    let first = &replies[0]["value"];
    let page = first["choices"].as_array().unwrap();
    assert_eq!(page.len(), 100);
    assert_eq!(
        page[0],
        json!({"id":"g:000", "label":"Group", "kind":"group", "account":""})
    );
    assert_eq!(
        page[99],
        json!({"id":"g:099", "label":"Group", "kind":"group"})
    );
    let next = first["next_cursor"].as_str().unwrap().to_owned();
    let (replies, _) =
        choice_replies(&[contacts_choices("group", Some(1), Some(next))], choices).await;
    assert_eq!(
        replies,
        [json!({"type":"result", "value": {"choices": [
            {"id":"g:100", "label":"Group", "kind":"group"}
        ]}})]
    );
}

#[tokio::test]
async fn invalid_choice_request_refuses_before_reading_the_store() {
    let (replies, calls) = choice_replies(
        &[
            contacts_choices("group", Some(0), None),
            contacts_choices("group", Some(201), None),
            contacts_choices("calendar", None, None),
            contacts_choices("group", None, Some("not-a-cursor".into())),
        ],
        Arc::from([]),
    )
    .await;
    assert_eq!(
        replies,
        vec![json!({"type":"error", "code":"ability_source_failed"}); 4]
    );
    assert_calls(&calls, &["factory"]);
}
