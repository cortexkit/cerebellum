use super::*;
use crate::private_content::format_tests::Scratch;
use crate::private_content_marks_tests::{head_stamp, program_stamp, query_scopes};
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};

const AGENT: &str = "agent-lin";

/// One start of the module: the marks file and the journal are what the
/// previous start left.
fn start(home: &Scratch, before: Option<&Planes>) -> Planes {
    if let Some(before) = before {
        before.private_content.shut_down_cleanly();
    }
    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    let marks = PrivateContent::open(home.marks());
    marks.set_write_deadline(crate::test_support::HANG_GUARD);
    marks.expect_earlier_reads();
    planes.private_content = Arc::new(marks);
    if let Some(before) = before {
        planes.browser = Arc::clone(&before.browser);
    }
    planes
}

/// A journal line as the builds before the rule wrote it.
fn old_line(principal: &str, key: &str, agent: &str, outcome: &str) -> JournalEntry {
    let mut entry = marked_line();
    entry.identity.principal = principal.into();
    entry.identity.conversation_key = key.into();
    entry.identity.agent_project_id = agent.into();
    entry.detail = Some(json!({"event": STORE_READ, "token": "messages",
        "operation": "messages.list", "bound_count": 1, "outcome": outcome, "item_count": 1}));
    entry
}

async fn add(planes: &Planes, entry: JournalEntry) {
    planes
        .browser
        .with_ability_journal(|store| store.unwrap().commit_policy_event(entry))
        .await
        .unwrap();
}

async fn marked_lines(planes: &Planes) -> usize {
    let export = planes.browser.journal_export_for_test().await;
    export.lines().filter(|line| line.contains(MARKED)).count()
}

fn private() -> Value {
    json!({"private_content": true, "sources": ["desktop_app"]})
}

fn public() -> Value {
    json!({"private_content": false, "sources": []})
}

#[tokio::test]
async fn a_read_from_before_the_rule_marks_exactly_the_session_its_line_names() {
    let home = Scratch::new();
    let planes = start(&home, None);
    add(
        &planes,
        old_line("reserved:broca", "prefrontal-head:chat-1:1", AGENT, "ok"),
    )
    .await;
    settle(&planes).await;
    let chat = head_stamp("chat-1", AGENT);
    assert_eq!(query_scopes(&planes, &chat, None).await, private());
    // A program under that chat can hold what the chat read.
    let program = program_stamp("program-1", AGENT, &chat);
    assert_eq!(
        query_scopes(&planes, &program, Some(&chat)).await,
        private()
    );
    for other in [head_stamp("chat-2", AGENT), {
        let mut next = head_stamp("chat-1", AGENT);
        next.scope_epoch = 2;
        next
    }] {
        assert_eq!(query_scopes(&planes, &other, None).await, public());
    }
}

#[tokio::test]
async fn an_automations_read_marks_its_own_session() {
    let mut stamp = ScopeStamp::new(
        subc_protocol::Principal::Reserved {
            module_id: "basal".into(),
        },
        "ref:with:colons",
        3,
        ScopeKind::Ephemeral,
    )
    .with_owner_authorized(true)
    .with_attributes(
        ScopeAttributes::new()
            .with_agent_id(Some(AGENT.into()))
            .with_delegates(true),
    );
    stamp.attributes.flow_id = Some("flow-1".into());
    let key = cerebellum_core::identity::flow_conversation_key(&stamp).unwrap();
    let home = Scratch::new();
    let planes = start(&home, None);
    add(&planes, old_line("reserved:basal", &key, AGENT, "ok")).await;
    settle(&planes).await;
    let document = load(&home.marks()).unwrap().unwrap();
    assert!(document.agents.is_empty() && document.sessions.heads.is_empty());
    let (session, marks) = document.sessions.runs.first_key_value().unwrap();
    assert!(session.matches(&stamp), "{session:?}");
    assert_eq!(marks.marks[&Source::DesktopApp].agent(), Some(AGENT));
}

/// Prefrontal chooses the label of the calls it relays itself, so even one
/// that looks like a runner's key proves only the agent.
#[tokio::test]
async fn a_read_that_names_only_the_agent_marks_all_its_sessions() {
    for label in ["any label", "prefrontal-head:chat-1:1"] {
        let home = Scratch::new();
        let planes = start(&home, None);
        add(&planes, old_line("reserved:prefrontal", label, AGENT, "ok")).await;
        settle(&planes).await;
        let chat = head_stamp("never-mentioned", AGENT);
        assert_eq!(query_scopes(&planes, &chat, None).await, private());
        let other = head_stamp("never-mentioned", "agent-ada");
        assert_eq!(query_scopes(&planes, &other, None).await, public());
    }
}

