use std::{
    sync::{atomic::Ordering, Mutex as StdMutex},
    time::Duration,
};

use cerebellum_ability::{
    helper_server::pim_changes::expected_result,
    notes::{revision, Format, Run, TextRange},
    Token,
};
use serde_json::json;
use tokio::time::Instant;

use super::{
    for_tests::{arrange, arrange_with_reads, field, Write},
    job::decode,
    *,
};
use crate::ability::call::for_tests::WaitingCall;

fn request(op: &str, with_field: bool) -> ChangeRequest {
    let revision = revision::for_note(
        "n",
        "picked",
        Some(1),
        "Milk",
        with_field.then(|| field("Milk")).as_ref(),
    );
    ChangeRequest {
        token: Token::Notes,
        op: op.into(),
        input: match op {
            "notes.create" => json!({"folder":"picked","fields":{"title":"New","body":"Body"}}),
            "notes.delete" => json!({"folder":"picked","id":"n","revision":revision}),
            "notes.edit" => {
                json!({"folder":"picked","id":"n","revision":revision,"old_text":"Milk","new_text":"Tea"})
            }
            _ => json!({"folder":"picked","id":"n","revision":revision,"text":"Tea"}),
        },
        scope: ["picked".into()].into(),
    }
}

fn gate() -> Arc<dyn AbilityCall> {
    Arc::new(WaitingCall::new())
}

fn deadline() -> ChangeDeadline {
    ChangeDeadline::new(Instant::now() + Duration::from_secs(60))
}

async fn ready(
    source: &Arc<NotesTurns>,
    request: &ChangeRequest,
) -> (NotesSession, ExpectedResult) {
    let gate = gate();
    let call = deadline();
    let InspectReply::Inspected { inspection } = source
        .inspect(request.clone(), call, gate.clone())
        .await
        .unwrap()
    else {
        panic!("initial inspection refused");
    };
    let expected = expected_result(&decode(request).unwrap(), &inspection).unwrap();
    let mut session = source
        .take(call, gate.as_ref())
        .await
        .unwrap()
        .open_session();
    assert!(matches!(
        session.inspect(request.clone(), gate).await,
        Ok(InspectReply::Inspected { .. })
    ));
    (session, expected)
}

#[derive(Clone, Default)]
struct Ends(Arc<StdMutex<Vec<HandoffEnd>>>);

impl Handoff for Ends {
    fn ended(self, end: HandoffEnd) {
        self.0.lock().unwrap().push(end);
    }
}

#[tokio::test]
async fn notes_person_using_the_field_after_commit_refuses_and_settles_once() {
    let (source, fake) = arrange(Write::Exact);
    let using = fake.lock().unwrap().using.clone();
    let (session, expected) = ready(&source, &request("notes.append", true)).await;
    let ends = Ends::default();
    let result = session
        .apply(expected, async {
            using.store(true, Ordering::Release);
            Ok::<_, ()>(ends.clone())
        })
        .await;
    assert_eq!(result, Err(NotSent::Stopped(refused("notes_in_use"))));
    assert_eq!(fake.lock().unwrap().writes, 0);
    assert_eq!(&*ends.0.lock().unwrap(), &[HandoffEnd::Refused]);
}

#[tokio::test]
async fn notes_handoff_is_refused_when_native_preflight_never_issues_the_write() {
    for (op, refusal) in [
        ("notes.create", ChangeStop::Expired),
        ("notes.delete", ChangeStop::Expired),
        ("notes.append", refused("note_not_shown")),
    ] {
        let (source, fake) = arrange(Write::NotIssued);
        let (session, expected) = ready(&source, &request(op, true)).await;
        let ends = Ends::default();
        assert_eq!(
            session
                .apply(expected, async { Ok::<_, ()>(ends.clone()) })
                .await,
            Err(NotSent::Stopped(refusal))
        );
        assert_eq!(fake.lock().unwrap().writes, 0);
        assert_eq!(&*ends.0.lock().unwrap(), &[HandoffEnd::Refused]);
    }
}

#[tokio::test]
async fn notes_unanswered_create_delete_and_append_end_uncertain_and_pause() {
    for op in ["notes.create", "notes.delete", "notes.append"] {
        let (source, fake) = arrange(Write::Unanswered);
        let request = request(op, true);
        let (session, expected) = ready(&source, &request).await;
        let ends = Ends::default();
        assert_eq!(
            session
                .apply(expected, async { Ok::<_, ()>(ends.clone()) })
                .await,
            Ok(ApplyOutcome::Uncertain)
        );
        assert_eq!(&*ends.0.lock().unwrap(), &[HandoffEnd::Uncertain]);
        assert!(matches!(
            source.inspect(request, deadline(), gate()).await,
            Err(ChangeStop::SourceRefused("notes_unresponsive"))
        ));
        assert_eq!(fake.lock().unwrap().writes, 1);
    }
}

#[tokio::test]
async fn notes_revision_of_a_change_holds_the_time_that_notes_saved_last() {
    let (source, fake) = arrange(Write::LateTime);
    let (session, expected) = ready(&source, &request("notes.append", true)).await;
    let done = session
        .apply(expected, async { Ok::<_, ()>(Ends::default()) })
        .await;
    let fake = fake.lock().unwrap();
    assert_eq!(fake.late, 0);
    let saved = revision::for_note(
        "n",
        "picked",
        Some(fake.now),
        &fake.field.text,
        Some(&fake.field),
    );
    assert!(
        matches!(&done, Ok(ApplyOutcome::Done { revision: Some(revision), .. }) if *revision == saved)
    );
}

