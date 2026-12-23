//! Text that moves the focus itself. Each character goes to the element that has
//! the focus when the application takes it, so a Tab in the text can carry the
//! rest of it into a password field.

use super::*;
use cerebellum_computer::platform::open_menu::OpenMenus;
use cerebellum_computer::platform::process_event::{
    post_action_sequence, PerProcessEventTransport, PostCallFailure, PostCallMade,
    ProcessEventTarget, ProcessGenerationReading, SyntheticStep, TextPacing,
    WindowServerVisibility,
};
use cerebellum_computer::platform::{SyntheticAction, TypedTextGuard};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;
use support::DeskFocus;

const FIELD: u64 = 20;
const PASSWORD: u64 = 21;
const NEXT_FIELD: u64 = 22;
const PACE: Duration = Duration::from_millis(crate::budgets::TYPE_CHARACTER_INTERVAL_MS);
/// The time that an application gets to move its focus.
const WAIT: Duration = Duration::from_millis(500);

/// What the application does with the text.
#[derive(Default)]
pub(super) struct Script {
    /// After this many characters the focus moves, once the time has passed.
    moves: Option<(usize, Duration, DeskFocus)>,
    due: Option<(Instant, DeskFocus)>,
    /// Real time passes, so that another task can end the call meanwhile.
    real_time: bool,
    /// What was typed, and how long that took.
    pub(super) typed: String,
    took: Duration,
}

struct Application<'a>(&'a Screen);

impl PerProcessEventTransport for Application<'_> {
    type Event = Option<char>;

    fn wait_between_characters(&mut self, interval: Duration) {
        if !fronting_clock::advance(interval) {
            std::thread::sleep(interval);
        }
    }
    fn process_generation(&mut self, _: u32) -> ProcessGenerationReading {
        ProcessGenerationReading::Started(1)
    }
    fn window_server_visibility(&mut self, _: u32) -> WindowServerVisibility {
        WindowServerVisibility::Visible
    }
    fn post_to_pid(
        &mut self,
        _: u32,
        event: Option<char>,
    ) -> Result<PostCallMade, PostCallFailure> {
        if let Some(character) = event {
            let mut state = self.0.state();
            let script = &mut state.typing;
            script.typed.push(character);
            if let Some((after, delay, focus)) = script.moves {
                if script.typed.chars().count() == after {
                    script.due = Some((fronting_clock::now() + delay, focus));
                }
            }
        }
        move_due_focus(self.0);
        Ok(PostCallMade::public_core_graphics())
    }
}

fn move_due_focus(screen: &Screen) {
    let due = {
        let mut state = screen.state();
        let now = fronting_clock::now();
        state.typing.due.take_if(|(at, _)| *at <= now)
    };
    if let Some((_, focus)) = due {
        screen.desk.state().focus = focus;
    }
}

/// Type as the macOS driver does, into the scripted application.
pub(super) fn post(
    screen: &Screen,
    action: &SyntheticAction,
    guard: &mut dyn TypedTextGuard,
    cancelled: &dyn Fn() -> bool,
) -> Result<DispatchResult, DriverError> {
    let SyntheticAction::TypeText { text } = action else {
        panic!("only text has a guard: {action:?}");
    };
    let characters: Vec<char> = text.chars().collect();
    let events = characters.iter().flat_map(|c| [Some(*c), None]);
    let steps = action
        .step_roles()
        .into_iter()
        .zip(events)
        .map(|(role, event)| SyntheticStep { role, event })
        .collect();
    let type_it = || {
        let started = fronting_clock::now();
        let posted = post_action_sequence(
            ProcessEventTarget {
                pid: TARGET,
                start_time_micros: 1,
            },
            steps,
            TextPacing {
                interval: PACE,
                guard: Some((characters, guard)),
            },
            OpenMenus::Allow,
            &mut Application(screen),
            cancelled,
        );
        screen.state().typing.took = fronting_clock::now() - started;
        posted
    };
    let real_time = screen.state().typing.real_time;
    let report = if real_time {
        type_it()
    } else {
        FakeClock::frozen().run(type_it)
    }
    .map_err(DriverError::SyntheticDispatchFailed)?;
    Ok(DispatchResult {
        accepted_by_platform: true,
        effect_status: EffectStatus::EffectIndeterminate,
        unreadable_subtrees: 0,
        delivery_posts_returned: report.posts_returned,
        delivery_generation_verifications: report.generation_verifications,
    })
}

