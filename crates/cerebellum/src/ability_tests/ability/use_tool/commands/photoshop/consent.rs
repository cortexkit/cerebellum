use super::*;
use cerebellum_permissions::computer_grants::CONSENT_PARK_LIMIT;
use tokio::time::{advance, pause};

const ROUTE_TIME: Duration = Duration::from_secs(240);
const LIST: [Sent; 3] = [Numbers, Current, Name(1)];

fn question(desk: &Desk) -> (blocking::Receiver<()>, blocking::Sender<Automation>) {
    let (asking, asked) = blocking::channel();
    let (answer, answered) = blocking::channel();
    desk.app.says([Automation::Undecided]);
    desk.app.on_question(move || {
        asking.send(()).unwrap();
        answered.recv().unwrap_or(Automation::Refused)
    });
    (asked, answer)
}

/// Keep Tokio from auto-advancing past the test's timers while waiting for an
/// ordinary thread to run. The test advances the clock explicitly instead.
fn pause_for_question() -> blocking::Sender<()> {
    pause();
    let (release, hold) = blocking::channel();
    tokio::task::spawn_blocking(move || {
        let _ = hold.recv_timeout(HANG_GUARD);
    });
    release
}

#[tokio::test]
async fn a_slow_allow_starts_the_full_command_budget_at_the_answer() {
    for (action, command_time) in [("documents", 10), ("export", 60)] {
        for answer_after in [25, 90] {
            let desk = desk(&[(1, "cover.psd")]);
            let work = Duration::from_secs(command_time);
            desk.give(work);
            let (asked, answer) = question(&desk);
            let (mut outgoing, route) = desk.start_until(action, Instant::now() + ROUTE_TIME);
            reached(asked).await;
            let before = Instant::now();
            let clock = pause_for_question();
            advance(Duration::from_secs(answer_after)).await;
            assert!(desk.app.sent().is_empty(), "{action}");
            assert!(outgoing.try_recv().is_err(), "{action}");
            assert_eq!(desk.turn.available_permits(), 1);

            let allowed = Clock::now();
            answer.send(Automation::Allowed).unwrap();
            let (_, reply) = receive(&mut outgoing).await;
            assert!(reply.get("result").is_some(), "{action}: {reply}");
            assert!(before.elapsed() >= Duration::from_secs(answer_after));
            assert_eq!(desk.app.questions.load(Ordering::SeqCst), 1);
            assert_eq!(desk.app.state_reads(), 1);
            let first = desk.app.sent.lock().unwrap()[0];
            assert_eq!(first.0, Numbers);
            assert!(first.1.deadline >= allowed + work, "{action}");
            assert!(first.1.deadline <= Clock::now() + work, "{action}");
            route.await.unwrap();
            drop(clock);
            tokio::time::resume();
        }
    }
}

#[tokio::test]
async fn a_second_call_joins_the_question_without_reading_or_sending() {
    let desk = desk(&[(1, "cover.psd")]);
    let (asked, answer) = question(&desk);
    let end = Instant::now() + ROUTE_TIME;
    let (mut first, first_route) = desk.start_until("documents", end);
    reached(asked).await;
    let (mut second, second_route) = desk.start_until_at(8, "export", end);
    until(async || desk.permission_waiters() == 1).await;
    let _clock = pause_for_question();
    advance(Duration::from_secs(25)).await;
    assert_eq!(desk.app.state_reads(), 1);
    assert_eq!(desk.app.questions.load(Ordering::SeqCst), 1);
    assert_eq!(desk.turn.available_permits(), 1);
    assert!(desk.app.sent().is_empty());
    assert!(first.try_recv().is_err());
    assert!(second.try_recv().is_err());

    answer.send(Automation::Allowed).unwrap();
    let (_, listed) = receive(&mut first).await;
    assert_eq!(listed["result"]["documents"][0]["id"], 1);
    let (_, saved) = receive(&mut second).await;
    assert_eq!(saved["result"], desk.saved("cover.png"));
    assert_eq!(desk.app.questions.load(Ordering::SeqCst), 1);
    assert_eq!(desk.app.state_reads(), 2);
    first_route.await.unwrap();
    second_route.await.unwrap();
}

