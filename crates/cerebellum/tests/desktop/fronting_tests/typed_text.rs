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
const PACE: Duration =
    Duration::from_millis(cerebellum::computer_capability::budgets::TYPE_CHARACTER_INTERVAL_MS);
/// The time that an application gets to move its focus.
const WAIT: Duration = Duration::from_millis(500);

/// What the application does with the text.
#[derive(Default)]
pub(super) struct Script {
    /// After this many characters the focus moves, once the time has passed.
    /// After none, it has moved since the check before the text.
    moves: Vec<(usize, Duration, DeskFocus)>,
    due: Option<(Instant, DeskFocus)>,
    /// What each key costs beyond the pace.
    slow: Duration,
    /// Real time passes, so that another task can end the call meanwhile.
    real_time: bool,
    /// What was typed, and how long that took.
    pub(super) typed: String,
    took: Duration,
}

impl Script {
    fn moved_after(&self, typed: usize) -> Option<(Duration, DeskFocus)> {
        self.moves
            .iter()
            .find(|(after, ..)| *after == typed)
            .map(|(_, delay, focus)| (*delay, *focus))
    }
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
            fronting_clock::advance(self.0.state().typing.slow);
            let mut state = self.0.state();
            let script = &mut state.typing;
            script.typed.push(character);
            let typed = script.typed.chars().count();
            if let Some((delay, focus)) = script.moved_after(typed) {
                script.due = Some((fronting_clock::now() + delay, focus));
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
    if let Some(focus) = screen.state().typing.moved_after(0).map(|(_, focus)| focus) {
        screen.desk.state().focus = focus;
    }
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
    cancel: cerebellum_permissions::cancel_handle::CancelHandle,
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
            cancel: cerebellum_permissions::cancel_handle::CancelHandle::pending(),
        }
    }

    fn moves(self, after: usize, delay_ms: u64, focus: DeskFocus) -> Self {
        self.rig
            .screen
            .state()
            .typing
            .moves
            .push((after, Duration::from_millis(delay_ms), focus));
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

/// The field doesn't show the text. It went out all the same, so typing it again
/// could put it there twice.
#[tokio::test]
async fn a_sent_text_that_was_not_seen_says_so_and_asks_for_a_read() {
    use cerebellum_core::reply_notes::{InputPosted, Posted, INPUT_POSTED};
    let typing = Typing::into("AXTextField").await;
    let posted = InputPosted::default();
    let reply = INPUT_POSTED.scope(posted.clone(), typing.text("abc")).await;
    assert_eq!(typing.typed(), "abc");
    assert_eq!(reply["outcome"], "delivery_unconfirmed", "{reply}");
    assert_eq!(
        reply["remedy"],
        "None of the text was confirmed. It was sent, but not seen in the app. Call read_state before you type again.",
        "{reply}"
    );
    assert_eq!(posted.get(), Some(&Posted::Text));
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

/// In a field of one line a Tab is meant to leave it. When it doesn't, the rest
/// would be added to the field before, or reach a password field late.
#[tokio::test]
async fn a_tab_that_leaves_the_focus_in_a_field_of_one_line_ends_the_text() {
    let typing = Typing::into("AXTextField")
        .await
        .moves(3, 600, DeskFocus::Element(PASSWORD));
    let reply = typing.text("al\tSECRET").await;
    assert_eq!(typing.typed(), "al\t", "{reply}");
    assert_stopped(
        &reply,
        "focus_not_moved",
        3,
        "The typing stopped after 3 of 9 characters. Call read_state to see what each field \
         holds. Then fill the next field by its element, or press Tab with keys, before you type \
         the rest.",
    );
    // A cell of a table can stay the focused element of the next one, too.
    for role in ["AXCell", "AXComboBox"] {
        let typing = Typing::into(role).await;
        let reply = typing.text("a\tb").await;
        assert_eq!(typing.typed(), "a\tb", "{role}: {reply}");
    }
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

/// The application names no focused element right before the Tab. The one that it
/// names first afterwards can still be the one that the Tab is about to leave.
#[tokio::test]
async fn a_field_that_is_named_first_after_the_tab_can_be_the_old_one() {
    for (role, before_text, first, moves) in [
        ("AXTextField", DeskFocus::Nothing, NEXT_FIELD, true),
        ("AXTextField", DeskFocus::Element(FIELD), NEXT_FIELD, true),
        // Only a line break may go on at once in a field with several lines.
        ("AXTextArea", DeskFocus::Nothing, FIELD, true),
        ("AXTextField", DeskFocus::Nothing, NEXT_FIELD, false),
    ] {
        let desk = form(role);
        desk.state().focus = before_text;
        let typing = Typing::on(desk)
            .await
            .moves(1, 0, DeskFocus::Nothing)
            .moves(3, 0, DeskFocus::Element(first));
        let (screen, desk) = (typing.rig.screen.clone(), typing.rig.desk.clone());
        let first_read = StdMutex::new(None);
        typing.rig.desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
            if moves && screen.state().typing.typed.ends_with('\t') {
                let now = fronting_clock::now();
                let first_read = *first_read.lock().unwrap().get_or_insert(now);
                if now - first_read >= Duration::from_millis(30) {
                    desk.state().focus = DeskFocus::Element(PASSWORD);
                }
            }
        })));
        let text = "al\tSECRET";
        let reply = typing.text(text).await;
        if moves {
            assert_eq!(typing.typed(), "al\t", "{role}, {before_text:?}: {reply}");
            assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
        } else {
            assert_eq!(typing.typed(), text, "{reply}");
            assert_eq!(typing.waited(text), WAIT);
        }
    }
}