#[tokio::test]
async fn lines_that_delivered_nothing_or_were_marked_when_read_add_no_mark() {
    let home = Scratch::new();
    let planes = start(&home, None);
    for outcome in ["stopped", "permission_missing", "ability_source_timeout"] {
        add(
            &planes,
            old_line("reserved:prefrontal", "label", AGENT, outcome),
        )
        .await;
    }
    let mut own = old_line("reserved:prefrontal", "label", AGENT, "ok");
    own.detail.as_mut().unwrap()["session_marked"] = json!(true);
    add(&planes, own).await;
    settle(&planes).await;
    let chat = head_stamp("chat-1", AGENT);
    assert_eq!(query_scopes(&planes, &chat, None).await, public());
    assert_eq!(marked_lines(&planes).await, 0);
    assert!(!home.marks().exists());
}

#[tokio::test]
async fn the_work_is_done_once_and_again_only_for_what_an_older_build_added() {
    let home = Scratch::new();
    let first = start(&home, None);
    add(
        &first,
        old_line("reserved:broca", "prefrontal-head:chat-1:1", AGENT, "ok"),
    )
    .await;
    settle(&first).await;
    assert_eq!(marked_lines(&first).await, 1);

    // The person deletes the marks. The next start must not bring them back.
    let second = start(&home, Some(&first));
    std::fs::remove_file(home.marks()).unwrap();
    let second = start(&home, Some(&second));
    settle(&second).await;
    let chat = head_stamp("chat-1", AGENT);
    assert_eq!(query_scopes(&second, &chat, None).await, public());
    assert_eq!(marked_lines(&second).await, 1);

    // An older build runs in between and reads for another chat.
    add(
        &second,
        old_line("reserved:broca", "prefrontal-head:chat-2:1", AGENT, "ok"),
    )
    .await;
    let third = start(&home, Some(&second));
    settle(&third).await;
    let later = head_stamp("chat-2", AGENT);
    assert_eq!(query_scopes(&third, &later, None).await, private());
    assert_eq!(query_scopes(&third, &chat, None).await, public());
    assert_eq!(marked_lines(&third).await, 2);
}

#[tokio::test]
async fn marks_that_did_not_reach_the_disk_are_tried_again_and_keep_queries_private() {
    let home = Scratch::new();
    let planes = start(&home, None);
    add(
        &planes,
        old_line("reserved:broca", "prefrontal-head:chat-1:1", AGENT, "ok"),
    )
    .await;
    let directory = home.marks().parent().unwrap().to_owned();
    directory_faults::fail(&directory, io::ErrorKind::Other);
    settle(&planes).await;
    assert_eq!(marked_lines(&planes).await, 0);
    let unrelated = head_stamp("unrelated", "agent-ada");
    let closed = query_scopes(&planes, &unrelated, None).await;
    assert_eq!(closed["private_content"], true, "{closed}");

    directory_faults::clear(&directory);
    // The query itself tries again and now succeeds.
    assert_eq!(query_scopes(&planes, &unrelated, None).await, public());
    let chat = head_stamp("chat-1", AGENT);
    assert_eq!(query_scopes(&planes, &chat, None).await, private());
    assert_eq!(marked_lines(&planes).await, 1);
}

#[tokio::test]
async fn an_unfinished_or_unreadable_journal_answers_private_for_everyone() {
    let home = Scratch::new();
    let planes = start(&home, None);
    let anyone = head_stamp("anyone", "agent-ada");
    let answer = |planes: &Planes| {
        planes
            .private_content
            .answer_exact_at(&anyone, u64::MAX / 2)
    };
    assert_eq!(answer(&planes)["private_content"], true);
    planes
        .browser
        .with_ability_journal(|store| {
            let store = store.unwrap();
            let handle = store.reserve_policy_event(&marked_line().identity)?;
            store.commit_reserved_policy(handle, format!("{{\"{STORE_READ}\n").into_bytes())
        })
        .await
        .unwrap();
    settle(&planes).await;
    assert_eq!(planes.private_content.health(), "unreadable");
    let reply = query_scopes(&planes, &anyone, None).await;
    assert_eq!(reply, recorder::closed_answer());
    assert_eq!(marked_lines(&planes).await, 0);
}
