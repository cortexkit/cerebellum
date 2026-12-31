//! An application can move its focus to a password field as it comes forward, as
//! a password manager does. Its focus before the front says nothing about that.

use super::*;
use support::DeskFocus;

const FIELD: u64 = 20;
const PASSWORD: u64 = 21;

/// A background application with the focus in an ordinary field.
async fn mail_rig(mode: AppUse) -> Rig {
    let field = |role: &str| support::DeskElement {
        facts: support::facts(role, &[]),
        ..support::DeskElement::default()
    };
    let desk = mail_desk()
        .with_element(FIELD, field("AXTextField"))
        .with_element(PASSWORD, field("AXSecureTextField"));
    desk.state().focus = DeskFocus::Element(FIELD);
    let rig = rig(AppUse::Background, desk).await;
    rig.read().await;
    rig.with_mode(mode)
}

impl Rig {
    async fn shortcut(&self) -> Value {
        self.call_under(&under_terminal(), "computer.keys", command_chord())
            .await
    }

    fn posts(&self) -> usize {
        self.screen
            .log()
            .iter()
            .filter(|line| *line == "post")
            .count()
    }
}

#[tokio::test]
async fn a_focus_that_moves_as_the_app_comes_forward_refuses_like_one_before_the_front() {
    use super::super::keystrokes::FocusRefusal;
    for (focus, refusal) in [
        (DeskFocus::Element(PASSWORD), FocusRefusal::Secure),
        (DeskFocus::Unreadable, FocusRefusal::Unreadable),
    ] {
        let rig = mail_rig(AppUse::Background).await;
        rig.screen.state().focus_on_front = Some((1, focus));
        let reply = rig.shortcut().await;
        assert_eq!(rig.posts(), 0, "{reply}");
        let before_a_front = refusal.reply();
        for key in ["outcome", "reason", "remedy"] {
            assert_eq!(reply[key], before_a_front[key], "{reply}");
        }
        assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
        assert_eq!(reply["posts_returned"], 0, "{reply}");
        assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
        assert_eq!(rig.screen.frontmost(), Some(PREVIOUS));
        assert!(!rig.lock.held());
    }
}

/// The first front finds no measured restore, so it only measures one. The
/// focus is ordinary until the second front brings the application forward.
///
/// This covers the bracket and the hooks, which get their check here. That a
/// call gives it to them is shown by the test above.
#[tokio::test]
async fn a_focus_that_moves_behind_the_second_front_refuses() {
    use cerebellum_computer::dispatch::{BracketPlan, BracketStop};
    for (moves, posts) in [(true, 0), (false, 1)] {
        let rig = mail_rig(AppUse::Background).await;
        {
            let mut state = rig.screen.state();
            state.measured_restore_ms = None;
            state.front_delay_ms = Some(10);
            state.focus_on_front = moves.then_some((2, DeskFocus::Element(PASSWORD)));
        }
        let mut hooks = CellHooks::new(restore_parts(&rig.lock).await);
        hooks.allow_second_front(
            super::super::fronting::SecondFront::retaking(rig.lock.clone(), Arc::default(), || {
                true
            })
            .unless_focus_is_secure(
                rig.desk.source(),
                support::grant(),
                super::super::quarantine::CallWork::current(),
            ),
        );
        recheck_front_focus(&hooks, rig.desk.source(), support::grant());
        let report = FakeClock::frozen()
            .run(|| {
                cerebellum_computer::platform::run_hooked_fronted(
                    &mut FakeBracket(rig.screen.clone()),
                    &mut UserIdleEstimator::new(),
                    BracketPlan {
                        target_pid: TARGET,
                        units: 1,
                        maximum_interval_ms: cerebellum_computer::dispatch::RESTORE_WAIT_MS,
                        maximum_seize_detection_latency_ms: 50,
                    },
                    &|| false,
                    &mut hooks,
                    None,
                )
            })
            .report;
        assert_eq!(report.chunks, 2, "{report:?} {:?}", rig.screen.log());
        assert_eq!(rig.posts(), posts, "{report:?}");
        assert_eq!(report.restore, RestoreStatus::Restored, "{report:?}");
        assert_eq!(rig.screen.frontmost(), Some(PREVIOUS));
        assert_eq!(hooks.focus_refusal().is_some(), moves);
        assert_eq!(
            matches!(&report.stop, Some(BracketStop::PostFailed(failure)) if failure.posts_returned == 0),
            moves,
            "{report:?}"
        );
    }
}