/// A card number that is complete passes the focus on to the next field by
/// itself, so the field before the text is not the one that the Tab leaves.
#[tokio::test]
async fn a_tab_after_a_field_that_passed_the_focus_on_is_still_waited_for() {
    let typing = Typing::into("AXTextField")
        .await
        .moves(2, 0, DeskFocus::Element(NEXT_FIELD))
        .moves(4, 30, DeskFocus::Element(PASSWORD));
    let reply = typing.text("421\tSECRET").await;
    assert_eq!(typing.typed(), "421\t", "{reply}");
    assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
}

/// Time passes between the check before the text and its first character.
#[tokio::test]
async fn a_tab_as_the_first_character_leaves_the_field_that_has_the_focus_then() {
    let typing = Typing::into("AXTextField")
        .await
        .moves(0, 0, DeskFocus::Element(NEXT_FIELD))
        .moves(1, 30, DeskFocus::Element(PASSWORD));
    let reply = typing.text("\tSECRET").await;
    assert_eq!(typing.typed(), "\t", "{reply}");
    assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
}

/// The second Tab leaves the field that the first one moved to.
#[tokio::test]
async fn a_second_tab_is_compared_with_the_field_that_the_first_one_reached() {
    let typing = Typing::into("AXTextField")
        .await
        .moves(3, 0, DeskFocus::Element(NEXT_FIELD))
        .moves(6, 30, DeskFocus::Element(PASSWORD));
    let reply = typing.text("al\tbo\tSECRET").await;
    assert_eq!(typing.typed(), "al\tbo\t", "{reply}");
    assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
}

/// The application names the element, but not what it is.
#[tokio::test]
async fn a_new_field_that_says_nothing_about_itself_gets_no_text() {
    const UNKNOWN: u64 = 99;
    let typing = Typing::into("AXTextField")
        .await
        .moves(3, 0, DeskFocus::Element(UNKNOWN));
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

/// The rest of the text went into a password field that nobody was asked about.
/// The Tab is not posted, so the person finds the focus where that happened.
#[tokio::test]
async fn a_text_that_is_found_in_a_password_field_stops_before_the_tab() {
    let typing = Typing::into("AXTextField")
        .await
        .moves(1, 0, DeskFocus::Element(PASSWORD));
    let reply = typing.text("ab\tSECRET").await;
    assert_eq!(typing.typed(), "ab");
    assert_stopped(
        &reply,
        "secure_field_focused",
        2,
        "the focus moved to a secure text field after 2 of 9 characters, and the rest was not \
         typed. Ask the person to type it themselves",
    );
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
    use super::super::keystrokes::FocusRefusal;
    for refusal in [
        FocusRefusal::Secure,
        FocusRefusal::Unreadable,
        FocusRefusal::TabStayed,
    ] {
        let after = |typed| refusal.reply_after(keystrokes::typed_part(typed, 5));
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
                stopping.stop(cerebellum::TerminalCause::Deadline);
            }
        })));
        cerebellum::for_tests::with_terminal(Arc::clone(&terminal), typing.text(&"a\t".repeat(60)))
            .await;
        assert_eq!(typing.typed(), "a\t");
        let remedy = terminal
            .stopped_typing_remedy(cerebellum::HeldState::NoneHeld)
            .expect("the count is known when the call answers");
        assert!(
            remedy.starts_with("The typing was stopped after 4 key events were sent"),
            "{remedy}"
        );
    }
}