#[tokio::test]
async fn dont_allow_returns_the_existing_permission_refusal_without_an_event() {
    for action in OPERATIONS {
        let desk = desk(&[(1, "cover.psd")]);
        let (asked, answer) = question(&desk);
        let (mut outgoing, route) = desk.start_until(action, Instant::now() + ROUTE_TIME);
        reached(asked).await;
        answer.send(Automation::Refused).unwrap();
        assert_eq!(
            receive(&mut outgoing).await.1,
            refused(action, "automation_permission_required"),
        );
        assert!(desk.app.sent().is_empty());
        assert!(desk.private_folders().is_empty());
        route.await.unwrap();
    }
}

#[tokio::test]
async fn no_answer_leaves_the_question_open_but_cannot_export_after_allow() {
    let desk = desk(&[(1, "cover.psd")]);
    desk.give(Duration::from_secs(60));
    let (asked, answer) = question(&desk);
    let end = Instant::now() + ROUTE_TIME;
    let (mut outgoing, route) = desk.start_until("export", end);
    reached(asked).await;
    let clock = pause_for_question();
    let last_second = Duration::from_secs(1);
    advance(CONSENT_PARK_LIMIT - last_second).await;
    assert!(outgoing.try_recv().is_err());
    advance(last_second).await;
    assert_eq!(
        receive(&mut outgoing).await.1,
        refused("export", "automation_permission_required"),
    );
    route.await.unwrap();
    assert!(desk.app.sent().is_empty());
    assert!(desk.private_folders().is_empty());

    // A later call can still join the same question. After Allow it can read,
    // but no event or file may come from the export that already got an answer.
    drop(clock);
    tokio::time::resume();
    let (mut later, later_route) = desk.start_until_at(8, "documents", end);
    until(async || desk.permission_waiters() == 1).await;
    assert_eq!(desk.app.state_reads(), 1);
    answer.send(Automation::Allowed).unwrap();
    assert!(receive(&mut later).await.1.get("result").is_some());
    later_route.await.unwrap();
    assert_eq!(desk.app.sent(), LIST);
    assert!(desk.pictures().is_empty());
}

#[tokio::test]
async fn a_stop_or_withdrawal_ends_the_wait_while_the_question_stays_open() {
    for (cause, outcome) in [("stop", "cancelled"), ("permission", "withdrawn")] {
        let desk = desk(&[(1, "cover.psd")]);
        let (asked, answer) = question(&desk);
        let (mut outgoing, route) = desk.start_until("export", Instant::now() + ROUTE_TIME);
        reached(asked).await;
        desk.end(cause).await;
        assert_eq!(receive(&mut outgoing).await.1["outcome"], outcome);
        route.await.unwrap();
        assert!(desk.app.sent().is_empty());
        assert!(desk.private_folders().is_empty());
        assert_eq!(desk.turn.available_permits(), 1);

        // The permission query outlives the stopped call, but the export doesn't.
        if cause == "permission" {
            desk.turn_on();
        }
        answer.send(Automation::Allowed).unwrap();
        assert_eq!(desk.documents().await["documents"][0]["id"], 1);
        assert_eq!(desk.app.sent(), LIST);
        assert!(desk.pictures().is_empty());
    }
}

#[tokio::test]
async fn the_route_deadline_also_ends_a_pending_question_for_the_caller() {
    let desk = desk(&[(1, "cover.psd")]);
    let (asked, answer) = question(&desk);
    let end = Instant::now() + Duration::from_secs(20);
    let (mut outgoing, route) = desk.start_until("export", end);
    reached(asked).await;
    let _clock = pause_for_question();
    advance(end.saturating_duration_since(Instant::now()) + Duration::from_secs(1)).await;
    let (_, reply) = receive(&mut outgoing).await;
    // Both the command and its route stop waiting at the call's deadline.
    assert!(
        matches!(
            reply["outcome"].as_str(),
            Some("action_deadline_exceeded" | "automation_permission_required")
        ),
        "{reply}"
    );
    route.await.unwrap();
    answer.send(Automation::Allowed).unwrap();
    assert_eq!(desk.documents().await["documents"][0]["id"], 1);
    assert_eq!(desk.app.sent(), LIST);
    assert!(desk.pictures().is_empty());
}