/// The answer is good, but it comes when the front has no time left for the
/// shortcut and the way back.
#[tokio::test]
async fn an_answer_that_takes_too_long_sends_nothing() {
    for (takes_ms, posts) in [
        (5, 1),
        (
            cerebellum::computer_capability::budgets::FRONTING_BRACKET_MS + 1,
            0,
        ),
    ] {
        let rig = mail_rig(AppUse::Background).await;
        let screen = rig.screen.clone();
        rig.desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
            if screen.frontmost() == Some(TARGET) {
                screen.advance(takes_ms);
            }
        })));
        let reply = rig.shortcut().await;
        assert_eq!(rig.posts(), posts, "{takes_ms} ms: {reply}");
        assert_eq!(reply["fronting"]["restore"], "restored", "{reply}");
        assert_eq!(
            reply["effect_status"] == "not_dispatched",
            posts == 0,
            "{reply}"
        );
        assert_eq!(rig.screen.frontmost(), Some(PREVIOUS));
    }
}

#[tokio::test]
async fn an_ordinary_focus_is_read_once_in_front_and_gets_the_shortcut() {
    let rig = mail_rig(AppUse::Background).await;
    let screen = rig.screen.clone();
    rig.desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
        if screen.frontmost() == Some(TARGET) {
            screen.state().log.push("focus".into());
        }
    })));
    let reply = rig.shortcut().await;
    let log = rig.screen.log();
    assert_eq!(
        log[..4],
        [
            "front:4242",
            "focus",
            "post",
            &format!("restore:{PREVIOUS}")
        ],
        "{reply}"
    );
}

/// In foreground mode the application stays in front, and the text goes out
/// once the badge, the agent's cursor on the screen, has moved to the field. The
/// password field can come up meanwhile, after the focus was read for the first
/// time in front.
#[tokio::test]
async fn text_is_not_typed_into_a_password_field_that_came_up_behind_the_front() {
    for moves in [false, true] {
        let rig = mail_rig(AppUse::Foreground).await;
        let (desk, screen) = (rig.desk.clone(), rig.screen.clone());
        // In front the focus is read once to record what our own front changed,
        // then to check it. It moves right behind that check.
        let mut reads = 0;
        let moving = StdMutex::new(move || {
            reads += usize::from(screen.frontmost() == Some(TARGET));
            if moves && reads == 2 {
                desk.state().focus = DeskFocus::Element(PASSWORD);
            }
        });
        rig.desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
            moving.lock().unwrap()()
        })));
        let reply = rig
            .call(
                "computer.type",
                json!({"text": "hi", "target": support::TARGET_BUNDLE_ID}),
            )
            .await;
        assert_eq!(reply["fronting"]["fronted"], true, "{reply}");
        assert_eq!(rig.posts(), usize::from(!moves), "{reply}");
        if moves {
            assert_eq!(reply["reason"], "secure_field_focused", "{reply}");
            assert_eq!(reply["effect_status"], "not_dispatched", "{reply}");
        }
    }
}

/// Every message to an application that hangs in front waits no longer than the
/// front has left.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn an_app_that_hangs_in_front_costs_only_what_the_front_has_left() {
    use cerebellum_macos::ax_budget;

    const LEFT: Duration = Duration::from_millis(40);
    let waits = Arc::new(StdMutex::new(Vec::new()));
    let desk = mail_desk();
    desk.state().focus = DeskFocus::Unreadable;
    let seen = Arc::clone(&waits);
    desk.state().on_focus_read = Some(support::DeskHook(Arc::new(move || {
        let wait = ax_budget::messaging_timeout(Duration::from_secs(2));
        seen.lock().unwrap().push(wait);
    })));
    let mut hooks = CellHooks::new(restore_parts(&FrontingLock::isolated()).await);
    assert!(!hooks.checks_focus_in_front());
    cerebellum_desktop::for_tests::fronting::recheck_front_focus(
        &hooks,
        desk.source(),
        support::grant(),
    );
    assert!(hooks.checks_focus_in_front());
    assert_eq!(
        FrontedDispatchHooks::check_focus_in_front(&mut hooks, LEFT),
        Err("focus_unreadable")
    );
    let waits = waits.lock().unwrap();
    assert_eq!(waits.len(), 1);
    assert!(waits[0] <= LEFT, "{waits:?}");
    assert_eq!(ax_budget::remaining(), None, "the limit ends with the read");
}