/// Every Tab that stays in the text costs the whole wait. The waits count
/// towards the time for posting, and the call ends when that is over.
#[tokio::test]
async fn a_text_with_many_tabs_ends_with_the_time_for_posting() {
    let typing = Typing::into("AXTextArea").await;
    let text = "a\t".repeat(200);
    let terminal = terminal_for(json!({"name": "computer_use", "arguments": {
        "action": "type", "target": support::TARGET_BUNDLE_ID, "text": text,
    }}));
    cerebellum::for_tests::with_terminal(Arc::clone(&terminal), typing.text(&text)).await;
    let took = typing.rig.screen.state().typing.took;
    let phase = Duration::from_millis(cerebellum::computer_capability::budgets::TYPE_POST_PHASE_MS);
    assert!(
        (phase - PACE..=phase + PACE).contains(&took),
        "{took:?} for {} characters",
        typing.typed().len()
    );
    let remedy = terminal
        .stopped_typing_remedy(cerebellum::HeldState::NoneHeld)
        .unwrap();
    let sent = format!("after {} key events were sent", 2 * typing.typed().len());
    assert!(remedy.contains(&sent), "{remedy}");
}

/// Line breaks in a text area wait for nothing, so a long text of lines isn't
/// cut off, even when each key takes longer than planned.
#[tokio::test]
async fn a_long_text_of_lines_is_not_cut_off() {
    let typing = Typing::into("AXTextArea").await;
    typing.rig.screen.state().typing.slow = Duration::from_millis(5);
    let text = "a\n".repeat(cerebellum::computer_capability::budgets::TYPE_MAX_CHARACTERS / 2);
    let terminal = terminal_for(json!({"name": "computer_use", "arguments": {
        "action": "type", "target": support::TARGET_BUNDLE_ID, "text": text,
    }}));
    cerebellum::for_tests::with_terminal(terminal, typing.text(&text)).await;
    assert_eq!(typing.typed(), text);
}

/// The call's own deadline ends while the text waits for the focus. The reply
/// says how much was sent, or the agent types it all again.
#[cfg(target_os = "macos")]
#[tokio::test(start_paused = true)]
async fn a_call_whose_time_ends_during_the_wait_says_how_much_was_typed() {
    let mut planes = cerebellum::for_tests::consent_planes();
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
    cerebellum::for_tests::script_desktop(
        &mut planes,
        Arc::new(
            ComputerPlane::with_synthetic_driver(move || {
                turn_stop_driver::Driver::fronted(Box::new(FakeDriver {
                    screen: driver_screen.clone(),
                    hooks: None,
                    pointer_guard: None,
                    typed_text_guard: None,
                }))
            })
            .with_permission_liveness(support::live_permissions())
            .with_session_lock_for_test(Some(false))
            .with_app_state_source(desk.source()),
        ),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let request = subc_protocol::Frame::build_with_version(
        subc_protocol::PROTOCOL_VERSION,
        subc_protocol::FrameType::Request,
        cerebellum::wire::control_flags(),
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
    cerebellum::handle_frame_for_test(request, &tx, &planes)
        .await
        .unwrap();
    let service = cerebellum::for_tests::consent_service(&planes).unwrap();
    let question = service.card(7, 1).await;
    assert!(service.answer(
        question.header.corr,
        cerebellum::cingulate_client::ScriptedAnswer::Answered(json!({"decision":"allow_30m"}))
    ));
    tokio::select! {
        () = waiting.notified() => {}
        early = rx.recv() => panic!(
            "the text must reach the application: {}",
            String::from_utf8_lossy(&early.unwrap().body)
        ),
    }
    // The call's timer counts from its arrival and includes the longest wait in
    // the queue and for the person, not only the work.
    tokio::time::advance(Duration::from_millis(
        cerebellum::budgets::COMPUTER_ENVELOPE_MS,
    ))
    .await;
    let reply = rx.recv().await.unwrap();
    let body = String::from_utf8_lossy(&reply.body).into_owned();
    assert!(
        body.contains("The typing was stopped after 4 key events were sent"),
        "{body}"
    );
    assert!(body.contains("action_deadline_exceeded"), "{body}");
    assert_eq!(screen.state().typing.typed, "a\t");
}