/// A form with the focus in its first field, which has this role.
fn form(role: &str) -> support::Desk {
    let field = |token, role: &str| RawElement::fixture(token, role);
    let mut desk = support::Desk::new(vec![RawElement::fixture(1, "AXWindow")
        .titled("Sign in")
        .with_children(vec![
            field(FIELD, role),
            field(PASSWORD, "AXSecureTextField"),
            field(NEXT_FIELD, "AXTextField"),
        ])]);
    for (token, role) in [
        (FIELD, role),
        (PASSWORD, "AXSecureTextField"),
        (NEXT_FIELD, "AXTextField"),
    ] {
        desk = desk.with_element(
            token,
            support::DeskElement {
                facts: support::facts(role, &[]),
                ..support::DeskElement::default()
            },
        );
    }
    desk.state().focus = DeskFocus::Element(FIELD);
    desk
}

struct Typing {
    rig: Rig,
    cancel: crate::CancelHandle,
}

impl Typing {
    async fn into(role: &str) -> Self {
        Self::on(form(role)).await
    }

    async fn on(desk: support::Desk) -> Self {
        let rig = rig(AppUse::Background, desk).await;
        rig.read().await;
        // The focus moves between two reads of it, as in a real application.
        let screen = rig.screen.clone();
        rig.desk.state().on_focus_read =
            Some(support::DeskHook(Arc::new(move || move_due_focus(&screen))));
        Self {
            rig,
            cancel: crate::CancelHandle::pending(),
        }
    }

    fn moves(self, after: usize, delay_ms: u64, focus: DeskFocus) -> Self {
        self.rig.screen.state().typing.moves =
            Some((after, Duration::from_millis(delay_ms), focus));
        self
    }

    async fn text(&self, text: &str) -> Value {
        self.rig
            .serve(
                "computer.type",
                json!({"text": text, "target": support::TARGET_BUNDLE_ID}),
                self.cancel.clone(),
            )
            .await
    }

    fn typed(&self) -> String {
        self.rig.screen.state().typing.typed.clone()
    }

    /// How long the typing waited beyond the pace of its characters.
    fn waited(&self, text: &str) -> Duration {
        self.rig.screen.state().typing.took - PACE * (text.chars().count() as u32 - 1)
    }
}

fn assert_stopped(reply: &Value, reason: &str, typed: usize, remedy: &str) {
    assert_eq!(reply["outcome"], "secure_field_refused", "{reply}");
    assert_eq!(reply["reason"], reason, "{reply}");
    assert_eq!(reply["posts_returned"], 2 * typed, "{reply}");
    assert_eq!(reply["effect_status"], "effect_indeterminate", "{reply}");
    assert_eq!(reply["remedy"], remedy, "{reply}");
}

#[tokio::test]
async fn a_tab_into_a_password_field_stops_right_behind_the_tab() {
    // One of the characters needs two UTF-16 units. It counts as one.
    let typing = Typing::into("AXTextField")
        .await
        .moves(3, 0, DeskFocus::Element(PASSWORD));
    let reply = typing.text("a🦀\tSECRET").await;
    assert_eq!(typing.typed(), "a🦀\t");
    assert_stopped(
        &reply,
        "secure_field_focused",
        3,
        "the focus moved to a secure text field after 3 of 9 characters, and the rest was not \
         typed. Ask the person to type it themselves",
    );
}

#[tokio::test]
async fn a_tab_into_an_ordinary_field_goes_on_at_once() {
    let typing = Typing::into("AXTextField")
        .await
        .moves(3, 0, DeskFocus::Element(NEXT_FIELD));
    let text = "al\tnext";
    let reply = typing.text(text).await;
    assert_eq!(typing.typed(), text, "{reply}");
    assert_eq!(typing.waited(text), Duration::ZERO);
}

#[tokio::test]
async fn a_focus_that_moves_late_is_still_seen() {
    for (delay_ms, role, character) in [
        (100, "AXTextField", '\t'),
        (490, "AXTextArea", '\t'),
        (100, "AXTextField", '\n'),
    ] {
        let typing = Typing::into(role)
            .await
            .moves(3, delay_ms, DeskFocus::Element(PASSWORD));
        let reply = typing.text(&format!("al{character}SECRET")).await;
        assert_eq!(typing.typed(), format!("al{character}"), "{reply}");
        assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
    }
}

/// A Tab that stays in the text, as in an editor.
#[tokio::test]
async fn a_focus_that_stays_lets_the_text_go_on_after_the_wait() {
    let typing = Typing::into("AXTextArea").await;
    let text = "a\tb\tc";
    let reply = typing.text(text).await;
    assert_eq!(typing.typed(), text, "{reply}");
    assert_eq!(typing.waited(text), 2 * WAIT);
}

