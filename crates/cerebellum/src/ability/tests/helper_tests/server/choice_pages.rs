use std::path::Path;

use cerebellum_ability::{
    helper_server::{Server, SystemClock, Transport},
    items::GroupKind,
    page::{ScopeChoice, CHOICE_LABEL_BYTES, MAX_PAGE_BYTES},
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

/// An account as the helper sends it: cut to the serialized label bound.
fn cut(mut account: String) -> String {
    cerebellum_ability::caps::cut_string(&mut account, CHOICE_LABEL_BYTES);
    account
}

fn choice(id: impl Into<String>, label: impl Into<String>, account: Option<String>) -> ScopeChoice {
    ScopeChoice {
        id: id.into(),
        label: label.into(),
        kind: None,
        account,
        detail: None,
    }
}

async fn offer(choices: Vec<ScopeChoice>) -> (Result<Vec<ScopeChoice>, PickError>, Calls) {
    let mut planes = fixture(Arc::new(FakeStatus::default()), Platform::MacOs);
    let abilities = &mut Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .abilities;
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
            &planes.activity,
            &facts("prefrontal"),
            Arc::new(TerminalArbiter::new(request(json!({"method":"fixture"})))),
            Token::Calendar,
            PickRequest::Grant,
            Vec::new(),
        )
        .await;
    (result, calls)
}

#[tokio::test]
async fn a_choice_detail_crosses_the_helper_boundary_cut_to_the_label_bound() {
    let long = format!("{}é", "x".repeat(CHOICE_LABEL_BYTES - 1));
    let mut with_detail = choice("a", "Work", None);
    with_detail.detail = Some("work@example.test".into());
    let mut long_detail = choice("b", "Home", None);
    long_detail.detail = Some(long);
    let (result, _) = offer(vec![with_detail, long_detail, choice("c", "Plain", None)]).await;
    let details: Vec<_> = result
        .unwrap()
        .into_iter()
        .map(|choice| (choice.id, choice.detail))
        .collect();
    assert_eq!(
        details,
        [
            ("a".to_owned(), Some("work@example.test".to_owned())),
            ("b".to_owned(), Some("x".repeat(CHOICE_LABEL_BYTES - 1))),
            ("c".to_owned(), None),
        ]
    );
}

#[tokio::test]
async fn byte_cut_choice_pages_keep_capped_accounts_and_qualify_labels_on_the_card() {
    // Each filler fits every per-choice bound, but the JSON escapes of its
    // id and account push the array past the byte bound before the
    // 200-choice limit, so the second Work choice is on page two. The
    // account's six-byte escapes fit the serialized label bound uncut.
    let filler_account = "\0".repeat(CHOICE_LABEL_BYTES / 6);
    let fillers = (0..190).map(|n| {
        choice(
            format!("c{n:04}{}", "\0".repeat(2043)),
            "Other",
            Some(filler_account.clone()),
        )
    });
    let cut_label = "x".repeat(1023);
    let mut choices = vec![
        choice("d", "Work", Some("Personal".into())),
        // The helper cuts an account to the label bound before the host sees it.
        choice("b", format!("{cut_label}é"), Some("\0".repeat(1500))),
        choice("a", "Work", Some("Company".into())),
        choice("", "invalid", None),
        choice("é".repeat(1025), "invalid", None),
    ];
    choices.extend(fillers);
    let (result, calls) = offer(choices).await;
    let choices = result.unwrap();
    assert_calls(&calls, &["factory", "status", "choices", "choices"]);
    assert_eq!(choices.len(), 193);
    let last = choices.len() - 1;
    assert_eq!(
        [
            choices[0].id.as_str(),
            choices[1].id.as_str(),
            choices[last].id.as_str()
        ],
        ["a", "b", "d"]
    );
    assert!(choices[2..last]
        .iter()
        .all(|choice| choice.id.starts_with('c')));
    assert_eq!(choices[1].label, cut_label);
    assert_eq!(
        choices[1].account.as_deref(),
        Some(cut("\0".repeat(1500)).as_str())
    );
    assert_eq!(choices[2].account.as_deref(), Some(filler_account.as_str()));
    assert_eq!(choices[0].label, "Work");
    assert_eq!(choices[last].label, "Work");
    assert_eq!(choices[0].account.as_deref(), Some("Company"));
    assert_eq!(choices[last].account.as_deref(), Some("Personal"));
    let options = store_options(Token::Calendar, &choices);
    assert_eq!(options[0], "Work · Company");
    assert_eq!(options[last], "Work · Personal");
}

#[tokio::test]
async fn an_account_longer_than_a_label_is_cut_so_the_choice_still_fits_a_page() {
    // An account only qualifies a label on the card, so the helper cuts it to
    // the label bound; one choice can no longer outgrow a whole page this way.
    let account = "\0".repeat(MAX_PAGE_BYTES / 6 + 1);
    let cut_account = cut(account.clone());
    let (replies, calls) = choice_replies(
        &[Request::Choices {
            token: Token::Calendar,
            key: "calendar".into(),
            limit: Some(1),
            cursor: None,
            saved: Vec::new(),
        }],
        Arc::from([choice("a", "Work", Some(account))]),
    )
    .await;
    assert_eq!(
        replies,
        [json!({"type":"result", "value": {"choices": [
            {"id":"a", "label":"Work", "account": cut_account}
        ]}})]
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
        saved: Vec::new(),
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