#[tokio::test]
async fn notes_missing_text_wrong_run_and_wrong_note_never_prove_a_write() {
    for script in [Write::MissingCharacter, Write::OtherRun, Write::OtherNote] {
        let (source, fake) = arrange(script);
        let (session, expected) = ready(&source, &request("notes.append", true)).await;
        let ends = Ends::default();
        assert_eq!(
            session
                .apply(expected, async { Ok::<_, ()>(ends.clone()) })
                .await,
            Ok(ApplyOutcome::Uncertain)
        );
        assert_eq!(&*ends.0.lock().unwrap(), &[HandoffEnd::Uncertain]);
        assert_eq!(fake.lock().unwrap().writes, 1);
    }
}

#[tokio::test]
async fn notes_first_inspect_never_writes_and_plain_revision_allows_only_delete() {
    let (source, fake) = arrange(Write::Exact);
    for op in ["notes.append", "notes.edit"] {
        let out = source.inspect(request(op, false), deadline(), gate()).await;
        assert!(matches!(
            out,
            Err(ChangeStop::SourceRefused("ticks_not_read"))
        ));
    }
    let out = source
        .inspect(request("notes.delete", false), deadline(), gate())
        .await;
    assert!(matches!(out, Ok(InspectReply::Inspected { .. })));
    assert_eq!(fake.lock().unwrap().writes, 0);
}

#[tokio::test]
async fn notes_edit_without_the_control_permission_names_it() {
    let (source, fake) = arrange(Write::Exact);
    fake.lock().unwrap().may_read_fields = false;
    for op in ["notes.append", "notes.edit"] {
        let out = source.inspect(request(op, false), deadline(), gate()).await;
        assert!(matches!(
            out,
            Err(ChangeStop::SourceRefused(
                "accessibility_permission_unavailable"
            ))
        ));
    }
    assert_eq!(fake.lock().unwrap().writes, 0);
}

#[tokio::test]
async fn notes_plan_and_field_refusals_do_not_issue_a_write() {
    use cerebellum_ability::notes::{ListItem, ListKind};

    let mut list = field("Milk");
    list.runs[0].format.list = Some(ListItem {
        kind: ListKind::Checklist,
        level: Some(0),
        checked: Some(true),
    });
    let mut mixed = field("Milk");
    mixed.runs[0].range.len = 2;
    mixed.runs.push(Run {
        range: TextRange { start: 2, len: 2 },
        format: Format {
            style_name: Some("Bold".into()),
            ..Format::default()
        },
    });
    for (field, old, code) in [
        (field("Milk"), "not here", "text_not_found"),
        (field("Milk Milk"), "Milk", "text_not_unique"),
        (list, "[x] Milk", "text_has_marks"),
        (mixed, "Milk", "mixed_formatting"),
        (field("A\u{fffc}B"), "A\u{fffc}", "over_attachment"),
        (field("Milk"), "Milk", "note_not_shown"),
        (field("Milk"), "Milk", "notes_in_use"),
        (field("Milk"), "absent", "notes_unresponsive"),
    ] {
        let (source, fake) = arrange(Write::Exact);
        let mut request = request("notes.edit", true);
        request.input["old_text"] = json!(old);
        request.input["revision"] = json!(revision::for_note(
            "n",
            "picked",
            Some(1),
            &field.text,
            Some(&field)
        ));
        {
            let mut desk = fake.lock().unwrap();
            desk.field = field;
            desk.has_field = code != "note_not_shown";
            desk.using.store(code == "notes_in_use", Ordering::Release);
            desk.unresponsive = code == "notes_unresponsive";
        }
        let outcome = source.inspect(request, deadline(), gate()).await;
        assert!(
            matches!(outcome, Err(ChangeStop::SourceRefused(found)) if found == code),
            "{code}"
        );
        assert_eq!(fake.lock().unwrap().writes, 0);
    }
}

#[tokio::test]
async fn notes_queued_read_cannot_enter_the_worker_between_inspect_and_write() {
    let (source, _, reads) = arrange_with_reads(Write::Exact);
    let (session, expected) = ready(&source, &request("notes.append", true)).await;
    let (seen, mut read) = oneshot::channel();
    reads
        .submit(move |fake, _| {
            let _ = seen.send(fake.lock().unwrap().writes);
        })
        .unwrap();
    assert!(matches!(
        read.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    let ends = Ends::default();
    let outcome = session
        .apply(expected, async { Ok::<_, ()>(ends.clone()) })
        .await;
    assert!(matches!(outcome, Ok(ApplyOutcome::Done { .. })));
    assert_eq!(read.await.unwrap(), 1);
    assert_eq!(&*ends.0.lock().unwrap(), &[HandoffEnd::Done]);
}

#[tokio::test]
async fn notes_drop_before_handoff_does_not_write_and_drop_after_handoff_still_proves() {
    let (source, _, reads) = arrange_with_reads(Write::Exact);
    let request = request("notes.edit", true);
    let (session, _) = ready(&source, &request).await;
    drop(session);
    let (seen, read) = oneshot::channel();
    reads
        .submit(move |fake, _| {
            let _ = seen.send(fake.lock().unwrap().writes);
        })
        .unwrap();
    assert_eq!(read.await.unwrap(), 0);

    let (session, expected) = ready(&source, &request).await;
    let ends = Ends::default();
    let handoff = ends.clone();
    let (committed, delivered) = oneshot::channel();
    let task = tokio::spawn(session.apply(expected, async {
        let _ = committed.send(());
        Ok::<_, ()>(handoff)
    }));
    delivered.await.unwrap();
    task.abort();
    let (seen, read) = oneshot::channel();
    reads
        .submit(move |fake, _| {
            let _ = seen.send(fake.lock().unwrap().writes);
        })
        .unwrap();
    assert_eq!(read.await.unwrap(), 1);
    assert_eq!(&*ends.0.lock().unwrap(), &[HandoffEnd::Done]);
}