#[tokio::test]
async fn line_breaks_in_a_field_with_several_lines_do_not_wait() {
    let text = "one\ntwo\r\nthree";
    let typing = Typing::into("AXTextArea").await;
    let reply = typing.text(text).await;
    assert_eq!(typing.typed(), text, "{reply}");
    assert_eq!(typing.waited(text), Duration::ZERO);

    let typing = Typing::into("AXTextField").await;
    typing.text(text).await;
    assert_eq!(typing.waited(text), 3 * WAIT);
}

/// The application names no focused element, neither before nor after the Tab,
/// but one of its elements carries its own focused flag.
#[tokio::test]
async fn an_app_that_names_no_focus_is_looked_through_after_the_wait() {
    for (flagged, stops) in [
        (Some(PASSWORD), true),
        (Some(NEXT_FIELD), false),
        (None, false),
    ] {
        let desk = form("AXTextField");
        desk.state().focus = DeskFocus::Nothing;
        let typing = Typing::on(desk).await;
        let (screen, desk) = (typing.rig.screen.clone(), typing.rig.desk.clone());
        typing.rig.desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
            if screen.state().typing.typed.ends_with('\t') {
                mark_focused(&desk, flagged);
            }
        })));
        let text = "al\tSECRET";
        let reply = typing.text(text).await;
        if stops {
            assert_eq!(typing.typed(), "al\t", "{reply}");
            assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
        } else {
            assert_eq!(typing.typed(), text, "{flagged:?}: {reply}");
            assert_eq!(typing.waited(text), WAIT);
        }
    }
}

fn mark_focused(desk: &support::Desk, token: Option<u64>) {
    let mut state = desk.state();
    for (child, name) in state.roots[0]
        .children
        .iter_mut()
        .zip([FIELD, PASSWORD, NEXT_FIELD])
    {
        child.focused = token == Some(name);
    }
}

#[tokio::test]
async fn an_app_that_does_not_answer_after_a_tab_gets_no_more_text() {
    let typing = Typing::into("AXTextField")
        .await
        .moves(3, 0, DeskFocus::Unreadable);
    let reply = typing.text("al\tSECRET").await;
    assert_eq!(typing.typed(), "al\t");
    assert_stopped(
        &reply,
        "focus_unreadable",
        3,
        "the application's focused element could not be read after 3 of 9 characters, so a \
         secure field could not be ruled out, and the rest was not typed. Read the state before \
         going on",
    );
}

#[tokio::test]
async fn a_cancel_during_the_wait_ends_it() {
    let typing = Typing::into("AXTextField").await;
    let (screen, cancel) = (typing.rig.screen.clone(), typing.cancel.clone());
    typing.rig.desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
        if screen.state().typing.typed.ends_with('\t') {
            cancel.cancel();
        }
    })));
    let reply = typing.text("al\tSECRET").await;
    assert_eq!(typing.typed(), "al\t");
    assert_eq!(reply["outcome"], "cancelled", "{reply}");
    assert_eq!(reply["posts_returned"], 6, "{reply}");
    assert!(typing.rig.screen.state().typing.took < PACE * 3 + WAIT);
}

/// Nothing is typed after the last character, so nothing is read for it.
#[tokio::test]
async fn a_control_character_at_the_end_reads_nothing() {
    let mut reads = Vec::new();
    for text in ["ab", "a\t"] {
        let typing = Typing::into("AXTextField").await;
        let read = Arc::new(AtomicUsize::new(0));
        let (count, screen) = (Arc::clone(&read), typing.rig.screen.clone());
        typing.rig.desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
            // The readings before the text and those of the readback have no
            // clock of their own.
            if FakeClock::current().is_some() && !screen.state().typing.typed.is_empty() {
                count.fetch_add(1, Ordering::SeqCst);
            }
        })));
        let reply = typing.text(text).await;
        assert_eq!(typing.typed(), text, "{reply}");
        assert_eq!(typing.waited(text), Duration::ZERO);
        reads.push(read.load(Ordering::SeqCst));
    }
    assert_eq!(reads, [0, 0]);
}

#[test]
fn the_refusal_says_nothing_was_posted_only_when_nothing_was() {
    use super::super::keystrokes::{FocusRefusal, TypedPart};
    for refusal in [FocusRefusal::Secure, FocusRefusal::Unreadable] {
        let after = |typed| refusal.reply_after(TypedPart { typed, total: 5 });
        assert_eq!(after(0), refusal.reply());
        let part = after(2);
        assert_eq!(part["reason"], refusal.reply()["reason"]);
        let remedy = part["remedy"].as_str().unwrap();
        assert!(remedy.contains("after 2 of 5 characters"), "{remedy}");
        assert!(!remedy.contains("nothing was posted"), "{remedy}");
    }
}

/// The time of a call can end while the application is asked for its focus. That
/// question then fails, and the call still ends for its time.
#[tokio::test]
async fn a_text_that_runs_out_of_time_during_the_wait_reports_what_was_sent() {
    for focus in [DeskFocus::Element(FIELD), DeskFocus::Unreadable] {
        let typing = Typing::into("AXTextArea").await;
        let terminal = terminal_for(json!({"name": "computer_use", "arguments": {
            "action": "type", "target": support::TARGET_BUNDLE_ID, "text": "a\tb",
        }}));
        let (screen, desk) = (typing.rig.screen.clone(), typing.rig.desk.clone());
        let stopping = Arc::clone(&terminal);
        let last_read = StdMutex::new(None);
        typing.rig.desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
            if screen.state().typing.typed != "a\t" {
                return;
            }
            desk.state().focus = focus;
            // The full look asks once more in the same instant as the last of
            // the readings that wait for the focus to move.
            let now = fronting_clock::now();
            let full_look = last_read.lock().unwrap().replace(now) == Some(now);
            if focus != DeskFocus::Unreadable || full_look {
                stopping.stop(crate::TerminalCause::Deadline);
            }
        })));
        crate::CALL_TERMINAL
            .scope(Arc::clone(&terminal), typing.text(&"a\t".repeat(60)))
            .await;
        assert_eq!(typing.typed(), "a\t");
        let remedy = terminal
            .stopped_typing_remedy(crate::terminal_arbiter::HeldState::NoneHeld)
            .expect("the count is known when the call answers");
        assert!(
            remedy.starts_with("The typing was stopped after 4 key events were sent"),
            "{remedy}"
        );
    }
}

/// A text with many Tabs runs out of the call's time while it waits for the
/// focus. The reply says how much was sent, or the agent types it all again.
#[cfg(target_os = "macos")]
#[tokio::test(start_paused = true)]
async fn a_call_whose_time_ends_during_the_wait_says_how_much_was_typed() {
    let mut planes = crate::computer_consent_wire_tests::planes();
    Arc::make_mut(&mut planes.computer_admitted).insert("computer.type".into());
    let desk = form("AXTextArea");
    let screen = Screen::new(&desk);
    screen.state().typing.real_time = true;
    let waiting = Arc::new(tokio::sync::Notify::new());
    let (seen, notify) = (screen.clone(), Arc::clone(&waiting));
    desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
        if seen.state().typing.typed == "a\t" {
            notify.notify_one();
        }
    })));
    let driver_screen = screen.clone();
    planes.computer_for_test = Some(Arc::new(
        ComputerPlane::with_synthetic_driver(
            computer_audit(crate::JournalPersistence::Isolated).unwrap(),
            move || {
                turn_stop_driver::Driver::fronted(Box::new(FakeDriver {
                    screen: driver_screen.clone(),
                    hooks: None,
                    pointer_guard: None,
                    typed_text_guard: None,
                }))
            },
        )
        .with_permission_liveness(support::live_permissions())
        .with_session_lock_for_test(Some(false))
        .with_app_state_source(desk.source()),
    ));
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let request = subc_protocol::Frame::build_with_version(
        crate::PROTOCOL_VERSION,
        subc_protocol::FrameType::Request,
        crate::wire::control_flags(),
        7,
        1,
        821,
        serde_json::to_vec(&json!({"name": "computer_use", "arguments": {
            "action": "type", "target": support::TARGET_BUNDLE_ID,
            "text": "a\t".repeat(60),
        }}))
        .unwrap(),
    )
    .unwrap();
    crate::handle_frame_for_test(request, &tx, &planes)
        .await
        .unwrap();
    let service = planes.consent_test.as_ref().unwrap();
    let question = service.card(7, 1).await;
    assert!(service.answer(
        question.header.corr,
        crate::cingulate_client::ScriptedAnswer::Answered(json!({"decision":"allow_30m"}))
    ));
    tokio::select! {
        () = waiting.notified() => {}
        early = rx.recv() => panic!(
            "the text must reach the application: {}",
            String::from_utf8_lossy(&early.unwrap().body)
        ),
    }
    tokio::time::advance(Duration::from_millis(crate::budgets::MAX_ACTION_WORK_MS)).await;
    let reply = rx.recv().await.unwrap();
    let body = String::from_utf8_lossy(&reply.body).into_owned();
    assert!(
        body.contains("The typing was stopped after 4 key events were sent"),
        "{body}"
    );
    assert!(body.contains("action_deadline_exceeded"), "{body}");
    assert_eq!(screen.state().typing.typed, "a\t");
}
